//! `System.Runtime.InteropServices.Marshal` services over the P/Invoke marshallers
//! (`crate::pinvoke`): native sizes, structure conversion and delegates as function pointers.

use super::reflection::{qcall_type, set_out, slot_value};
use crate::bind::{Addr, CilCtx};
use crate::objects::obj_of;
use crate::pinvoke::layout::layout_of;
use crate::value::Value;

type R<T> = Result<T, Value>;

fn argument(rt: &mut CilCtx, message: String) -> Value {
    crate::bind::throw(rt, "System.ArgumentException", &message)
}

/// NativeLibrary.TryLoad and TryGetExport return false and clear their output
/// handles on failure. Only the throwing overloads should raise an exception.
#[cfg(not(feature = "interop"))]
fn unavailable_lookup(rt: &mut CilCtx, required: bool) -> R<isize> {
    if required {
        Err(crate::pinvoke::unsupported(rt))
    } else {
        Ok(0)
    }
}

/// The type of a boxed struct or formatted class and the address of its fields.
fn structure(rt: &mut CilCtx, v: &Value) -> R<(crate::types::TypeId, usize)> {
    let Some(t) = rt.type_of_value(v) else { return rt.null_ref() };
    let body = obj_of(v).map_or(0, |o| o.body() as usize);
    Ok((t, body))
}

#[lumen_bind::module(name = "interop")]
pub mod interop {
    use super::*;

    #[op(rename(cil = "QCall!NativeLibrary_LoadByName"))]
    pub fn load_by_name(rt: &mut CilCtx, name: Addr, assembly: Addr, has_flags: i32, flags: u32, required: i32) -> Result<isize, Value> {
        if name.0 == 0 {
            return rt.null_ref();
        }
        #[cfg(feature = "interop")]
        {
            let caller = super::super::assembly::qcall_id(rt, assembly)?;
            // SAFETY: the UTF-16 interop stub pins this terminated string until return.
            let name = unsafe { super::super::win::wide_string(name.0) };
            let search = if has_flags != 0 { flags } else { 0 };
            crate::pinvoke::load_explicit(rt, &name, Some(caller), search, required != 0)
        }
        #[cfg(not(feature = "interop"))]
        {
            let _ = (assembly, has_flags, flags);
            unavailable_lookup(rt, required != 0)
        }
    }

    #[op(rename(cil = "override System.Runtime.InteropServices.NativeLibrary::LoadFromPath(string,bool)"))]
    pub fn load_path(rt: &mut CilCtx, path: Value, required: bool) -> Result<isize, Value> {
        let Some(_chars) = crate::objects::chars_of(&path) else { return rt.null_ref() };
        #[cfg(feature = "interop")]
        {
            crate::pinvoke::load_explicit(rt, &String::from_utf16_lossy(_chars), None, 0, required)
        }
        #[cfg(not(feature = "interop"))]
        {
            unavailable_lookup(rt, required)
        }
    }

    #[op(rename(cil = "override System.Runtime.InteropServices.NativeLibrary::GetSymbol(i,string,bool)"))]
    pub fn get_symbol(rt: &mut CilCtx, handle: Addr, name: Value, required: bool) -> Result<isize, Value> {
        let Some(_chars) = crate::objects::chars_of(&name) else { return rt.null_ref() };
        #[cfg(feature = "interop")]
        {
            crate::pinvoke::symbol_explicit(rt, handle.0, &String::from_utf16_lossy(_chars), required)
        }
        #[cfg(not(feature = "interop"))]
        {
            let _ = handle;
            unavailable_lookup(rt, required)
        }
    }

    #[op(rename(cil = "override System.Runtime.InteropServices.NativeLibrary::FreeLib(i)"))]
    pub fn free_library(rt: &mut CilCtx, handle: Addr) -> Result<(), Value> {
        #[cfg(feature = "interop")]
        {
            crate::pinvoke::free_explicit(rt, handle.0)
        }
        #[cfg(not(feature = "interop"))]
        {
            if handle.0 == 0 { Ok(()) } else { Err(crate::pinvoke::unsupported(rt)) }
        }
    }

