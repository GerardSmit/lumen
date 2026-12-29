//! The begin of a construction without the runtime: the instance is made from the image that an [`abi::Birth`] has of
//! it, and the activation of the initializer is pushed with the instance and the arguments. For an object that is
//! there already only the second. Nothing changes before all that can fail was looked at.
use super::body::{borrowed, found};
use super::direct;
use super::program::{Build, Refs};
use crate::aot_abi::dynamic as abi;
use crate::bytecode::jit::emit;
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value};
use std::mem::{offset_of, size_of};

/// Where a construction begins: the header of the call stack with its top and depth, and the registers of the caller
/// with the number of the one before the `count` arguments.
pub(super) struct At {
    pub stack: Value,
    pub regs: Value,
    pub a: Value,
    pub top: Value,
    pub depth: Value,
    pub count: u32,
}

const TAG: i32 = abi::TAG_OFFSET as i32;
const AUX: i32 = abi::AUX_OFFSET as i32;
const BITS: i32 = abi::BITS_OFFSET as i32;

fn field(offset: usize) -> i32 { offset as i32 }

pub(super) fn word_at(b: &mut FunctionBuilder<'_>, regs: Value, r: Value) -> Value {
    let wide = b.convert(ConvOp::Uext, Type::I64, r);
    b.scaled_addr(regs, wide, i64::from(abi::WORD_BYTES))
}

pub(super) fn put_object(b: &mut FunctionBuilder<'_>, at: Value, object: Value) {
    let (tag, none) = (b.iconst(Type::I32, i64::from(abi::REF)), b.iconst(Type::I32, 0));
    b.store(MemKind::I32, at, tag, TAG);
    b.store(MemKind::I32, at, none, AUX);
    b.store(MemKind::I64, at, object, BITS);
}

/// The record of the function with the number `which` and the top of the stack above its registers, where it takes
/// an object with the arguments and there is room for its activation.
fn fits(b: &mut FunctionBuilder<'_>, at: &At, which: Value, miss: Block) -> (Value, Value) {
    let callees = b.load(MemKind::I64, at.stack, field(offset_of!(abi::CallStack, callees)));
    let callee = b.scaled_addr(callees, which, size_of::<abi::Callee>() as i64);
    let given = b.iconst(Type::I32, i64::from(at.count + 1));
    let size = b.load(MemKind::I64U32, callee, field(offset_of!(abi::Callee, size)));
    let next = b.binary(Bin::Iadd, at.top, size);
    let end = b.load(MemKind::I64, at.stack, field(offset_of!(abi::CallStack, end)));
    let room = b.load(MemKind::I64, at.stack, field(offset_of!(abi::CallStack, room)));
    let mut tests = vec![direct::accepts(b, callee, given), b.icmp(IntCC::Ule, next, end), b.icmp(IntCC::Ult, at.depth, room)];
    let first = word_at(b, at.regs, at.a);
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    for i in 1..=at.count {
        let tag = b.load(MemKind::I32, first, (i * abi::WORD_BYTES) as i32 + TAG);
        tests.push(b.icmp(IntCC::Ne, tag, hole));
    }
    let all = emit::all(b, &tests);
    b.guard(all, miss);
    (callee, next)
}

/// Push the activation of the function `which`, whose closure is the word `(head, bits)`, for the construction of the
/// class in `target`, which owns that word. `object` has an owner for its register already.
fn push(b: &mut FunctionBuilder<'_>, at: &At, next: Value, which: Value, (head, bits): (Value, Value), target: (Value, Value), object: Value) {
    let frames = b.load(MemKind::I64, at.stack, field(offset_of!(abi::CallStack, frames)));
    let frame = b.scaled_addr(frames, at.depth, size_of::<abi::Frame>() as i64);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    direct::retain(b, reference, bits);
    let (function, class) = (field(offset_of!(abi::Frame, function)), field(offset_of!(abi::Frame, target)));
    b.store(MemKind::I64, frame, head, function);
    b.store(MemKind::I64, frame, bits, function + BITS);
    b.store(MemKind::I64, frame, target.0, class);
    b.store(MemKind::I64, frame, target.1, class + BITS);
    let (base, info) = (b.convert(ConvOp::Wrap, Type::I32, at.top), b.convert(ConvOp::Wrap, Type::I32, which));
    let (given, none) = (b.iconst(Type::I32, i64::from(at.count + 1)), b.iconst(Type::I32, 0));
    for (offset, value) in [
        (offset_of!(abi::Frame, base), base), (offset_of!(abi::Frame, varargs), none), (offset_of!(abi::Frame, given), given),
        (offset_of!(abi::Frame, info), info), (offset_of!(abi::Frame, dest), none), (offset_of!(abi::Frame, want), none),
    ] {
        b.store(MemKind::I32, frame, value, field(offset));
    }
    let one = b.iconst(Type::I64, 1);
    let deeper = b.binary(Bin::Iadd, at.depth, one);
    b.store(MemKind::I64, at.stack, deeper, field(offset_of!(abi::CallStack, depth)));
    b.store(MemKind::I64, at.stack, next, field(offset_of!(abi::CallStack, top)));

    let cells = b.load(MemKind::I64, at.stack, field(offset_of!(abi::CallStack, cells)));
    let own = b.scaled_addr(cells, at.top, i64::from(abi::WORD_BYTES));
    put_object(b, own, object);
    let first = word_at(b, at.regs, at.a);
    for i in 1..=at.count {
        let offset = (i * abi::WORD_BYTES) as i32;
        let (tag, head, bits) = (b.load(MemKind::I32, first, offset + TAG), b.load(MemKind::I64, first, offset), b.load(MemKind::I64, first, offset + BITS));
        direct::retain(b, tag, bits);
        b.store(MemKind::I64, own, head, offset);
        b.store(MemKind::I64, own, bits, offset + BITS);
    }
}

