//! Boxes of the heap ([`crate::heap`]) that native code takes itself.
use lumen_codegen::ir::AliasClass;
use lumen_codegen::{BinaryOp, FunctionBuilder, IntCC, MemFlags, MemKind, Type, Value};

use crate::exec::native::{PTR, PTR_MEM};
use crate::heap::{SlotSource, YOUNG_LINE};

/// The address of a free slot of `from`, no longer free: the code goes on to write a whole box there.
/// `more` has the heap hand out one, when none is listed or when the collector wants to be asked first.
pub fn take_slot(fb: &mut FunctionBuilder<'_>, from: &SlotSource, more: impl FnOnce(&mut FunctionBuilder<'_>) -> Value) -> Value {
    let (miss, got) = (fb.create_block(), fb.create_block());
    let taken = fb.append_block_param(got, PTR);
    let own = MemFlags::new(AliasClass::BOXES).notrap();
    let imm = |fb: &mut FunctionBuilder<'_>, op: BinaryOp, x: Value, k: i64| {
        let k = fb.iconst(Type::I64, k);
        fb.binary(op, x, k)
    };
    let count = fb.iconst(PTR, from.live as i64);
    let live = fb.load_with(MemKind::I64, count, 0, own);
    let live = imm(fb, BinaryOp::Iadd, live, 1);
    let due = fb.iconst(PTR, from.due as i64);
    let due = fb.load_with(MemKind::I64, due, 0, own);
    let early = fb.icmp(IntCC::Slt, live, due);
    fb.guard(early, miss);
    let head = fb.iconst(PTR, from.free as i64);
    let slot = fb.load_with(PTR_MEM, head, 0, own);
    let none = fb.iconst(PTR, 0);
    let some = fb.icmp(IntCC::Ne, slot, none);
    fb.guard(some, miss);
    let next = fb.load_with(PTR_MEM, slot, from.link, MemFlags::new(AliasClass::UNKNOWN).notrap());
    if let Some(later) = from.later {
        let later = fb.load_with(PTR_MEM, slot, later, MemFlags::new(AliasClass::UNKNOWN).notrap());
        for line in (0..from.size.min(128) as i32).step_by(64) {
            fb.prefetch(later, line);
        }
    }
    fb.store_with(PTR_MEM, head, next, 0, own);
    fb.store_with(MemKind::I64, count, live, 0, own);
    let chunk = imm(fb, BinaryOp::Band, slot, from.chunk);
    let at = imm(fb, BinaryOp::Band, slot, !from.chunk);
    // One more in use, and new ones in this part of the chunk.
    let part = imm(fb, BinaryOp::Ushr, at, YOUNG_LINE.trailing_zeros().into());
    let first = fb.iconst(Type::I64, 1 << 32);
    let part = fb.binary(BinaryOp::Ishl, first, part);
    let used = fb.load_with(MemKind::I64, chunk, from.used, own);
    let used = imm(fb, BinaryOp::Iadd, used, 1);
    let used = fb.binary(BinaryOp::Bor, used, part);
    fb.store_with(MemKind::I64, chunk, used, from.used, own);
    // The bit for where the box starts.
    let word = imm(fb, BinaryOp::Ushr, at, 10);
    let word = fb.scaled_addr(chunk, word, 8);
    let bit = imm(fb, BinaryOp::Ushr, at, 4);
    let one = fb.iconst(Type::I64, 1);
    let bit = fb.binary(BinaryOp::Ishl, one, bit);
    let bits = fb.load_with(MemKind::I64, word, from.young, own);
    let bits = fb.binary(BinaryOp::Bor, bits, bit);
    fb.store_with(MemKind::I64, word, bits, from.young, own);
    fb.jump(got, &[slot]);
    fb.seal_block(miss);
    fb.switch_to_block(miss);
    fb.mark_cold();
    let slot = more(fb);
    fb.jump(got, &[slot]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    taken
}
