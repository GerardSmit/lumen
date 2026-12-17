//! Reflection objects and the corresponding unboxed Runtime*Handle values
//! describe the same metadata row. Only the handle's single reference is
//! passed by value. Integer ids never double as host addresses.

use super::*;
use super::super::attributes::{field_info, field_of};
use super::super::reflection::{arg_exception, base_type};
use crate::bind::Addr;
use crate::corelib::mem;
use crate::types::{FieldId, TokenHandle};

impl crate::runtime::Runtime {
    pub(crate) fn handle_object(&mut self, h: TokenHandle) -> R<Value> {
        match h {
            TokenHandle::Type(t) => self.type_object(t),
            TokenHandle::Method(m) => method_info(self, m),
            TokenHandle::Field(f) => {
                let owner = self.ts.field(f).owner;
                field_info(self, f, owner)
            }
        }
    }

    /// Shared by a fused ldtoken+call and a call through a saved handle.
    /// Resolve the field after checking the array for null. No destination
    /// bytes change until the entire source range and element type are valid.
    pub(crate) fn initialize_array(&mut self, array: Value, field: impl FnOnce(&mut CilCtx) -> R<FieldId>) -> R<()> {
        if array.is_null() {
            return Err(exception(self, "System.ArgumentNullException", "Value cannot be null. (Parameter 'array')"));
        }
        let field = field(self)?;
        let Some(data) = self.ts.rva_data(field).ok().flatten() else {
            return Err(arg_exception(self, "The field does not provide array initialization data."));
        };
        let Some(o) = obj_of(&array).filter(|o| o.is_managed()) else {
            return Err(arg_exception(self, "An array is required."));
        };
        let desc = self.ts.ty(o.type_id());
        let element = matches!(desc.kind, TypeKind::SzArray | TypeKind::Array { .. })
            .then_some(desc.element).flatten();
        let width = o.method_table().component_size();
        if element.and_then(|t| self.ts.prim_of_type(t)).map(|p| Store::of_prim(p).size()) != Some(width) {
            return Err(arg_exception(self, "The array must have primitive or enum elements."));
        }
        let Some(source) = o.len().checked_mul(width).and_then(|n| data.get(..n)) else {
            return Err(arg_exception(self, "The array is larger than the field data."));
        };
        // SAFETY: this primitive array owns exactly len * component_size
        // bytes. The field belongs to a separate, live assembly image.
        unsafe {
            std::ptr::copy_nonoverlapping(source.as_ptr(), o.body(), source.len());
            #[cfg(target_endian = "big")]
            for lane in std::slice::from_raw_parts_mut(o.body(), source.len()).chunks_exact_mut(width) {
                lane.reverse();
            }
        }
        Ok(())
    }

    /// Keep a counted owner until the caller consumes the RETV buffer.
    fn return_handle(&mut self, name: &'static str, value: &Value) -> R<Value> {
        let handle = self.ts.reference_handle_type(name);
        self.lift(handle)?;
        let dst = self.vt.zeroed_result(Store::Ref.size());
        // SAFETY: layout checked above. This slot owns the stored count.
        unsafe { mem::store(dst, Store::Ref, value) };
        Ok(Value::Ptr(dst))
    }
}

/// A by-value struct argument arrives as the address of the caller's
/// temporary copy. It is live, with all of its reference fields counted.
fn descriptor(rt: &mut CilCtx, slot: Addr) -> R<Value> {
    if slot.0 != 0 {
        // SAFETY: slot is the by-value Runtime*Handle argument or its this.
        let v = unsafe { mem::load(slot.0, Store::Ref) };
        if !v.is_null() {
            return Ok(v);
        }
    }
    Err(arg_exception(rt, "The runtime handle is invalid."))
}

fn reflected(rt: &mut CilCtx, decl: TypeId, owner: Option<Addr>) -> R<TypeId> {
    if let Some(slot) = owner {
        let t = descriptor(rt, slot)?;
        return receiver(rt, &t);
    }
    if rt.ts.ty(decl).generic_params > 0 {
        return Err(arg_exception(rt, "Supply the declaring type handle for a member on a generic type."));
    }
    Ok(decl)
}