/// Take a free slot of the kind that `birth` names from the heap, as `ObjHeap::try_alloc` does.
pub(super) fn take(b: &mut FunctionBuilder<'_>, birth: Value, miss: Block) -> Value {
    let (zero, one) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1));
    let left_at = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, left)));
    let due_at = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, due)));
    let head = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, free)));
    let most = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, most)));
    let (left, due) = (b.load(MemKind::I64, left_at, 0), b.load(MemKind::I64, due_at, 0));
    let (less, live) = (b.binary(Bin::Isub, left, one), b.binary(Bin::Isub, due, left));
    let tests = [b.icmp(IntCC::Sgt, less, zero), b.icmp(IntCC::Slt, live, most)];
    let may = emit::all(b, &tests);
    b.guard(may, miss);
    let slot = crate::bytecode::jit::boxes::take_free(
        b, head, MemKind::I64, abi::VIEW_OFFSET as i32, lumen_codegen::MemFlags::DEFAULT, miss,
    );
    b.store(MemKind::I64, left_at, less, 0);

    let [mark, marked, count, done] = std::array::from_fn(|_| b.create_block());
    let marks = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, marks)));
    let has = b.icmp(IntCC::Ne, marks, zero);
    b.brif(has, mark, &[], marked, &[]);
    b.switch_to_block(mark);
    let bits_at = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, mark_bits)));
    let (table, bits) = (b.load(MemKind::I64, marks, 0), b.load(MemKind::I64, bits_at, 0));
    let line = b.load(MemKind::I64U32, birth, field(offset_of!(abi::Birth, line)));
    let number = b.binary(Bin::Ushr, slot, line);
    let number = b.binary(Bin::Band, number, bits);
    let address = b.binary(Bin::Iadd, table, number);
    let set = b.iconst(Type::I32, 1);
    b.store(MemKind::I32U8, address, set, 0);
    b.jump(marked, &[]);

    b.switch_to_block(marked);
    let chunk = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, chunk)));
    let counts = b.icmp(IntCC::Ne, chunk, zero);
    b.brif(counts, count, &[], done, &[]);
    b.switch_to_block(count);
    let at = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, used_at)));
    let chunk = b.binary(Bin::Band, slot, chunk);
    let at = b.binary(Bin::Iadd, chunk, at);
    let used = b.load(MemKind::I32, at, 0);
    let set = b.iconst(Type::I32, 1);
    let used = b.binary(Bin::Iadd, used, set);
    b.store(MemKind::I32, at, used, 0);
    b.jump(done, &[]);
    b.switch_to_block(done);
    slot
}

/// Take an object that died with the shape at the address `shape` and the prototype that [`abi::Direct::proto`] names
/// `proto` (see [`abi::Spares`]). It has one owner then, and its fields are to be written.
pub(super) fn again(b: &mut FunctionBuilder<'_>, shape: Value, proto: Value, none: Block) -> Value {
    let at = |offset: usize| abi::Spares::AT + offset as i32;
    let count = b.load(MemKind::I32, shape, at(offset_of!(abi::Spares, count)));
    let like = b.load(MemKind::I64, shape, at(offset_of!(abi::Spares, proto)));
    let zero = b.iconst(Type::I32, 0);
    let tests = [b.icmp(IntCC::Ne, count, zero), b.icmp(IntCC::Eq, like, proto)];
    let may = emit::all(b, &tests);
    b.guard(may, none);
    let one = b.iconst(Type::I32, 1);
    let left = b.binary(Bin::Isub, count, one);
    b.store(MemKind::I32, shape, left, at(offset_of!(abi::Spares, count)));
    let list = b.load(MemKind::I64, shape, at(offset_of!(abi::Spares, list)));
    let left = b.convert(ConvOp::Uext, Type::I64, left);
    let place = b.scaled_addr(list, left, 8);
    let slot = b.load(MemKind::I64, place, 0);
    b.store(MemKind::I32, slot, one, abi::STRONG_OFFSET);
    b.store(MemKind::I32, slot, zero, abi::SCRATCH_OFFSET as i32);
    slot
}

/// Copy `words` words, an even number.
fn copy_words(b: &mut FunctionBuilder<'_>, from: Value, at: i32, to: Value, words: u32) {
    for i in (0..words as i32).step_by(2) {
        let pair = b.load(MemKind::V128, from, at + i * 8);
        b.store(MemKind::V128, to, pair, i * 8);
    }
}

/// Fill a slot from the image of an object with a head alone, up to where its fields or its elements begin.
pub(super) fn fill_head(b: &mut FunctionBuilder<'_>, birth: Value, slot: Value) {
    const WORDS: u32 = (abi::RECORD_ROOM + 4).div_ceil(8).next_multiple_of(2);
    const { assert!(WORDS <= abi::Birth::HEAD && abi::LIST_ITEMS as i32 + abi::LIST_CAPACITY_OFFSET + 8 <= WORDS as i32 * 8) };
    let image = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, image)));
    copy_words(b, image, abi::Birth::WORDS as i32, slot, WORDS);
}

/// The same for an object without a table, whose fields come after this. An initializer that proved all its additions
/// gives the shape and the count that they end with. Other images keep the ones they have.
pub(super) fn fill_record(b: &mut FunctionBuilder<'_>, birth: Value, slot: Value, ends: Option<(Value, u32)>) {
    fill_head(b, birth, slot);
    let Some((shape, count)) = ends else { return };
    let count = b.iconst(Type::I32, i64::from(count));
    b.store(MemKind::I64, slot, shape, abi::RECORD_SHAPE as i32);
    b.store(MemKind::I32, slot, count, abi::RECORD_COUNT as i32);
}

