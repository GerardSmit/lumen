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
use crate::metadata::MethodSignature;
use crate::objects::{load_elem, obj_of, store};
use crate::runtime::RtExc;
use crate::types::{MethodId, Prim, Store, TypeId, TypeKind};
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
const ET_VAR: i32 = 0x13;
const ET_ARRAY: i32 = 0x14;
const ET_I: i32 = 0x18;
const ET_U: i32 = 0x19;
const ET_FNPTR: i32 = 0x1b;
const ET_OBJECT: i32 = 0x1c;
const ET_SZARRAY: i32 = 0x1d;
const ET_MVAR: i32 = 0x1e;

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
pub(super) fn cor_element(rt: &mut CilCtx, t: TypeId, signature: bool) -> i32 {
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
        (_, TypeKind::FunctionPointer(_)) => ET_FNPTR,
        (_, TypeKind::ByRef) => ET_BYREF,
        (_, TypeKind::GenericParam { of_method, .. }) => if of_method { ET_MVAR } else { ET_VAR },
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

pub(super) const IGNORE_CASE: i32 = 1;
pub(super) const DECLARED_ONLY: i32 = 2;
pub(super) const INSTANCE: i32 = 4;
pub(super) const STATIC: i32 = 8;
pub(super) const PUBLIC: i32 = 16;
pub(super) const NON_PUBLIC: i32 = 32;
pub(super) const FLATTEN_HIERARCHY: i32 = 64;

const ACCESS_MASK: u16 = 7;
const ACCESS_PUBLIC: u16 = 6;
const ACCESS_PRIVATE: u16 = 1;

/// ECMA-335 method and field attributes share their access bits. Both
/// member kinds use the same BindingFlags for inheritance and visibility.
pub(super) fn visible(flags: i32, attrs: u16, is_static: bool, inherited: bool) -> bool {
    let access = attrs & ACCESS_MASK;
    if inherited && (flags & DECLARED_ONLY != 0 || access == ACCESS_PRIVATE
        || is_static && flags & FLATTEN_HIERARCHY == 0)
    {
        return false;
    }
    let kind = if is_static { STATIC } else { INSTANCE };
    let visibility = if access == ACCESS_PUBLIC { PUBLIC } else { NON_PUBLIC };
    flags & kind != 0 && flags & visibility != 0
}

pub(super) fn member_name(rt: &mut CilCtx, name: &Value, param: &str) -> R<String> {
    crate::objects::text_of(name).ok_or_else(|| {
        exception(rt, "System.ArgumentNullException", format!("Value cannot be null. (Parameter '{param}')"))
    })
}

pub(super) fn same_name(a: &str, b: &str, ignore_case: bool) -> bool {
    if !ignore_case {
        return a == b;
    }
    if a.is_ascii() && b.is_ascii() {
        return a.eq_ignore_ascii_case(b);
    }
    // Ordinal comparisons do not expand one character into several.
    fn upper(c: char) -> char {
        let mut chars = c.to_uppercase();
        let first = chars.next().unwrap_or(c);
        if chars.next().is_none() { first } else { c }
    }
    a.chars().map(upper).eq(b.chars().map(upper))
}

pub(super) fn arg_exception(rt: &mut CilCtx, message: impl Into<String>) -> Value {
    rt.exc(RtExc::Other { type_name: "System.ArgumentException".into(), message: message.into() })
}

pub(crate) fn is_generic_definition(rt: &CilCtx, t: TypeId) -> bool {
    rt.ts.is_generic_definition(t)
}

pub(super) fn contains_generic_parameters(rt: &CilCtx, t: TypeId) -> bool {
    let d = rt.ts.ty(t);
    if is_generic_definition(rt, t) || matches!(d.kind, TypeKind::GenericParam { .. }) {
        return true;
    }
    rt.ts.type_components(t).any(|a| contains_generic_parameters(rt, a))
}

/// CoreLib only exposes names that can round-trip through Type.GetType.
/// An array of the definition List<> qualifies, an array of its parameter T does not.
pub(crate) fn has_full_name(rt: &CilCtx, t: TypeId) -> bool {
    let t = rt.ts.root_element(t);
    rt.ts.function_signature(t).is_none() && (is_generic_definition(rt, t) || !contains_generic_parameters(rt, t))
}

/// The types a `Type[]` holds.
pub(super) fn types_of_array(rt: &mut CilCtx, arr: &Value) -> R<Vec<TypeId>> {
    let Some(o) = obj_of(arr) else { return Err(exception(rt, "System.ArgumentNullException", "Missing type arguments.")) };
    let mut out = Vec::with_capacity(o.len());
    for i in 0..o.len() {
        // SAFETY: `i < len` and the elements are references.
        let v = unsafe { load_elem(o, Store::Ref, i) };
        match rt.type_of_type_object(&v) {
            Some(t) => out.push(t),
            None if v.is_null() => return Err(exception(rt, "System.ArgumentNullException", "Null type argument.")),
            None => return Err(arg_exception(rt, "Type arguments must be runtime types.")),
        }
    }
    Ok(out)
}

fn instantiate(rt: &mut CilCtx, def: TypeId, args: &[TypeId]) -> R<TypeId> {
    if !is_generic_definition(rt, def) {
        let name = rt.ts.ty(def).name.to_string();
        return Err(exception(rt, "System.InvalidOperationException", format!("The type '{name}' is not a generic type definition.")));
    }
    if rt.ts.ty(def).generic_params as usize != args.len() {
        return Err(arg_exception(rt, "The number of generic arguments provided doesn't equal the arity of the generic type definition."));
    }
    if args.iter().all(|&t| !contains_generic_parameters(rt, t)) {
        rt.ts.check_constraints(def, args).map_err(|e| arg_exception(rt, e.to_string()))?;
    }
    let r = rt.ts.instantiate_type(def, args);
    rt.lift(r)
}

/// Resolve an open hierarchy with the definition's own !n descriptors.
/// Resolving it with no arguments would drop e.g. IEquatable<T>.
pub(super) fn dispatch_type(rt: &mut CilCtx, t: TypeId) -> R<TypeId> {
    if !is_generic_definition(rt, t) {
        return Ok(t);
    }
    let args = super::methodinfo::generic::type_arguments(rt, t)?;
    instantiate(rt, t, &args)
}

pub(super) fn base_type(rt: &mut CilCtx, t: TypeId) -> R<Option<TypeId>> {
    let kind = rt.ts.ty(t).kind;
    if kind == TypeKind::Interface || kind.is_address() {
        return Ok(None);
    }
    if matches!(kind, TypeKind::GenericParam { .. }) {
        return super::methodinfo::generic::parameter_base(rt, t).map(Some);
    }
    let descriptor = dispatch_type(rt, t)?;
    Ok(rt.ts.base_of(descriptor))
}

/// Reflection includes generic constraints when classifying a parameter.
/// Its descriptor still has no concrete storage, so this must not change
/// the layout and boxing decisions made by TypeSystem::is_value_type.
fn value_kind(rt: &mut CilCtx, t: TypeId, only_enum: bool) -> R<bool> {
    if !matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }) {
        return Ok(if only_enum { rt.ts.ty(t).kind == TypeKind::Enum } else { rt.ts.is_value_type(t) });
    }
    let wanted = rt.ts.known_type(if only_enum { "System.Enum" } else { "System.ValueType" });
    let wanted = rt.lift(wanted)?;
    let mut at = t;
    let mut seen = std::collections::HashSet::new();
    while seen.insert(at) {
        let Some(next) = base_type(rt, at)? else { break };
        if next == wanted {
            return Ok(true);
        }
        at = next;
    }
    Ok(false)
}

