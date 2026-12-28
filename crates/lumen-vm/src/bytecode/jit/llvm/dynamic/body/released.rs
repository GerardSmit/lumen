//! Letting an object go that loses its last owner, without the runtime: one without a table, a list
//! or tuple whose elements lie in its slot, a closure or a cell, that no weak handle knows of. What it holds loses an owner, and what dies with that goes the
//! same way. Then the slot is the next free one of its kind. Where these things lie is in an [`abi::Burial`].
//!
//! Everything else is for [`abi::Service::Clear`], whose place [`release`] takes for all code of a module.
use super::{abi, aot_abi, borrowed, Bin, Block, ConvOp, Function, FunctionBuilder, IntCC, MemKind, Refs, Type, Value};
use super::super::births::word_at;
use super::super::program::Build;
use crate::bytecode::jit::emit;
use lumen_codegen::{FuncRef, Signature};
use std::mem::{offset_of, size_of};

const RELEASE: u32 = super::super::helpers::RELEASE;
const BURY: u32 = super::super::helpers::BURY;
const RELEASE_ANY: u32 = super::super::helpers::RELEASE_ANY;
/// How deep objects that die with others go this way. The runtime takes no native stack for deeper ones.
const DEEPEST: i64 = 24;

fn field(offset: usize) -> i32 { offset as i32 }

/// Clears registers as [`abi::Service::Clear`] does.
pub(in super::super) fn release(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
    build.reference(b, refs, RELEASE, sig, |build, sig| {
        let mut f = Function::new("release", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let any = release_any(build, &mut b, &mut refs)?;
        emit_release(&mut b, any);
        b.finish();
        build.module.define_local(RELEASE, &f, &[0, 1], &[], 0, true)
    })
}

/// [`release`] for what [`emit_release`] does not do, apart so that that needs no native frame.
fn release_any(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I32, I32, I32], vec![I32]);
    build.reference(b, refs, RELEASE_ANY, sig, |build, sig| {
        let mut f = Function::new("release_any", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let clear = build.clear(&mut b, &mut refs)?;
        let bury = bury(build, &mut b, &mut refs)?;
        emit_release_any(&mut b, clear, bury);
        b.finish();
        build.module.define_local(RELEASE_ANY, &f, &[0, 1], &[], 0, true)
    })
}

/// `(context, registers, register, object, depth)`. The object has one owner, which goes. Answers 1, or 0 with nothing
/// changed. The register is used on the way and holds nothing after that.
fn bury(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs) -> Result<FuncRef, String> {
    use Type::{I32, I64};
    let sig = Signature::new(vec![I64, I64, I32, I64, I32], vec![I32]);
    build.reference(b, refs, BURY, sig, |build, sig| {
        let mut f = Function::new("bury", sig.clone());
        let mut b = FunctionBuilder::new(&mut f);
        let mut refs = Refs::new();
        let clear = build.clear(&mut b, &mut refs)?;
        // It is declared by now, so this is only the reference to itself.
        let again = bury(build, &mut b, &mut refs)?;
        emit_bury(&mut b, clear, again);
        b.finish();
        build.module.define_local(BURY, &f, &[0, 1], &[], 0, true)
    })
}

/// One register whose plain object or list dies where others like it wait (see [`abi::Spares`]), while its fields or
/// elements own nothing. Everything else is for `any`.
fn emit_release(b: &mut FunctionBuilder<'_>, any: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, index, more) = (p[0], p[1], p[2], p[3]);
    let other = b.create_block();
    let zero = b.iconst(Type::I32, 0);
    let cell = word_at(b, regs, index);
    let tag = b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let tests = [b.icmp(IntCC::Eq, more, zero), b.icmp(IntCC::Eq, tag, reference)];
    let one = emit::all(b, &tests);
    b.guard(one, other);
    let object = b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
    alone(b, object, other);
    let [record, list, dying] = std::array::from_fn(|_| b.create_block());
    let own = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let none = b.iconst(Type::I64, 0);
    let fielded = b.icmp(IntCC::Ne, own, none);
    b.brif(fielded, record, &[], list, &[]);
    let r = Record::passed(b, object, dying);
    b.switch_to_block(record);
    Record::of(b, object, own, other).pass(b, dying);
    b.switch_to_block(list);
    let stack = b.load(MemKind::I64, ctx, 0);
    Record::list(b, stack, object, other).pass(b, dying);
    b.switch_to_block(dying);
    let count = r.room(b, other);
    each(b, r.start, r.fields, |b, word| {
        let tag = b.load(MemKind::I32, word, abi::TAG_OFFSET as i32);
        let plain = b.icmp(IntCC::Ult, tag, reference);
        b.guard(plain, other);
    });
    r.leave(b);
    r.wait(b, count);
    empty(b, cell);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
    b.switch_to_block(other);
    let status = b.call_fn(any, &p)[0];
    b.ret(&[status]);
}

fn emit_release_any(b: &mut FunctionBuilder<'_>, clear: FuncRef, bury: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, index, more) = (p[0], p[1], p[2], p[3]);
    let other = b.create_block();
    let zero = b.iconst(Type::I32, 0);
    let one = b.icmp(IntCC::Eq, more, zero);
    b.guard(one, other);
    let cell = word_at(b, regs, index);
    let tag = b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let object = b.icmp(IntCC::Eq, tag, reference);
    b.guard(object, other);
    let bits = b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
    let gone = b.call_fn(bury, &[ctx, regs, index, bits, zero])[0];
    b.guard(gone, other);
    empty(b, cell);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    b.ret(&[ok]);
    b.switch_to_block(other);
    let status = b.call_fn(clear, &p)[0];
    b.ret(&[status]);
}

fn empty(b: &mut FunctionBuilder<'_>, cell: Value) {
    let nil = b.iconst(Type::I64, 0);
    b.store(MemKind::I64, cell, nil, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, cell, nil, abi::BITS_OFFSET as i32);
}

