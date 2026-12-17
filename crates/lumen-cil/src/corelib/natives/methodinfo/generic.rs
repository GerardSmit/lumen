//! Open reflection signatures need real Type objects for !n and !!n. Their
//! identity includes the owner: a position alone is not unique. Closed calls
//! continue to use the normal TypeSystem instantiation and dispatch caches.

use super::*;
use super::super::reflection::{arg_exception, exception, type_array};
use crate::generics::{GenericArgs, parameters::Owner};
use crate::metadata::assembly::GenericParamInfo;
use cildec::Token;

pub(in crate::corelib::natives) fn declaring_type(rt: &CilCtx, t: TypeId) -> Option<TypeId> {
    rt.ts.parameter_metadata(t).map(|(owner, _)| owner.ty(&rt.ts))
}

pub(in crate::corelib::natives) fn parameter_token(rt: &CilCtx, t: TypeId) -> Option<(crate::metadata::AsmId, Token)> {
    rt.ts.parameter_token(t)
}

pub(in crate::corelib::natives) fn type_arguments(rt: &mut CilCtx, t: TypeId) -> R<Vec<TypeId>> {
    let args = rt.ts.type_arguments(t);
    rt.lift(args)
}

/// The open method on its exact declaring type. Preserve class arguments
/// while dropping a possible method instantiation.
pub(super) fn declaration(rt: &mut CilCtx, m: MethodId) -> R<MethodId> {
    let Some(inst) = rt.ts.method_inst(m) else { return Ok(m) };
    match rt.ts.method_on_type(rt.ts.method(m).owner, inst.def) {
        Some(def) => Ok(def),
        None => rt.bad_program("missing generic method declaration"),
    }
}

pub(super) fn definition(rt: &CilCtx, m: MethodId) -> bool {
    rt.ts.is_generic_method_definition(m)
}

pub(super) fn open(rt: &CilCtx, m: MethodId) -> bool {
    open_type(rt, rt.ts.method(m).owner) || definition(rt, m)
        || rt.ts.method_inst(m).is_some_and(|i| i.args.method.iter().any(|&a| open_type(rt, a)))
}

pub(super) fn method_arguments(rt: &mut CilCtx, m: MethodId) -> R<Vec<TypeId>> {
    let args = rt.ts.method_arguments(m);
    rt.lift(args)
}

pub(super) fn context(rt: &mut CilCtx, m: MethodId) -> R<GenericArgs> {
    let ctx = rt.ts.open_method_context(m);
    rt.lift(ctx)
}

fn parameter(rt: &mut CilCtx, this: &Value) -> R<(Owner, GenericParamInfo)> {
    let t = receiver(rt, this)?;
    parameter_info(rt, t)
}

fn parameter_info(rt: &mut CilCtx, t: TypeId) -> R<(Owner, GenericParamInfo)> {
    rt.ts.parameter_metadata(t).cloned().ok_or_else(|| {
        exception(rt, "System.InvalidOperationException", "The type must be a generic parameter.")
    })
}

pub(super) fn constraint_types(rt: &mut CilCtx, t: TypeId) -> R<Vec<TypeId>> {
    if rt.ts.parameter_metadata(t).is_none() {
        return Err(exception(rt, "System.InvalidOperationException", "The type must be a generic parameter."));
    }
    let constraints = rt.ts.parameter_constraints(t);
    rt.lift(constraints)
}

pub(in crate::corelib::natives) fn constraint_chain(rt: &mut CilCtx, t: TypeId) -> R<Vec<TypeId>> {
    let chain = rt.ts.constraint_chain(t);
    rt.lift(chain)
}

pub(in crate::corelib::natives) fn parameter_base(rt: &mut CilCtx, t: TypeId) -> R<TypeId> {
    // RuntimeType.GetBaseType uses direct constraints. If T : U and U :
    // Parent, T is assignable to Parent, but T.BaseType is still object.
    let object = rt.ts.known_type("System.Object");
    let object = rt.lift(object)?;
    let mut base = object;
    for c in constraint_types(rt, t)? {
        match rt.ts.ty(c).kind {
            TypeKind::Interface => continue,
            TypeKind::GenericParam { .. } => {
                let info = parameter_info(rt, c)?.1;
                if info.flags & (GenericParamInfo::REFERENCE_TYPE | GenericParamInfo::VALUE_TYPE) == 0 {
                    continue;
                }
            }
            _ => {}
        }
        base = c;
    }
    if base == object && parameter_info(rt, t)?.1.flags & GenericParamInfo::VALUE_TYPE != 0 {
        let value_type = rt.ts.known_type("System.ValueType");
        return rt.lift(value_type);
    }
    Ok(base)
}