fn type_assignable(rt: &mut CilCtx, from: TypeId, target: TypeId) -> R<bool> {
    if matches!(rt.ts.ty(from).kind, TypeKind::GenericParam { .. }) {
        let result = rt.ts.variable_assignable(from, target);
        return rt.lift(result);
    }
    Ok(rt.ts.type_assignable(from, target))
}

/// A `Type[]` (or `RuntimeType[]`) of the type objects of `types`.
pub(super) fn type_array(rt: &mut CilCtx, types: &[TypeId], runtime_elements: bool) -> R<Value> {
    let elem = if runtime_elements { "System.RuntimeType" } else { "System.Type" };
    rt.new_ref_array_with(elem, types, |rt, &t| rt.type_object(t))
}

pub(super) fn exception(rt: &mut CilCtx, ty: &str, message: impl Into<String>) -> Value {
    rt.exc(RtExc::Other { type_name: ty.into(), message: message.into() })
}

/// Reuse the execution engine's class-init state, including recursive calls
/// and previously failed initializers. An open definition has no static data
/// of its own to initialize.
pub(super) fn run_class_init(rt: &mut CilCtx, t: TypeId) -> R<()> {
    if rt.ts.ty(t).kind.is_address() || contains_generic_parameters(rt, t) {
        return Ok(());
    }
    let th = rt.th;
    // SAFETY: this is the current managed thread, exclusively borrowed by
    // the native until the managed invocation returns (as in call_func).
    rt.ensure_class_init(unsafe { &mut *th }, t)
}