/// The word at the address `base` plus what the descriptor says at `offset`.
pub(super) fn at(b: &mut FunctionBuilder<'_>, burial: Value, base: Value, offset: usize) -> Value {
    let delta = b.load(MemKind::I64U32, burial, field(offset));
    b.binary(Bin::Iadd, base, delta)
}

/// Go on where the word at the address `at` is zero.
pub(super) fn nothing(b: &mut FunctionBuilder<'_>, at: Value, miss: Block) {
    let (held, zero) = (b.load(MemKind::I64, at, 0), b.iconst(Type::I64, 0));
    let none = b.icmp(IntCC::Eq, held, zero);
    b.guard(none, miss);
}

fn emit_bury(b: &mut FunctionBuilder<'_>, clear: FuncRef, again: FuncRef) {
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, index, object, depth) = (p[0], p[1], p[2], p[3], p[4]);
    let miss = b.create_block();
    let zero = b.iconst(Type::I64, 0);
    let one = b.iconst(Type::I64, 1);
    let stack = b.load(MemKind::I64, ctx, 0);
    let burial = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, burial)));
    let any = b.icmp(IntCC::Ne, burial, zero);
    b.guard(any, miss);
    alone(b, object, miss);

    // The address and the number of the words it holds next to each other, the address of another one or zero, and the
    // object it inherits from, which is one for none.
    let [record, other, cell, whole, list, function, held] = std::array::from_fn(|_| b.create_block());
    let first = b.append_block_param(held, Type::I64);
    let count = b.append_block_param(held, Type::I64);
    let extra = b.append_block_param(held, Type::I64);
    let above = b.append_block_param(held, Type::I64);
    let view = b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32);
    let own = b.load(MemKind::I64, object, abi::RECORD_SHAPE as i32);
    let is_record = b.icmp(IntCC::Ne, own, zero);
    b.brif(is_record, record, &[], other, &[]);

    b.switch_to_block(record);
    let r = Record::of(b, object, own, miss);
    let deeper = Deeper { ctx, regs, index, depth, clear, again };
    emit_wait(b, &deeper, &r, miss);
    b.jump(held, &[r.start, r.fields, zero, r.proto]);

    b.switch_to_block(other);
    let odd = b.binary(Bin::Band, view, one);
    let is_cell = b.icmp(IntCC::Ne, odd, zero);
    b.brif(is_cell, cell, &[], whole, &[]);
    b.switch_to_block(cell);
    let start = b.binary(Bin::Isub, view, one);
    b.jump(held, &[start, one, zero, one]);

    b.switch_to_block(whole);
    let owned = b.create_block();
    let r = Record::list(b, stack, object, owned);
    emit_wait(b, &deeper, &r, miss);
    b.jump(held, &[r.start, r.fields, zero, one]);

    // A list or tuple with nothing but its elements, which has no prototype then.
    b.switch_to_block(owned);
    let shape = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, shape)));
    let [bare, fixed] = [abi::LIST, abi::TUPLE].map(|kind| b.iconst(Type::I64, abi::library_shape(kind, true, false) as i64));
    let (bare, fixed) = (b.icmp(IntCC::Eq, shape, bare), b.icmp(IntCC::Eq, shape, fixed));
    let is_list = b.binary(Bin::Bor, bare, fixed);
    b.brif(is_list, list, &[], function, &[]);
    b.switch_to_block(list);
    for offset in [offset_of!(abi::Burial, entries), offset_of!(abi::Burial, rest)] {
        let place = at(b, burial, view, offset);
        nothing(b, place, miss);
    }
    let elements = at(b, burial, view, offset_of!(abi::Burial, elements));
    let room = b.load(MemKind::I64, elements, 0);
    let inside = b.icmp(IntCC::Slt, room, zero);
    b.guard(inside, miss);
    let start = b.load(MemKind::I64, elements, -abi::LIST_CAPACITY_OFFSET);
    let elements = b.load(MemKind::I64, elements, abi::LIST_LENGTH_OFFSET - abi::LIST_CAPACITY_OFFSET);
    b.jump(held, &[start, elements, zero, one]);

    // A closure as written, with its captures behind it.
    b.switch_to_block(function);
    let marker = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, length)));
    let three = b.iconst(Type::I64, 3);
    let low = b.binary(Bin::Band, marker, three);
    let closure = b.icmp(IntCC::Eq, low, three);
    b.guard(closure, miss);
    let place = at(b, burial, view, offset_of!(abi::Burial, extras));
    nothing(b, place, miss);
    let (shift, mask) = (b.iconst(Type::I64, 16), b.iconst(Type::I64, 0xffff));
    let captures = b.binary(Bin::Ushr, marker, shift);
    let captures = b.binary(Bin::Band, captures, mask);
    let start = at(b, burial, view, offset_of!(abi::Burial, captures));
    let data = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, data)));
    let (none, inside) = (b.icmp(IntCC::Eq, captures, zero), b.icmp(IntCC::Eq, data, start));
    let here = b.binary(Bin::Bor, none, inside);
    b.guard(here, miss);
    let properties = at(b, burial, view, offset_of!(abi::Burial, properties));
    b.jump(held, &[start, captures, properties, one]);

    // The heap wants to be asked now and then, and when a chunk gets empty.
    b.switch_to_block(held);
    let names = b.load(MemKind::I64, burial, field(offset_of!(abi::Burial, chunk)));
    let chunk = b.binary(Bin::Band, object, names);
    let list = at(b, burial, chunk, offset_of!(abi::Burial, free));
    let list = b.load(MemKind::I64, list, 0);
    let listed = b.icmp(IntCC::Ne, list, zero);
    b.guard(listed, miss);
    let pushed_at = at(b, burial, list, offset_of!(abi::Burial, pushed));
    let pushed = b.load(MemKind::I64, pushed_at, 0);
    let pushed = b.binary(Bin::Iadd, pushed, one);
    let most = b.load(MemKind::I64U32, burial, field(offset_of!(abi::Burial, most)));
    let below = b.icmp(IntCC::Ult, pushed, most);
    b.guard(below, miss);
    let used_at = at(b, burial, chunk, offset_of!(abi::Burial, used));
    let used = b.load(MemKind::I32, used_at, 0);
    let single = b.iconst(Type::I32, 1);
    let shared = b.icmp(IntCC::Ugt, used, single);
    b.guard(shared, miss);

    // From here on it is dead. The counts are right before anything else dies.
    let dead = b.iconst(Type::I32, 0);
    b.store(MemKind::I32, object, dead, abi::STRONG_OFFSET);
    b.store(MemKind::I64, pushed_at, pushed, 0);
    let used = b.binary(Bin::Isub, used, single);
    b.store(MemKind::I32, used_at, used, 0);
    let left_at = at(b, burial, chunk, offset_of!(abi::Burial, left));
    let left_at = b.load(MemKind::I64, left_at, 0);
    let left = b.load(MemKind::I64, left_at, 0);
    let left = b.binary(Bin::Iadd, left, one);
    b.store(MemKind::I64, left_at, left, 0);

    let [final_word, last, inherited, free] = std::array::from_fn(|_| b.create_block());
    each(b, first, count, |b, word| deeper.release(b, word));
    let has = b.icmp(IntCC::Ne, extra, zero);
    b.brif(has, final_word, &[], last, &[]);
    b.switch_to_block(final_word);
    deeper.release(b, extra);
    b.jump(last, &[]);
    b.switch_to_block(last);
    let inherits = b.icmp(IntCC::Ugt, above, one);
    b.brif(inherits, inherited, &[], free, &[]);
    b.switch_to_block(inherited);
    let head = b.iconst(Type::I64, i64::from(abi::REF));
    deeper.let_go(b, head, above);
    b.jump(free, &[]);

    // A slot without any count is a free one.
    b.switch_to_block(free);
    b.store(MemKind::I64, object, zero, 0);
    let next = b.load(MemKind::I64, list, 0);
    b.store(MemKind::I64, object, next, abi::VIEW_OFFSET as i32);
    b.store(MemKind::I64, list, object, 0);
    let done = b.iconst(Type::I32, 1);
    b.ret(&[done]);
    b.switch_to_block(miss);
    let not = b.iconst(Type::I32, 0);
    b.ret(&[not]);
}

