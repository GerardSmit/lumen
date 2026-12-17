//! Exact value-type method instantiations reached from a closed CIL call
//! graph. Resolve through the runtime's descriptors and IL translator. A
//! generic definition is not itself a callable export.

use super::*;
use crate::metadata::MethodSignature;
use crate::types::method_table::flags::CONTAINS_GENERIC_VARIABLES;
use std::rc::Rc;

/// Ensure each dictionary argument is a closed numeric value, including
/// phantom parameters that don't appear in the method's own signature.
/// No dictionary, class object or reference type crosses the native ABI.
fn arguments(rt: &mut Runtime, m: MethodId) -> Result<(), String> {
    let desc = rt.ts.method(m);
    let Some(inst) = desc.inst.clone() else { return Ok(()) };
    let owner = rt.ts.ty(desc.owner);
    let definition = owner.generic_def;
    let args = &inst.args;
    if owner.generic_args != args.class || owner.generic_params as usize != args.class.len()
        || desc.sig().generic_arity as usize != args.method.len()
    {
        return Err("open generic call requires a managed context".into());
    }
    for &id in args.class.iter().chain(&args.method) {
        if rt.ts.contains_canon(id) || rt.ts.ty(id).mt.flags & CONTAINS_GENERIC_VARIABLES != 0
            || rt.ts.is_byref_like(id) || rt.ts.is_nullable(id)
        {
            return Err(format!("{} needs a managed generic context", rt.ts.ty(id).name));
        }
        rt.ts.numeric_fields(id)?;
    }
    if let Some(def) = definition {
        rt.ts.check_constraints(def, &args.class).map_err(|e| e.to_string())?;
    }
    if !args.method.is_empty() {
        rt.ts.check_method_constraints(m, &args.method).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Substitution represents T as Type(id), including for primitive T. Turn
/// primitive parameters back into scalars before assigning guards and the
/// internal calling convention. A byref always keeps its pointer ABI.
pub(super) fn signature(rt: &mut Runtime, m: MethodId) -> Result<Rc<MethodSignature>, String> {
    arguments(rt, m)?;
    let md = rt.ts.method(m);
    let asm = md.asm;
    let mut sig = md.sig().clone();
    let mut normalize = |ty: &SigType| -> Result<Option<SigType>, String> {
        let id = match ty {
            SigType::Type(id) => *id,
            SigType::ValueType(token) => rt.ts.type_of_token(asm, *token)?,
            _ => return Ok(None),
        };
        Ok(rt.ts.prim_of_type(id).map(crate::generics::sig_of_prim))
    };
    for n in 0..sig.params.len() {
        if let Some(ty) = normalize(&sig.params[n])? {
            Rc::make_mut(&mut sig).params[n] = ty;
        }
    }
    if let Some(ty) = normalize(&sig.ret)? {
        Rc::make_mut(&mut sig).ret = ty;
    }
    Ok(sig)
}

/// Translate with the exact declaring-type and method arguments. Never
/// cache this body under just the MethodDef. Distinct layouts can share
/// the same metadata row and the same human-readable method name.
pub(super) fn body(
    rt: &mut Runtime,
    m: MethodId,
    signature: &MethodSignature,
) -> Result<Proto<Runtime>, String> {
    let body = if let Some(mi) = rt.ts.method_inst(m).cloned() {
        crate::translate::translate_in(rt, mi.def, (*mi.args).clone())?
    } else {
        crate::translate::translate(rt, m)?
    };
    body.set_param_guards(crate::jit::llvm_guards(signature));
    Ok(body)
}
