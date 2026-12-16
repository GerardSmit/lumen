//! `MethodInfo` over the method table: `RuntimeMethodInfo` objects for a `MethodId`, the
//! `RuntimeType` method queries, `Delegate.Method`, `CreateDelegate` over a `MethodInfo` and
//! `Exception.TargetSite`.
//!
//! A `RuntimeMethodInfo` keeps `MethodId + 1` in its `m_handle`; its members are replaced by
//! natives over the method descriptor because CoreLib's versions go through `RuntimeTypeCache`,
//! `Signature` and the `RuntimeMethodHandle` internals. One object exists per method.

mod property;

use super::reflection::{contains_generic_parameters as open_type, receiver, types_of_array};
use crate::bind::CilCtx;
use crate::objects::{chars_of, load_elem, obj_of, read_field, store, write_field};
use crate::runtime::RtExc;
use crate::types::{MethodId, Store, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

const IGNORE_CASE: i32 = 1;
const DECLARED_ONLY: i32 = 2;
const INSTANCE: i32 = 4;
const STATIC: i32 = 8;
const PUBLIC: i32 = 16;
const NON_PUBLIC: i32 = 32;
const FLATTEN_HIERARCHY: i32 = 64;

const ACCESS_MASK: u16 = 7;
const ACCESS_PUBLIC: u16 = 6;
const ACCESS_PRIVATE: u16 = 1;

const HAS_THIS: i32 = 0x20;
const STANDARD: i32 = 1;

fn field_aux(rt: &mut CilCtx, t: TypeId, name: &str) -> R<u32> {
    let auxes = rt.ts.instance_field_auxes(t);
    let auxes = rt.lift(auxes)?;
    match auxes.get(name) {
        Some(&a) => Ok(a),
        None => rt.bad_program(format!("{} has no field {name}", rt.ts.ty(t).name)),
    }
}

pub(super) fn set_named(rt: &mut CilCtx, obj: &Value, t: TypeId, name: &str, v: Value) -> R<()> {
    let aux = field_aux(rt, t, name)?;
    if let Value::Obj(g) = obj {
        write_field(g, aux, &v);
    }
    Ok(())
}

/// The reflection object of a method or constructor.
pub(crate) fn method_info(rt: &mut CilCtx, m: MethodId) -> R<Value> {
    if let Some(v) = rt.objs.method_infos.get(&m.0) {
        return Ok(v.clone());
    }
    let is_ctor = rt.ts.method(m).is_ctor() || rt.ts.method(m).name == ".cctor";
    let class = if is_ctor { "System.Reflection.RuntimeConstructorInfo" } else { "System.Reflection.RuntimeMethodInfo" };
    let ty = rt.ts.known_type(class);
    let ty = rt.lift(ty)?;
    let obj = rt.new_object(ty)?;
    let owner = rt.ts.method(m).owner;
    let declaring = rt.type_object(owner)?;
    set_named(rt, &obj, ty, "m_handle", Value::NInt(m.0 as i64 + 1))?;
    set_named(rt, &obj, ty, "m_declaringType", declaring)?;
    if is_ctor {
        let flags = rt.ts.method(m).flags;
        set_named(rt, &obj, ty, "m_methodAttributes", Value::i4(flags as i32))?;
    }
    rt.objs.method_infos.insert(m.0, obj.clone());
    Ok(obj)
}

fn method_of(rt: &mut CilCtx, this: &Value) -> R<MethodId> {
    let Some(ty) = rt.type_of_value(this) else { return rt.null_ref() };
    let aux = field_aux(rt, ty, "m_handle")?;
    let Value::Obj(g) = this else { return rt.null_ref() };
    match read_field(g, aux) {
        Value::NInt(h) if h > 0 => Ok(MethodId(h as u32 - 1)),
        _ => rt.bad_program("not a runtime method"),
    }
}

fn string_of(v: &Value) -> Option<String> {
    chars_of(v).map(String::from_utf16_lossy)
}

fn signature(rt: &mut CilCtx, m: MethodId) -> R<(Vec<TypeId>, TypeId)> {
    let s = rt.ts.sig_types(m, &[]);
    match s {
        Some(s) => Ok(s),
        None => rt.bad_program("method signature of a generic definition"),
    }
}

pub(super) fn type_display(rt: &CilCtx, t: TypeId) -> String {
    let full = crate::corelib::objects::clr_name(rt, t, true);
    crate::corelib::objects::simple_name(&full).to_string()
}

fn store_elems(arr: &Value, values: &[Value]) {
    if let Some(o) = obj_of(arr) {
        for (i, v) in values.iter().enumerate() {
            // SAFETY: `i < len` and the elements are references.
            unsafe { store(o.body().add(i * 8), Store::Ref, v) };
        }
    }
}

fn parameter_infos(rt: &mut CilCtx, m: MethodId, member: &Value) -> R<Vec<Value>> {
    let (params, _) = signature(rt, m)?;
    let (asm, rid) = {
        let md = rt.ts.method(m);
        (md.asm, md.rid)
    };
    let names = rt.ts.universe.get(asm).param_names(rid);
    let pi = rt.ts.known_type("System.Reflection.ParameterInfo");
    let pi = rt.lift(pi)?;
    let mut out = Vec::with_capacity(params.len());
    for (i, &p) in params.iter().enumerate() {
        let info = rt.new_object(pi)?;
        let name = names.iter().find(|(pos, _)| *pos as usize == i + 1).map(|(_, n)| *n);
        let name = match name {
            Some(n) => rt.new_string(n)?,
            None => Value::Null,
        };
        let class = rt.type_object(p)?;
        set_named(rt, &info, pi, "NameImpl", name)?;
        set_named(rt, &info, pi, "ClassImpl", class)?;
        set_named(rt, &info, pi, "PositionImpl", Value::i4(i as i32))?;
        set_named(rt, &info, pi, "MemberImpl", member.clone())?;
        out.push(info);
    }
    Ok(out)
}

fn matches_flags(rt: &CilCtx, m: MethodId, flags: i32, declared: TypeId) -> bool {
    let md = rt.ts.method(m);
    if flags & DECLARED_ONLY != 0 && md.owner != declared {
        return false;
    }
    let public = md.flags & ACCESS_MASK == ACCESS_PUBLIC;
    if (public && flags & PUBLIC == 0) || (!public && flags & NON_PUBLIC == 0) {
        return false;
    }
    let is_static = md.is_static();
    (is_static && flags & STATIC != 0) || (!is_static && flags & INSTANCE != 0)
}

/// The methods `flags` selects on `t` and its base classes, most derived first. A method an
/// override or a hiding method replaced is left out; private methods of base classes are not
/// inherited.
fn selected_methods(rt: &mut CilCtx, t: TypeId, flags: i32) -> Vec<MethodId> {
    let mut out: Vec<MethodId> = Vec::new();
    let mut cur = Some(t);
    while let Some(c) = cur {
        for m in rt.ts.ty(c).methods.clone() {
            if rt.ts.method(m).is_ctor() || rt.ts.method(m).name == ".cctor" || !matches_flags(rt, m, flags, t) {
                continue;
            }
            let md = rt.ts.method(m);
            if c != t && (md.flags & ACCESS_MASK == ACCESS_PRIVATE || (md.is_static() && flags & FLATTEN_HIERARCHY == 0)) {
                continue;
            }
            let hidden = out.iter().any(|&o| {
                let od = rt.ts.method(o);
                // Overloads on the same declaring type never hide one another.
                od.owner != md.owner && od.name == md.name && od.is_static() == md.is_static()
                    && od.sig().generic_arity == md.sig().generic_arity && od.sig().params == md.sig().params
            });
            if !hidden {
                out.push(m);
            }
        }
        if flags & DECLARED_ONLY != 0 {
            break;
        }
        cur = rt.ts.base_of(c);
    }
    out
}

fn param_types_match(rt: &mut CilCtx, m: MethodId, types: &[TypeId]) -> bool {
    match rt.ts.sig_types(m, &[]) {
        Some((p, _)) => p == types,
        None => false,
    }
}

/// An exception of CoreLib type `name` wrapping `inner`.
fn wrap_invocation(rt: &mut CilCtx, inner: Value) -> Value {
    let build = |rt: &mut CilCtx| -> R<Value> {
        let t = rt.ts.known_type("System.Reflection.TargetInvocationException");
        let t = rt.lift(t)?;
        let obj = rt.new_object(t)?;
        let ctor = rt.ts.ty(t).methods.iter().copied().find(|&m| {
            let md = rt.ts.method(m);
            md.is_ctor() && md.sig().params.len() == 1 && matches!(&md.sig().params[0], crate::metadata::SigType::Class(_))
        });
        let Some(ctor) = ctor else { return Ok(inner.clone()) };
        let f = rt.method_value(ctor);
        rt.call_func(f, &[obj.clone(), inner.clone()])?;
        Ok(obj)
    };
    build(rt).unwrap_or(inner)
}

fn argument_value(rt: &mut CilCtx, arg: &Value, t: TypeId) -> R<Value> {
    if !rt.ts.is_value_type(t) {
        return Ok(arg.clone());
    }
    if arg.is_null() {
        return rt.null_ref();
    }
    if rt.ts.prim_of_type(t).is_some() {
        return rt.unbox_value(arg, t);
    }
    // The callee reads the full layout of t from this address. An unrelated
    // box, even one whose type is assignable to t, cannot provide that storage.
    // invoke_method keeps the owning argument or receiver live across the call.
    if let Some(o) = obj_of(arg) {
        if o.type_id() == t {
            return Ok(Value::Ptr(o.body() as usize));
        }
    }
    Err(rt.exc(RtExc::Other { type_name: "System.ArgumentException".into(), message: "Expected a box of the declared value type.".into() }))
}

fn return_value(rt: &mut CilCtx, result: Value, ret: TypeId, returns: bool) -> R<Value> {
    if !returns {
        return Ok(Value::Null);
    }
    if !rt.ts.is_value_type(ret) {
        return Ok(result);
    }
    if rt.ts.prim_of_type(ret).is_some() {
        return rt.box_value(ret, &result);
    }
    let boxed = rt.new_object(ret)?;
    if let (Some(o), Value::Ptr(src)) = (obj_of(&boxed), &result) {
        let size = rt.ts.ty(ret).obj.size.get() as usize;
        let refs = rt.ts.ty(ret).mt.ref_offsets().to_vec();
        // SAFETY: the result is a struct of the return type and the box has room for one.
        unsafe { crate::valuetypes::copy_value(o.body() as usize, *src, size, &refs) };
    }
    Ok(boxed)
}

fn arity_error(rt: &mut CilCtx) -> Value {
    rt.exc(RtExc::Other { type_name: "System.Reflection.TargetParameterCountException".into(), message: "Parameter count mismatch.".into() })
}

fn invoke_method(rt: &mut CilCtx, m: MethodId, receiver: &Value, args: &Value) -> R<Value> {
    let (ptypes, ret) = signature(rt, m)?;
    let returns = rt.ts.method(m).sig().returns_value();
    let is_static = rt.ts.method(m).is_static();
    let given: Vec<Value> = match obj_of(args) {
        Some(o) => (0..o.len()).map(|i| unsafe { load_elem(o, Store::Ref, i) }).collect(),
        None => Vec::new(),
    };
    if given.len() != ptypes.len() {
        return Err(arity_error(rt));
    }
    let mut argv = Vec::with_capacity(ptypes.len() + 1);
    let mut target = m;
    if !is_static {
        if receiver.is_null() {
            return Err(rt.exc(RtExc::Other { type_name: "System.Reflection.TargetException".into(), message: "Non-static method requires a target.".into() }));
        }
        let owner = rt.ts.method(m).owner;
        if rt.ts.is_value_type(owner) {
            argv.push(argument_value(rt, receiver, owner)?);
        } else {
            argv.push(receiver.clone());
            if rt.ts.method(m).is_virtual() {
                if let Some(ty) = rt.type_of_value(receiver) {
                    if let Ok(t) = rt.ts.virtual_target(ty, m) {
                        target = t;
                    }
                }
            }
        }
    }
    for (a, &p) in given.iter().zip(&ptypes) {
        argv.push(argument_value(rt, a, p)?);
    }
    let f = rt.method_value(target);
    match rt.call_func(f, &argv) {
        Ok(r) => return_value(rt, r, ret, returns),
        Err(e) => Err(wrap_invocation(rt, e)),
    }
}

#[lumen_bind::module(name = "methodinfo")]
pub mod methodinfo {
    use super::*;

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_Name()"))]
    pub fn name(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let n = rt.ts.method(m).name.to_string();
        rt.new_string(&n)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_DeclaringType()"))]
    pub fn declaring_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let owner = rt.ts.method(m).owner;
        rt.type_object(owner)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_ReflectedType()"))]
    pub fn reflected_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        declaring_type(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_Attributes()"))]
    pub fn attributes(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let m = method_of(rt, &this)?;
        Ok(rt.ts.method(m).flags as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetMethodImplementationFlags()"))]
    pub fn impl_flags(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let m = method_of(rt, &this)?;
        Ok(rt.ts.method(m).impl_flags as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_CallingConvention()"))]
    pub fn calling_convention(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let m = method_of(rt, &this)?;
        Ok(if rt.ts.method(m).sig().has_this { STANDARD | HAS_THIS } else { STANDARD })
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_MetadataToken()"))]
    pub fn metadata_token(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let m = method_of(rt, &this)?;
        Ok(0x0600_0000 | rt.ts.method(m).rid as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_ReturnType()"))]
    pub fn return_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let (_, ret) = signature(rt, m)?;
        rt.type_object(ret)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_IsGenericMethod()"))]
    pub fn is_generic_method(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let m = method_of(rt, &this)?;
        Ok(rt.ts.method(m).sig().generic_arity > 0)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_IsGenericMethodDefinition()"))]
    pub fn is_generic_method_definition(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        is_generic_method(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_ContainsGenericParameters()"))]
    pub fn contains_generic_parameters(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        is_generic_method(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetBaseDefinition()"))]
    pub fn base_definition(this: Value) -> Value {
        this
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetParameters()"))]
    pub fn parameters(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let infos = parameter_infos(rt, m, &this)?;
        let t = rt.ts.known_type("System.Reflection.ParameterInfo");
        let t = rt.lift(t)?;
        let arr = rt.new_array_of(t, infos.len() as i64)?;
        store_elems(&arr, &infos);
        Ok(arr)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::ToString()"))]
    pub fn to_string(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let (params, ret) = signature(rt, m)?;
        let ps: Vec<String> = params.iter().map(|&p| type_display(rt, p)).collect();
        let s = format!("{} {}({})", type_display(rt, ret), rt.ts.method(m).name, ps.join(", "));
        rt.new_string(&s)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::Invoke/5"))]
    pub fn invoke(rt: &mut CilCtx, this: Value, target: Value, _flags: i32, _binder: Value, args: Value, _culture: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        invoke_method(rt, m, &target, &args)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetCustomAttributes/1"))]
    pub fn custom_attributes_all(rt: &mut CilCtx, this: Value, _inherit: i32) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        crate::corelib::natives::attributes::method_attributes(rt, m, None)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetCustomAttributes/2"))]
    pub fn custom_attributes_of(rt: &mut CilCtx, this: Value, attribute: Value, _inherit: i32) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let Some(w) = rt.type_of_type_object(&attribute) else { return rt.null_ref() };
        crate::corelib::natives::attributes::method_attributes(rt, m, Some(w))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::IsDefined/2"))]
    pub fn is_defined(rt: &mut CilCtx, this: Value, attribute: Value, _inherit: i32) -> Result<bool, Value> {
        let m = method_of(rt, &this)?;
        let Some(w) = rt.type_of_type_object(&attribute) else { return rt.null_ref() };
        let found = crate::corelib::natives::attributes::method_attributes(rt, m, Some(w))?;
        Ok(obj_of(&found).is_some_and(|o| !o.is_empty()))
    }

    #[op(rename(cil = "override System.RuntimeType::GetMethodImplCommon/7"))]
    pub fn get_method_impl(rt: &mut CilCtx, this: Value, name: Value, _generic_count: i32, flags: i32, _binder: Value, _call_conv: i32, types: Value, _modifiers: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let Some(wanted) = string_of(&name) else { return rt.null_ref() };
        let wanted_types = if types.is_null() { None } else { Some(types_of_array(rt, &types)?) };
        for m in selected_methods(rt, t, flags) {
            let n = rt.ts.method(m).name.to_string();
            let same = if flags & IGNORE_CASE != 0 { n.eq_ignore_ascii_case(&wanted) } else { n == wanted };
            if !same {
                continue;
            }
            if let Some(ts) = &wanted_types {
                if !param_types_match(rt, m, ts) {
                    continue;
                }
            }
            return method_info(rt, m);
        }
        Ok(Value::Null)
    }

    #[op(rename(cil = "override System.RuntimeType::GetPropertyImpl/6"))]
    pub fn get_property(rt: &mut CilCtx, this: Value, name: Value, flags: i32, _binder: Value, ret: Value, types: Value, _modifiers: Value) -> Result<Value, Value> {
        property::find(rt, &this, &name, flags, &ret, &types)
    }

    #[op(rename(cil = "override System.Reflection.RuntimePropertyInfo::get_PropertyType()"))]
    pub fn property_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        property::property_type(rt, &this)
    }

    #[op(rename(cil = "override System.RuntimeType::GetConstructors/1"))]
    pub fn constructors(rt: &mut CilCtx, this: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let mut infos = Vec::new();
        // Constructors are never inherited.
        for m in rt.ts.ty(t).methods.clone() {
            let md = rt.ts.method(m);
            if (md.is_ctor() || md.name == ".cctor") && matches_flags(rt, m, flags, t) {
                infos.push(method_info(rt, m)?);
            }
        }
        let et = rt.ts.known_type("System.Reflection.ConstructorInfo");
        let et = rt.lift(et)?;
        let arr = rt.new_array_of(et, infos.len() as i64)?;
        store_elems(&arr, &infos);
        Ok(arr)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::GetParameters()"))]
    pub fn ctor_parameters(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        parameters(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::Invoke/4"))]
    pub fn invoke_constructor(rt: &mut CilCtx, this: Value, _flags: i32, _binder: Value, args: Value, _culture: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let md = rt.ts.method(m);
        if !md.is_ctor() || md.is_static() {
            return Err(rt.exc(RtExc::Other { type_name: "System.MemberAccessException".into(), message: "Expected an instance constructor.".into() }));
        }
        let owner = md.owner;
        let ty = rt.ts.ty(owner);
        const ABSTRACT: u32 = 0x80;
        let abstract_type = ty.def.is_some_and(|d| rt.ts.universe.get(d.asm).type_flags(d.rid) & ABSTRACT != 0);
        if abstract_type || open_type(rt, owner) {
            return Err(rt.exc(RtExc::Other { type_name: "System.MemberAccessException".into(), message: "Cannot construct an abstract or open type.".into() }));
        }
        if !matches!(ty.kind, TypeKind::Struct | TypeKind::Class) || ty.name.as_ref() == "System.String"
            || rt.ts.is_byref_like(owner) || rt.ts.is_nullable(owner)
        {
            return Err(rt.exc(RtExc::Other { type_name: "System.NotSupportedException".into(), message: "This type needs a specialized constructor.".into() }));
        }
        let instance = rt.new_object(owner)?;
        invoke_method(rt, m, &instance, &args)?;
        Ok(instance)
    }

    #[op(rename(cil = "override System.RuntimeType::GetMethods/1"))]
    pub fn get_methods(rt: &mut CilCtx, this: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let mut infos = Vec::new();
        for m in selected_methods(rt, t, flags) {
            infos.push(method_info(rt, m)?);
        }
        let et = rt.ts.known_type("System.Reflection.MethodInfo");
        let et = rt.lift(et)?;
        let arr = rt.new_array_of(et, infos.len() as i64)?;
        store_elems(&arr, &infos);
        Ok(arr)
    }

    #[op(rename(cil = "override System.Delegate::GetMethodImpl()"))]
    pub fn delegate_method(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        match crate::delegates::delegate_method(rt, &this) {
            Some(m) => method_info(rt, m),
            None => Err(rt.exc(RtExc::Other { type_name: "System.NotSupportedException".into(), message: "The delegate does not target a managed method.".into() })),
        }
    }

    #[op(rename(cil = "override System.Delegate::DynamicInvokeImpl/1"))]
    pub fn dynamic_invoke(rt: &mut CilCtx, this: Value, args: Value) -> Result<Value, Value> {
        let Some(m) = crate::delegates::delegate_method(rt, &this) else { return rt.null_ref() };
        let target = crate::delegates::delegate_target(rt, &this);
        invoke_method(rt, m, &target, &args)
    }

    #[op(rename(cil = "override System.MulticastDelegate::GetMethodImpl()"))]
    pub fn multicast_method(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        delegate_method(rt, this)
    }

    fn make_delegate(rt: &mut CilCtx, delegate_type: Value, target: Value, method: Value) -> Result<Value, Value> {
        let Some(dt) = rt.type_of_type_object(&delegate_type) else { return rt.null_ref() };
        let m = method_of(rt, &method)?;
        let ptr = crate::delegates::FnPtr::Method(m).encode();
        crate::delegates::new_delegate(rt, dt, target, ptr)
    }

    #[op(rename(cil = "override System.Delegate::CreateDelegate/3"))]
    pub fn create_delegate_three(rt: &mut CilCtx, delegate_type: Value, a: Value, b: Value) -> Result<Value, Value> {
        if crate::objects::obj_of(&a).is_some_and(|_| crate::objects::obj_of(&b).is_some()) {
            return make_delegate(rt, delegate_type, a, b);
        }
        make_delegate(rt, delegate_type, Value::Null, a)
    }

    #[op(rename(cil = "override System.Delegate::CreateDelegate/2"))]
    pub fn create_delegate(rt: &mut CilCtx, delegate_type: Value, method: Value) -> Result<Value, Value> {
        make_delegate(rt, delegate_type, Value::Null, method)
    }

    #[op(rename(cil = "override System.Delegate::CreateDelegate/4"))]
    pub fn create_delegate_target_checked(rt: &mut CilCtx, delegate_type: Value, target: Value, method: Value, _throw: i32) -> Result<Value, Value> {
        make_delegate(rt, delegate_type, target, method)
    }

    #[op(rename(cil = "override System.Exception::get_TargetSite()"))]
    pub fn target_site(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let frames = rt.trace_frames(&this);
        match frames.iter().find_map(|f| f.method) {
            Some(m) => method_info(rt, m),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_MethodHandle()"))]
    pub fn method_handle(rt: &mut CilCtx, _this: Value) -> Result<Value, Value> {
        Err(rt.exc(RtExc::Other { type_name: "System.NotSupportedException".into(), message: "RuntimeMethodHandle is not supported.".into() }))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_Module()"))]
    pub fn module(rt: &mut CilCtx, _this: Value) -> Result<Value, Value> {
        Ok(rt.objs.module_obj.clone().unwrap_or(Value::Null))
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<methodinfo::Module>(table);
}
