//! Guarded field and by-reference operations. A guard may only fail before
//! the first side effect, so the interpreter can retry the original opcode.
use super::*;
use crate::bytecode::jit::{MemoryBase, MemoryOp};

impl<L: Lang> Tr<'_, '_, L> {
    fn memory_base(&mut self, b: MemoryBase, miss: Block) -> V {
        let reg = b.reg as usize;
        if self.tags[reg] != Some(b.tag) {
            let t = self.tag(reg);
            let matches = self.is_tag(t, b.tag);
            self.guard_or(matches, miss);
            self.tags[reg] = Some(b.tag);
        }
        let (p, checked) = self.pointers[reg].unwrap_or_else(|| {
            let slots = self.slots();
            (self.fb.load(PTR_MEM, slots, Self::roff(reg) + PAYLOAD), false)
        });
        let zero = self.ptrc(0);
        if !checked {
            let valid = self.fb.icmp(IntCC::Ne, p, zero);
            self.guard_or(valid, miss);
            self.pointers[reg] = Some((p, true));
        }
        if let Some((ty, flags, mask)) = b.header {
            let mt = self.fb.load(PTR_MEM, p, ty);
            let valid = self.fb.icmp(IntCC::Ne, mt, zero);
            let bits = self.fb.load(MemKind::I32, p, flags);
            let mask = self.i32c(mask as i64);
            let set = self.fb.binary(BinaryOp::Band, bits, mask);
            let zero = self.i32c(0);
            let clear = self.fb.icmp(IntCC::Eq, set, zero);
            let inline = self.fb.binary(BinaryOp::Band, valid, clear);
            self.guard_or(inline, miss);
        }
        p
    }

    fn memory_result(&mut self, dst: u8, tag: u8, kind: MemKind, value: V) {
        let r = dst as usize;
        if !self.known_trivial(r) {
            self.drop_reg(r);
        }
        if self.tags[r] != Some(tag) {
            self.store_tag(r, tag);
        }
        self.tags[r] = Some(tag);
        self.pointers[r] = None;
        let slots = self.slots();
        self.fb.store(kind, slots, value, Self::roff(r) + PAYLOAD);
    }

    pub(super) fn memory(&mut self, pc: usize, op: MemoryOp) -> bool {
        use MemoryOp::*;
        let boxed = match op {
            Address { base, dst, .. } | Load { base, dst, .. } =>
                self.var(base.reg as usize).is_none() && self.boxed(dst as usize).is_ok(),
            Store { base, src, .. } =>
                self.var(base.reg as usize).is_none() && self.var(src as usize).is_none(),
            Copy { dst, src, bytes } => bytes > 0 && bytes <= 32 && bytes % 4 == 0
                && self.var(dst.reg as usize).is_none() && src.is_none_or(|b| self.var(b.reg as usize).is_none()),
        };
        if !boxed {
            return false;
        }
        let miss = self.fb.create_block();
        let scalar = |wide| if wide { MemKind::I64 } else { MemKind::I32 };
        match op {
            Address { base, dst, tag } => {
                let p = self.memory_base(base, miss);
                let off = self.ptrc(base.offset as i64);
                let addr = self.fb.binary(BinaryOp::Iadd, p, off);
                self.memory_result(dst, tag, PTR_MEM, addr);
                // Only an unchanged address inherits the non-null proof.
                self.pointers[dst as usize] = Some((addr, base.offset == 0));
            }
            Load { base, dst, tag, wide } => {
                let p = self.memory_base(base, miss);
                let value = self.fb.load(scalar(wide), p, base.offset);
                self.memory_result(dst, tag, scalar(wide), value);
            }
            Store { base, src, tag, wide } => {
                let p = self.memory_base(base, miss);
                if self.tags[src as usize] != Some(tag) {
                    let t = self.tag(src as usize);
                    let matches = self.is_tag(t, tag);
                    self.guard_or(matches, miss);
                    self.tags[src as usize] = Some(tag);
                }
                let slots = self.slots();
                let value = self.fb.load(scalar(wide), slots, Self::roff(src as usize) + PAYLOAD);
                self.fb.store(scalar(wide), p, value, base.offset);
            }
            Copy { dst, src, bytes } => {
                let d = self.memory_base(dst, miss);
                let source = src.map(|b| (self.memory_base(b, miss), b.offset));
                // Read the full range before writing, including for partial overlap.
                let mut chunks = Vec::new();
                for i in (0..bytes as i32).step_by(8) {
                    let wide = bytes as i32 - i >= 8;
                    let kind = scalar(wide);
                    let value = match source {
                        Some((s, off)) => self.fb.load(kind, s, off + i),
                        None if wide => self.i64c(0),
                        None => self.i32c(0),
                    };
                    chunks.push((kind, value, i));
                }
                for (kind, value, i) in chunks {
                    self.fb.store(kind, d, value, dst.offset + i);
                }
            }
        }
        let done = self.fb.create_block();
        self.fb.jump(done, &[]);
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        self.exit(pc, EXIT_RESUME);
        self.fb.switch_to_block(done);
        self.keep_tags = true;
        true
    }
}