/// CoreLib normally caches two native constructor thunks. Lumen has a method
/// descriptor for the same managed constructor. Keep activation separate from
/// raw allocation, which has different validation and exception semantics.
pub(super) fn check_activation(rt: &mut CilCtx, t: TypeId, uninitialized: bool, boxed: bool) -> R<()> {
    let ty = rt.ts.ty(t);
    let name = ty.name.clone();
    if contains_generic_parameters(rt, t) {
        let ex = if uninitialized { "System.MemberAccessException" } else { "System.ArgumentException" };
        return Err(exception(rt, ex, format!("Cannot instantiate open type '{name}'.")));
    }
    if matches!(ty.kind, TypeKind::Delegate) {
        return Err(arg_exception(rt, "Cannot instantiate a delegate without a target."));
    }
    if ty.kind.is_address() || matches!(ty.kind, TypeKind::Array { .. } | TypeKind::SzArray)
        || name.as_ref() == "System.String"
    {
        let ex = if uninitialized { "System.ArgumentException" } else { "System.MissingMethodException" };
        return Err(exception(rt, ex, format!("Cannot allocate type '{name}' without arguments.")));
    }
    const ABSTRACT: u32 = 0x80;
    if ty.kind == TypeKind::Interface || ty.def.is_some_and(|d| rt.ts.universe.get(d.asm).type_flags(d.rid) & ABSTRACT != 0) {
        let ex = if uninitialized { "System.MemberAccessException" } else { "System.MissingMethodException" };
        return Err(exception(rt, ex, format!("Cannot instantiate abstract type '{name}'.")));
    }
    if name.as_ref() == "System.Void" || (boxed && rt.ts.is_byref_like(t)) {
        return Err(exception(rt, "System.NotSupportedException", format!("Cannot instantiate type '{name}'.")));
    }
    Ok(())
}

/// A value type without a metadata .ctor uses the zeroed storage supplied
/// by the allocator or Activator.CreateInstance<T> itself.
fn default_ctor(rt: &mut CilCtx, t: TypeId, public_only: bool) -> R<Option<MethodId>> {
    let ctor = rt.ts.ty(t).methods.iter().copied().find(|&m| {
        let md = rt.ts.method(m);
        md.is_ctor() && !md.is_static() && md.sig().params.is_empty()
    });
    match ctor {
        Some(m) if !public_only || rt.ts.method(m).flags & 7 == 6 => Ok(Some(m)),
        None if rt.ts.is_value_type(t) => Ok(None),
        _ => {
            let name = rt.ts.ty(t).name.clone();
            Err(exception(rt, "System.MissingMethodException", format!("No parameterless constructor defined for type '{name}'.")))
        }
    }
}

fn call_ctor(rt: &mut CilCtx, ctor: MethodId, this: Value, wrap: bool) -> R<()> {
    let f = rt.method_value(ctor);
    let result = rt.call_func(f, &[this]);
    super::methodinfo::invocation_result(rt, result, wrap).map(drop)
}

pub(super) fn activate(rt: &mut CilCtx, t: TypeId, public_only: bool, wrap: bool) -> R<Value> {
    check_activation(rt, t, false, true)?;
    if rt.ts.is_nullable(t) {
        return Ok(Value::Null);
    }
    let ctor = default_ctor(rt, t, public_only)?;
    // Validate before allocating. A missing or inaccessible .ctor must not
    // leave a receiver on the finalization queue.
    let obj = rt.new_object(t)?;
    let Some(ctor) = ctor else {
        return Ok(obj);
    };
    let this = match (rt.ts.is_value_type(t), obj_of(&obj)) {
        (true, Some(o)) => Value::Ptr(o.body() as usize),
        _ => obj.clone(),
    };
    call_ctor(rt, ctor, this, wrap)?;
    Ok(obj)
}