/// Fill a slot from the image of an object with more than a head.
pub(super) fn fill(b: &mut FunctionBuilder<'_>, birth: Value, slot: Value) {
    const { assert!(abi::Birth::HEAD.is_multiple_of(2) && abi::Birth::LEAST == 4) };
    let image = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, image)));
    copy_words(b, image, abi::Birth::WORDS as i32, slot, abi::Birth::HEAD);
    let skip = b.iconst(Type::I64, i64::from(abi::Birth::WORDS + abi::Birth::HEAD * 8));
    let words = b.binary(Bin::Iadd, image, skip);
    let at = b.load(MemKind::I64U32, birth, field(offset_of!(abi::Birth, at)));
    let rest = b.load(MemKind::I64U32, birth, field(offset_of!(abi::Birth, rest)));
    let to = b.binary(Bin::Iadd, slot, at);
    let (zero, step) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, i64::from(abi::Birth::LEAST)));
    // The last words are copied together, whatever part of them was before.
    let last = b.binary(Bin::Isub, rest, step);
    let [head, copy, done] = std::array::from_fn(|_| b.create_block());
    let n = b.append_block_param(head, Type::I64);
    b.jump(head, &[zero]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Ult, n, last);
    b.brif(more, copy, &[], done, &[]);
    b.switch_to_block(copy);
    let (from, place) = (b.scaled_addr(words, n, 8), b.scaled_addr(to, n, 8));
    copy_words(b, from, 0, place, abi::Birth::LEAST);
    let next = b.binary(Bin::Iadd, n, step);
    b.jump(head, &[next]);
    b.switch_to_block(done);
    let (from, place) = (b.scaled_addr(words, last, 8), b.scaled_addr(to, last, 8));
    copy_words(b, from, 0, place, abi::Birth::LEAST);
    for i in 0..abi::Birth::MOVED as i32 {
        let [place, address] = [i * 8, i * 8 + 4].map(|at| {
            let offset = b.load(MemKind::I64U32, image, at);
            b.binary(Bin::Iadd, slot, offset)
        });
        b.store(MemKind::I64, place, address, 0);
    }
}

/// The count against which construction and its field additions are checked.
pub(super) fn changes(b: &mut FunctionBuilder<'_>, stack: Value) -> Value {
    let counter = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, changes)));
    b.load(MemKind::I32, counter, 0)
}

fn unchanged(b: &mut FunctionBuilder<'_>, stack: Value, then: Value) -> Value {
    let now = changes(b, stack);
    b.icmp(IntCC::Eq, now, then)
}

/// The record of the class at the address `class` and the count it holds for.
fn known(b: &mut FunctionBuilder<'_>, stack: Value, class: Value, asks: bool, now: Option<Value>, miss: Block) -> (Value, Value) {
    let births = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, births)));
    let zero = b.iconst(Type::I64, 0);
    let any = b.icmp(IntCC::Ne, births, zero);
    b.guard(any, miss);
    // As `Birth::index` has it.
    let (spread, shift) = (b.iconst(Type::I64, abi::Lookup::SPREAD as i64), b.iconst(Type::I64, i64::from(abi::Lookup::SHIFT)));
    let mixed = b.binary(Bin::Imul, class, spread);
    let high = b.binary(Bin::Ushr, mixed, shift);
    let mask = b.iconst(Type::I64, abi::Birth::COUNT as i64 - 1);
    let index = b.binary(Bin::Band, high, mask);
    let birth = b.scaled_addr(births, index, size_of::<abi::Birth>() as i64);
    let kept = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, class)));
    let then = b.load(MemKind::I32, birth, field(offset_of!(abi::Birth, changes)));
    let now = now.unwrap_or_else(|| changes(b, stack));
    let mut tests = vec![b.icmp(IntCC::Eq, class, kept), b.icmp(IntCC::Eq, now, then)];
    if !asks {
        let asked = b.load(MemKind::I32, birth, field(offset_of!(abi::Birth, asks)));
        let none = b.iconst(Type::I32, 0);
        tests.push(b.icmp(IntCC::Eq, asked, none));
    }
    let holds = emit::all(b, &tests);
    b.guard(holds, miss);
    (birth, then)
}

pub(super) struct Empty {
    pub birth: Value,
    pub changes: Value,
    pub closure: Value,
    pub shape: Value,
    pub proto: Value,
}

/// What the empty instance will have, without taking a slot yet. The runtime
/// keeps only images of objects without a table and without fields. They say
/// for how many of those there is room.
pub(super) fn empty(b: &mut FunctionBuilder<'_>, stack: Value, class: Value, asks: bool, fields: u32, now: Option<Value>, miss: Block) -> Empty {
    let (birth, changes) = known(b, stack, class, asks, now, miss);
    let image = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, image)));
    let room = b.load(MemKind::I32, image, (abi::Birth::WORDS + abi::RECORD_ROOM) as i32);
    let needed = b.iconst(Type::I32, i64::from(fields));
    let fits = b.icmp(IntCC::Uge, room, needed);
    b.guard(fits, miss);
    Empty {
        birth, changes,
        closure: b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, init)) + BITS),
        shape: b.load(MemKind::I64, image, (abi::Birth::WORDS + abi::RECORD_SHAPE) as i32),
        proto: b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, proto))),
    }
}

/// The object that is made of a slot that was taken, with `owners` owners. `ends` as in [`fill_record`].
pub(super) fn make(b: &mut FunctionBuilder<'_>, birth: Value, slot: Value, owners: u32, ends: Option<(Value, u32)>) {
    fill_record(b, birth, slot, ends);
    if owners != 1 {
        let owners = b.iconst(Type::I32, i64::from(owners));
        b.store(MemKind::I32, slot, owners, abi::STRONG_OFFSET);
    }
    let proto = b.load(MemKind::I64, birth, field(offset_of!(abi::Birth, proto)));
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    direct::retain(b, reference, proto);
}

const INSTANCE: u32 = super::helpers::INSTANCE;
const INITIALIZER: u32 = super::helpers::INITIALIZER;

/// The helper `(context, registers, to, class)` that puts an instance of the class in register `class` in register `to`
/// and its initializer behind it, both free of references, and answers 1, or 0 with nothing changed. With `asks`
/// also where the initializer asks for the class.
pub(super) fn instance(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, asks: bool) -> Result<FuncRef, String> {
    let sig = Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32], vec![Type::I32]);
    let id = INSTANCE + u32::from(asks);
    build.reference(b, refs, id, sig, |build, sig| {
        let mut f = Function::new(if asks { "instance_of" } else { "instance" }, sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        emit_instance(&mut b, asks);
        b.finish();
        build.module.define_local(id, &f, &[0, 1], &[], 0, true)
    })
}