    #[op(rename(cil = "QCall!MarshalNative_SizeOfHelper"))]
    pub fn size_of_helper(rt: &mut CilCtx, t: Addr, throw_if_not_marshalable: i32) -> Result<i32, Value> {
        let t = qcall_type(rt, t)?;
        match crate::pinvoke::native_size(rt, t) {
            Ok(n) => Ok(n as i32),
            Err(_) if throw_if_not_marshalable == 0 => Ok(0),
            Err(e) => Err(argument(rt, e)),
        }
    }

    #[op(rename(cil = "QCall!MarshalNative_GetFunctionPointerForDelegateInternal"))]
    pub fn function_pointer_for_delegate(rt: &mut CilCtx, d: Addr) -> Result<Addr, Value> {
        let d = slot_value(d);
        if d.is_null() {
            return rt.null_ref();
        }
        Ok(Addr(crate::pinvoke::delegate_pointer(rt, &d)? as usize))
    }

    #[op(rename(cil = "QCall!MarshalNative_GetDelegateForFunctionPointerInternal"))]
    pub fn delegate_for_function_pointer(rt: &mut CilCtx, ptr: Addr, t: Addr, out: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, t)?;
        let d = crate::pinvoke::delegate_for_pointer(rt, ptr.0 as u64, t)?;
        set_out(out, &d);
        Ok(())
    }

    #[op(rename(cil = "override System.Runtime.InteropServices.Marshal::StructureToPtr(object,i,bool)"))]
    pub fn structure_to_ptr(rt: &mut CilCtx, structure_obj: Value, ptr: Addr, delete_old: bool) -> Result<(), Value> {
        if ptr.0 == 0 || structure_obj.is_null() {
            return Err(crate::bind::throw(rt, "System.ArgumentNullException", "Value cannot be null."));
        }
        let (t, body) = structure(rt, &structure_obj)?;
        let layout = layout_of(rt, t).map_err(|e| argument(rt, e))?;
        // SAFETY: structure_obj roots this instance of the managed layout.
        #[cfg(not(feature = "interop"))]
        if unsafe { layout.has_callback(body, true) } {
            return Err(crate::pinvoke::unsupported(rt));
        }
        if delete_old {
            layout.destroy(ptr.0);
        }
        layout.transfer_native(rt, body, ptr.0)
    }

    #[op(rename(cil = "override System.Runtime.InteropServices.Marshal::PtrToStructureHelper(i,object,bool)"))]
    pub fn ptr_to_structure_helper(rt: &mut CilCtx, ptr: Addr, structure_obj: Value, allow_value_classes: bool) -> Result<(), Value> {
        let (t, body) = structure(rt, &structure_obj)?;
        if !allow_value_classes && rt.ts.is_value_type(t) {
            return Err(argument(rt, "The structure must not be a value class. (Parameter 'structure')".into()));
        }
        if ptr.0 == 0 {
            return Ok(());
        }
        let layout = layout_of(rt, t).map_err(|e| argument(rt, e))?;
        // SAFETY: PtrToStructure requires a readable instance of the native layout.
        #[cfg(not(feature = "interop"))]
        if unsafe { layout.has_callback(ptr.0, false) } {
            return Err(crate::pinvoke::unsupported(rt));
        }
        layout.to_managed(rt, ptr.0, body)
    }

    #[op(rename(cil = "override System.Runtime.InteropServices.Marshal::DestroyStructure(i,System.Type)"))]
    pub fn destroy_structure(rt: &mut CilCtx, ptr: Addr, structure_type: Value) -> Result<(), Value> {
        let Some(t) = rt.type_of_type_object(&structure_type) else { return rt.null_ref() };
        if ptr.0 == 0 {
            return Ok(());
        }
        let layout = layout_of(rt, t).map_err(|e| argument(rt, e))?;
        layout.destroy(ptr.0);
        Ok(())
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<interop::Module>(table);
}