pub(crate) fn create_default_instance(rt: &mut CilCtx, t: TypeId) -> R<Value> {
    activate(rt, t, true, true)
}

fn array_rank(rt: &mut CilCtx, t: TypeId) -> R<u32> {
    match rt.ts.ty(t).kind {
        TypeKind::SzArray => Ok(1),
        TypeKind::Array { rank } => Ok(rank),
        _ => Err(arg_exception(rt, "Expected an array type.")),
    }
}

fn make_derived(rt: &mut CilCtx, handle: Addr, kind: TypeKind, out: Addr) -> R<()> {
    let elem = qcall_type(rt, handle)?;
    let array = matches!(kind, TypeKind::SzArray | TypeKind::Array { .. });
    if rt.ts.ty(elem).kind == TypeKind::ByRef || (array && rt.ts.is_byref_like(elem)) {
        return Err(exception(rt, "System.TypeLoadException", "Invalid element type."));
    }
    let derived = rt.ts.derived_type(kind, elem);
    let derived = rt.lift(derived)?;
    let v = rt.type_object(derived)?;
    set_out(out, &v);
    Ok(())
}

fn declaring_type(rt: &mut CilCtx, t: TypeId) -> R<Option<TypeId>> {
    if let Some(owner) = super::methodinfo::generic::declaring_type(rt, t) {
        return Ok(Some(owner));
    }
    let Some(def) = rt.ts.ty(t).def else { return Ok(None) };
    let Some(rid) = rt.ts.universe.get(def.asm).enclosing(def.rid) else { return Ok(None) };
    // A constructed nested type still names its enclosing definition.
    let result = rt.ts.type_from_def(crate::metadata::DefRef { rid, ..def });
    rt.lift(result).map(Some)
}

fn native_handle(rt: &CilCtx, t: Option<TypeId>) -> Addr {
    Addr(t.map_or(0, |t| &*rt.ts.ty(t).mt as *const crate::types::MethodTable as usize))
}

/// The type a `RuntimeType` receiver stands for.
pub(super) fn receiver(rt: &mut CilCtx, this: &Value) -> R<TypeId> {
    match rt.type_of_type_object(this) {
        Some(t) => Ok(t),
        None => rt.bad_program("not a runtime type"),
    }
}

/// Read a pinned vector of native RuntimeTypeHandle values, as passed by
/// CoreLib to the generic and function-pointer construction QCalls.
fn type_handles(rt: &mut CilCtx, args: Addr, count: i32) -> R<Vec<TypeId>> {
    if count < 0 || count > 0 && args.0 == 0 {
        return rt.bad_program("invalid array of runtime type handles");
    }
    (0..count as usize).map(|i| {
        // SAFETY: CoreLib pins the array for the entire call.
        let handle = unsafe { mem::read::<usize>(args.0 + i * size_of::<usize>()) };
        type_of_mt(rt, handle)
    }).collect()
}

fn function_type<T>(rt: &mut CilCtx, this: &Value, read: impl FnOnce(&MethodSignature<TypeId>) -> T) -> R<T> {
    let t = receiver(rt, this)?;
    match rt.ts.function_signature(t) {
        Some(sig) => Ok(read(sig)),
        None => Err(exception(rt, "System.InvalidOperationException", "Type must be a function pointer.")),
    }
}

#[lumen_bind::module(name = "reflection")]
pub mod reflection {
    use super::*;

