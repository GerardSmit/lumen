//! Prove static call targets and translate small expression bodies. Register
//! substitution and constant relocation live in the shared bytecode builder.

use super::*;
use crate::heap::{payload, ObjData};
use crate::types::{MethodImpl, TypeId};
use lumen_vm::bytecode::{Insn, LeafOp};

fn operands(i: &Insn) -> Option<LeafOp> {
    Some(match i.opcode() {
        extops::LDFLD | extops::CONV | extops::LEA => LeafOp::Unary,
        extops::STFLD => LeafOp::Store,
        extops::ZERO => LeafOp::Effect,
        extops::CMP => LeafOp::Binary,
        extops::ARITH if AOp::from_u32(i.aux)?.is_unary() => LeafOp::Unary,
        extops::ARITH => LeafOp::Binary,
        _ => return None,
    })
}

struct Leaf {
    code: Builder<Runtime>,
    consts: Vec<(u32, Const)>,
    // A reference-free aggregate constructed directly in the caller's frame.
    storage: Option<(u32, u32)>,
}

fn candidate(rt: &Runtime, m: MethodId, f: &Value, ctor: bool) -> Option<IlBody> {
    let md = rt.ts.method(m);
    // NoInlining, Synchronized and NoOptimization all require a real call.
    if md.imp != MethodImpl::Il || md.is_virtual() || md.is_ctor() != ctor
        || md.impl_flags & (0x08 | 0x20 | 0x40) != 0 || md.sig().arg_count() > 8
        || rt.debug.attached() || rt.ts.method_inst(m).is_some()
        || ((ctor || md.is_static()) && rt.ts.ty(md.owner).cctor.is_some()
            && !rt.ts.initialises_lazily(md.owner))
    {
        return None;
    }
    let Value::Func(g) = f else { return None };
    // SAFETY: the target value keeps the immutable method allocation alive.
    if !matches!(unsafe { payload(g).data() }, ObjData::Method(method) if method.method == m) {
        return None;
    }
    let asm = rt.ts.universe.get(md.asm);
    let raw = asm.method_body(md.rid).ok()??;
    if raw.code.len() > 64 || !raw.exception_handlers.is_empty() || raw.local_var_sig.is_some_and(|s| !s.is_null()) {
        return None;
    }
    let il = IlBody::decode(asm, md.rid).ok()??;
    let (ret, body) = il.insns.split_last()?;
    if ret.instruction.opcode != OpCode::Ret || body.len() > 20 {
        return None;
    }
    for (n, item) in body.iter().enumerate() {
        use OpCode::*;
        if item.first_offset != item.instruction.offset {
            return None;
        }
        match item.instruction.opcode {
            Ldarg0 | Ldarg1 | Ldarg2 | Ldarg3 | Ldarg | LdargS | Ldfld
            | LdcI4M1 | LdcI40 | LdcI41 | LdcI42 | LdcI43 | LdcI44 | LdcI45 | LdcI46
            | LdcI47 | LdcI48 | LdcI4S | LdcI4 | LdcI8 | LdcR4 | LdcR8
            | Add | Sub | Mul | Neg | Not | And | Or | Xor | Shl | Shr | ShrUn
            | ConvR4 | ConvR8 | ConvI4 | ConvI8 | Ceq | Clt | CltUn | Cgt | CgtUn => {}
            Stfld if ctor => {}
            Newobj | Call if !ctor && n + 1 == body.len() => {}
            _ => return None,
        }
    }
    Some(il)
}