/// Run `body` for the addresses of `count` words from the address `first` on.
fn each(b: &mut FunctionBuilder<'_>, first: Value, count: Value, mut body: impl FnMut(&mut FunctionBuilder<'_>, Value)) {
    let [head, inside, done] = std::array::from_fn(|_| b.create_block());
    let n = b.append_block_param(head, Type::I64);
    let zero = b.iconst(Type::I64, 0);
    b.jump(head, &[zero]);
    b.switch_to_block(head);
    let more = b.icmp(IntCC::Ult, n, count);
    b.brif(more, inside, &[], done, &[]);
    b.switch_to_block(inside);
    let word = b.scaled_addr(first, n, i64::from(abi::WORD_BYTES));
    body(b, word);
    let one = b.iconst(Type::I64, 1);
    let next = b.binary(Bin::Iadd, n, one);
    b.jump(head, &[next]);
    b.switch_to_block(done);
}

/// One owner, only the implicit weak handle, and no borrow.
fn alone(b: &mut FunctionBuilder<'_>, object: Value, miss: Block) {
    let header = b.load(MemKind::I64, object, 0);
    let alone = b.iconst(Type::I64, 1 | 1 << 32);
    let alone = b.icmp(IntCC::Eq, header, alone);
    b.guard(alone, miss);
}

fn kept(offset: usize) -> i32 { abi::Spares::AT + offset as i32 }

/// An object without a table that dies, with the address of its shape and of its first field. Or a list, with what
/// stands for the shape of one (see [`abi::Birth::shape`]).
struct Record { object: Value, shape: Value, proto: Value, start: Value, fields: Value }

impl Record {
    /// The one at the address `object` that `block` gets by [`Record::pass`].
    fn passed(b: &mut FunctionBuilder<'_>, object: Value, block: Block) -> Self {
        let [shape, proto, start, fields] = std::array::from_fn(|_| b.append_block_param(block, Type::I64));
        Self { object, shape, proto, start, fields }
    }

