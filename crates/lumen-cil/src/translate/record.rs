//! Proof shared by local scalar replacement and managed record export.
//! A private allocation can contain counted fields and call a verified
//! base constructor. Exported storage keeps its stricter flat class ABI.

use super::*;
use crate::types::{MethodImpl, Store, TypeKind};

const MAX_BASES: usize = 8;
const MAX_PARAMETERS: usize = 12;

pub(super) struct Assignment {
    /// Byte offset of the containing struct within the object payload.
    pub offset: u32,
    pub field: FieldId,
    pub argument: usize,
}

pub(crate) struct Constructor {
    pub owner: TypeId,
    pub parameters: usize,
    /// In IL store order, indexed from the first parameter after `this`.
    pub(super) stores: Vec<Assignment>,
}

fn body(rt: &Runtime, m: MethodId, owner: TypeId, ctor: bool) -> Option<IlBody> {
    let md = rt.ts.method(m);
    md.check_sig().ok()?;
    let sig = md.sig();
    let (max_params, max_bytes) = if ctor { (MAX_PARAMETERS, 160) } else { (0, 10) };
    if md.owner != owner || md.imp != MethodImpl::Il || md.is_ctor() != ctor || md.is_static()
        || md.is_virtual() || md.inst.is_some() || md.impl_flags & (0x08 | 0x20 | 0x40) != 0
        || !sig.has_this || sig.vararg || sig.unmanaged || sig.generic_arity != 0
        || sig.returns_value() == ctor || sig.params.len() > max_params
    {
        return None;
    }
    let asm = rt.ts.universe.get(md.asm);
    if asm.method_body(md.rid).ok()??.code.len() > max_bytes {
        return None;
    }
    let il = IlBody::decode(asm, md.rid).ok()??;
    if il.insns.len() > 40 || !il.locals.is_empty() || !il.handlers.is_empty()
        || il.insns.iter().any(|f| !f.prefixes.is_empty())
    {
        return None;
    }
    Some(il)
}

fn receiver(ins: &Instruction) -> bool {
    ins.opcode.canonical() == OpCode::Ldarg && matches!(ins.operand, Operand::Var(0))
}

/// A base field has the same payload offset in the exact derived receiver.
/// Struct field projections always require their exact declaring type.
fn declares(rt: &mut Runtime, mut owner: TypeId, declaring: TypeId) -> bool {
    for _ in 0..MAX_BASES {
        if owner == declaring {
            return true;
        }
        if rt.ts.ty(owner).kind != TypeKind::Class {
            return false;
        }
        let Some(base) = rt.ts.base_of(owner) else { return false };
        owner = base;
    }
    false
}

pub(super) fn field(rt: &mut Runtime, owner: TypeId, asm: AsmId, args: &GenericArgs, ins: &Instruction) -> Option<FieldId> {
    let Operand::Field(token) = ins.operand else { return None };
    let id = rt.ts.resolve_field_token(asm, token, args).ok()?;
    let f = rt.ts.field(id);
    if f.is_static() || f.is_literal() {
        return None;
    }
    let declaring = f.owner;
    declares(rt, owner, declaring).then_some(id)
}

pub(super) fn field_type(rt: &mut Runtime, id: FieldId) -> Option<TypeId> {
    let f = rt.ts.field(id);
    let (asm, sig) = (f.asm, f.ty.clone());
    rt.ts.type_of_sig_in(asm, &sig, &GenericArgs::default()).ok()
}

pub(super) fn projected_type(rt: &mut Runtime, id: FieldId) -> Option<TypeId> {
    if rt.ts.field(id).store != Store::Struct {
        return None;
    }
    let t = field_type(rt, id)?;
    (rt.ts.ty(t).kind == TypeKind::Struct && !rt.ts.is_byref_like(t)).then_some(t)
}

/// Constructing an instance of an unsealed class still gives an exact
/// receiver. Consumers exposing a shape to other code can require sealing.
pub(crate) struct Class {
    owner: TypeId,
    object: TypeId,
    export: bool,
}

pub(crate) fn class(rt: &mut Runtime, owner: TypeId, require_sealed: bool) -> Option<Class> {
    let core = rt.ts.corelib_asm().ok()?;
    let object = rt.ts.known_type("System.Object").ok()?;
    let mut current = owner;
    for _ in 0..MAX_BASES {
        let td = rt.ts.ty(current);
        if td.kind != TypeKind::Class || td.cctor.is_some() || td.generic_params != 0
            || td.generic_def.is_some() || !td.generic_args.is_empty()
        {
            return None;
        }
        let def = td.def?;
        if def.asm == core {
            return None;
        }
        let flags = rt.ts.universe.get(def.asm).type_def(def.rid).ok()?.flags;
        // Explicit layout, imported and Windows Runtime classes require
        // their ordinary allocation path. Abstract bases are never allocated.
        if flags & (0x0010 | 0x1000 | 0x4000) != 0 || (current == owner && flags & 0x0080 != 0)
            || (require_sealed && flags & 0x0100 == 0)
        {
            return None;
        }
        current = rt.ts.base_of(current)?;
        if current == object {
            break;
        }
        if require_sealed {
            return None;
        }
    }
    if current != object {
        return None;
    }
    rt.ts.ensure_layout(owner).ok()?;
    let td = rt.ts.ty(owner);
    if td.obj.finalizer.get().is_some() || (require_sealed && !td.mt.ref_offsets().is_empty()) {
        return None;
    }
    Some(Class { owner, object, export: require_sealed })
}

