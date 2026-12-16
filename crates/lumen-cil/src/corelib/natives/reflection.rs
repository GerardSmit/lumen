//! Reflection over generics: the `RuntimeType` side of instantiation (`MakeGenericType`,
//! `GetGenericTypeDefinition`, `GetGenericArguments`) and the QCalls CoreLib's
//! `ComparerHelpers` / `RuntimeTypeHandle` reach (`RuntimeTypeHandle_Instantiate`,
//! `CreateInstanceForAnotherGenericParameter`, `TypeHandle_GetCorElementType`).
//!
//! A type handle is the address of the type's `MethodTable` record, a `RuntimeType` object is
//! `Runtime::type_object`, and an open generic type is the definition's own descriptor.
//! A `QCallTypeHandle` argument is a pointer to the struct `{ void* _ptr; nint _handle }` and an
//! `ObjectHandleOnStack` a pointer to `{ object* slot }`, so a QCall writes its result through
//! the slot. The `RuntimeType` members are replaced by natives over the type table because
//! CoreLib's own versions go through `RuntimeTypeCache` and the metadata reflection stack.

use crate::bind::{Addr, CilCtx};
use crate::corelib::mem;
use crate::objects::{load_elem, obj_of, store};
use crate::runtime::RtExc;
use crate::types::{Prim, Store, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

const ET_BOOLEAN: i32 = 0x02;
const ET_CHAR: i32 = 0x03;
const ET_I1: i32 = 0x04;
const ET_U1: i32 = 0x05;
const ET_I2: i32 = 0x06;
const ET_U2: i32 = 0x07;
const ET_I4: i32 = 0x08;
const ET_U4: i32 = 0x09;
const ET_I8: i32 = 0x0a;
const ET_U8: i32 = 0x0b;
const ET_R4: i32 = 0x0c;
const ET_R8: i32 = 0x0d;
const ET_STRING: i32 = 0x0e;
const ET_PTR: i32 = 0x0f;
const ET_BYREF: i32 = 0x10;
const ET_VALUETYPE: i32 = 0x11;
const ET_CLASS: i32 = 0x12;
const ET_ARRAY: i32 = 0x14;
const ET_I: i32 = 0x18;
const ET_U: i32 = 0x19;
const ET_OBJECT: i32 = 0x1c;
const ET_SZARRAY: i32 = 0x1d;

fn prim_element(p: Prim) -> i32 {
    match p {
        Prim::Bool => ET_BOOLEAN,
        Prim::Char => ET_CHAR,
        Prim::I1 => ET_I1,
        Prim::U1 => ET_U1,
        Prim::I2 => ET_I2,
        Prim::U2 => ET_U2,
        Prim::I4 => ET_I4,
        Prim::U4 => ET_U4,
        Prim::I8 => ET_I8,
        Prim::U8 => ET_U8,
        Prim::R4 => ET_R4,
        Prim::R8 => ET_R8,
        Prim::IntPtr => ET_I,
        Prim::UIntPtr => ET_U,
    }
}

/// The `CorElementType` of `t`; `signature` keeps an enum a value type, otherwise it reports the
/// underlying primitive (what the method table stores).
fn cor_element(rt: &mut CilCtx, t: TypeId, signature: bool) -> i32 {
    let kind = rt.ts.ty(t).kind;
    if kind == TypeKind::Enum && signature {
        return ET_VALUETYPE;
    }
    if let Some(p) = rt.ts.prim_of_type(t) {
        return prim_element(p);
    }
    match (&*rt.ts.ty(t).name, kind) {
        ("System.String", _) => ET_STRING,
        ("System.Object", _) => ET_OBJECT,
        (_, TypeKind::SzArray) => ET_SZARRAY,
        (_, TypeKind::Array { .. }) => ET_ARRAY,
        (_, TypeKind::Pointer) => ET_PTR,
        (_, TypeKind::ByRef) => ET_BYREF,
        (_, TypeKind::Struct | TypeKind::Enum | TypeKind::Primitive(_)) => ET_VALUETYPE,
        _ => ET_CLASS,
    }
}

pub(super) fn type_of_mt(rt: &mut CilCtx, p: usize) -> R<TypeId> {
    match rt.type_of_handle(&Value::NInt(p as i64)) {
        Some(t) => Ok(t),
        None => rt.null_ref(),
    }
}

/// The type of a `QCallTypeHandle` (the struct's `_handle` word).
pub(super) fn qcall_type(rt: &mut CilCtx, q: Addr) -> R<TypeId> {
    if q.0 == 0 {
        return rt.null_ref();
    }
    // SAFETY: a QCallTypeHandle is two words.
    let h = unsafe { mem::read::<usize>(q.0 + 8) };
    type_of_mt(rt, h)
}

/// Store `v` into the object slot an `ObjectHandleOnStack` points at.
pub(super) fn set_out(out: Addr, v: &Value) {
    if out.0 == 0 {
        return;
    }
    // SAFETY: the struct's only word is the address of a managed reference slot.
    unsafe {
        let slot = mem::read::<usize>(out.0);
        store(slot as *mut u8, Store::Ref, v);
    }
}

/// The object an `ObjectHandleOnStack` / `StringHandleOnStack` refers to.
pub(super) fn slot_value(h: Addr) -> Value {
    if h.0 == 0 {
        return Value::Null;
    }
    // SAFETY: the struct's word is the address of a managed reference slot.
    unsafe { crate::heap::value_of_word(mem::read::<usize>(mem::read::<usize>(h.0))) }
}

fn arg_exception(rt: &mut CilCtx, message: impl Into<String>) -> Value {
    rt.exc(RtExc::Other { type_name: "System.ArgumentException".into(), message: message.into() })
}

pub(crate) fn is_generic_definition(rt: &CilCtx, t: TypeId) -> bool {
    let d = rt.ts.ty(t);
    d.generic_params > 0 && d.generic_def.is_none()
}

pub(super) fn contains_generic_parameters(rt: &CilCtx, t: TypeId) -> bool {
    let d = rt.ts.ty(t);
    if is_generic_definition(rt, t) || matches!(d.kind, TypeKind::GenericParam { .. }) {
        return true;
    }
    d.element.is_some_and(|e| contains_generic_parameters(rt, e)) || d.generic_args.iter().any(|&a| contains_generic_parameters(rt, a))
}

/// The types a `Type[]` holds.
pub(super) fn types_of_array(rt: &mut CilCtx, arr: &Value) -> R<Vec<TypeId>> {
    let Some(o) = obj_of(arr) else { return rt.null_ref() };
    let mut out = Vec::with_capacity(o.len());
    for i in 0..o.len() {
        // SAFETY: `i < len` and the elements are references.
        let v = unsafe { load_elem(o, Store::Ref, i) };
        match rt.type_of_type_object(&v) {
            Some(t) => out.push(t),
            None => return Err(arg_exception(rt, "Type arguments must be runtime types.")),
        }
    }
    Ok(out)
}

fn instantiate(rt: &mut CilCtx, def: TypeId, args: &[TypeId]) -> R<TypeId> {
    if !is_generic_definition(rt, def) {
        let name = rt.ts.ty(def).name.to_string();
        return Err(arg_exception(rt, format!("The type '{name}' is not a generic type definition.")));
    }
    if rt.ts.ty(def).generic_params as usize != args.len() {
        return Err(arg_exception(rt, "The number of generic arguments provided doesn't equal the arity of the generic type definition."));
    }
    let r = rt.ts.instantiate_type(def, args);
    rt.lift(r)
}

/// A `Type[]` (or `RuntimeType[]`) of the type objects of `types`.
pub(super) fn type_array(rt: &mut CilCtx, types: &[TypeId], runtime_elements: bool) -> R<Value> {
    let elem = rt.ts.known_type(if runtime_elements { "System.RuntimeType" } else { "System.Type" });
    let elem = rt.lift(elem)?;
    let arr = rt.new_array_of(elem, types.len() as i64)?;
    if let Some(o) = obj_of(&arr) {
        for (i, &t) in types.iter().enumerate() {
            let v = rt.type_object(t)?;
            // SAFETY: `i < len` and the elements are references.
            unsafe { store(o.body().add(i * 8), Store::Ref, &v) };
        }
    }
    Ok(arr)
}

/// A new instance of `t` built with its parameterless constructor.
pub(crate) fn create_default_instance(rt: &mut CilCtx, t: TypeId) -> R<Value> {
    let obj = rt.new_object(t)?;
    let ctor = rt.ts.ty(t).methods.iter().copied().find(|&m| {
        let md = rt.ts.method(m);
        md.is_ctor() && !md.is_static() && md.sig().params.is_empty()
    });
    let Some(ctor) = ctor else {
        if rt.ts.is_value_type(t) {
            return Ok(obj);
        }
        let name = rt.ts.ty(t).name.to_string();
        return Err(rt.exc(RtExc::Other { type_name: "System.MissingMethodException".into(), message: format!("No parameterless constructor defined for type '{name}'.") }));
    };
    let this = match (rt.ts.is_value_type(t), obj_of(&obj)) {
        (true, Some(o)) => Value::Ptr(o.body() as usize),
        _ => obj.clone(),
    };
    let f = rt.method_value(ctor);
    rt.call_func(f, &[this])?;
    Ok(obj)
}

/// The type a `RuntimeType` receiver stands for.
pub(super) fn receiver(rt: &mut CilCtx, this: &Value) -> R<TypeId> {
    match rt.type_of_type_object(this) {
        Some(t) => Ok(t),
        None => rt.bad_program("not a runtime type"),
    }
}

#[lumen_bind::module(name = "reflection")]
pub mod reflection {
    use super::*;

    #[op(rename(cil = "QCall!TypeHandle_GetCorElementType"))]
    pub fn handle_cor_element_type(rt: &mut CilCtx, handle: Addr) -> Result<i32, Value> {
        let t = type_of_mt(rt, handle.0)?;
        Ok(cor_element(rt, t, true))
    }

    #[op(rename(cil = "System.Runtime.CompilerServices.MethodTable::GetPrimitiveCorElementType()"))]
    pub fn primitive_cor_element_type(rt: &mut CilCtx, this: Addr) -> Result<i32, Value> {
        let t = type_of_mt(rt, this.0)?;
        Ok(cor_element(rt, t, false))
    }

    #[op(rename(cil = "System.Runtime.CompilerServices.MethodTable::GetNumInstanceFieldBytes()"))]
    pub fn num_instance_field_bytes(rt: &mut CilCtx, this: Addr) -> Result<i32, Value> {
        let t = type_of_mt(rt, this.0)?;
        Ok(rt.ts.ty(t).obj.size.get() as i32)
    }

    #[op(rename(cil = "System.Runtime.CompilerServices.MethodTable::InstantiationArg0()"))]
    pub fn instantiation_arg0(rt: &mut CilCtx, this: Addr) -> Result<Addr, Value> {
        let t = type_of_mt(rt, this.0)?;
        let Some(&arg) = rt.ts.ty(t).generic_args.first() else { return Ok(Addr(0)) };
        Ok(Addr(&*rt.ts.ty(arg).mt as *const crate::types::MethodTable as usize))
    }
    #[op(rename(cil = "QCall!RuntimeTypeHandle_Instantiate"))]
    pub fn handle_instantiate(rt: &mut CilCtx, def: Addr, args: Addr, count: i32, out: Addr) -> Result<(), Value> {
        let def = qcall_type(rt, def)?;
        let mut targs = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count.max(0) as usize {
            // SAFETY: the caller passes `count` type handles.
            let h = unsafe { mem::read::<usize>(args.0 + i * 8) };
            targs.push(type_of_mt(rt, h)?);
        }
        let t = instantiate(rt, def, &targs)?;
        let v = rt.type_object(t)?;
        set_out(out, &v);
        Ok(())
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_GetGenericTypeDefinition"))]
    pub fn handle_generic_type_definition(rt: &mut CilCtx, q: Addr, out: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        let v = match rt.ts.ty(t).generic_def {
            Some(d) => rt.type_object(d)?,
            None => rt.type_object(t)?,
        };
        set_out(out, &v);
        Ok(())
    }

    /// Types are equivalent beyond being the same only through COM type equivalence.
    #[op(rename(cil = "QCall!RuntimeTypeHandle_IsEquivalentTo"))]
    pub fn handle_is_equivalent(rt: &mut CilCtx, a: Addr, b: Addr) -> Result<i32, Value> {
        Ok((qcall_type(rt, a)? == qcall_type(rt, b)?) as i32)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_GetInstantiation"))]
    pub fn handle_instantiation(rt: &mut CilCtx, q: Addr, out: Addr, as_runtime_array: i32) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        let args = rt.ts.ty(t).generic_args.clone();
        let v = type_array(rt, &args, as_runtime_array != 0)?;
        set_out(out, &v);
        Ok(())
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_CreateInstanceForAnotherGenericParameter"))]
    pub fn create_instance_for_another_generic_parameter(rt: &mut CilCtx, q: Addr, args: Addr, count: i32, out: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        let def = rt.ts.ty(t).generic_def.unwrap_or(t);
        let mut targs = Vec::with_capacity(count.max(0) as usize);
        for i in 0..count.max(0) as usize {
            // SAFETY: the caller passes `count` type handles.
            let h = unsafe { mem::read::<usize>(args.0 + i * 8) };
            targs.push(type_of_mt(rt, h)?);
        }
        let inst = instantiate(rt, def, &targs)?;
        let obj = create_default_instance(rt, inst)?;
        set_out(out, &obj);
        Ok(())
    }

    #[op(rename(cil = "QCall!Enum_GetValuesAndNames"))]
    pub fn enum_values_and_names(rt: &mut CilCtx, q: Addr, values: Addr, names: Addr, get_names: i32) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        let fields: Vec<_> = rt.ts.ty(t).fields.iter().copied().filter(|&f| rt.ts.field(f).is_literal()).collect();
        let mut list: Vec<(u64, String)> = Vec::new();
        for f in fields {
            let fd = rt.ts.field(f);
            let a = rt.ts.universe.get(fd.asm).clone();
            if let Some(v) = a.field_constant(fd.rid) {
                list.push((v, fd.name.to_string()));
            }
        }
        let Some(prim) = rt.ts.prim_of_type(t) else { return rt.bad_program("enum without underlying type") };
        let elem = rt.ts.prim_type(prim);
        let elem = rt.lift(elem)?;
        let arr = rt.new_array_of(elem, list.len() as i64)?;
        if let Some(o) = obj_of(&arr) {
            let (width, kind) = match prim_element(prim) {
                ET_I1 | ET_U1 | ET_BOOLEAN => (1, Store::I1),
                ET_I2 | ET_U2 | ET_CHAR => (2, Store::I2),
                ET_I4 | ET_U4 => (4, Store::I4),
                _ => (8, Store::I8),
            };
            for (i, (v, _)) in list.iter().enumerate() {
                let value = if width == 8 { Value::I8(*v as i64) } else { Value::i4(*v as i32) };
                // SAFETY: i < len and the element width matches the array's element type.
                unsafe { store(o.body().add(i * width), kind, &value) };
            }
        }
        set_out(values, &arr);
        if get_names != 0 {
            let strings: Vec<Value> = list.iter().map(|(_, n)| rt.new_string(n)).collect::<Result<_, _>>()?;
            let string_t = rt.ts.known_type("System.String");
            let string_t = rt.lift(string_t)?;
            let arr = rt.new_array_of(string_t, strings.len() as i64)?;
            if let Some(o) = obj_of(&arr) {
                for (i, s) in strings.iter().enumerate() {
                    // SAFETY: i < len and the elements are references.
                    unsafe { store(o.body().add(i * 8), Store::Ref, s) };
                }
            }
            set_out(names, &arr);
        }
        Ok(())
    }

    #[op(rename(cil = "override System.RuntimeType::Box/1"))]
    pub fn box_value(rt: &mut CilCtx, this: Value, data: Addr) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let obj = rt.new_object(t)?;
        let size = rt.ts.ty(t).obj.size.get() as usize;
        let refs = rt.ts.ty(t).mt.ref_offsets().to_vec();
        if let Some(o) = obj_of(&obj) {
            // SAFETY: `data` addresses a value of type `t`, and the new box has room for one.
            unsafe { crate::valuetypes::copy_value(o.body() as usize, data.0, size, &refs) };
        }
        Ok(obj)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_GetRuntimeTypeFromHandleSlow"))]
    pub fn runtime_type_from_handle(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let t = type_of_mt(rt, handle.0)?;
        let v = rt.type_object(t)?;
        set_out(out, &v);
        Ok(())
    }

    #[op(rename(cil = "QCall!Array_CreateInstance"))]
    pub fn array_create_instance(rt: &mut CilCtx, q: Addr, rank: i32, lengths: Addr, bounds: Addr, from_array_type: i32, out: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        let elem = if from_array_type != 0 {
            match rt.ts.ty(t).element {
                Some(e) => e,
                None => return rt.bad_program("Array.CreateInstance of a type that is not an array"),
            }
        } else {
            t
        };
        let rank = rank.max(1) as usize;
        // SAFETY: the caller passes `rank` lengths and, when non-null, `rank` lower bounds.
        let dims: Vec<i64> = (0..rank).map(|i| unsafe { mem::read::<i32>(lengths.0 + 4 * i) } as i64).collect();
        let lows: Vec<i32> = if bounds.0 == 0 { vec![0; rank] } else { (0..rank).map(|i| unsafe { mem::read::<i32>(bounds.0 + 4 * i) }).collect() };
        let arr = if rank == 1 && lows[0] == 0 {
            rt.new_array_of(elem, dims[0])?
        } else {
            let r = rt.ts.array_type(elem, rank as u32);
            let at = rt.lift(r)?;
            rt.new_md_array(at, &dims, &lows)?
        };
        set_out(out, &arr);
        Ok(())
    }

    #[op(rename(cil = "QCall!String_Intern"))]
    pub fn string_intern(rt: &mut CilCtx, handle: Addr) -> Result<(), Value> {
        let s = slot_value(handle);
        let Some(chars) = crate::objects::chars_of(&s).map(<[u16]>::to_vec) else { return Ok(()) };
        let v = rt.intern_u16(&chars)?;
        set_out(handle, &v);
        Ok(())
    }

    #[op(rename(cil = "QCall!String_IsInterned"))]
    pub fn string_is_interned(rt: &mut CilCtx, handle: Addr) {
        let s = slot_value(handle);
        let found = crate::objects::chars_of(&s).and_then(|c| rt.objs.interned.get(c).cloned());
        set_out(handle, &found.unwrap_or(Value::Null));
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::InternalAllocNoChecks_FastPath"))]
    pub fn alloc_fast(rt: &mut CilCtx, mt: Addr) -> Result<Value, Value> {
        let t = type_of_mt(rt, mt.0)?;
        rt.new_object(t)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_InternalAllocNoChecks"))]
    pub fn alloc_slow(rt: &mut CilCtx, mt: Addr, out: Addr) -> Result<(), Value> {
        let t = type_of_mt(rt, mt.0)?;
        let o = rt.new_object(t)?;
        set_out(out, &o);
        Ok(())
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::IsGenericVariable"))]
    pub fn is_generic_variable(rt: &mut CilCtx, ty: Value) -> Result<bool, Value> {
        let t = receiver(rt, &ty)?;
        Ok(matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }))
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_GetDeclaringTypeHandle"))]
    pub fn declaring_type_handle(rt: &mut CilCtx, handle: Addr) -> Result<Addr, Value> {
        let t = type_of_mt(rt, handle.0)?;
        let Some(def) = rt.ts.ty(t).def else { return Ok(Addr(0)) };
        let Some(rid) = rt.ts.universe.get(def.asm).enclosing(def.rid) else { return Ok(Addr(0)) };
        // The declaring type of a constructed nested type is its enclosing
        // definition, not an instantiation with the nested type's arguments.
        let result = rt.ts.type_from_def(crate::metadata::DefRef { rid, ..def });
        let owner = rt.lift(result)?;
        Ok(Addr(&*rt.ts.ty(owner).mt as *const crate::types::MethodTable as usize))
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetNumVirtuals"))]
    pub fn virtual_count(rt: &mut CilCtx, ty: Value) -> Result<i32, Value> {
        let t = receiver(rt, &ty)?;
        let result = rt.ts.ensure_dispatch(t);
        rt.lift(result)?;
        Ok(rt.ts.ty(t).vtable.len() as i32)
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetModuleIfExists"))]
    pub fn module_if_exists(rt: &mut CilCtx, _type: Value) -> Result<Value, Value> {
        if let Some(m) = &rt.objs.module_obj {
            return Ok(m.clone());
        }
        let t = rt.ts.known_type("System.Reflection.RuntimeModule");
        let t = rt.lift(t)?;
        let m = rt.new_object(t)?;
        rt.objs.module_obj = Some(m.clone());
        Ok(m)
    }

    #[op(rename(cil = "QCall!ModuleHandle_GetModuleType"))]
    pub fn module_type(_module: Addr, out: Addr) {
        set_out(out, &Value::Null);
    }

    #[op(rename(cil = "override System.RuntimeType::MakeGenericType(System.Type[])"))]
    pub fn make_generic_type(rt: &mut CilCtx, this: Value, args: Value) -> Result<Value, Value> {
        let def = receiver(rt, &this)?;
        let targs = types_of_array(rt, &args)?;
        let t = instantiate(rt, def, &targs)?;
        rt.type_object(t)
    }

    #[op(rename(cil = "override System.RuntimeType::IsDefined(System.Type,bool)"))]
    pub fn is_defined(rt: &mut CilCtx, this: Value, attribute: Value, _inherit: i32) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        let Some(a) = rt.type_of_type_object(&attribute) else { return rt.null_ref() };
        let name = rt.ts.ty(a).name.to_string();
        Ok(rt.ts.type_has_attribute(t, &name))
    }

    #[op(rename(cil = "override System.RuntimeType::get_IsActualEnum()"))]
    pub fn is_actual_enum(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        Ok(rt.ts.ty(t).kind == TypeKind::Enum)
    }

    #[op(rename(cil = "override System.RuntimeType::get_IsGenericType()"))]
    pub fn is_generic_type(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        Ok(rt.ts.ty(t).generic_params > 0)
    }

    #[op(rename(cil = "override System.RuntimeType::get_IsGenericTypeDefinition()"))]
    pub fn is_generic_type_definition(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        Ok(is_generic_definition(rt, t))
    }

    #[op(rename(cil = "override System.RuntimeType::get_IsConstructedGenericType()"))]
    pub fn is_constructed_generic_type(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        Ok(rt.ts.ty(t).generic_def.is_some())
    }

    #[op(rename(cil = "override System.RuntimeType::get_ContainsGenericParameters()"))]
    pub fn contains_generic_params(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        Ok(contains_generic_parameters(rt, t))
    }

    #[op(rename(cil = "override System.RuntimeType::GetGenericTypeDefinition()"))]
    pub fn generic_type_definition(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        match rt.ts.ty(t).generic_def {
            Some(d) => rt.type_object(d),
            None if is_generic_definition(rt, t) => Ok(this),
            None => {
                let name = rt.ts.ty(t).name.to_string();
                Err(rt.exc(RtExc::Other {
                    type_name: "System.InvalidOperationException".into(),
                    message: format!("This operation is only valid on generic types. ({name})"),
                }))
            }
        }
    }

    #[op(rename(cil = "override System.RuntimeType::GetGenericArguments()"))]
    pub fn generic_arguments(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let args = rt.ts.ty(t).generic_args.clone();
        type_array(rt, &args, false)
    }

    #[op(rename(cil = "override System.RuntimeType::get_GenericTypeArguments()"))]
    pub fn generic_type_arguments(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        generic_arguments(rt, this)
    }

    #[op(rename(cil = "override System.RuntimeType::CreateInstanceDefaultCtor(bool,bool)"))]
    pub fn create_instance_default_ctor(rt: &mut CilCtx, this: Value, _public_only: i32, _wrap_exceptions: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        create_default_instance(rt, t)
    }

    #[op(rename(cil = "override System.RuntimeType::CreateInstanceOfT()"))]
    pub fn create_instance_of_t(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        create_default_instance(rt, t)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<reflection::Module>(table);
}