    fn pass(self, b: &mut FunctionBuilder<'_>, block: Block) { b.jump(block, &[self.shape, self.proto, self.start, self.fields]); }

    /// A list that owns nothing but its elements, in its slot, and that anything may be done to.
    fn list(b: &mut FunctionBuilder<'_>, stack: Value, object: Value, other: Block) -> Self {
        let (view, near) = (b.load(MemKind::I64, object, abi::VIEW_OFFSET as i32), b.iconst(Type::I64, i64::from(abi::RECORD_FIELDS)));
        let near = b.binary(Bin::Iadd, object, near);
        let here = b.icmp(IntCC::Eq, view, near);
        b.guard(here, other);
        let plain = b.iconst(Type::I64, abi::library_shape(abi::LIST, true, false) as i64);
        let shape = b.load(MemKind::I64, object, abi::RECORD_FIELDS as i32 + field(offset_of!(abi::Direct, shape)));
        let plain = b.icmp(IntCC::Eq, shape, plain);
        b.guard(plain, other);
        let (entries, rest) = (b.load(MemKind::I64, object, abi::SHORT_ENTRIES as i32), b.load(MemKind::I64, object, abi::SHORT_REST as i32));
        let flags = b.load(MemKind::I32U8, object, abi::SHORT_FLAGS as i32);
        let flags = b.convert(ConvOp::Uext, Type::I64, flags);
        let more = b.binary(Bin::Bor, entries, rest);
        let more = b.binary(Bin::Bor, more, flags);
        let room = b.load(MemKind::I64, object, abi::SHORT_ITEMS as i32 + abi::LIST_CAPACITY_OFFSET);
        let inside = b.iconst(Type::I64, abi::LIST_IN_SLOT as i64);
        let room = b.binary(Bin::Bxor, room, inside);
        let lists = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, lists)));
        let (zero, most) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, i64::from(abi::SHORT_LIST)));
        let tests = [b.icmp(IntCC::Eq, more, zero), b.icmp(IntCC::Ule, room, most), b.icmp(IntCC::Ne, lists, zero)];
        let all = emit::all(b, &tests);
        b.guard(all, other);
        let (at, before) = (b.scaled_addr(lists, room, size_of::<abi::Spares>() as i64), b.iconst(Type::I64, i64::from(abi::Spares::AT)));
        let shape = b.binary(Bin::Isub, at, before);
        let first = b.iconst(Type::I64, i64::from(abi::SHORT_ELEMENTS));
        Self {
            object, shape, proto: b.iconst(Type::I64, 1), start: b.binary(Bin::Iadd, object, first),
            fields: b.load(MemKind::I64, object, abi::SHORT_ITEMS as i32 + abi::LIST_LENGTH_OFFSET),
        }
    }

    /// One without a table owns no more than its prototype and its fields.
    fn of(b: &mut FunctionBuilder<'_>, object: Value, shape: Value, miss: Block) -> Self {
        let (room, none) = (b.load(MemKind::I32, object, abi::RECORD_ROOM as i32), b.iconst(Type::I32, 0));
        let bare = b.icmp(IntCC::Ne, room, none);
        b.guard(bare, miss);
        let fields = b.load(MemKind::I64U32, object, abi::RECORD_COUNT as i32);
        let proto = b.load(MemKind::I64, object, abi::RECORD_PROTO as i32);
        Self { object, shape, proto, start: borrowed::own_fields(b, object).slots, fields }
    }

    /// How many wait, where one more can that is like them.
    fn room(&self, b: &mut FunctionBuilder<'_>, other: Block) -> Value {
        let count = b.load(MemKind::I32, self.shape, kept(offset_of!(abi::Spares, count)));
        let most = b.load(MemKind::I32, self.shape, kept(offset_of!(abi::Spares, most)));
        let theirs = b.load(MemKind::I64, self.shape, kept(offset_of!(abi::Spares, proto)));
        let tests = [b.icmp(IntCC::Ult, count, most), b.icmp(IntCC::Eq, self.proto, theirs)];
        let may = emit::all(b, &tests);
        b.guard(may, other);
        count
    }

    /// It has no owner from now on.
    fn leave(&self, b: &mut FunctionBuilder<'_>) {
        let none = b.iconst(Type::I32, 0);
        b.store(MemKind::I32, self.object, none, abi::STRONG_OFFSET);
    }

    /// It waits behind the `count` others.
    fn wait(&self, b: &mut FunctionBuilder<'_>, count: Value) {
        let list = b.load(MemKind::I64, self.shape, kept(offset_of!(abi::Spares, list)));
        let index = b.convert(ConvOp::Uext, Type::I64, count);
        let place = b.scaled_addr(list, index, 8);
        b.store(MemKind::I64, place, self.object, 0);
        let one = b.iconst(Type::I32, 1);
        let more = b.binary(Bin::Iadd, count, one);
        b.store(MemKind::I32, self.shape, more, kept(offset_of!(abi::Spares, count)));
    }
}

/// Have the object wait to be another one of its shape where there is room (see [`abi::Spares`]), and answer 1. Goes on
/// where there is none, or where it is not like the others there. The runtime has to see the first one of a shape.
fn emit_wait(b: &mut FunctionBuilder<'_>, deeper: &Deeper, r: &Record, miss: Block) {
    let [asked, open, over, other] = std::array::from_fn(|_| b.create_block());
    let (none, one) = (b.iconst(Type::I32, 0), b.iconst(Type::I32, 1));
    let most = b.load(MemKind::I32, r.shape, kept(offset_of!(abi::Spares, most)));
    let known = b.icmp(IntCC::Ne, most, none);
    b.brif(known, asked, &[], miss, &[]);
    b.switch_to_block(asked);
    r.room(b, other);
    // What dies with it can ask the runtime, which must not see it with half of its fields.
    r.leave(b);
    each(b, r.start, r.fields, |b, word| deeper.release(b, word));
    let count = b.load(MemKind::I32, r.shape, kept(offset_of!(abi::Spares, count)));
    let fits = b.icmp(IntCC::Ult, count, most);
    b.brif(fits, open, &[], over, &[]);
    b.switch_to_block(open);
    r.wait(b, count);
    b.ret(&[one]);
    // The others that died with it took the room. It goes as it would have, without fields.
    b.switch_to_block(over);
    each(b, r.start, r.fields, empty);
    b.store(MemKind::I32, r.object, one, abi::STRONG_OFFSET);
    b.jump(other, &[]);
    b.switch_to_block(other);
}

/// How what an object holds goes with it.
struct Deeper { ctx: Value, regs: Value, index: Value, depth: Value, clear: FuncRef, again: FuncRef }

impl Deeper {
    /// The word at the address `word` loses its value, and nothing reads it again.
    fn release(&self, b: &mut FunctionBuilder<'_>, word: Value) {
        let (counted, done) = (b.create_block(), b.create_block());
        let head = b.load(MemKind::I64, word, abi::TAG_OFFSET as i32);
        let tag = b.convert(ConvOp::Wrap, Type::I32, head);
        let reference = b.iconst(Type::I32, i64::from(abi::REF));
        let plain = b.icmp(IntCC::Ult, tag, reference);
        b.brif(plain, done, &[], counted, &[]);
        b.switch_to_block(counted);
        let bits = b.load(MemKind::I64, word, abi::BITS_OFFSET as i32);
        self.let_go(b, head, bits);
        b.jump(done, &[]);
        b.switch_to_block(done);
    }