fn method_from_handle(rt: &mut CilCtx, handle: Addr, owner: Option<Addr>) -> R<Value> {
    let descriptor = descriptor(rt, handle)?;
    let method = method_of(rt, &descriptor)?;
    let decl = rt.ts.method(method).owner;
    let reflected = reflected(rt, decl, owner)?;
    if decl == reflected {
        return method_info(rt, method);
    }
    if rt.ts.ty(decl).generic_params == 0 {
        if rt.ts.is_assignable(reflected, decl) {
            return reflected_method(rt, method, reflected);
        }
    } else {
        // A definition's handle can be rebound to a compatible constructed
        // declaring type (or one of its subclasses). Preserve method arguments.
        let def = rt.ts.il_method(method);
        let mut current = Some(reflected);
        while let Some(t) = current {
            if let Some(mut target) = rt.ts.method_on_type(t, def) {
                if let Some(inst) = rt.ts.method_inst(method).filter(|i| !i.args.method.is_empty()) {
                    let args = inst.args.clone();
                    let r = rt.ts.instantiate_method(target, &args.method);
                    target = rt.lift(r)?;
                }
                return reflected_method(rt, target, reflected);
            }
            current = base_type(rt, t)?;
        }
    }
    Err(arg_exception(rt, "The method does not belong to this type."))
}

fn field_from_handle(rt: &mut CilCtx, handle: Addr, owner: Option<Addr>) -> R<Value> {
    let descriptor = descriptor(rt, handle)?;
    let f = field_of(rt, &descriptor)?;
    let decl = rt.ts.field(f).owner;
    let reflected = reflected(rt, decl, owner)?;
    if reflected == decl {
        return field_info(rt, f, decl);
    }
    // Shared instance fields may obtain their type context from the
    // receiver. Static fields belong to one precise constructed type.
    if !rt.ts.field(f).is_static() && rt.ts.ty(decl).generic_def.is_some()
        && rt.ts.ty(decl).generic_def == rt.ts.ty(reflected).generic_def
    {
        let a = rt.ts.ty(decl).generic_args.clone();
        let b = rt.ts.ty(reflected).generic_args.clone();
        if a.iter().zip(&b).all(|(&x, &y)| rt.ts.canonical_layout(x) == rt.ts.canonical_layout(y)) {
            let def = rt.ts.generics.field_def(f);
            let r = rt.ts.field_of_instance(reflected, def);
            let actual = rt.lift(r)?;
            return field_info(rt, actual, reflected);
        }
    }
    Err(arg_exception(rt, "The field does not belong to this type."))
}

fn from_raw(rt: &mut CilCtx, value: usize, count: usize, make: impl FnOnce(u32) -> TokenHandle) -> R<Value> {
    let Some(index) = value.checked_sub(1).filter(|&n| n < count) else {
        return Err(arg_exception(rt, "Invalid runtime handle."));
    };
    let h = make(index as u32);
    let v = rt.handle_object(h)?;
    rt.return_handle(h.name(), &v)
}

#[lumen_bind::module(name = "member_handles")]
pub mod handles {
    use super::*;

    #[op(rename(cil = "override System.Reflection.MethodBase::GetMethodFromHandle/1"))]
    pub fn method(rt: &mut CilCtx, handle: Addr) -> Result<Value, Value> {
        method_from_handle(rt, handle, None)
    }

    #[op(rename(cil = "override System.Reflection.MethodBase::GetMethodFromHandle/2"))]
    pub fn method_on_type(rt: &mut CilCtx, handle: Addr, ty: Addr) -> Result<Value, Value> {
        method_from_handle(rt, handle, Some(ty))
    }

