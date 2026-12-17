//! Method and constructor binding for ordinary fixed-arity signatures. Use
//! actual parameter types and the same widening rules as invocation itself.

use super::*;
use super::super::reflection::{activate, run_class_init};

fn converts(rt: &mut CilCtx, from: TypeId, to: TypeId) -> bool {
    if from == to {
        return true;
    }
    if let (Some(a), Some(b)) = (rt.ts.prim_of_type(from), rt.ts.prim_of_type(to)) {
        return invoke::widens(a, b);
    }
    rt.ts.type_assignable(from, to)
}

/// Prefer the exact argument type, otherwise the more specific parameter.
/// A candidate must win at least one position and lose none.
fn better(rt: &mut CilCtx, actual: &[Option<TypeId>], left: &[TypeId], right: &[TypeId]) -> bool {
    let mut wins = false;
    for ((&source, &a), &b) in actual.iter().zip(left).zip(right) {
        if a == b {
            continue;
        }
        if source == Some(b) || (source != Some(a) && (!converts(rt, a, b) || converts(rt, b, a))) {
            return false;
        }
        wins = true;
    }
    wins
}

pub(super) fn select(
    rt: &mut CilCtx,
    methods: &[MethodId],
    flags: i32,
    actual: Option<&[Option<TypeId>]>,
    for_call: bool,
) -> R<Option<MethodId>> {
    let mut matching = Vec::new();
    for &m in methods {
        let Some(types) = actual else {
            matching.push((m, Vec::new()));
            continue;
        };
        if rt.ts.method(m).sig().params.len() != types.len() {
            continue;
        }
        let (mut params, _) = signature(rt, m)?;
        if for_call {
            for p in &mut params {
                if rt.ts.ty(*p).kind == TypeKind::ByRef {
                    let Some(elem) = rt.ts.ty(*p).element else { return rt.bad_program("missing byref element") };
                    *p = elem;
                }
            }
        }
        if types.iter().zip(&params).all(|(&source, &dest)| match source {
            None => true,
            Some(t) => t == dest || (flags & EXACT_BINDING == 0 && converts(rt, t, dest)),
        }) {
            matching.push((m, params));
        }
    }
    match matching.as_slice() {
        [] => Ok(None),
        [(m, _)] => Ok(Some(*m)),
        _ => {
            if let Some(types) = actual {
                for (m, params) in &matching {
                    if matching.iter().all(|(other, p)| m == other || better(rt, types, params, p)) {
                        return Ok(Some(*m));
                    }
                }
            }
            Err(exception(rt, "System.Reflection.AmbiguousMatchException", "Multiple methods match this query."))
        }
    }
}

fn constructors(rt: &CilCtx, t: TypeId, flags: i32) -> Vec<MethodId> {
    rt.ts.ty(t).methods.iter().copied().filter(|&m| {
        let md = rt.ts.method(m);
        (md.is_ctor() || md.name == ".cctor") && matches_flags(rt, m, flags, t)
    }).collect()
}

#[lumen_bind::module(name = "reflection_constructors")]
pub mod reflection_constructors {
    use super::*;
    use super::super::methodinfo as methods;

    #[op(rename(cil = "override System.RuntimeType::GetConstructorImpl/5"))]
    pub fn get_constructor(rt: &mut CilCtx, this: Value, flags: i32, _binder: Value, _convention: i32, types: Value, _modifiers: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let kinds: Vec<_> = types_of_array(rt, &types)?.into_iter().map(Some).collect();
        let candidates = constructors(rt, t, flags);
        match select(rt, &candidates, flags, Some(&kinds), false)? {
            Some(m) => method_info(rt, m),
            None => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.RuntimeType::CreateInstanceImpl/4"))]
    pub fn create(rt: &mut CilCtx, this: Value, flags: i32, binder: Value, args: Value, culture: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        if open_type(rt, t) {
            return Err(exception(rt, "System.ArgumentException", "Cannot instantiate an open type."));
        }
        if invoke::custom_binder(rt, &binder) {
            return Err(exception(rt, "System.NotSupportedException", "Custom constructor binders are not supported."));
        }
        let mut actual = Vec::new();
        if let Some(o) = obj_of(&args) {
            for i in 0..o.len() {
                // SAFETY: args is an object[] of the given length.
                let a = unsafe { load_elem(o, Store::Ref, i) };
                actual.push(rt.type_of_value(&a));
            }
        }
        if actual.is_empty() && flags & (PUBLIC | INSTANCE) == (PUBLIC | INSTANCE) {
            return activate(rt, t, flags & NON_PUBLIC == 0, flags & invoke::DO_NOT_WRAP_EXCEPTIONS == 0);
        }
        let candidates = constructors(rt, t, flags & !STATIC);
        let Some(m) = select(rt, &candidates, flags, Some(&actual), true)? else {
            return Err(exception(rt, "System.MissingMethodException", "No matching instance constructor."));
        };
        let ctor = method_info(rt, m)?;
        methods::invoke_constructor(rt, ctor, flags, binder, args, culture)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::Invoke/5"))]
    pub fn invoke_existing(rt: &mut CilCtx, this: Value, target: Value, flags: i32, binder: Value, args: Value, culture: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let owner = rt.ts.method(m).owner;
        if rt.ts.method(m).name == ".cctor" {
            if obj_of(&args).is_some_and(|o| !o.is_empty()) {
                return Err(exception(rt, "System.Reflection.TargetParameterCountException", "Parameter count mismatch."));
            }
            run_class_init(rt, owner)?;
            return Ok(Value::Null);
        }
        invoke_method(rt, m, &target, &args, Binding::new(flags, binder, culture))
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::ToString()"))]
    pub fn to_string(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        methods::to_string(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::get_Name()"))]
    pub fn name(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        methods::name(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::get_DeclaringType()"))]
    pub fn declaring_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        methods::declaring_type(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::get_ReflectedType()"))]
    pub fn reflected_type(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        methods::reflected_type(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::get_CallingConvention()"))]
    pub fn convention(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        methods::calling_convention(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::get_Module()"))]
    pub fn module(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        methods::module(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::get_MetadataToken()"))]
    pub fn token(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        methods::metadata_token(rt, this)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeConstructorInfo::GetMethodImplementationFlags()"))]
    pub fn impl_flags(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        methods::impl_flags(rt, this)
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<reflection_constructors::Module>(table);
}