    /// What the word `(head, bits)` refers to loses an owner.
    fn let_go(&self, b: &mut FunctionBuilder<'_>, head: Value, bits: Value) {
        let [fewer, last, nested, service, done] = std::array::from_fn(|_| b.create_block());
        let tag = b.convert(ConvOp::Wrap, Type::I32, head);
        let reference = b.iconst(Type::I32, i64::from(abi::REF));
        let owners = b.load(MemKind::I32, bits, abi::STRONG_OFFSET);
        let one = b.iconst(Type::I32, 1);
        let dies = b.icmp(IntCC::Eq, owners, one);
        b.brif(dies, last, &[], fewer, &[]);
        b.switch_to_block(fewer);
        let sticky = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
        let counts = b.icmp(IntCC::Ne, owners, sticky);
        let less = b.binary(Bin::Isub, owners, counts);
        b.store(MemKind::I32, bits, less, abi::STRONG_OFFSET);
        b.jump(done, &[]);

        b.switch_to_block(last);
        let deepest = b.iconst(Type::I32, DEEPEST);
        let shallow = b.icmp(IntCC::Ult, self.depth, deepest);
        let object = b.icmp(IntCC::Eq, tag, reference);
        let here = b.binary(Bin::Band, shallow, object);
        b.brif(here, nested, &[], service, &[]);
        b.switch_to_block(nested);
        let depth = b.binary(Bin::Iadd, self.depth, one);
        let gone = b.call_fn(self.again, &[self.ctx, self.regs, self.index, bits, depth])[0];
        b.brif(gone, done, &[], service, &[]);
        // The register that is cleared has room for it.
        b.switch_to_block(service);
        let cell = word_at(b, self.regs, self.index);
        b.store(MemKind::I64, cell, head, abi::TAG_OFFSET as i32);
        b.store(MemKind::I64, cell, bits, abi::BITS_OFFSET as i32);
        let zero = b.iconst(Type::I32, 0);
        b.call_fn(self.clear, &[self.ctx, self.regs, self.index, zero, zero, zero]);
        b.jump(done, &[]);
        b.switch_to_block(done);
    }
}

#[cfg(all(test, target_pointer_width = "64", target_endian = "little"))]
mod tests {
    use super::*;
    use lumen_codegen::{interp::{run, BufferEnv, Env}, ExtFunc};

    const STACK: usize = 64;
    const BURIAL: usize = 512;
    const REGS: usize = 640;
    const LEFT: usize = 704;
    const LIST: usize = 768;
    /// The chunk starts at a power of two, and so do the offsets that name the parts of its header.
    const CHUNK: usize = 4096;
    const FREE: u32 = 0;
    const COUNTED: u32 = 8;
    const USED: u32 = 16;
    const PUSHED: u32 = 8;
    /// Behind the view of a table and of a function.
    const ELEMENTS: u32 = 128;
    const ENTRIES: u32 = 168;
    const REST: u32 = 144;
    const EXTRAS: u32 = 128;
    const PROPERTIES: u32 = 136;
    const CAPTURES: u32 = 152;
    /// A shape whose objects do not wait, one whose do, and the addresses of those.
    const SHAPE: usize = CHUNK + 3584;
    const OPEN: usize = SHAPE + 256;
    const WAITING: usize = 896;
    const CLEAR: u32 = 1;
    const AGAIN: u32 = 2;

    fn sig(params: Vec<Type>) -> Signature { Signature::new(params, vec![Type::I32]) }

