//! `MethodInfo` over the method table: `RuntimeMethodInfo` objects for a `MethodId`, the
//! `RuntimeType` method queries, `Delegate.Method`, `CreateDelegate` over a `MethodInfo` and
//! `Exception.TargetSite`.
//!
//! A `RuntimeMethodInfo` keeps `MethodId + 1` in its `m_handle`; its members are replaced by
//! natives over the method descriptor because CoreLib's versions go through `RuntimeTypeCache`,
//! `Signature` and the `RuntimeMethodHandle` internals. Identity is the method plus the type
//! through which it was reflected. Inherited methods retain their original declaring type.

mod binding;
mod construct;
pub(super) mod generic;
pub(super) mod interface;
mod handles;
pub(super) mod invoke;
pub(super) mod property;

use invoke::{box_data, invoke_method, Binding};

use super::reflection::{
    contains_generic_parameters as open_type, exception, member_name, receiver, same_name, types_of_array, visible,
    DECLARED_ONLY, IGNORE_CASE, INSTANCE, NON_PUBLIC, PUBLIC, STATIC,
};
use crate::bind::CilCtx;
use crate::objects::{load_elem, obj_of, read_field, store_ref_elem, write_field};
use crate::runtime::RtExc;
use crate::types::{MethodId, Store, TypeId, TypeKind};
use crate::value::Value;

type R<T> = Result<T, Value>;

const EXACT_BINDING: i32 = 0x10000;
const HAS_THIS: i32 = 0x20;
const STANDARD: i32 = 1;

