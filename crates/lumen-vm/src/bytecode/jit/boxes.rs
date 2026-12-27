//! Boxes of the heap ([`crate::heap`]) that native code takes itself.
use lumen_codegen::ir::AliasClass;
use lumen_codegen::{BinaryOp, Block, FunctionBuilder, IntCC, MemFlags, MemKind, Type, Value};

use crate::exec::native::{PTR, PTR_MEM};
use crate::heap::SlotSource;

/// A compiled image supplies the stride at run time and does its own marking.
#[cfg(any(feature = "aot-dynamic-lowering", test))]
pub(super) fn take_free(
    fb: &mut FunctionBuilder<'_>, head: Value, word: MemKind, link: i32, own: MemFlags, miss: Block,
) -> Value {
    take_from(fb, head, word, link, own, miss, None)
}

/// Emit FreeList::take after the budget check. A native heap knows the slot
/// class and publishes all claims from the run together, at the bump pointer.
fn take_from(
    fb: &mut FunctionBuilder<'_>, head: Value, word: MemKind, link: i32, own: MemFlags, miss: Block,
    native: Option<&SlotSource>,
) -> Value {
    let [listed, run, got] = std::array::from_fn(|_| fb.create_block());
    let slot = fb.append_block_param(got, word.ty());
    let bytes = word.bytes() as i32;
    let none = fb.iconst(word.ty(), 0);
    let first = fb.load_with(word, head, 0, own);
    let some = fb.icmp(IntCC::Ne, first, none);
    fb.brif(some, listed, &[], run, &[]);

    fb.seal_block(listed);
    fb.switch_to_block(listed);
    let next = fb.load(word, first, link);
    fb.store_with(word, head, next, 0, own);
    if let Some(from) = native {
        mark_returned(fb, from, first, own);
    }
    fb.jump(got, &[first]);

    fb.seal_block(run);
    fb.switch_to_block(run);
    let next = fb.load_with(word, head, SlotSource::NEXT * bytes, own);
    let end = fb.load_with(word, head, SlotSource::END * bytes, own);
    let room = fb.icmp(IntCC::Ult, next, end);
    fb.guard(room, miss);
    let stride = match native {
        Some(from) => fb.iconst(word.ty(), from.size.into()),
        None => fb.load_with(word, head, SlotSource::STRIDE * bytes, own),
    };
    let after = fb.binary(BinaryOp::Iadd, next, stride);
    fb.store_with(word, head, after, SlotSource::NEXT * bytes, own);
    fb.jump(got, &[next]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    slot
}

fn mark_returned(fb: &mut FunctionBuilder<'_>, from: &SlotSource, slot: Value, own: MemFlags) {
    let (marks, bits) = (fb.iconst(PTR, from.marks.0 as i64), fb.iconst(PTR, from.marks.1 as i64));
    // Both counters store pointer-sized values in their low bits.
    let low = if cfg!(target_endian = "big") { 8 - PTR_MEM.bytes() as i32 } else { 0 };
    let (marks, bits) = (fb.load_with(PTR_MEM, marks, low, own), fb.load_with(PTR_MEM, bits, low, own));
    let line = {
        let shift = fb.iconst(PTR, from.line.into());
        fb.binary(BinaryOp::Ushr, slot, shift)
    };
    let line = fb.binary(BinaryOp::Band, line, bits);
    let mark = fb.scaled_addr(marks, line, 1);
    let one = fb.iconst(Type::I32, 1);
    fb.store_with(MemKind::I32U8, mark, one, 0, own);
}

/// The address of a free slot of `from`, no longer free: the code goes on to write a whole box there.
/// `more` has the heap hand out one, when none is listed or when the collector wants to be asked first.
pub fn take_slot(fb: &mut FunctionBuilder<'_>, from: &SlotSource, more: impl FnOnce(&mut FunctionBuilder<'_>) -> Value) -> Value {
    let (miss, got) = (fb.create_block(), fb.create_block());
    let taken = fb.append_block_param(got, PTR);
    let own = MemFlags::new(AliasClass::BOXES).notrap();
    let imm = |fb: &mut FunctionBuilder<'_>, op: BinaryOp, x: Value, k: i64| {
        let k = fb.iconst(fb.func.value_type(x), k);
        fb.binary(op, x, k)
    };
    let none = fb.iconst(Type::I64, 0);
    let count = fb.iconst(PTR, from.left as i64);
    let left = fb.load_with(MemKind::I64, count, 0, own);
    let left = imm(fb, BinaryOp::Iadd, left, -1);
    let early = fb.icmp(IntCC::Sgt, left, none);
    fb.guard(early, miss);
    let head = fb.iconst(PTR, from.free as i64);
    let slot = take_from(fb, head, PTR_MEM, from.link, own, miss, Some(from));
    fb.store_with(MemKind::I64, count, left, 0, own);
    if let Some((chunk, at)) = from.used {
        let chunk = imm(fb, BinaryOp::Band, slot, chunk);
        let used = fb.load_with(MemKind::I32, chunk, at, own);
        let used = imm(fb, BinaryOp::Iadd, used, 1);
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

#[cfg(all(test, target_endian = "little"))]
#[test]
fn native_claims_only_mark_individually_returned_slots() {
    use lumen_codegen::interp::{run, BufferEnv};
    use lumen_codegen::{Function, Signature};
    let from = SlotSource {
        free: 0, link: 8, size: 48, left: 56, due: 48,
        marks: (64, 72), line: 4, used: Some((0, 96)),
    };
    let mut f = Function::new("claim_native", Signature::new(vec![], vec![PTR]));
    let mut b = FunctionBuilder::new(&mut f);
    b.create_entry_block();
    let slot = take_slot(&mut b, &from, |b| b.iconst(PTR, 0));
    b.ret(&[slot]);
    b.finish();
    lumen_codegen::verify::verify(&f).unwrap();
    let mut env = BufferEnv { mem: vec![0; 128] };
    let bytes = PTR_MEM.bytes() as usize;
    // No readable stride is needed and the run itself is outside this buffer.
    for (at, n) in [(0, 104), (2 * bytes, 128), (3 * bytes, 224), (56, 4), (64, 80), (72, 15)] {
        env.mem[at] = n;
    }
    for expected in [104, 128, 176, 0] {
        assert_eq!(run(&f, &mut env, &[]).unwrap()[0], expected);
    }
    assert_eq!(env.mem[56], 1);
    assert_eq!(env.mem[86], 1);
    assert_eq!(&env.mem[87..96], &[0; 9]);
    // Both the listed slot and the two run slots count, the miss does not.
    assert_eq!(env.mem[96], 3);
}

#[cfg(all(test, target_endian = "little"))]
#[test]
fn returned_slots_precede_the_run_and_exhaustion_does_not_read_a_link() {
    use lumen_codegen::interp::{run, BufferEnv};
    use lumen_codegen::{Function, Signature};
    for word in [MemKind::I32, MemKind::I64] {
        let mut f = Function::new("claim", Signature::new(vec![], vec![word.ty()]));
        let mut b = FunctionBuilder::new(&mut f);
        b.create_entry_block();
        let head = b.iconst(word.ty(), 0);
        let miss = b.create_block();
        let slot = take_free(&mut b, head, word, 8, MemFlags::DEFAULT, miss);
        b.ret(&[slot]);
        b.switch_to_block(miss);
        b.ret(&[head]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 96] };
        // Only the returned slot at 64 has a readable link.
        let bytes = word.bytes() as usize;
        for (i, n) in [(0, 64), (2, 128), (3, 224), (4, 48)] {
            env.mem[i * bytes] = n;
        }
        for expected in [64, 128, 176, 0, 0] {
            assert_eq!(run(&f, &mut env, &[]).unwrap()[0], expected);
        }
    }
}