    /// Memory whose `again` runs the function itself and whose service notes the word it was to clear.
    struct Heap<'f> { mem: BufferEnv, bury: &'f Function, cleared: Vec<(u32, u64)> }

    impl Env for Heap<'_> {
        fn load(&mut self, addr: u64, bytes: u32) -> u64 { self.mem.load(addr, bytes) }
        fn store(&mut self, addr: u64, bytes: u32, value: u64) { self.mem.store(addr, bytes, value) }
        fn call(&mut self, f: &ExtFunc, _: &Signature, args: &[u64]) -> Result<Vec<u64>, u32> {
            if f.id == AGAIN { let bury = self.bury; return run(bury, self, args); }
            assert_eq!((f.id, args), (CLEAR, &[0, REGS as u64, 1, 0, 0, 0][..]));
            let at = REGS as u64 + 16;
            let word = (self.load(at, 4) as u32, self.load(at + 8, 8));
            self.cleared.push(word);
            self.store(at, 8, 0);
            self.store(at + 8, 8, 0);
            Ok(vec![0])
        }
        fn call_indirect(&mut self, _: &Signature, _: u64, _: &[u64]) -> Result<Vec<u64>, u32> { unreachable!() }
    }

    fn put(m: &mut [u8], at: usize, value: u64) { m[at..at + 8].copy_from_slice(&value.to_le_bytes()); }
    fn put32(m: &mut [u8], at: usize, value: u32) { m[at..at + 4].copy_from_slice(&value.to_le_bytes()); }
    fn get(m: &[u8], at: usize) -> u64 { u64::from_le_bytes(m[at..at + 8].try_into().unwrap()) }
    fn get32(m: &[u8], at: usize) -> u32 { u32::from_le_bytes(m[at..at + 4].try_into().unwrap()) }
    fn slot(n: usize) -> usize { CHUNK + 512 + n * 512 }

    fn memory() -> Vec<u8> {
        let mut m = vec![0; 2 * CHUNK];
        put(&mut m, 0, STACK as u64);
        put(&mut m, STACK + offset_of!(abi::CallStack, burial), BURIAL as u64);
        put(&mut m, BURIAL + offset_of!(abi::Burial, chunk), !(CHUNK as u64 - 1));
        for (offset, value) in [
            (offset_of!(abi::Burial, free), FREE), (offset_of!(abi::Burial, left), COUNTED), (offset_of!(abi::Burial, used), USED),
            (offset_of!(abi::Burial, pushed), PUSHED), (offset_of!(abi::Burial, most), 100),
            (offset_of!(abi::Burial, elements), ELEMENTS), (offset_of!(abi::Burial, entries), ENTRIES), (offset_of!(abi::Burial, rest), REST),
            (offset_of!(abi::Burial, extras), EXTRAS),
            (offset_of!(abi::Burial, properties), PROPERTIES), (offset_of!(abi::Burial, captures), CAPTURES),
        ] { put32(&mut m, BURIAL + offset, value); }
        put(&mut m, CHUNK + FREE as usize, LIST as u64);
        put(&mut m, CHUNK + COUNTED as usize, LEFT as u64);
        put32(&mut m, CHUNK + USED as usize, 9);
        for (shape, most, proto) in [(SHAPE, 1, 0), (OPEN, 2, slot(5) as u64)] {
            let at = shape + abi::Spares::AT as usize;
            put32(&mut m, at + offset_of!(abi::Spares, count), 1);
            put32(&mut m, at + offset_of!(abi::Spares, most), most);
            put(&mut m, at + offset_of!(abi::Spares, proto), proto);
            put(&mut m, at + offset_of!(abi::Spares, list), WAITING as u64);
        }
        put(&mut m, slot(5), 9 | 1 << 32);
        put(&mut m, LIST, 0x77);
        put(&mut m, LEFT, 40);
        m
    }

    fn word(m: &mut [u8], at: usize, tag: u32, bits: u64) { put32(m, at, tag); put(m, at + 8, bits); }

    /// A record in slot `n` with these fields and no prototype.
    fn record(m: &mut [u8], n: usize, fields: &[(u32, u64)]) {
        let at = slot(n);
        put(m, at, 1 | 1 << 32);
        put(m, at + abi::RECORD_SHAPE as usize, SHAPE as u64);
        put(m, at + abi::RECORD_PROTO as usize, 1);
        put32(m, at + abi::RECORD_COUNT as usize, fields.len() as u32);
        put32(m, at + abi::RECORD_ROOM as usize, 8);
        for (i, &(tag, bits)) in fields.iter().enumerate() { word(m, at + abi::RECORD_FIELDS as usize + i * 16, tag, bits); }
    }

    /// What burying the object in slot 0 answers, the memory after that, and what the service was given.
    fn bury(mem: Vec<u8>) -> (u64, Vec<u8>, Vec<(u32, u64)>) {
        use Type::{I32, I64};
        let mut f = Function::new("bury", sig(vec![I64, I64, I32, I64, I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let clear = b.func.import_function(sig(vec![I64, I64, I32, I32, I32, I32]), CLEAR);
        let again = b.func.import_function(sig(vec![I64, I64, I32, I64, I32]), AGAIN);
        emit_bury(&mut b, clear, again);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = Heap { mem: BufferEnv { mem }, bury: &f, cleared: vec![] };
        let gone = run(&f, &mut env, &[0, REGS as u64, 1, slot(0) as u64, 0]).unwrap()[0];
        (gone, env.mem.mem, env.cleared)
    }

    #[test]
    fn a_record_goes_with_what_only_it_holds() {
        let mut m = memory();
        // A number, a record of its own, one with four owners, a text, and the last owner of something else.
        record(&mut m, 0, &[(abi::NUM, 7), (abi::REF, slot(1) as u64), (abi::REF, slot(2) as u64), (abi::TEXT, slot(3) as u64), (abi::REF, slot(4) as u64)]);
        record(&mut m, 1, &[(abi::REF, slot(2) as u64)]);
        put(&mut m, slot(2), 4 | 1 << 32);
        put(&mut m, slot(3), 1);
        put(&mut m, slot(4), 1 | 2 << 32);
        put(&mut m, slot(0) + abi::RECORD_PROTO as usize, slot(2) as u64);
        let (gone, m, cleared) = bury(m);
        assert_eq!(gone, 1);
        assert_eq!(cleared, [(abi::TEXT, slot(3) as u64), (abi::REF, slot(4) as u64)]);
        assert_eq!(get32(&m, slot(2)), 1, "three owners went");
        // Both slots are free, the outer one first.
        assert_eq!((get(&m, slot(0)), get(&m, slot(1))), (0, 0));
        assert_eq!((get(&m, LIST), get(&m, slot(0) + 8), get(&m, slot(1) + 8)), (slot(0) as u64, slot(1) as u64, 0x77));
        assert_eq!((get(&m, LIST + PUSHED as usize), get32(&m, CHUNK + USED as usize), get(&m, LEFT)), (2, 7, 42));
    }

    /// A [`record`] of the shape whose objects wait, with the prototype that they have.
    fn like_others(m: &mut [u8], n: usize, fields: &[(u32, u64)]) {
        record(m, n, fields);
        put(m, slot(n) + abi::RECORD_SHAPE as usize, OPEN as u64);
        put(m, slot(n) + abi::RECORD_PROTO as usize, slot(5) as u64);
    }

    fn waiting(m: &[u8]) -> u32 { get32(m, OPEN + abi::Spares::AT as usize) }

    #[test]
    fn a_record_waits_with_all_but_its_owner_and_fields() {
        let mut m = memory();
        like_others(&mut m, 0, &[(abi::NUM, 7), (abi::REF, slot(2) as u64)]);
        put(&mut m, slot(2), 4 | 1 << 32);
        let (gone, after, cleared) = bury(m.clone());
        assert_eq!((gone, cleared.len(), waiting(&after), get(&after, WAITING + 8)), (1, 0, 2, slot(0) as u64));
        assert_eq!((get(&after, slot(0)), get32(&after, slot(2))), (1 << 32, 3));
        assert_eq!((get(&after, LIST), get32(&after, CHUNK + USED as usize), get(&after, LEFT)), (0x77, 9, 40), "the heap was not told");
        // One with another prototype goes to the heap.
        put(&mut m, slot(0) + abi::RECORD_PROTO as usize, 1);
        let (gone, after, _) = bury(m);
        assert_eq!((gone, waiting(&after), get(&after, LIST), get32(&after, slot(2))), (1, 1, slot(0) as u64, 3));
    }

    #[test]
    fn a_record_whose_place_another_took_goes_to_the_heap() {
        let mut m = memory();
        like_others(&mut m, 0, &[(abi::REF, slot(1) as u64), (abi::REF, slot(2) as u64)]);
        like_others(&mut m, 1, &[]);
        put(&mut m, slot(2), 4 | 1 << 32);
        let (gone, after, cleared) = bury(m);
        assert_eq!((gone, cleared.len(), waiting(&after), get(&after, WAITING + 8)), (1, 0, 2, slot(1) as u64));
        assert_eq!((get(&after, LIST), get(&after, slot(0)), get32(&after, slot(2))), (slot(0) as u64, 0, 3), "its field lost one owner");
        assert_eq!(get32(&after, slot(5)), 8, "and its prototype");
    }

    /// How often clearing register 1 asks somebody else, and the memory after that.
    fn release_one(mem: Vec<u8>) -> (usize, Vec<u8>) {
        let mut f = Function::new("release", sig(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32, Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let any = b.func.import_function(sig(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32, Type::I32]), CLEAR);
        emit_release(&mut b, any);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = Heap { mem: BufferEnv { mem }, bury: &f, cleared: vec![] };
        assert_eq!(run(&f, &mut env, &[0, REGS as u64, 1, 0, 0, 0]).unwrap(), [0]);
        assert_eq!((env.load(REGS as u64 + 16, 8), env.load(REGS as u64 + 24, 8)), (0, 0));
        (env.cleared.len(), env.mem.mem)
    }

    #[test]
    fn a_record_that_holds_nothing_waits_without_a_call() {
        let mut m = memory();
        like_others(&mut m, 0, &[(abi::NUM, 7), (abi::NIL, 0)]);
        word(&mut m, REGS + 16, abi::REF, slot(0) as u64);
        let (calls, after) = release_one(m.clone());
        assert_eq!((calls, waiting(&after), get(&after, WAITING + 8), get(&after, slot(0))), (0, 2, slot(0) as u64, 1 << 32));
        // What has an owned field, another owner or prototype, no room to wait or a table is left as it is.
        let full = OPEN + abi::Spares::AT as usize + offset_of!(abi::Spares, count);
        for (place, value) in [
            (slot(0) + abi::RECORD_FIELDS as usize + 16, u64::from(abi::REF)), (slot(0), 2 | 1 << 32), (slot(0) + abi::RECORD_PROTO as usize, 1),
            (slot(0) + abi::RECORD_COUNT as usize, 2), (full, 2 | 2 << 32), (slot(0) + abi::RECORD_SHAPE as usize, 0),
        ] {
            let mut m = m.clone();
            put(&mut m, place, value);
            let (calls, after) = release_one(m.clone());
            assert_eq!((calls, get(&after, slot(0)), waiting(&after)), (1, get(&m, slot(0)), waiting(&m)), "{place} {value}");
        }
    }

    /// The places of lists by their room, and a list of such a room in slot 0 with these elements.
    const LISTS: usize = 1024;
    const ROOM: usize = 2;

    fn short_list(m: &mut [u8], elements: &[(u32, u64)]) {
        const { assert!(LISTS + (ROOM + 1) * size_of::<abi::Spares>() <= CHUNK) };
        put(m, STACK + offset_of!(abi::CallStack, lists), LISTS as u64);
        let place = LISTS + ROOM * size_of::<abi::Spares>();
        put32(m, place + offset_of!(abi::Spares, count), 1);
        put32(m, place + offset_of!(abi::Spares, most), 2);
        put(m, place + offset_of!(abi::Spares, proto), 1);
        put(m, place + offset_of!(abi::Spares, list), WAITING as u64);
        let (at, view) = (slot(0), slot(0) + abi::RECORD_FIELDS as usize);
        put(m, at, 1 | 1 << 32);
        put(m, at + abi::VIEW_OFFSET as usize, view as u64);
        put(m, view + offset_of!(abi::Direct, shape), abi::library_shape(abi::LIST, true, false));
        let items = at + abi::SHORT_ITEMS as usize;
        put(m, items, at as u64 + u64::from(abi::SHORT_ELEMENTS));
        put(m, items + abi::LIST_CAPACITY_OFFSET as usize, ROOM as u64 | abi::LIST_IN_SLOT);
        put(m, items + abi::LIST_LENGTH_OFFSET as usize, elements.len() as u64);
        for (i, &(tag, bits)) in elements.iter().enumerate() { word(m, at + abi::SHORT_ELEMENTS as usize + i * 16, tag, bits); }
        put(m, slot(2), 5 | 1 << 32);
    }

    fn lists_waiting(m: &[u8]) -> u32 { get32(m, LISTS + ROOM * size_of::<abi::Spares>()) }

    #[test]
    fn a_short_list_waits_with_others_of_its_room() {
        let mut m = memory();
        // Its last element counts, and what is behind that does not.
        short_list(&mut m, &[(abi::NUM, 7), (abi::REF, slot(2) as u64)]);
        let (gone, after, cleared) = bury(m.clone());
        assert_eq!((gone, cleared.len(), lists_waiting(&after), get(&after, WAITING + 8)), (1, 0, 2, slot(0) as u64));
        assert_eq!((get(&after, slot(0)), get32(&after, slot(2)), get(&after, LIST)), (1 << 32, 4, 0x77));
        let mut fewer = m.clone();
        put(&mut fewer, slot(0) + (abi::SHORT_ITEMS as i32 + abi::LIST_LENGTH_OFFSET) as usize, 1);
        let (gone, after, _) = bury(fewer);
        assert_eq!((gone, lists_waiting(&after), get32(&after, slot(2))), (1, 2, 5));
        // Without room for one more it goes to the heap. The runtime sees the first one of its kind.
        let place = LISTS + ROOM * size_of::<abi::Spares>();
        put(&mut m, place, 2 | 2 << 32);
        let (gone, after, _) = bury(m.clone());
        assert_eq!((gone, lists_waiting(&after), get(&after, LIST), get32(&after, slot(2))), (1, 2, slot(0) as u64, 4));
        put(&mut m, place, 0);
        assert_eq!(bury(m.clone()), (0, m, vec![]));
    }

    #[test]
    fn a_list_of_plain_elements_waits_without_a_call() {
        let mut m = memory();
        short_list(&mut m, &[(abi::NUM, 7), (abi::NIL, 0)]);
        word(&mut m, REGS + 16, abi::REF, slot(0) as u64);
        let (calls, after) = release_one(m.clone());
        assert_eq!((calls, lists_waiting(&after), get(&after, WAITING + 8), get(&after, slot(0))), (0, 2, slot(0) as u64, 1 << 32));
        let at = slot(0);
        let capacity = at + abi::SHORT_ITEMS as usize + abi::LIST_CAPACITY_OFFSET as usize;
        for (place, value) in [
            (at, 2 | 1 << 32), (at + abi::VIEW_OFFSET as usize, slot(1) as u64), (at + abi::SHORT_ENTRIES as usize, 1), (at + abi::SHORT_REST as usize, 1),
            (at + abi::SHORT_FLAGS as usize, 1), (capacity, ROOM as u64), (capacity, u64::from(abi::SHORT_LIST) + 1 | abi::LIST_IN_SLOT),
            (at + abi::RECORD_FIELDS as usize + offset_of!(abi::Direct, shape), abi::library_shape(abi::LIST, true, true)),
            (at + abi::SHORT_ELEMENTS as usize + 16, u64::from(abi::TEXT)), (STACK + offset_of!(abi::CallStack, lists), 0),
        ] {
            let mut m = m.clone();
            put(&mut m, place, value);
            let (calls, after) = release_one(m.clone());
            assert_eq!((calls, get(&after, at), lists_waiting(&after)), (1, get(&m, at), 1), "{place} {value}");
        }
    }

    #[test]
    fn closures_and_cells_go_with_what_they_hold() {
        for captures in [None, Some(0), Some(2)] {
            let mut m = memory();
            let (at, view) = (slot(0), slot(0) + 80);
            put(&mut m, at, 1 | 1 << 32);
            put(&mut m, slot(2), 5 | 1 << 32);
            let first = match captures {
                None => { put(&mut m, at + 8, at as u64 + 48 + 1); at + 48 }
                Some(n) => {
                    put(&mut m, at + 8, view as u64);
                    put(&mut m, view + offset_of!(abi::Direct, length), abi::closure_marker(3, n));
                    if n != 0 { put(&mut m, view + offset_of!(abi::Direct, data), view as u64 + u64::from(CAPTURES)); }
                    view + CAPTURES as usize
                }
            };
            let count = captures.unwrap_or(1);
            for i in 0..usize::from(count) { word(&mut m, first + i * 16, abi::REF, slot(2) as u64); }
            let (gone, after, cleared) = bury(m.clone());
            assert_eq!((gone, cleared.len(), get32(&after, slot(2))), (1, 0, 5 - u32::from(count)));
            assert_eq!(get(&after, LIST), at as u64);
            // With something bound, or captures elsewhere, it is for the runtime.
            if captures.is_some() {
                for (offset, value) in [(EXTRAS as usize, 1), (offset_of!(abi::Direct, length), 8)] {
                    let mut m = m.clone();
                    put(&mut m, view + offset, value);
                    assert_eq!(bury(m.clone()), (0, m, vec![]));
                }
            }
        }
    }

    #[test]
    fn a_list_goes_with_the_elements_in_its_slot() {
        for kind in [abi::LIST, abi::TUPLE] {
            let mut m = memory();
            let (at, view) = (slot(0), slot(0) + 256);
            put(&mut m, at, 1 | 1 << 32);
            put(&mut m, at + 8, view as u64);
            put(&mut m, view + offset_of!(abi::Direct, shape), abi::library_shape(kind, true, false));
            let first = at + abi::RECORD_FIELDS as usize;
            let storage = view + ELEMENTS as usize - abi::LIST_CAPACITY_OFFSET as usize;
            put(&mut m, storage, first as u64);
            put(&mut m, storage + abi::LIST_CAPACITY_OFFSET as usize, 4 | abi::LIST_IN_SLOT);
            put(&mut m, storage + abi::LIST_LENGTH_OFFSET as usize, 2);
            // Past the end nothing counts.
            for i in 0..3 { word(&mut m, first + i * 16, abi::REF, slot(2) as u64); }
            put(&mut m, slot(2), 5 | 1 << 32);
            let (gone, after, cleared) = bury(m.clone());
            assert_eq!((gone, cleared.len(), get32(&after, slot(2)), get(&after, LIST)), (1, 0, 3, at as u64));
            for (place, value) in [
                (storage + abi::LIST_CAPACITY_OFFSET as usize, 4), (view + REST as usize, 1), (view + ENTRIES as usize, 1),
                (view + offset_of!(abi::Direct, shape), abi::library_shape(kind, true, true)),
            ] {
                let mut m = m.clone();
                put(&mut m, place, value);
                assert_eq!(bury(m.clone()), (0, m, vec![]), "{place} {value}");
            }
        }
    }

    #[test]
    fn what_the_runtime_has_to_see_changes_nothing() {
        let at = slot(0);
        for (place, value) in [
            (STACK + offset_of!(abi::CallStack, burial), 0), (at, 2 | 1 << 32), (at, 1 | 2 << 32), (at, 1 | 1 << 32 | 1 << 48),
            (at + abi::RECORD_COUNT as usize, 1),
            // The runtime was not asked yet whether objects of the shape wait.
            (SHAPE + abi::Spares::AT as usize, 0),
            (CHUNK + FREE as usize, 0), (LIST + PUSHED as usize, 99), (CHUNK + USED as usize, 1), (at + abi::RECORD_SHAPE as usize, 0),
        ] {
            let mut m = memory();
            record(&mut m, 0, &[(abi::REF, slot(2) as u64)]);
            put(&mut m, slot(2), 2 | 1 << 32);
            put(&mut m, place, value);
            assert_eq!(bury(m.clone()), (0, m, vec![]), "{place} {value}");
        }
    }
}