    #[op(rename(cil = "override System.Runtime.CompilerServices.RuntimeHelpers::InitializeArray/2"))]
    pub fn initialize(rt: &mut CilCtx, array: Value, handle: Addr) -> Result<(), Value> {
        rt.initialize_array(array, |rt| {
            let info = descriptor(rt, handle)?;
            field_of(rt, &info)
        })
    }

    #[op(rename(cil = "override System.Runtime.CompilerServices.RuntimeHelpers::GetSpanDataFrom/3"))]
    pub fn span_data(rt: &mut CilCtx, field: Addr, element: Addr, count: Addr) -> Result<Addr, Value> {
        let info = descriptor(rt, field)?;
        let field = field_of(rt, &info)?;
        let ty = descriptor(rt, element)?;
        let element = receiver(rt, &ty)?;
        let Some((data, n)) = rt.ts.span_data(field, element) else {
            return Err(arg_exception(rt, "The field or element type is invalid for a span."));
        };
        if cfg!(target_endian = "big") {
            return Err(exception(rt, "System.PlatformNotSupportedException", "RVA spans require little-endian data."));
        }
        if count.0 == 0 {
            return Err(exception(rt, "System.NullReferenceException", "Null span length destination."));
        }
        // SAFETY: the managed out parameter holds one int32. The returned
        // address points into the same retained assembly image as ldtoken.
        unsafe { mem::store(count.0, Store::I4, &Value::i4(n)) };
        Ok(Addr(data.as_ptr() as usize))
    }

    #[op(rename(cil = "override System.Reflection.FieldInfo::GetFieldFromHandle/1"))]
    pub fn field(rt: &mut CilCtx, handle: Addr) -> Result<Value, Value> {
        field_from_handle(rt, handle, None)
    }

    #[op(rename(cil = "override System.Reflection.FieldInfo::GetFieldFromHandle/2"))]
    pub fn field_on_type(rt: &mut CilCtx, handle: Addr, ty: Addr) -> Result<Value, Value> {
        field_from_handle(rt, handle, Some(ty))
    }

    #[op(rename(cil = "override System.Reflection.RtFieldInfo::get_FieldHandle()"))]
    pub fn field_handle(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let f = field_of(rt, &this)?;
        if rt.ts.field(f).is_literal() {
            return Err(exception(rt, "System.NotSupportedException", "Literal fields have no runtime storage."));
        }
        rt.return_handle("System.RuntimeFieldHandle", &this)
    }

    #[op(rename(cil = "override System.RuntimeMethodHandle::FromIntPtr/1"))]
    pub fn raw_method(rt: &mut CilCtx, raw: usize) -> Result<Value, Value> {
        let count = rt.ts.method_count();
        from_raw(rt, raw, count, |id| TokenHandle::Method(MethodId(id)))
    }

    #[op(rename(cil = "override System.RuntimeFieldHandle::FromIntPtr/1"))]
    pub fn raw_field(rt: &mut CilCtx, raw: usize) -> Result<Value, Value> {
        let count = rt.ts.field_count();
        from_raw(rt, raw, count, |id| TokenHandle::Field(FieldId(id)))
    }

    #[op(rename(cil = "override System.RuntimeMethodHandle::GetFunctionPointer()"))]
    pub fn function_pointer(rt: &mut CilCtx, handle: Addr) -> Result<isize, Value> {
        let obj = descriptor(rt, handle)?;
        let m = method_of(rt, &obj)?;
        if generic::open(rt, m) {
            return Err(exception(rt, "System.InvalidOperationException", "The method is open."));
        }
        if rt.ts.method_has_attribute(m, "System.Runtime.InteropServices.UnmanagedCallersOnlyAttribute") {
            #[cfg(feature = "interop")]
            return crate::pinvoke::unmanaged_entry(rt, m).map(|p| p as isize)
                .map_err(|why| exception(rt, "System.NotSupportedException", why));
            #[cfg(not(feature = "interop"))]
            return Err(crate::pinvoke::unsupported(rt));
        }
        Ok(crate::delegates::FnPtr::Method(m).encode() as isize)
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<handles::Module>(table);
}