#[lumen_bind::module(name = "generic_reflection")]
pub mod generic_reflection {
    use super::*;

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetGenericArguments()"))]
    pub fn arguments(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let args = method_arguments(rt, m)?;
        type_array(rt, &args, false)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetGenericArgumentsInternal()"))]
    pub fn runtime_arguments(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        let args = method_arguments(rt, m)?;
        type_array(rt, &args, true)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::get_GenericParameterCount()"))]
    pub fn parameter_count(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        let m = method_of(rt, &this)?;
        Ok(rt.ts.method(m).sig().generic_arity as i32)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::GetGenericMethodDefinition()"))]
    pub fn method_definition(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        if rt.ts.method(m).sig().generic_arity == 0 {
            return Err(exception(rt, "System.InvalidOperationException", "The method is not generic."));
        }
        // StripMethodInstantiation rebinds via the declaring type, even
        // when MakeGenericMethod started on an inherited method.
        let def = declaration(rt, m)?;
        method_info(rt, def)
    }

    #[op(rename(cil = "override System.Reflection.RuntimeMethodInfo::MakeGenericMethod/1"))]
    pub fn make_method(rt: &mut CilCtx, this: Value, arguments: Value) -> Result<Value, Value> {
        let m = method_of(rt, &this)?;
        if arguments.is_null() {
            return Err(exception(rt, "System.ArgumentNullException", "Missing method type arguments."));
        }
        if !definition(rt, m) {
            return Err(exception(rt, "System.InvalidOperationException", "Expected a generic method definition."));
        }
        let args = types_of_array(rt, &arguments)?;
        if args.len() != rt.ts.method(m).sig().generic_arity as usize {
            return Err(arg_exception(rt, "Incorrect number of method type arguments."));
        }
        if !open_type(rt, rt.ts.method(m).owner) && !args.iter().any(|&t| open_type(rt, t)) {
            rt.ts.check_method_constraints(m, &args).map_err(|e| arg_exception(rt, e.to_string()))?;
        }
        let target = rt.ts.instantiate_method(m, &args).map_err(|e| arg_exception(rt, e))?;
        let reflected = reflected_on(rt, m, &this);
        reflected_method(rt, target, reflected)
    }

    #[op(rename(cil = "override System.RuntimeType::get_GenericParameterPosition()"))]
    pub fn position(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        Ok(parameter(rt, &this)?.1.number as i32)
    }

    #[op(rename(cil = "override System.RuntimeType::get_GenericParameterAttributes()"))]
    pub fn attributes(rt: &mut CilCtx, this: Value) -> Result<i32, Value> {
        Ok(parameter(rt, &this)?.1.flags as i32)
    }

    #[op(rename(cil = "override System.RuntimeType::get_DeclaringMethod()"))]
    pub fn declaring_method(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        match parameter(rt, &this)?.0 {
            Owner::Method(m) => method_info(rt, m),
            Owner::Type(_) => Ok(Value::Null),
        }
    }

    #[op(rename(cil = "override System.RuntimeType::GetGenericParameterConstraints()"))]
    pub fn constraints(rt: &mut CilCtx, this: Value) -> Result<Value, Value> {
        let t = receiver(rt, &this)?;
        let types = constraint_types(rt, t)?;
        type_array(rt, &types, false)
    }

    #[op(rename(cil = "System.RuntimeTypeHandle::GetToken"))]
    pub fn token(rt: &mut CilCtx, ty: Value) -> Result<i32, Value> {
        let t = receiver(rt, &ty)?;
        if let Some((_, token)) = parameter_token(rt, t) {
            return Ok(token.value() as i32);
        }
        if matches!(rt.ts.ty(t).kind, TypeKind::GenericParam { .. }) {
            return rt.bad_program("missing generic parameter token");
        }
        Ok(0x0200_0000 | rt.ts.ty(t).def.map_or(0, |d| d.rid as i32))
    }
}

pub(super) fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<generic_reflection::Module>(table);
}
