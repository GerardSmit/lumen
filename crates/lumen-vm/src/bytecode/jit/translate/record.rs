//! Native accesses to a host's exact int/float records. The IC is a hint for
//! the key, never for the value or even the current representation of a field.

use super::{Kind, Tr, PAYLOAD};
use crate::bytecode::jit::record::NumericPath;
use crate::bytecode::{Insn, Lang, Op};
use lumen_codegen::{BinaryOp, Block, ConvOp, IntCC, MemFlags, MemKind, Type};

impl<L: Lang> Tr<'_, '_, L> {
    pub(super) fn record_inlines(&self, pc: usize, insn: &Insn) -> bool {
        if self.aot || self.spec.int_tag.is_none() || self.kind(insn.b()) != Kind::Boxed {
            return false;
        }
        let store = match insn.op() {
            Some(Op::GetField | Op::SetField)
                if L::JIT_RECORD_FIELD.is_some() && self.spec.rc.is_some() =>
            {
                insn.op() == Some(Op::SetField)
            }
            Some(Op::GetIndex | Op::SetIndex)
                if L::JIT_RECORD_INDEX.is_some()
                    && (self.outer.is_some() || self.record_indices.contains(&pc))
                    && self.kind(insn.c()) == Kind::Boxed =>
            {
                insn.op() == Some(Op::SetIndex)
            }
            _ => return false,
        };
        !store
            || matches!(
                self.kind(insn.a()),
                Kind::Int | Kind::Num | Kind::Boxed | Kind::Bool
            )
    }

    pub(super) fn record_access(&mut self, pc: usize, insn: &Insn) -> Result<(), String> {
        let a = insn.a();
        let store = matches!(insn.op(), Some(Op::SetField | Op::SetIndex));
        if !store {
            self.boxed(a)?;
        }
        let slow = self.fb.create_block();
        let obj = self.slot_addr(insn.b());
        let (ordinary, packed) = if matches!(insn.op(), Some(Op::GetField | Op::SetField)) {
            let field = L::JIT_RECORD_FIELD.ok_or("no record field emitter")?;
            let cells = self.p.ic(insn.ic()) as *const std::cell::Cell<L::Ic>;
            let name = &self.p.consts[insn.k()] as *const L::Value as *const u8;
            let Some(found) = field(&mut self.fb, cells, name, obj, slow, store) else {
                self.fb.jump(slow, &[]);
                self.fb.switch_to_block(slow);
                return self.generic(pc, insn);
            };
            (Some(found.ordinary), found.packed)
        } else {
            let index = L::JIT_RECORD_INDEX.ok_or("no record index emitter")?;
            let key = self.slot_addr(insn.c());
            let Some(found) = index(&mut self.fb, obj, key, slow, store) else {
                self.fb.jump(slow, &[]);
                self.fb.switch_to_block(slow);
                return self.generic(pc, insn);
            };
            (None, Some(found))
        };

        let join = self.fb.create_block();
        if let Some(at) = ordinary {
            if store {
                self.value_store(a, at, MemFlags::DEFAULT, slow)?;
                self.fb.jump(join, &[]);
            } else {
                self.value_to(a, at, MemFlags::DEFAULT, slow, join);
            }
        }
        if let Some(path) = packed {
            self.fb.switch_to_block(path.ready);
            if store {
                self.record_store(a, path, slow);
            } else {
                self.record_load(a, path);
            }
            if !self.fb.is_filled() {
                self.fb.jump(join, &[]);
            }
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    fn record_load(&mut self, a: usize, path: NumericPath) {
        let mask = self.fb.load(MemKind::I32U8, path.mask, 0);
        let tag_bit = self.fb.binary(BinaryOp::Band, mask, path.bit);
        let zero = self.i32c(0);
        let is_int = self.fb.icmp(IntCC::Ne, tag_bit, zero);
        let int = self.i32c(self.int_tag() as i64);
        let float = self.i32c(self.spec.num_tag as i64);
        let tag = self.fb.select(is_int, int, float);
        // Read both words before releasing the destination. It may own the record.
        let bits = self.fb.load(MemKind::I64, path.word, 0);
        self.drop_reg(a);
        let s = self.slots();
        self.fb
            .store(MemKind::I64, s, bits, Self::roff(a) + PAYLOAD);
        self.fb.store(MemKind::I32U8, s, tag, Self::roff(a));
    }

    fn record_store(&mut self, a: usize, path: NumericPath, slow: Block) {
        let zero = self.i32c(0);
        let (bits, new_bit) = match (self.var(a), self.kind(a)) {
            (Some(var), Kind::Int) => (self.fb.use_var(var), path.bit),
            (Some(var), Kind::Num) => {
                let v = self.fb.use_var(var);
                (self.fb.convert(ConvOp::Bitcast, Type::I64, v), zero)
            }
            (None, _) => {
                let tag = self.tag(a);
                let int = self.is_tag(tag, self.int_tag());
                let float = self.is_tag(tag, self.spec.num_tag);
                let number = self.fb.binary(BinaryOp::Bor, int, float);
                self.guard_or(number, slow);
                let slot = self.slot_addr(a);
                let bits = self.fb.load(MemKind::I64, slot, PAYLOAD);
                (bits, self.fb.select(int, path.bit, zero))
            }
            _ => {
                self.fb.jump(slow, &[]);
                return;
            }
        };
        let mask = self.fb.load(MemKind::I32U8, path.mask, 0);
        let all = self.i32c(0xff);
        let keep = self.fb.binary(BinaryOp::Bxor, path.bit, all);
        let cleared = self.fb.binary(BinaryOp::Band, mask, keep);
        let updated = self.fb.binary(BinaryOp::Bor, cleared, new_bit);
        if let Some(version) = path.version {
            let old = self.fb.load(MemKind::I64, path.word, 0);
            let same_bits = self.fb.icmp(IntCC::Eq, bits, old);
            let same_tag = self.fb.icmp(IntCC::Eq, mask, updated);
            let same = self.fb.binary(BinaryOp::Band, same_bits, same_tag);
            let previous = self.fb.load(MemKind::I64, version, 0);
            let reset = self.i64c(0);
            let next = self.fb.select(same, previous, reset);
            self.fb.store(MemKind::I64, version, next, 0);
        }
        self.fb.store(MemKind::I64, path.word, bits, 0);
        self.fb.store(MemKind::I32U8, path.mask, updated, 0);
    }
}
