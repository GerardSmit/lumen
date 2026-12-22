//! Boxes of the heap ([`crate::heap`]) that native code takes itself.
use lumen_codegen::ir::AliasClass;
use lumen_codegen::{BinaryOp, Block, FunctionBuilder, IntCC, MemFlags, MemKind, Type, Value};

use crate::exec::native::{PTR, PTR_MEM};
use crate::heap::SlotSource;

/// The address of a free slot of `from`, no longer free: the code goes on to write a whole box there.
/// To `miss` when none is listed.
pub fn take_slot(fb: &mut FunctionBuilder<'_>, from: &SlotSource, miss: Block) -> Value {
    let own = MemFlags::new(AliasClass::BOXES).notrap();
    let head = fb.iconst(PTR, from.free as i64);
    let slot = fb.load_with(PTR_MEM, head, 0, own);
    let none = fb.iconst(PTR, 0);
    let some = fb.icmp(IntCC::Ne, slot, none);
    fb.guard(some, miss);
    let next = fb.load_with(PTR_MEM, slot, from.link, MemFlags::new(AliasClass::UNKNOWN).notrap());
    fb.store_with(PTR_MEM, head, next, 0, own);
    let mask = fb.iconst(PTR, from.chunk);
    let chunk = fb.binary(BinaryOp::Band, slot, mask);
    let one = fb.iconst(Type::I32, 1);
    let used = fb.load_with(MemKind::I32, chunk, from.used, own);
    let used = fb.binary(BinaryOp::Iadd, used, one);
    fb.store_with(MemKind::I32, chunk, used, from.used, own);
    let count = fb.iconst(PTR, from.live as i64);
    let one = fb.iconst(Type::I64, 1);
    let live = fb.load_with(MemKind::I64, count, 0, own);
    let live = fb.binary(BinaryOp::Iadd, live, one);
    fb.store_with(MemKind::I64, count, live, 0, own);
    slot
}