/// Follow only direct argument forwarding. Each entry is the *original*
/// parameter slot and its resolved type, even across module boundaries.
fn initialize(
    rt: &mut Runtime,
    class: &Class,
    owner: TypeId,
    ctor: MethodId,
    arguments: &[(usize, TypeId)],
    stores: &mut Vec<Assignment>,
) -> Option<()> {
    let asm = rt.ts.method(ctor).asm;
    let il = body(rt, ctor, owner, true)?;
    let (end, mut code) = il.insns.split_last()?;
    if end.instruction.opcode != OpCode::Ret {
        return None;
    }
    let args = GenericArgs::default();
    let mut called_base = false;
    let mut forwarded = Vec::new();
    while let Some((this, rest)) = code.split_first() {
        if !receiver(&this.instruction) {
            return None;
        }
        code = rest;
        // Address-taking is local to this one store. A reference field
        // would require a dereference and cannot be part of the path.
        let mut container = owner;
        let mut offset = 0u32;
        while let Some((next, tail)) = code.split_first() {
            if next.instruction.opcode != OpCode::Ldflda {
                break;
            }
            if class.export {
                return None;
            }
            let id = field(rt, container, asm, &args, &next.instruction)?;
            container = projected_type(rt, id)?;
            offset = offset.checked_add(rt.ts.field(id).offset)?;
            code = tail;
        }
        forwarded.clear();
        while let Some((next, tail)) = code.split_first() {
            if next.instruction.opcode.canonical() != OpCode::Ldarg {
                break;
            }
            let Operand::Var(n) = next.instruction.operand else { return None };
            forwarded.push(*arguments.get((n as usize).checked_sub(1)?)?);
            code = tail;
        }
        let (next, tail) = code.split_first()?;
        code = tail;
        let ins = &next.instruction;
        if ins.opcode == OpCode::Call && !called_base && container == owner {
            let Operand::Method(token) = ins.operand else { return None };
            let CallTarget::Method(m) = rt.ts.resolve_callee(asm, token).ok()? else { return None };
            let parent = rt.ts.base_of(owner)?;
            let base = rt.ts.method(m);
            base.check_sig().ok()?;
            if base.owner != parent || !base.is_ctor() || base.is_static() || !base.sig().has_this
                || base.sig().returns_value() || base.sig().params.len() != forwarded.len()
            {
                return None;
            }
            if parent == class.object {
                if !forwarded.is_empty() {
                    return None;
                }
            } else {
                let (base_asm, sig) = (base.asm, base.sig().clone());
                for (p, &(_, t)) in sig.params.iter().zip(&forwarded) {
                    if rt.ts.type_of_sig_in(base_asm, p, &args).ok()? != t {
                        return None;
                    }
                }
                initialize(rt, class, parent, m, &forwarded, stores)?;
            }
            called_base = true;
            continue;
        }
        let &[(argument, ty)] = forwarded.as_slice() else { return None };
        if ins.opcode != OpCode::Stfld {
            return None;
        }
        let field = field(rt, container, asm, &args, ins)?;
        if field_type(rt, field)? != ty {
            return None;
        }
        stores.push(Assignment { offset, field, argument });
    }
    called_base.then_some(())
}

pub(crate) fn constructor(rt: &mut Runtime, class: Class, ctor: MethodId) -> Option<Constructor> {
    let md = rt.ts.method(ctor);
    let (asm, sig) = (md.asm, md.sig().clone());
    if sig.params.len() > MAX_PARAMETERS {
        return None;
    }
    let mut arguments = Vec::with_capacity(sig.params.len());
    for (index, p) in sig.params.iter().enumerate() {
        let ty = rt.ts.type_of_sig_in(asm, p, &GenericArgs::default()).ok()?;
        if rt.ts.ty(ty).kind.is_address() || rt.ts.is_byref_like(ty) {
            return None;
        }
        arguments.push((index, ty));
    }
    let mut stores = Vec::new();
    initialize(rt, &class, class.owner, ctor, &arguments, &mut stores)?;
    Some(Constructor { owner: class.owner, parameters: arguments.len(), stores })
}

/// A parameterless, non-virtual getter that reads the exact receiver field.
/// Never infer behavior from a property or backing-field name.
pub(super) fn getter(rt: &mut Runtime, owner: TypeId, m: MethodId) -> Option<FieldId> {
    let declaring = rt.ts.method(m).owner;
    if !declares(rt, owner, declaring) {
        return None;
    }
    let il = body(rt, m, declaring, false)?;
    let [this, get, end] = &il.insns[..] else { return None };
    if !receiver(&this.instruction) || get.instruction.opcode != OpCode::Ldfld
        || end.instruction.opcode != OpCode::Ret
    {
        return None;
    }
    let asm = rt.ts.method(m).asm;
    let args = GenericArgs::default();
    let id = field(rt, declaring, asm, &args, &get.instruction)?;
    let ret = rt.ts.method(m).sig().ret.clone();
    (rt.ts.type_of_sig_in(asm, &ret, &args).ok()? == field_type(rt, id)?).then_some(id)
}
