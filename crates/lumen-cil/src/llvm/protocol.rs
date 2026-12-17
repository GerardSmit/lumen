//! Verify a complete IL protocol before replacing its bookkeeping.
//! Resolve operands against the declaring assembly, including framework
//! instantiations and field types. A name alone never proves a binding.
use super::*;
use crate::generics::GenericArgs;
use crate::metadata::IlBody;
use crate::types::{CallTarget, FieldId};
use cildec::{OpCode, Operand};

pub(super) fn normalized(method: MethodId) -> crate::translate::CilProto {
    crate::translate::CilProto { method, lookups: vec![], eh: Default::default() }
}

pub(super) struct Method {
    pub(super) asm: AsmId,
    pub(super) il: IlBody,
}

impl Method {
    pub(super) fn load(rt: &Runtime, id: MethodId) -> Result<Self, String> {
        let (asm, il) = plain_il(rt, id)?;
        Ok(Self { asm, il })
    }

    pub(super) fn check(&self, rt: &Runtime, id: MethodId, ops: &[OpCode]) -> Result<(), String> {
        let il = &self.il;
        let md = rt.ts.method(id);
        if il.insns.len() != ops.len() || il.insns.iter().zip(ops).any(|(i, expected)| {
            !i.prefixes.is_empty() || i.instruction.opcode != *expected
        }) {
            return Err(format!("{} has unproved operations: {:?}", md.name,
                il.insns.iter().take(80).map(|i| i.instruction.opcode).collect::<Vec<_>>()));
        }
        Ok(())
    }

    pub(super) fn operand(&self, n: usize) -> &Operand { &self.il.insns[n].instruction.operand }

    pub(super) fn offset(&self, n: usize) -> u32 { self.il.insns[n].first_offset }

    pub(super) fn branches(&self, edges: &[(usize, usize)]) -> Result<(), String> {
        for &(branch, target) in edges {
            if !matches!(*self.operand(branch), Operand::BranchTarget(pc) if pc == self.offset(target)) {
                return Err("unproved branch in IL protocol".into());
            }
        }
        Ok(())
    }

    pub(super) fn field(&self, rt: &mut Runtime, n: usize, state: TypeId, ty: TypeId) -> Result<FieldId, String> {
        let Operand::Field(token) = *self.operand(n) else { return Err("missing field".into()) };
        let id = rt.ts.resolve_field_token(self.asm, token, &GenericArgs::default())?;
        let f = rt.ts.field(id);
        if f.owner != state || f.is_static() || f.is_literal() {
            return Err("expected a field of the proven receiver".into());
        }
        let (asm, sig) = (f.asm, f.ty.clone());
        if rt.ts.type_of_sig(asm, &sig)? != ty { return Err(format!("unexpected field type at {n}")); }
        Ok(id)
    }

    pub(super) fn callee(&self, rt: &mut Runtime, n: usize) -> Result<MethodId, String> {
        let Operand::Method(token) = *self.operand(n) else { return Err("missing method token".into()) };
        let CallTarget::Method(id) = rt.ts.resolve_callee(self.asm, token)?
            else { return Err("unresolved call".into()) };
        rt.ts.method(id).check_sig()?;
        Ok(id)
    }

    pub(super) fn call(&self, rt: &mut Runtime, n: usize, owner: TypeId, name: &str, generics: &[TypeId]) -> Result<(), String> {
        let id = self.callee(rt, n)?;
        let m = rt.ts.method(id);
        let args = m.inst.as_ref().map(|mi| mi.args.method.as_slice()).unwrap_or_default();
        if m.owner != owner || m.name != name || args != generics || m.sig().vararg || m.sig().unmanaged {
            return Err(format!("expected framework call {name}, got {}::{}", rt.ts.ty(m.owner).name, m.name));
        }
        Ok(())
    }
}
