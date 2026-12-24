//! Boxes of the heap ([`crate::heap`]) that native code takes itself.
use lumen_codegen::ir::AliasClass;
use lumen_codegen::{BinaryOp, FunctionBuilder, IntCC, MemFlags, MemKind, Type, Value};

use crate::exec::native::{PTR, PTR_MEM};
use crate::heap::SlotSource;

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
    let none = fb.iconst(PTR, 0);
    let count = fb.iconst(PTR, from.left as i64);
    let left = fb.load_with(MemKind::I64, count, 0, own);
    let left = imm(fb, BinaryOp::Iadd, left, -1);
    let early = fb.icmp(IntCC::Sgt, left, none);
    fb.guard(early, miss);
    let head = fb.iconst(PTR, from.free as i64);
    let slot = fb.load_with(PTR_MEM, head, 0, own);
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
    fb.store_with(MemKind::I64, count, left, 0, own);
    let (marks, bits) = (fb.iconst(PTR, from.marks.0 as i64), fb.iconst(PTR, from.marks.1 as i64));
    let (marks, bits) = (fb.load_with(PTR_MEM, marks, 0, own), fb.load_with(MemKind::I64, bits, 0, own));
    let line = imm(fb, BinaryOp::Ushr, slot, from.line.into());
    let line = fb.binary(BinaryOp::Band, line, bits);
    let mark = fb.scaled_addr(marks, line, 1);
    let one = fb.iconst(Type::I32, 1);
    fb.store_with(MemKind::I32U8, mark, one, 0, own);
    if let Some((chunk, at)) = from.used {
        let chunk = imm(fb, BinaryOp::Band, slot, chunk);
        let used = fb.load_with(MemKind::I32, chunk, at, own);
        let used = fb.binary(BinaryOp::Iadd, used, one);
        fb.store_with(MemKind::I32, chunk, used, at, own);
    }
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