    #[op(rename(cil = "QCall!ReflectionInvocation_RunClassConstructor"))]
    pub fn run_class_constructor(rt: &mut CilCtx, q: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        run_class_init(rt, t)
    }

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
        let targs = type_handles(rt, args, count)?;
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
        let args = super::super::methodinfo::generic::type_arguments(rt, t)?;
        let v = type_array(rt, &args, as_runtime_array != 0)?;
        set_out(out, &v);
        Ok(())
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_CreateInstanceForAnotherGenericParameter"))]
    pub fn create_instance_for_another_generic_parameter(rt: &mut CilCtx, q: Addr, args: Addr, count: i32, out: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        let def = rt.ts.ty(t).generic_def.unwrap_or(t);
        let targs = type_handles(rt, args, count)?;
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
        if rt.ts.ty(t).kind.is_address() || rt.ts.is_byref_like(t) || contains_generic_parameters(rt, t) {
            return Err(arg_exception(rt, "The type cannot be boxed."));
        }
        if data.0 == 0 {
            return rt.null_ref();
        }
        if !rt.ts.is_value_type(t) {
            // SAFETY: for a reference type the input is a managed reference slot.
            return Ok(unsafe { mem::load(data.0, Store::Ref) });
        }
        super::super::methodinfo::invoke::box_data(rt, t, data.0, false)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_AllocateTypeAssociatedMemory"))]
    pub fn allocate_type_memory(rt: &mut CilCtx, ty: Addr, size: u32) -> Result<isize, Value> {
        allocate_aligned_type_memory(rt, ty, size, size_of::<usize>() as u32)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_AllocateTypeAssociatedMemoryAligned"))]
    pub fn allocate_aligned_type_memory(rt: &mut CilCtx, ty: Addr, size: u32, alignment: u32) -> Result<isize, Value> {
        qcall_type(rt, ty)?;
        if !alignment.is_power_of_two() {
            return Err(arg_exception(rt, "Alignment must be a power of two."));
        }
        let p = rt.objs.type_memory.zeroed(size as usize, alignment as usize);
        p.map(|a| a as isize).ok_or_else(|| rt.exc(RtExc::OutOfMemory))
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_GetRuntimeTypeFromHandleSlow"))]
    pub fn runtime_type_from_handle(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        let t = type_of_mt(rt, handle.0)?;
        let v = rt.type_object(t)?;
        set_out(out, &v);
        Ok(())
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetArrayRank"))]
    pub fn get_array_rank(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let t = receiver(rt, &this)?;
        Ok(array_rank(rt, t)? as i32)
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetElementTypeHandle"))]
    pub fn element_handle(rt: &mut CilCtx, handle: Addr) -> Result<Addr, Value> {
        let t = type_of_mt(rt, handle.0)?;
        Ok(native_handle(rt, rt.ts.ty(t).element))
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetAttributes"))]
    pub fn type_attributes(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let t = receiver(rt, &this)?;
        let ty = rt.ts.ty(t);
        if let Some(def) = ty.def {
            return Ok(rt.ts.universe.get(def.asm).type_flags(def.rid) as i32);
        }
        // CoreCLR gives arrays Public | Sealed | Serializable and other
        // descriptors (byrefs, pointers and generic parameters) Public.
        Ok(if matches!(ty.kind, TypeKind::SzArray | TypeKind::Array { .. }) { 0x2101 } else { 1 })
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_MakeArray"))]
    pub fn make_array(rt: &mut CilCtx, handle: Addr, rank: i32, out: Addr) -> Result<(), Value> {
        if rank <= 0 {
            return Err(rt.exc(RtExc::IndexOutOfRange));
        }
        if rank > 32 {
            return Err(exception(rt, "System.TypeLoadException", "Array rank exceeds 32."));
        }
        make_derived(rt, handle, TypeKind::Array { rank: rank as u32 }, out)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_MakeSZArray"))]
    pub fn make_sz_array(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        make_derived(rt, handle, TypeKind::SzArray, out)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_MakeByRef"))]
    pub fn make_byref(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        make_derived(rt, handle, TypeKind::ByRef, out)
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_MakePointer"))]
    pub fn make_pointer(rt: &mut CilCtx, handle: Addr, out: Addr) -> Result<(), Value> {
        make_derived(rt, handle, TypeKind::Pointer, out)
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::IsUnmanagedFunctionPointer"))]
    pub fn is_unmanaged_function_pointer(rt: &mut CilCtx, ty: Value) -> Result<bool, Value> {
        let t = receiver(rt, &ty)?;
        Ok(rt.ts.function_signature(t).is_some_and(|sig| sig.unmanaged))
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_MakeFunctionPointer"))]
    pub fn make_function_pointer(rt: &mut CilCtx, types: Addr, count: i32, unmanaged: i32, out: Addr) -> Result<(), Value> {
        let Some(total) = count.checked_add(1).filter(|&n| n > 0) else {
            return rt.bad_program("invalid function pointer signature length");
        };
        // CoreLib has already validated each parameter. The pinned array
        // starts with its return type, which may be void.
        let mut params = type_handles(rt, types, total)?;
        let ret = params.remove(0);
        let t = rt.ts.function_pointer_type(MethodSignature {
            has_this: false, generic_arity: 0, unmanaged: unmanaged != 0,
            vararg: false, vararg_params: Vec::new(), ret, params,
        });
        let result = rt.type_object(t)?;
        set_out(out, &result);
        Ok(())
    }

    #[op(rename(cil = "override System.RuntimeType::GetFunctionPointerReturnType()"))]
    pub fn function_pointer_return(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let ret = function_type(rt, &this, |sig| sig.ret)?;
        rt.type_object(ret)
    }

    #[op(rename(cil = "override System.RuntimeType::GetFunctionPointerParameterTypes()"))]
    pub fn function_pointer_parameters(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let args: Vec<_> = function_type(rt, &this, |sig| sig.types().skip(1).copied().collect())?;
        type_array(rt, &args, false)
    }

    #[op(rename(cil = "QCall!Array_CreateInstance"))]
    pub fn array_create_instance(rt: &mut CilCtx, q: Addr, rank: i32, lengths: Addr, bounds: Addr, from_array_type: i32, out: Addr) -> Result<(), Value> {
        let t = qcall_type(rt, q)?;
        if rank <= 0 || lengths.0 == 0 {
            return Err(arg_exception(rt, "Array dimensions are required."));
        }
        if rank > 32 {
            return Err(exception(rt, "System.TypeLoadException", "Array rank exceeds 32."));
        }
        let elem = if from_array_type != 0 {
            if array_rank(rt, t)? != rank as u32 {
                return Err(arg_exception(rt, "Array rank does not match the number of lengths."));
            }
            rt.ts.ty(t).element.ok_or_else(|| rt.exc(RtExc::InvalidProgram("array without an element type".into())))?
        } else {
            t
        };
        if rt.ts.ty(elem).kind == TypeKind::ByRef || rt.ts.is_byref_like(elem)
            || rt.ts.ty(elem).name.as_ref() == "System.Void" || contains_generic_parameters(rt, elem)
        {
            return Err(exception(rt, "System.NotSupportedException", "Unsupported array element type."));
        }
        let rank = rank as usize;
        // SAFETY: the caller passes `rank` lengths and, when non-null, `rank` lower bounds.
        let dims: Vec<i64> = (0..rank).map(|i| unsafe { mem::read::<i32>(lengths.0 + 4 * i) } as i64).collect();
        let lows: Vec<i32> = if bounds.0 == 0 { vec![0; rank] } else { (0..rank).map(|i| unsafe { mem::read::<i32>(bounds.0 + 4 * i) }).collect() };
        if from_array_type != 0 && rt.ts.ty(t).kind == TypeKind::SzArray && lows[0] != 0 {
            return Err(arg_exception(rt, "A vector requires a zero lower bound."));
        }
        // CoreCLR normalizes rank-one arrays with a zero lower bound to
        // vectors, even when the supplied array descriptor was T[*].
        let arr = if rank == 1 && lows[0] == 0 {
            rt.new_array_of(elem, dims[0])?
        } else if from_array_type != 0 {
            rt.new_md_array(t, &dims, &lows)?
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
        let v = rt.intern_instance(&s)?;
        set_out(handle, &v);
        Ok(())
    }

    #[op(rename(cil = "QCall!String_IsInterned"))]
    pub fn string_is_interned(rt: &mut CilCtx, handle: Addr) {
        let s = slot_value(handle);
        let found = rt.interned_instance(&s);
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
        let owner = declaring_type(rt, t)?;
        Ok(native_handle(rt, owner))
    }

    #[op(rename(cil = "override System.RuntimeType::get_DeclaringType()"))]
    pub fn get_declaring_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        match declaring_type(rt, t)? {
            Some(owner) => rt.type_object(owner),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "QCall!RuntimeTypeHandle_GetDeclaringTypeHandleForGenericVariable"))]
    pub fn declaring_type_of_param(rt: &mut CilCtx, handle: Addr) -> Result<Addr, Value> {
        declaring_type_handle(rt, handle)
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetNumVirtuals"))]
    pub fn virtual_count(rt: &mut CilCtx, ty: Value) -> Result<i32, Value> {
        let t = receiver(rt, &ty)?;
        let result = rt.ts.ensure_dispatch(t);
        rt.lift(result)?;
        Ok(rt.ts.ty(t).vtable.len() as i32)
    }

    #[op(rename(cil = "override System.RuntimeType::MakeGenericType(System.Type[])"))]
    pub fn make_generic_type(rt: &mut CilCtx, this: Value, args: Value) -> Result<Value, Value> {
        let def = receiver(rt, &this)?;
        let targs = types_of_array(rt, &args)?;
        let t = instantiate(rt, def, &targs)?;
        rt.type_object(t)
    }

    // Both BaseType and IsSubclassOf call GetBaseType. A generic parameter
    // has a reflected base even though it has no physical parent type.
    #[op(rename(cil = "override System.RuntimeType::GetBaseType()"))]
    pub fn get_base_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        match base_type(rt, t)? {
            Some(b) => rt.type_object(b),
            None => Ok(Value::Null),
        }
    }

    // The method table parent is populated lazily for reflected types.
    #[op(rename(cil = "override System.RuntimeType::GetParentType()"))]
    pub fn parent_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        if matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }) {
            return Ok(Value::Null);
        }
        get_base_type(rt, this)
    }

    // IsValueType and IsClass are nonvirtual properties of System.Type.
    // Override the virtual implementation only on actual RuntimeType objects.
    // CoreCLR tags generic variables as TypeDesc pointers, while Lumen
    // gives them method tables so it must consult the parameter metadata.
    #[op(rename(cil = "override System.RuntimeType::IsValueTypeImpl()"))]
    pub fn is_value_type(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        value_kind(rt, t, false)
    }

    #[op(rename(cil = "override System.RuntimeType::get_IsEnum()"))]
    pub fn is_enum(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let t = receiver(rt, &this)?;
        value_kind(rt, t, true)
    }

    // Keep the two IsAssignableFrom overloads in CoreLib. They unwrap
    // TypeInfo.AsType and UnderlyingSystemType (including TypeDelegator)
    // before consulting the runtime with two genuine RuntimeType instances.
    #[op(rename(cil = "override System.RuntimeTypeHandle::CanCastTo/2"))]
    pub fn can_cast_to(rt: &mut CilCtx, source: Value, target: Value) -> Result<bool, Value> {
        let from = receiver(rt, &source)?;
        let to = receiver(rt, &target)?;
        type_assignable(rt, from, to)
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
        let def = rt.ts.root_element(t);
        let args = super::super::methodinfo::generic::type_arguments(rt, def)?;
        type_array(rt, &args, false)
    }

    #[op(rename(cil = "override System.RuntimeType::get_GenericTypeArguments()"))]
    pub fn generic_type_arguments(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let args = rt.ts.ty(t).generic_args.clone();
        type_array(rt, &args, false)
    }

    #[op(rename(cil = "override System.RuntimeType::CreateInstanceDefaultCtor(bool,bool)"))]
    pub fn create_instance_default_ctor(rt: &mut CilCtx, this: Value, public_only: i32, wrap_exceptions: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        activate(rt, t, public_only != 0, wrap_exceptions != 0)
    }

    #[op(rename(cil = "override System.RuntimeType::CreateInstanceOfT()"))]
    pub fn create_instance_of_t(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        create_default_instance(rt, t)
    }

    #[op(rename(cil = "override System.RuntimeType::CallDefaultStructConstructor/1"))]
    pub fn call_default_struct_ctor(rt: &mut CilCtx, this: Value, data: Addr) -> Result<(), Value> {
        let t = receiver(rt, &this)?;
        if !rt.ts.is_value_type(t) {
            return rt.bad_program("a value constructor requires a struct receiver");
        }
        check_activation(rt, t, false, false)?;
        if let Some(ctor) = default_ctor(rt, t, true)? {
            if data.0 == 0 {
                return rt.null_ref();
            }
            // The caller already zeroed this storage. Invoke the unboxed
            // constructor in place, preserving embedded references.
            call_ctor(rt, ctor, Value::Ptr(data.0), true)?;
        }
        Ok(())
    }

    #[op(rename(cil = "override System.RuntimeType::GetUninitializedObject()"))]
    pub fn uninitialized_object(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        check_activation(rt, t, true, true)?;
        let t = if rt.ts.is_nullable(t) { rt.ts.ty(t).generic_args[0] } else { t };
        if !rt.ts.initialises_lazily(t) {
            run_class_init(rt, t)?;
        }
        rt.new_object(t)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<reflection::Module>(table);
}