pub(super) fn field_aux(rt: &mut CilCtx, t: TypeId, name: &str) -> R<u32> {
    if !rt.assemblies.reflection_fields.contains_key(&t) {
        let auxes = rt.ts.instance_field_auxes(t);
        let auxes = rt.lift(auxes)?;
        rt.assemblies.reflection_fields.insert(t, auxes);
    }
    match rt.assemblies.reflection_fields[&t].get(name) {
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
    let owner = rt.ts.method(m).owner;
    reflected_method(rt, m, owner)
}

fn reflected_method(rt: &mut CilCtx, m: MethodId, reflected: TypeId) -> R<Value> {
    let owner = rt.ts.method(m).owner;
    let cached = if owner == reflected {
        rt.objs.method_infos.get(&m.0)
    } else {
        rt.assemblies.inherited_methods.get(&(m, reflected))
    };
    if let Some(v) = cached {
        return Ok(v.clone());
    }
    let is_ctor = rt.ts.method(m).is_ctor() || rt.ts.method(m).name == ".cctor";
    let class = if is_ctor { "System.Reflection.RuntimeConstructorInfo" } else { "System.Reflection.RuntimeMethodInfo" };
    let ty = rt.ts.known_type(class);
    let ty = rt.lift(ty)?;
    let obj = rt.new_object(ty)?;
    let declaring = rt.type_object(owner)?;
    set_named(rt, &obj, ty, "m_handle", Value::NInt(m.0 as i64 + 1))?;
    set_named(rt, &obj, ty, "m_declaringType", declaring)?;
    let flags = rt.ts.method(m).flags;
    set_named(rt, &obj, ty, "m_methodAttributes", Value::i4(flags as i32))?;
    if owner == reflected {
        rt.objs.method_infos.insert(m.0, obj.clone());
    } else {
        rt.assemblies.inherited_methods.insert((m, reflected), obj.clone());
        rt.assemblies.reflected_types.insert(obj.identity(), reflected);
    }
    Ok(obj)
}

fn reflected_on(rt: &CilCtx, m: MethodId, this: &Value) -> TypeId {
    rt.assemblies.reflected_types.get(&this.identity()).copied().unwrap_or_else(|| rt.ts.method(m).owner)
}

pub(super) fn method_of(rt: &mut CilCtx, this: &Value) -> R<MethodId> {
    let Some(ty) = rt.type_of_value(this) else { return rt.null_ref() };
    let aux = field_aux(rt, ty, "m_handle")?;
    let Value::Obj(g) = this else { return rt.null_ref() };
    match read_field(g, aux) {
        Value::NInt(h) if h > 0 => Ok(MethodId(h as u32 - 1)),
        _ => rt.bad_program("not a runtime method"),
    }
}

/// Follow one override at a time for inherited attributes. A new slot,
/// a static method or an interface declaration has no class predecessor.
pub(super) fn parent_definition(rt: &mut CilCtx, m: MethodId) -> R<Option<MethodId>> {
    let md = rt.ts.method(m);
    let owner = md.owner;
    if !md.is_virtual() || md.is_static() || rt.ts.ty(owner).kind == TypeKind::Interface {
        return Ok(None);
    }
    let dispatch = rt.ts.ensure_dispatch(owner);
    rt.lift(dispatch)?;
    let def = generic::declaration(rt, m)?;
    let Some(slot) = rt.ts.method(def).vslot.get() else { return Ok(None) };
    let Some(parent) = rt.ts.base_of(owner) else { return Ok(None) };
    Ok(rt.ts.ty(parent).vtable.get(slot as usize).copied())
}

fn signature(rt: &mut CilCtx, m: MethodId) -> R<(Vec<TypeId>, TypeId)> {
    if let Some(s) = rt.ts.sig_types(m, &[]) {
        return Ok(s);
    }
    let ctx = generic::context(rt, m)?;
    let md = rt.ts.method(m);
    let (asm, sig) = (md.asm, md.sig().clone());
    let mut params = Vec::with_capacity(sig.params.len());
    for p in &sig.params {
        let r = rt.ts.type_of_sig_in(asm, p, &ctx);
        params.push(rt.lift(r)?);
    }
    let ret = rt.ts.type_of_sig_in(asm, &sig.ret, &ctx);
    Ok((params, rt.lift(ret)?))
}

pub(super) fn type_display(rt: &CilCtx, t: TypeId) -> String {
    // Type.FormatTypeName abbreviates primitives, nested types, Void
    // and TypedReference. Other signatures retain their namespace,
    // including the complete signature of a function pointer.
    let root = rt.ts.root_element(t);
    let name = &rt.ts.ty(root).name;
    let short = rt.ts.is_primitive(root) || name.contains('+')
        || matches!(name.as_ref(), "System.Void" | "System.TypedReference");
    let full = crate::corelib::objects::clr_name(rt, t, !short);
    if short { crate::corelib::objects::simple_name(&full).to_owned() } else { full }
}

fn display_parameters(rt: &CilCtx, params: &[TypeId], vararg: bool) -> String {
    let mut names: Vec<_> = params.iter().map(|&p| {
        let mut name = type_display(rt, p);
        if rt.ts.ty(p).kind == TypeKind::ByRef {
            if name.ends_with('&') { name.pop(); }
            name.push_str(" ByRef");
        }
        name
    }).collect();
    if vararg { names.push("...".into()); }
    names.join(", ")
}

fn parameter_infos(rt: &mut CilCtx, m: MethodId, member: &Value, return_only: bool) -> R<Vec<Value>> {
    let (params, ret) = signature(rt, m)?;
    let (asm, rid) = {
        let md = rt.ts.method(m);
        (md.asm, md.rid)
    };
    let names = rt.ts.universe.get(asm).param_names(rid);
    let rows = rt.ts.universe.get(asm).param_rows(rid);
    let pi = rt.ts.known_type("System.Reflection.ParameterInfo");
    let pi = rt.lift(pi)?;
    let selected = if return_only { std::slice::from_ref(&ret) } else { params.as_slice() };
    let mut out = Vec::with_capacity(selected.len());
    for (i, &p) in selected.iter().enumerate() {
        let sequence = if return_only { 0 } else { i + 1 };
        let info = rt.new_object(pi)?;
        let name = names.iter().find(|(pos, _)| *pos as usize == sequence).map(|(_, n)| *n);
        let attrs = rows.iter().find(|(pos, _, _)| *pos as usize == sequence).map_or(0, |(_, attrs, _)| i32::from(*attrs));
        let name = match name {
            Some(n) => rt.new_string(n)?,
            None => Value::Null,
        };
        let class = rt.type_object(p)?;
        set_named(rt, &info, pi, "NameImpl", name)?;
        set_named(rt, &info, pi, "ClassImpl", class)?;
        set_named(rt, &info, pi, "PositionImpl", Value::i4(sequence as i32 - 1))?;
        set_named(rt, &info, pi, "AttrsImpl", Value::i4(attrs))?;
        set_named(rt, &info, pi, "MemberImpl", member.clone())?;
        out.push(info);
    }
    Ok(out)
}

fn matches_flags(rt: &CilCtx, m: MethodId, flags: i32, declared: TypeId) -> bool {
    let md = rt.ts.method(m);
    visible(flags, md.flags, md.is_static(), md.owner != declared)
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
            let hidden = c != t && out.iter().any(|&o| {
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

/// Only failures from the invoked method or initializer are wrapped.
/// Host interruptions and stack stops must unwind unchanged.
pub(super) fn invocation_result<T>(rt: &mut CilCtx, result: R<T>, wrap: bool) -> R<T> {
    match result {
        Err(e) if wrap && crate::exceptions::catchable(&e) => Err(wrap_invocation(rt, e)),
        other => other,
    }
}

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
        let m = method_of(rt, &this)?;
        let t = reflected_on(rt, m, &this);
        rt.type_object(t)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::Equals(object)"))]
    pub fn equals(rt: &mut CilCtx, this: Value, other: Value) -> Result<bool, Value> {
        if rt.type_of_value(&other) != rt.type_of_value(&this) {
            return Ok(false);
        }
        let m = method_of(rt, &this)?;
        Ok(method_of(rt, &other)? == m && reflected_on(rt, m, &this) == reflected_on(rt, m, &other))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetHashCode()"))]
    pub fn hash_code(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let m = method_of(rt, &this)?;
        let t = reflected_on(rt, m, &this);
        Ok((m.0 ^ t.0.rotate_left(16)) as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_IsCollectible()"))]
    pub fn collectible(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        use super::super::assembly::collectible_type;
        let m = method_of(rt, &this)?;
        Ok(collectible_type(rt, reflected_on(rt, m, &this))
            || collectible_type(rt, rt.ts.method(m).owner)
            || rt.ts.method_inst(m).is_some_and(|i| i.args.method.iter().any(|&a| collectible_type(rt, a))))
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
        let m = method_of(rt, &this)?;
        Ok(generic::definition(rt, m))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_ContainsGenericParameters()"))]
    pub fn contains_generic_parameters(rt: &mut CilCtx, this: Value) -> Result<bool, Value> {
        let m = method_of(rt, &this)?;
        Ok(generic::open(rt, m))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetBaseDefinition()"))]
    pub fn base_definition(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let md = rt.ts.method(m);
        let owner = md.owner;
        if !md.is_virtual() || md.is_static() || rt.ts.ty(owner).kind == TypeKind::Interface {
            return Ok(this);
        }
        let dispatch = rt.ts.ensure_dispatch(owner);
        rt.lift(dispatch)?;
        let def = generic::declaration(rt, m)?;
        let Some(slot) = rt.ts.method(def).vslot.get() else { return Ok(this) };
        let mut current = Some(owner);
        let mut base = def;
        while let Some(t) = current {
            let Some(&entry) = rt.ts.ty(t).vtable.get(slot as usize) else { break };
            base = entry;
            current = rt.ts.base_of(t);
        }
        method_info(rt, base)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetParameters()"))]
    pub fn parameters(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let infos = parameter_infos(rt, m, &this, false)?;
        rt.new_ref_array("System.Reflection.ParameterInfo", &infos)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_ReturnParameter()"))]
    pub fn return_parameter(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let mut infos = parameter_infos(rt, m, &this, true)?;
        Ok(infos.remove(0))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::ToString()"))]
    pub fn to_string(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let (params, ret) = signature(rt, m)?;
        let ps = display_parameters(rt, &params, rt.ts.method(m).sig().vararg);
        let args = generic::method_arguments(rt, m)?;
        let suffix = if args.is_empty() { String::new() } else {
            let names: Vec<_> = args.iter().map(|&a| type_display(rt, a)).collect();
            format!("[{}]", names.join(","))
        };
        let s = format!("{} {}{}({ps})", type_display(rt, ret), rt.ts.method(m).name, suffix);
        rt.new_string(&s)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::Invoke/5"))]
    pub fn invoke(rt: &mut CilCtx, this: Value, target: Value, flags: i32, binder: Value, args: Value, culture: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        invoke_method(rt, m, &target, &args, Binding::new(flags, binder, culture))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetParentDefinition()"))]
    pub fn parent_method(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        match parent_definition(rt, m)? {
            Some(p) => method_info(rt, p),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.RuntimeType::GetMethodImplCommon/7"))]
    pub fn get_method_impl(rt: &mut CilCtx, this: Value, name: Value, generic_count: i32, flags: i32, _binder: Value, _call_conv: i32, types: Value, _modifiers: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let wanted = member_name(rt, &name, "name")?;
        let wanted_types = if types.is_null() {
            None
        } else {
            Some(types_of_array(rt, &types)?.into_iter().map(Some).collect::<Vec<_>>())
        };
        let mut candidates = Vec::new();
        for m in selected_methods(rt, t, flags) {
            let n = rt.ts.method(m).name;
            let same = same_name(n, &wanted, flags & IGNORE_CASE != 0);
            if !same || (generic_count >= 0 && rt.ts.method(m).sig().generic_arity as i32 != generic_count) {
                continue;
            }
            candidates.push(m);
        }
        match construct::select(rt, &candidates, flags, wanted_types.as_deref(), false)? {
            Some(m) => reflected_method(rt, m, t),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.RuntimeType::GetPropertyImpl/6"))]
    pub fn get_property(rt: &mut CilCtx, this: Value, name: Value, flags: i32, _binder: Value, ret: Value, types: Value, _modifiers: Value) -> Result<Value, Value> {
        property::find(rt, &this, &name, flags, &ret, &types)
    }

    #[op(rename(cil = "override System.Reflection.RuntimePropertyInfo::get_PropertyType()"))]
    pub fn property_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let (_, ty) = property::signature_of(rt, &this)?;
        rt.type_object(ty)
    }

    #[op(rename(cil = "override System.Reflection.RuntimePropertyInfo::GetIndexParameters()"))]
    pub fn index_parameters(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let (get, set) = property::accessors(rt, &this)?;
        let Some(m) = get.or(set) else { return rt.bad_program("property without an accessor") };
        let mut infos = parameter_infos(rt, m, &this, false)?;
        if get.is_none() {
            infos.pop();
        }
        rt.new_ref_array("System.Reflection.ParameterInfo", &infos)
    }

    #[op(rename(cil = "override System.Reflection.RuntimePropertyInfo::ToString()"))]
    pub fn property_to_string(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let (args, value) = property::signature_of(rt, &this)?;
        let Some(ty) = rt.type_of_value(&this) else { return rt.null_ref() };
        let Value::Obj(g) = &this else { return rt.null_ref() };
        let name = read_field(g, field_aux(rt, ty, "m_name")?);
        let name = member_name(rt, &name, "name")?;
        let mut text = format!("{} {name}", type_display(rt, value));
        if !args.is_empty() {
            text.push_str(&format!(" [{}]", display_parameters(rt, &args, false)));
        }
        rt.new_string(&text)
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
        rt.new_ref_array("System.Reflection.ConstructorInfo", &infos)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::GetParameters()"))]
    pub fn ctor_parameters(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        parameters(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::Invoke/4"))]
    pub fn invoke_constructor(rt: &mut CilCtx, this: Value, flags: i32, binder: Value, args: Value, culture: Value) -> Result<Value, Value> {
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
            || rt.ts.is_byref_like(owner)
        {
            return Err(rt.exc(RtExc::Other { type_name: "System.NotSupportedException".into(), message: "This type needs a specialized constructor.".into() }));
        }
        if md.sig().params.len() != obj_of(&args).map_or(0, |o| o.len()) {
            return Err(exception(rt, "System.Reflection.TargetParameterCountException", "Parameter count mismatch."));
        }
        let instance = rt.new_object(owner)?;
        invoke_method(rt, m, &instance, &args, Binding::new(flags, binder, culture))?;
        if rt.ts.is_nullable(owner) {
            let Some(o) = obj_of(&instance) else { return rt.null_ref() };
            return box_data(rt, owner, o.body() as usize, false);
        }
        Ok(instance)
    }

    #[op(rename(cil = "override System.RuntimeType::GetInterfaces()"))]
    pub fn get_interfaces(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let interfaces = interface::interfaces(rt, t)?;
        super::super::reflection::type_array(rt, &interfaces, false)
    }

    #[op(rename(cil = "override System.RuntimeType::GetInterface/2"))]
    pub fn get_interface(rt: &mut CilCtx, this: Value, name: Value, ignore_case: bool) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        interface::find(rt, t, &name, ignore_case)
    }

    #[op(rename(cil = "override System.RuntimeType::GetInterfaceMap/1"))]
    pub fn get_interface_map(rt: &mut CilCtx, this: Value, iface: Value) -> Result<Value, Value> {
        interface::mapping(rt, &this, &iface)
    }

    #[op(rename(cil = "override System.RuntimeType::GetMethods/1"))]
    pub fn get_methods(rt: &mut CilCtx, this: Value, flags: i32) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let mut infos = Vec::new();
        for m in selected_methods(rt, t, flags) {
            infos.push(reflected_method(rt, m, t)?);
        }
        rt.new_ref_array("System.Reflection.MethodInfo", &infos)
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
        let Some(dt) = rt.type_of_value(&this) else { return rt.null_ref() };
        let slot = binding::invoke_slot(rt, dt)?;
        invoke_method(rt, slot, &this, &args, Binding::DEFAULT)
    }

    #[op(rename(cil = "override System.MulticastDelegate::GetMethodImpl()"))]
    pub fn multicast_method(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        delegate_method(rt, this)
    }

    #[op(rename(cil = "override System.Delegate::CreateDelegate(System.Type,System.Reflection.MethodInfo,bool)"))]
    pub fn create_delegate(rt: &mut CilCtx, ty: Value, method: Value, required: bool) -> Result<Value, Value> {
        binding::create(rt, &ty, None, &method, required)
    }

    #[op(rename(cil = "override System.Delegate::CreateDelegate(System.Type,object,System.Reflection.MethodInfo,bool)"))]
    pub fn create_delegate_target(rt: &mut CilCtx, ty: Value, first: Value, method: Value, required: bool) -> Result<Value, Value> {
        binding::create(rt, &ty, Some(first), &method, required)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::CreateDelegate(System.Type)"))]
    pub fn method_delegate(rt: &mut CilCtx, this: Value, ty: Value) -> Result<Value, Value> {
        binding::create(rt, &ty, None, &this, true)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::CreateDelegate(System.Type,object)"))]
    pub fn method_target(rt: &mut CilCtx, this: Value, ty: Value, first: Value) -> Result<Value, Value> {
        binding::create(rt, &ty, Some(first), &this, true)
    }

    #[op(rename(cil = "override System.Exception::get_TargetSite()"))]
    pub fn target_site(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let frames = rt.trace_frames(&this);
        match frames.iter().find_map(|f| f.method) {
            Some(m) => method_info(rt, m),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_Module()"))]
    pub fn module(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let asm = rt.ts.method(m).asm;
        super::super::assembly::module_for(rt, asm)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<methodinfo::Module>(table);
    construct::install(table);
    generic::install(table);
    handles::install(table);
}