/// The helper `(context, registers, to, class, name)` that puts the initializer that the class in register `class`
/// itself has under a constant in register `to`, which is free of references, and answers 1. It answers 0 with nothing
/// changed where none is known, and without `asks` where that asks for the class.
pub(super) fn initializer(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, asks: bool) -> Result<FuncRef, String> {
    let sig = Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32], vec![Type::I32]);
    let id = INITIALIZER + u32::from(asks);
    build.reference(b, refs, id, sig, |build, sig| {
        let mut f = Function::new(if asks { "find_any_initializer" } else { "find_initializer" }, sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        emit_initializer(&mut b, asks);
        b.finish();
        build.module.define_local(id, &f, &[0, 1], &[], 0, true)
    })
}

/// The record of the class's own initializer, which without `asks` does not ask for the class, and the count that holds
/// for. The caller still checks which closure is there.
pub(super) fn own_initializer(
    b: &mut FunctionBuilder<'_>, (stack, rules): (Value, Value), class: Value, name: Value, asks: bool, now: Option<Value>, miss: Block,
) -> (Value, Value) {
    let record = found::probe_in(b, stack, rules, class, name, abi::Lookup::OWN, miss);
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, changes)));
    let now = now.unwrap_or_else(|| changes(b, stack));
    let mut may = b.icmp(IntCC::Eq, now, then);
    if !asks {
        let packed = b.load(MemKind::I64, record, field(offset_of!(abi::Lookup, proto)));
        let (bit, zero) = (b.iconst(Type::I64, abi::Lookup::ASKS as i64), b.iconst(Type::I64, 0));
        let wants = b.binary(Bin::Band, packed, bit);
        let none = b.icmp(IntCC::Eq, wants, zero);
        may = emit::all(b, &[may, none]);
    }
    b.guard(may, miss);
    (record, then)
}

fn emit_initializer(b: &mut FunctionBuilder<'_>, asks: bool) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, to, class, name) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let register = word_at(b, regs, class);
    let class = borrowed::object(b, register, miss);
    let (stack, rules) = found::recorded(b, ctx);
    let (record, _) = own_initializer(b, (stack, rules), class, name, asks, None, miss);
    let to = word_at(b, regs, to);
    let old = b.load(MemKind::I32, to, TAG);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let may = b.icmp(IntCC::Ult, old, reference);
    b.guard(may, miss);
    let value = field(offset_of!(abi::Lookup, value));
    let (head, closure) = (b.load(MemKind::I64, record, value), b.load(MemKind::I64, record, value + BITS));
    found::takes_receiver(b, stack, closure, miss);
    direct::retain(b, reference, closure);
    b.store(MemKind::I64, to, head, 0);
    b.store(MemKind::I64, to, closure, BITS);
    let done = b.iconst(Type::I32, 1);
    b.ret(&[done]);
    b.switch_to_block(miss);
    let missed = b.iconst(Type::I32, 0);
    b.ret(&[missed]);
}

fn emit_instance(b: &mut FunctionBuilder<'_>, asks: bool) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, to, class) = (p[0], p[1], p[2], p[3]);
    let miss = b.create_block();
    let stack = b.load(MemKind::I64, ctx, 0);
    let register = word_at(b, regs, class);
    let class = borrowed::object(b, register, miss);
    let (birth, _) = known(b, stack, class, asks, None, miss);
    let first = word_at(b, regs, to);
    let init = field(offset_of!(abi::Birth, init));
    let (head, closure) = (b.load(MemKind::I64, birth, init), b.load(MemKind::I64, birth, init + BITS));
    found::takes_receiver(b, stack, closure, miss);
    let (none, reference) = (b.iconst(Type::I32, 0), b.iconst(Type::I32, i64::from(abi::REF)));
    let behind = abi::WORD_BYTES as i32;
    let (one, two) = (b.load(MemKind::I32, first, TAG), b.load(MemKind::I32, first, behind + TAG));
    let tests = [b.icmp(IntCC::Ult, one, reference), b.icmp(IntCC::Ult, two, reference)];
    let may = emit::all(b, &tests);
    b.guard(may, miss);
    let slot = take(b, birth, miss);
    make(b, birth, slot, 1, None);
    put_object(b, first, slot);
    direct::retain(b, reference, closure);
    b.store(MemKind::I64, first, head, behind);
    b.store(MemKind::I64, first, closure, behind + BITS);
    let made = b.iconst(Type::I32, 1);
    b.ret(&[made]);
    b.switch_to_block(miss);
    b.ret(&[none]);
}

/// Begin the construction of the class in register `a`, which the instance replaces. Gives the address of the body
/// to run, whose activation is on top then. Control goes to `miss` with nothing changed otherwise.
pub(super) fn construct(b: &mut FunctionBuilder<'_>, at: &At, miss: Block) -> Value {
    let register = word_at(b, at.regs, at.a);
    let class = borrowed::object(b, register, miss);
    let (birth, _) = known(b, at.stack, class, true, None, miss);
    let which = b.load(MemKind::I64U32, birth, field(offset_of!(abi::Birth, unit)));
    let (callee, next) = fits(b, at, which, miss);
    let slot = take(b, birth, miss);

    // From here on nothing fails. The object belongs to register `a` and to that of the activation.
    make(b, birth, slot, 2, None);
    let zero = b.iconst(Type::I64, 0);
    // The class goes from the register to the activation, or loses that owner: the record is another one.
    let [free, pushed] = std::array::from_fn(|_| b.create_block());
    let (target, bits) = (b.append_block_param(pushed, Type::I64), b.append_block_param(pushed, Type::I64));
    let head = b.load(MemKind::I64, register, 0);
    let asks = b.load(MemKind::I32, birth, field(offset_of!(abi::Birth, asks)));
    b.brif(asks, pushed, &[head, class], free, &[]);
    b.switch_to_block(free);
    let owners = b.load(MemKind::I32, class, abi::STRONG_OFFSET);
    let sticky = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
    let counts = b.icmp(IntCC::Ne, owners, sticky);
    let fewer = b.binary(Bin::Isub, owners, counts);
    b.store(MemKind::I32, class, fewer, abi::STRONG_OFFSET);
    b.jump(pushed, &[zero, zero]);
    b.switch_to_block(pushed);
    let init = field(offset_of!(abi::Birth, init));
    let closure = (b.load(MemKind::I64, birth, init), b.load(MemKind::I64, birth, init + BITS));
    push(b, at, next, which, closure, (target, bits), slot);
    put_object(b, register, slot);
    b.load(MemKind::I64, callee, field(offset_of!(abi::Callee, body)))
}

