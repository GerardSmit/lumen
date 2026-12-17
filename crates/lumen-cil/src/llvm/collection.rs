//! Prove the exact framework type, instantiation, constructor and call
//! target once for closed, non-escaping collections. A user type with
//! a matching name or method signature cannot enter this path.
use super::*;
use crate::types::{MethodDesc, Prim};
use lumen_vm::bytecode::jit::llvm::ManagedOp as M;

pub(super) fn instance(rt: &Runtime, owner: TypeId, id: MethodId) -> Result<&MethodDesc, String> {
    let md = rt.ts.method(id);
    md.check_sig()?;
    let sig = md.sig();
    if md.owner != owner || !rt.ts.is_framework(md.asm) || md.is_static() || !sig.has_this
        || sig.generic_arity != 0 || sig.vararg || sig.unmanaged || md.is_abstract()
    {
        return Err("unproved collection method owner or signature".into());
    }
    Ok(md)
}

/// Return the primitive for a recognized closed instantiation. The caller
/// checks the specific initialization policy of the framework type.
pub(super) fn closed(
    rt: &mut Runtime, owner: TypeId, ctor: MethodId,
    name: &'static str, arity: usize, diagnostic: &str,
) -> Result<Option<TypeId>, String> {
    let Some(def) = rt.ts.ty(owner).generic_def else { return Ok(None) };
    if rt.ts.ty(def).name.as_ref() != name { return Ok(None); }
    let double = rt.ts.prim_type(Prim::R8)?;
    if def != rt.ts.known_type(name)? || rt.ts.ty(owner).generic_args.len() != arity
        || rt.ts.ty(owner).generic_args.iter().any(|&t| t != double)
    {
        return Err(diagnostic.into());
    }
    let md = instance(rt, owner, ctor)?;
    if md.name != ".ctor" || !md.sig().params.is_empty() || md.sig().ret != SigType::Void {
        return Err(diagnostic.into());
    }
    Ok(Some(double))
}

pub(super) fn r8(t: &SigType, double: TypeId) -> bool {
    matches!(t, SigType::R8) || matches!(t, SigType::Type(id) if *id == double)
}

pub(super) fn target(
    rt: &mut Runtime, p: &Proto<Runtime>, owner: TypeId, i: &Insn,
) -> Result<Option<(MethodId, Option<usize>)>, String> {
    Ok(if i.opcode() == extops::LDVIRT {
        let decl = MethodId(i.aux);
        if rt.ts.method(decl).owner != owner { return Err("unexpected collection dispatch".into()); }
        let (id, unbox) = rt.ts.resolve_virtual(owner, decl)?;
        if unbox || id != decl { return Err("collection dispatch changed implementation".into()); }
        Some((id, Some(i.b())))
    } else {
        M::literal(i).and_then(|k| p.consts.get(k)).and_then(direct).map(|id| (id, None))
    })
}