impl Translator<'_> {
    /// Build in isolation. Unsupported IL and failed speculative translation
    /// leave the original lazy call intact, even on paths never executed.
    fn leaf(rt: &mut Runtime, m: MethodId, f: &Value, ret: Option<Kind>, offset: u32) -> Option<Leaf> {
        let il = candidate(rt, m, f, ret.is_none())?;
        let asm = rt.ts.method(m).asm;
        let mut t = Translator::new(rt, m, asm, il.into(), "", GenericArgs::default(), None, false, 0).ok()?;
        if t.has_frame || t.async_body || t.transfers || t.ret_kind != ret {
            return None;
        }
        let storage = if let Some(Kind::Val) = ret {
            let ty = t.ret_ty?;
            Some(t.construct_result(ty, offset)?)
        } else {
            // Reject newobj here too, before entering the regular call translator.
            if t.body.insns.iter().any(|i| i.instruction.opcode == OpCode::Newobj) {
                return None;
            }
            if t.body.insns.iter().any(|i| i.instruction.opcode == OpCode::Call) {
                // Only plain scalar wrappers. Do not elide a lifetime,
                // constructor, managed-pointer transfer or recursive frame.
                if !ret.is_some_and(|k| k.is_int() || k.is_float())
                    || t.arg_kinds.iter().any(|k| !k.is_int() && !k.is_float())
                {
                    return None;
                }
                let Operand::Method(token) = t.body.insns[t.body.insns.len() - 2].instruction.operand else { return None };
                let CallTarget::Method(inner) = t.rt.ts.resolve_callee_in(asm, token, &t.g.args).ok()? else { return None };
                if inner == m || !t.rt.ts.method(inner).is_static() { return None; }
                t.in_candidate = true;
            }
            t.run().ok()?;
            None
        };
        if t.pins_needed != 0 || t.g.uses_ctx || !t.g.lookup_consts.is_empty() {
            return None;
        }
        let consts = t.named_consts();
        Some(Leaf { code: t.b, consts, storage })
    }

    /// Name the constants of a leaf that were appended to the pool from `first` on.
    fn name_copied(&mut self, first: usize, copied: &[u32], names: &[(u32, Const)]) {
        for (n, k) in copied.iter().enumerate() {
            if let Some((_, c)) = names.iter().find(|(x, _)| x == k) {
                self.inlined.push(((first + n) as u32, c.clone()));
            }
        }
    }

    /// The only nested call permitted is a terminal value constructor, which
    /// must itself be a leaf. Give it a fresh address in the caller's frame
    /// and avoid copying through the global struct return buffer.
    fn construct_result(&mut self, ty: TypeId, offset: u32) -> Option<(u32, u32)> {
        let end = self.body.insns.len().checked_sub(2)?;
        let new = &self.body.insns[end].instruction;
        if new.opcode != OpCode::Newobj {
            return None;
        }
        let Operand::Method(tok) = new.operand else { return None };
        let CallTarget::Method(m) = self.rt.ts.resolve_callee_in(self.asm, tok, &self.g.args).ok()? else { return None };
        if self.rt.ts.method(m).owner != ty {
            return None;
        }
        self.rt.ts.ensure_layout(ty).ok()?;
        let td = self.rt.ts.ty(ty);
        let size = td.obj.size.get();
        if size == 0 || size > 64 || offset.checked_add(size).is_none() || !td.mt.ref_offsets().is_empty() {
            return None;
        }
        let f = self.rt.method_value(m);
        let ctor = Self::leaf(self.rt, m, &f, None, 0)?;
        // With no locals, the frame anchor immediately follows the arguments.
        self.b = Builder::new("", self.anchor + 1, false);
        for i in 0..end {
            self.cur_insn = i;
            let ins = self.body.insns[i].instruction.clone();
            self.insn(i, &ins).ok()?;
        }
        let this = self.reg(self.w).ok()?;
        let mut args = Vec::new();
        while !self.stack.is_empty() {
            args.push(self.pop().ok()?.1);
        }
        args.push(this);
        args.reverse();
        self.ext2(extops::LEA, this, self.anchor, 0, offset);
        self.ext2(extops::ZERO, this, 0, 0, ty.0);
        let first = self.b.const_count();
        let copied = self.b.inline_leaf(&ctor.code, &args, None, this + 1..MAX_FRAME as u8, operands)?;
        self.name_copied(first, &copied, &ctor.consts);
        self.b.abc(Op::Return, this, 2, 0);
        Some((offset, size))
    }

    pub(super) fn inline_value(&mut self, m: MethodId, f: &Value, args: &[u8], ret: Kind) -> bool {
        if self.filter.is_some() || ret == Kind::Ptr || (ret == Kind::Val && !self.has_frame) {
            return false;
        }
        let Ok(dst) = self.slot(self.stack.len()) else { return false };
        let Some(offset) = self.block_size.checked_next_multiple_of(8) else { return false };
        let Some(leaf) = Self::leaf(self.rt, m, f, Some(ret), offset) else { return false };
        let start = self.b.pc();
        let mut actuals = args.to_vec();
        if leaf.storage.is_some() {
            actuals.push(self.anchor);
        }
        let first = self.b.const_count();
        let Some(copied) = self.b.inline_expression(&leaf.code, &actuals, dst, self.w as u8..MAX_FRAME as u8, operands) else { return false };
        self.name_copied(first, &copied, &leaf.consts);
        if let Some((off, size)) = leaf.storage {
            self.block_size = off + size;
        }
        self.stack.push(Ent::new(ret, Loc::Slot));
        // Keep the translator's store forwarding for a one-instruction leaf.
        self.last_def = None;
        let words = self.b.pc() - start;
        if words == 1 || (words == 2 && self.b.word_at(start) as u8 == extops::LDFLD) {
            self.def_end(start, dst);
        }
        true
    }

    pub(super) fn inline_ctor(&mut self, m: MethodId, f: &Value, args: &[u8], scratch: usize) -> bool {
        let md = self.rt.ts.method(m);
        if scratch >= MAX_FRAME || !md.is_ctor() || !self.rt.ts.is_value_type(md.owner) {
            return false;
        }
        let Some(leaf) = Self::leaf(self.rt, m, f, None, 0) else { return false };
        let first = self.b.const_count();
        let Some(copied) = self.b.inline_leaf(&leaf.code, args, None, scratch as u8..MAX_FRAME as u8, operands) else { return false };
        self.name_copied(first, &copied, &leaf.consts);
        self.last_def = None;
        true
    }
}