/// Begin to run the initializer that a class itself has under the constant `name` on the object in register `a`. The
/// registers of that class and of the one that is constructed are the halves of `classes`. As [`construct`].
pub(super) fn initialize(b: &mut FunctionBuilder<'_>, ctx: Value, at: &At, classes: Value, name: Value, miss: Block) -> Value {
    let (low, half) = (b.iconst(Type::I32, 0xffff), b.iconst(Type::I32, 16));
    let (own, constructed) = (b.binary(Bin::Band, classes, low), b.binary(Bin::Ushr, classes, half));
    let own = word_at(b, at.regs, own);
    let class = borrowed::object(b, own, miss);
    let (stack, record) = found::probe(b, ctx, class, name, abi::Lookup::OWN, miss);
    let then = b.load(MemKind::I32, record, field(offset_of!(abi::Lookup, changes)));
    let holds = unchanged(b, stack, then);
    b.guard(holds, miss);
    let register = word_at(b, at.regs, at.a);
    let object = borrowed::object(b, register, miss);
    let proto = field(offset_of!(abi::Lookup, proto));
    let which = b.load(MemKind::I64U32, record, proto);
    let packed = b.load(MemKind::I64, record, proto);
    let (callee, next) = fits(b, at, which, miss);

    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    direct::retain(b, reference, object);
    let [asks, pushed] = std::array::from_fn(|_| b.create_block());
    let (target, bits) = (b.append_block_param(pushed, Type::I64), b.append_block_param(pushed, Type::I64));
    let (zero, bit) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, abi::Lookup::ASKS as i64));
    let asked = b.binary(Bin::Band, packed, bit);
    let asked = b.icmp(IntCC::Ne, asked, zero);
    b.brif(asked, asks, &[], pushed, &[zero, zero]);
    b.switch_to_block(asks);
    let from = word_at(b, at.regs, constructed);
    let (tag, head, owner) = (borrowed::tag(b, from), b.load(MemKind::I64, from, 0), b.load(MemKind::I64, from, BITS));
    direct::retain(b, tag, owner);
    b.jump(pushed, &[head, owner]);
    b.switch_to_block(pushed);
    let value = field(offset_of!(abi::Lookup, value));
    let closure = (b.load(MemKind::I64, record, value), b.load(MemKind::I64, record, value + BITS));
    push(b, at, next, which, closure, (target, bits), object);
    b.load(MemKind::I64, callee, field(offset_of!(abi::Callee, body)))
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv};

    const STACK: usize = 64;
    const COUNTER: usize = 320;
    const REGS: usize = 384;
    const CLASS: usize = 512;
    const INIT: usize = 576;
    const PROTO: usize = 640;
    const TEXT: usize = 704;
    const HEAP: usize = 768;
    const CALLEES: usize = 832;
    const FRAMES: usize = 960;
    const CELLS: usize = 1152;
    const IMAGE: usize = 1408;
    const WORDS: usize = IMAGE + abi::Birth::WORDS as usize;
    const SLOT: usize = 1792;
    const BIRTHS: usize = 2048;
    const LOOKUPS: usize = BIRTHS + abi::Birth::COUNT as usize * size_of::<abi::Birth>();
    const END: usize = LOOKUPS + 64;
    const BODY: u64 = 0xb0d1;
    const NAME: u32 = 9;

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn birth() -> usize { BIRTHS + abi::Birth::index(CLASS as u64) as usize * size_of::<abi::Birth>() }

    /// The class in register 0, a text in register 1 and an object in register 2, function 1 for the initializer, and
    /// one free slot.
    fn memory(asks: bool) -> Vec<u8> {
        let mut m = vec![0; END];
        put(&mut m, 0, STACK as u64);
        for (offset, value) in [
            (offset_of!(abi::CallStack, cells), CELLS as u64), (offset_of!(abi::CallStack, top), 2), (offset_of!(abi::CallStack, end), 10),
            (offset_of!(abi::CallStack, frames), FRAMES as u64), (offset_of!(abi::CallStack, depth), 1), (offset_of!(abi::CallStack, room), 2),
            (offset_of!(abi::CallStack, changes), COUNTER as u64), (offset_of!(abi::CallStack, callees), CALLEES as u64),
            (offset_of!(abi::CallStack, births), BIRTHS as u64), (offset_of!(abi::CallStack, lookups), LOOKUPS as u64),
        ] { put(&mut m, STACK + offset, value); }
        put32(&mut m, COUNTER, 5);
        for (r, tag, bits) in [(0, abi::REF, CLASS), (1, abi::TEXT, TEXT), (2, abi::REF, PROTO)] {
            put32(&mut m, REGS + r * 16, tag);
            put(&mut m, REGS + r * 16 + 8, bits as u64);
        }
        for at in [CLASS, INIT, PROTO, TEXT] { put32(&mut m, at, 3); }
        let callee = CALLEES + size_of::<abi::Callee>();
        put(&mut m, callee + offset_of!(abi::Callee, body), BODY);
        put32(&mut m, callee + offset_of!(abi::Callee, size), 8);
        put32(&mut m, callee + offset_of!(abi::Callee, least), 1);
        put32(&mut m, callee + offset_of!(abi::Callee, span), 1);
        // The heap: what is left, what is due, the first free slot, the marks and their bits.
        for (n, value) in [7, 9, SLOT as u64, HEAP as u64 + 48, 7].into_iter().enumerate() { put(&mut m, HEAP + n * 8, value); }
        put(&mut m, SLOT + 8, 0x77);
        // The words of the image count up behind its one owner. Its last one says that there is room for one field.
        for n in 1..abi::Birth::HEAD as usize { put(&mut m, WORDS + n * 8, n as u64 + 100); }
        put(&mut m, WORDS, 1 | 1 << 32);
        put32(&mut m, WORDS + abi::RECORD_ROOM as usize, 1);
        let b = birth();
        for (offset, value) in [
            (offset_of!(abi::Birth, class), CLASS), (offset_of!(abi::Birth, proto), PROTO), (offset_of!(abi::Birth, image), IMAGE),
            (offset_of!(abi::Birth, left), HEAP), (offset_of!(abi::Birth, due), HEAP + 8), (offset_of!(abi::Birth, free), HEAP + 16),
            (offset_of!(abi::Birth, marks), HEAP + 24), (offset_of!(abi::Birth, mark_bits), HEAP + 32), (offset_of!(abi::Birth, most), 3),
        ] { put(&mut m, b + offset, value as u64); }
        for (offset, value) in [
            (offset_of!(abi::Birth, init), abi::REF), (offset_of!(abi::Birth, changes), 5), (offset_of!(abi::Birth, unit), 1),
            (offset_of!(abi::Birth, asks), u32::from(asks)), (offset_of!(abi::Birth, line), 8),
        ] { put32(&mut m, b + offset, value); }
        put(&mut m, b + offset_of!(abi::Birth, init) + 8, INIT as u64);
        put(&mut m, LOOKUPS + offset_of!(abi::Lookup, shape), CLASS as u64);
        put(&mut m, LOOKUPS + offset_of!(abi::Lookup, key), abi::Lookup::key(NAME, 0) | abi::Lookup::OWN);
        put(&mut m, LOOKUPS + offset_of!(abi::Lookup, proto), 1 | if asks { abi::Lookup::ASKS } else { 0 });
        put32(&mut m, LOOKUPS + offset_of!(abi::Lookup, changes), 5);
        put32(&mut m, LOOKUPS + offset_of!(abi::Lookup, value), abi::REF);
        put(&mut m, LOOKUPS + offset_of!(abi::Lookup, value) + 8, INIT as u64);
        m
    }

    /// What `construct` of register 0, or `initialize` of register `a`, gives with one argument, zero for a miss.
    fn begin(mem: Vec<u8>, on: Option<u32>) -> (u64, Vec<u8>) {
        let mut f = Function::new("begin", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let ctx = b.block_params(entry)[0];
        let miss = b.create_block();
        let stack = b.load(MemKind::I64, ctx, 0);
        let (regs, a) = (b.iconst(Type::I64, REGS as i64), b.iconst(Type::I32, i64::from(on.unwrap_or(0))));
        let top = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, top)));
        let depth = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, depth)));
        let at = At { stack, regs, a, top, depth, count: u32::from(on.is_none()) };
        let body = if on.is_some() {
            let (classes, name) = (b.iconst(Type::I32, 0), b.iconst(Type::I32, i64::from(NAME)));
            initialize(&mut b, ctx, &at, classes, name, miss)
        } else { construct(&mut b, &at, miss) };
        b.ret(&[body]);
        b.switch_to_block(miss);
        let none = b.iconst(Type::I64, 0);
        b.ret(&[none]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0]).unwrap()[0];
        (result, env.mem)
    }

    fn frame(m: &[u8]) -> [u32; 4] {
        let at = FRAMES + size_of::<abi::Frame>();
        [offset_of!(abi::Frame, base), offset_of!(abi::Frame, given), offset_of!(abi::Frame, info), offset_of!(abi::Frame, target)].map(|o| get32(m, at + o))
    }

    #[test]
    fn an_instance_is_its_image_and_its_initializer_is_entered() {
        for asks in [false, true] {
            let (body, m) = begin(memory(asks), None);
            assert_eq!(body, BODY);
            // The slot is no longer free, and the heap knows of the object.
            assert_eq!((get(&m, HEAP), get(&m, HEAP + 16), m[HEAP + 48 + (SLOT >> 8 & 7)]), (6, 0x77, 1));
            assert_eq!((get32(&m, SLOT), get(&m, SLOT + 8)), (2, 101));
            assert_eq!([abi::RECORD_ROOM, abi::RECORD_FIELDS].map(|at| get32(&m, SLOT + at as usize)), [1, 0]);
            assert_eq!((get32(&m, REGS), get(&m, REGS + 8)), (abi::REF, SLOT as u64));
            assert_eq!((get32(&m, CELLS + 32), get(&m, CELLS + 40)), (abi::REF, SLOT as u64));
            assert_eq!((get32(&m, CELLS + 48), get(&m, CELLS + 56)), (abi::TEXT, TEXT as u64));
            assert_eq!([CLASS, INIT, PROTO, TEXT].map(|at| get32(&m, at)), [if asks { 3 } else { 2 }, 4, 4, 4]);
            assert_eq!(frame(&m), [2, 2, 1, if asks { abi::REF } else { 0 }]);
            assert_eq!((get(&m, STACK + offset_of!(abi::CallStack, depth)), get(&m, STACK + offset_of!(abi::CallStack, top))), (2, 10));
        }
    }

    #[test]
    fn an_initializer_is_entered_on_an_object_there_is() {
        for asks in [false, true] {
            let (body, m) = begin(memory(asks), Some(2));
            assert_eq!(body, BODY);
            assert_eq!((get32(&m, CELLS + 32), get(&m, CELLS + 40)), (abi::REF, PROTO as u64));
            assert_eq!([CLASS, INIT, PROTO, TEXT].map(|at| get32(&m, at)), [if asks { 4 } else { 3 }, 4, 4, 3]);
            assert_eq!(frame(&m), [2, 1, 1, if asks { abi::REF } else { 0 }]);
            assert_eq!(get(&m, HEAP), 7);
        }
    }

    /// What [`emit_instance`] answers for the class in register 0, with registers 4 and 5 for what it gives.
    fn made(mem: Vec<u8>, asks: bool) -> (u64, Vec<u8>) {
        let mut f = Function::new("instance", Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        emit_instance(&mut b, asks);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem };
        let result = run(&f, &mut env, &[0, REGS as u64, 4, 0]).unwrap()[0];
        (result, env.mem)
    }

    /// [`memory`] where the initializer is a plain closure of function 1, which takes a receiver.
    fn callable(asks: bool) -> Vec<u8> {
        const VIEW: usize = 80;
        let mut m = memory(asks);
        put32(&mut m, CALLEES + size_of::<abi::Callee>() + offset_of!(abi::Callee, passes), 1);
        let view = m.len();
        m.resize(view + size_of::<abi::Direct>().max(VIEW), 0);
        put(&mut m, INIT + abi::VIEW_OFFSET as usize, view as u64);
        put(&mut m, view + offset_of!(abi::Direct, length), abi::closure_marker(1, 0));
        m
    }

    #[test]
    fn the_initializer_and_room_are_checked_before_taking_a_slot_for_the_final_shape() {
        let mut f = Function::new("empty", Signature::new(vec![Type::I64, Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (stack, class) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let miss = b.create_block();
        let e = empty(&mut b, stack, class, false, 1, None, miss);
        borrowed::closure(&mut b, e.closure, 1, 0, miss);
        let slot = take(&mut b, e.birth, miss);
        let shape = b.iconst(Type::I64, 0x9000);
        make(&mut b, e.birth, slot, 1, Some((shape, 1)));
        b.ret(&[e.shape]);
        b.switch_to_block(miss);
        let none = b.iconst(Type::I64, 0);
        b.ret(&[none]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let result = |m: Vec<u8>| {
            let mut env = BufferEnv { mem: m.clone() };
            let answer = run(&f, &mut env, &[STACK as u64, CLASS as u64]).unwrap()[0];
            if answer == 0 {
                assert_eq!(env.mem, m);
            } else {
                assert_eq!(get(&env.mem, SLOT + abi::RECORD_SHAPE as usize), 0x9000);
                assert_eq!(get(&env.mem, SLOT + abi::RECORD_COUNT as usize), 1 | 1 << 32);
                assert_eq!(get32(&env.mem, INIT), get32(&m, INIT));
                assert_eq!(get32(&env.mem, PROTO), get32(&m, PROTO) + 1);
            }
            answer
        };
        let m = callable(false);
        assert_eq!(result(m.clone()), get(&m, WORDS + abi::RECORD_SHAPE as usize));
        assert_eq!(result(callable(true)), 0);
        for (at, value) in [
            (COUNTER, 6), (COUNTER, u32::MAX), (birth() + offset_of!(abi::Birth, class), 0),
            (WORDS + abi::RECORD_ROOM as usize, 0),
        ] {
            let mut changed = m.clone();
            put32(&mut changed, at, value);
            assert_eq!(result(changed), 0);
        }
        let mut changed = m;
        let view = get(&changed, INIT + abi::VIEW_OFFSET as usize) as usize;
        put(&mut changed, view + offset_of!(abi::Direct, length), abi::closure_marker(2, 0));
        assert_eq!(result(changed), 0);
    }

    #[test]
    fn replacing_the_last_instance_takes_a_slot_on_every_warm_trip() {
        use crate::ir::{classes::initialization::{Field, Initialization, Start, Value as Source}, Const};
        use lumen_codegen::{interp::Env, ExtFunc, Type::{I32, I64}};
        use super::super::body::words;

        const OTHER: usize = SLOT + 128;
        const RESULT: usize = REGS + 4 * 16;
        struct Heap { data: BufferEnv, takes: usize, releases: usize, change: bool }
        impl Env for Heap {
            fn load(&mut self, a: u64, n: u32) -> u64 { self.data.load(a, n) }
            fn store(&mut self, a: u64, n: u32, v: u64) {
                if a == (HEAP + 16) as u64 { self.takes += 1; }
                self.data.store(a, n, v);
            }
            fn call(&mut self, _: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
                assert_eq!(args[2], 4);
                self.releases += 1;
                let m = &mut self.data.mem;
                let old = get(m, RESULT + 8) as usize;
                let new = if old == OTHER { SLOT } else { OTHER };
                assert_eq!(get32(m, old), 1);
                assert_eq!(get(m, new + abi::RECORD_SHAPE as usize), 0x9000);
                assert_eq!(get(m, new + abi::RECORD_FIELDS as usize + 8), self.takes as u64);
                // A last-owner callback can change the class now. The
                // current field must be complete, the next guard must miss.
                if self.change { put32(m, COUNTER, 6); }
                put(m, old + abi::VIEW_OFFSET as usize, 0);
                put(m, HEAP + 16, old as u64);
                put(m, HEAP, 7);
                put32(m, PROTO, 3);
                put(m, RESULT, 0);
                put(m, RESULT + 8, 0);
                Ok(vec![0])
            }
            fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
        }

        let plan = Initialization {
            start: Start::New { asks: false }, class: 0, object: 4, init: 5, function: 1, parents: vec![], steps: false,
            fields: vec![Field { pc: 3, name: Const::text("value"), value: Source::Input(3) }],
            scratch: vec![6], kept: vec![], next: 4,
        };
        let mut f = Function::new("replace", Signature::new(vec![I64], vec![I64]));
        let clear = f.import_function(Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]), 7);
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let value = b.block_params(entry)[0];
        let miss = b.create_block();
        let regs = b.iconst(I64, REGS as i64);
        let stack = b.iconst(I64, STACK as i64);
        let class = b.iconst(I64, CLASS as i64);
        let e = empty(&mut b, stack, class, false, 1, None, miss);
        borrowed::closure(&mut b, e.closure, 1, 0, miss);
        words::guard_unowned(&mut b, regs, plan.scratch_owners(|_| false), miss);
        let slot = take(&mut b, e.birth, miss);
        let shape = b.iconst(I64, 0x9000);
        make(&mut b, e.birth, slot, 1, Some((shape, 1)));
        let tag = b.iconst(I64, i64::from(abi::INT));
        b.store(MemKind::I64, slot, tag, abi::RECORD_FIELDS as i32);
        b.store(MemKind::I64, slot, value, abi::RECORD_FIELDS as i32 + BITS);
        let result = b.iconst(I64, RESULT as i64);
        let index = b.iconst(I32, plan.object as i64);
        let zero = b.iconst(I64, 0);
        direct::release(&mut b, clear, zero, regs, index, result);
        put_object(&mut b, result, slot);
        b.ret(&[slot]);
        b.switch_to_block(miss);
        let none = b.iconst(I64, 0);
        b.ret(&[none]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        // Trip one installed the image and left its result in the register.
        let mut mem = callable(false);
        put32(&mut mem, OTHER, 1);
        put32(&mut mem, RESULT, abi::REF);
        put(&mut mem, RESULT + 8, OTHER as u64);
        put32(&mut mem, RESULT + 16, abi::REF);
        put(&mut mem, RESULT + 24, INIT as u64);
        let mut heap = Heap { data: BufferEnv { mem }, takes: 0, releases: 0, change: false };
        // Even with a value already in a machine register, a due
        // collection or an empty list must miss before touching owners.
        for (at, stop) in [(HEAP, 1), (HEAP + 16, 0)] {
            let saved = get(&heap.data.mem, at);
            put(&mut heap.data.mem, at, stop);
            let before = heap.data.mem.clone();
            assert_eq!(run(&f, &mut heap, &[42]).unwrap(), [0]);
            assert_eq!(heap.data.mem, before);
            assert_eq!((heap.takes, heap.releases), (0, 0));
            put(&mut heap.data.mem, at, saved);
        }
        for trip in 2..=9 {
            heap.change = trip == 9;
            let slot = run(&f, &mut heap, &[trip - 1]).unwrap()[0];
            assert_ne!(slot, 0);
            assert_eq!(slot, get(&heap.data.mem, RESULT + 8));
            assert_eq!((heap.takes, heap.releases), ((trip - 1) as usize, (trip - 1) as usize));
        }
        assert_eq!(run(&f, &mut heap, &[9]).unwrap(), [0]);
        assert_eq!((heap.takes, heap.releases), (8, 8));
    }

    #[test]
    fn an_instance_comes_with_its_initializer_and_nothing_is_entered() {
        let before = callable(false);
        let (yes, m) = made(before.clone(), false);
        assert_eq!(yes, 1);
        assert_eq!((get32(&m, REGS + 64), get(&m, REGS + 72)), (abi::REF, SLOT as u64));
        assert_eq!((get32(&m, REGS + 80), get(&m, REGS + 88)), (abi::REF, INIT as u64));
        assert_eq!([SLOT, CLASS, INIT, PROTO].map(|at| get32(&m, at)), [1, 3, 4, 4]);
        assert_eq!(m[STACK..COUNTER], before[STACK..COUNTER]);
        let changes = [
            (COUNTER, 6), (REGS, abi::INT), (REGS + 64, abi::REF), (REGS + 80, abi::TEXT), (HEAP + 16, 0),
            (CALLEES + size_of::<abi::Callee>() + offset_of!(abi::Callee, passes), 0), (birth() + offset_of!(abi::Birth, asks), 1),
        ];
        for (at, value) in changes {
            let mut m = callable(false);
            put32(&mut m, at, value);
            assert_eq!(made(m.clone(), false), (0, m), "{at}");
        }
        assert_eq!(made(callable(true), true).0, 1);
    }

    #[test]
    fn the_own_initializer_of_a_parent_must_match_the_birth_count() {
        let mut f = Function::new("parent", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let ctx = b.block_params(entry)[0];
        let miss = b.create_block();
        let class = b.iconst(Type::I64, CLASS as i64);
        let name = b.iconst(Type::I32, i64::from(NAME));
        let now = b.iconst(Type::I32, 5);
        let recorded = found::recorded(&mut b, ctx);
        let (found, _) = own_initializer(&mut b, recorded, class, name, false, Some(now), miss);
        b.ret(&[found]);
        b.switch_to_block(miss);
        let zero = b.iconst(Type::I64, 0);
        b.ret(&[zero]);
        b.finish();
        let find = |mem| run(&f, &mut BufferEnv { mem }, &[0]).unwrap()[0];
        let mut m = memory(false);
        assert_eq!(find(m.clone()), LOOKUPS as u64);
        put32(&mut m, LOOKUPS + offset_of!(abi::Lookup, changes), 6);
        assert_eq!(find(m), 0);
    }

    #[test]
    fn the_initializer_of_a_class_is_given_unless_nobody_tells_it_the_class_it_asks_for() {
        let find = |mem: Vec<u8>, told: bool| {
            let mut f = Function::new("find", Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32], vec![Type::I32]));
            let mut b = FunctionBuilder::new(&mut f);
            emit_initializer(&mut b, told);
            b.finish();
            lumen_codegen::verify::verify(&f).unwrap();
            let mut env = BufferEnv { mem };
            let result = run(&f, &mut env, &[0, REGS as u64, 4, 0, u64::from(NAME)]).unwrap()[0];
            (result, env.mem)
        };
        for (asks, told) in [(false, false), (false, true), (true, true)] {
            let (yes, m) = find(callable(asks), told);
            assert_eq!((yes, get32(&m, REGS + 64), get(&m, REGS + 72), get32(&m, INIT)), (1, abi::REF, INIT as u64, 4));
        }
        let asks = callable(true);
        assert_eq!(find(asks.clone(), false), (0, asks));
        for (at, value) in [(COUNTER, 6), (REGS, abi::INT), (REGS + 64, abi::REF), (LOOKUPS + offset_of!(abi::Lookup, shape), 1)] {
            let mut m = callable(false);
            put32(&mut m, at, value);
            assert_eq!(find(m.clone(), false), (0, m), "{at}");
        }
    }

    #[test]
    fn what_does_not_hold_changes_nothing() {
        let b = birth();
        let callee = CALLEES + size_of::<abi::Callee>();
        let both = [
            (COUNTER, 6), (REGS, abi::INT), (STACK + offset_of!(abi::CallStack, end), 9), (STACK + offset_of!(abi::CallStack, room), 1),
            (callee + offset_of!(abi::Callee, least), 3),
        ];
        let made = [
            (STACK + offset_of!(abi::CallStack, births), 0), (b + offset_of!(abi::Birth, class), 0), (REGS + 16, abi::HOLE),
            (HEAP, 1), (HEAP + 16, 0), (b + offset_of!(abi::Birth, most), 2),
        ];
        let there = [(STACK + offset_of!(abi::CallStack, lookups), 0), (LOOKUPS + offset_of!(abi::Lookup, key), 8), (REGS + 32, abi::NUM)];
        for (on, changes) in [(None, both.iter().chain(&made).collect::<Vec<_>>()), (Some(2), both.iter().chain(&there).collect())] {
            for &(at, value) in changes {
                let mut m = memory(true);
                put32(&mut m, at, value);
                assert_eq!(begin(m.clone(), on), (0, m), "{on:?} {at}");
            }
        }
    }
}
