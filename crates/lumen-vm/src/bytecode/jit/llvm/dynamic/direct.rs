//! Calls compiled code makes itself. One helper per argument count enters any plain closure
//! whose function takes that many arguments as they are, or drops those after its parameters (see
//! [`abi::Callee`]), however many functions the call site sees. It pushes the activation on the call stack the context's first word
//! points to, moves the arguments, calls the body, and pops the activation again when the body
//! returned one value. Everything else goes to the runtime: a call it cannot enter to
//! [`Service::CallSite`], a body that ended otherwise to [`Service::Leave`]. Constructions run
//! the body of the initializer [`Service::ConstructEnter`] pushes in the same way.
use super::program::{body_signature, Build, Refs};
use crate::aot_abi::{self, dynamic::{self as abi, Service}};
use crate::bytecode::jit::emit;
use lumen_codegen::{BinaryOp as Bin, Block, ConvOp, FuncRef, Function, FunctionBuilder, IntCC, MemKind, Signature, Type, Value};
use std::mem::{offset_of, size_of};

const DIRECT: u32 = (1 << 27) + 0x30_0000;
/// The most arguments a call passes through a helper; calls with more use the service.
pub(super) const ARGS: u32 = 8;

/// `(context, registers, a, c, imm)`: the operands of [`Service::CallSite`] but `b`, which the
/// helper's argument count gives.
pub(super) fn signature() -> Signature {
    Signature::new(vec![Type::I64, Type::I64, Type::I32, Type::I32, Type::I32], vec![Type::I32])
}

/// Helpers that move the arguments come after those that copy them, those of constructions after
/// both, then those of calls with a receiver, and those that move that receiver last.
const HANDS: u32 = 16;
const MAKES: u32 = 32;
const RECEIVES: u32 = 48;
const TAKES: u32 = 80;
/// Those that run an initializer on an object there is, after all others.
const INITIALIZES: u32 = 112;

/// What is in the register before the closure: nothing of the call, or its receiver, which a callee
/// that takes it gets first. It gets a copy, or the value itself when nothing reads that register
/// after the call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Receiver { None, Copied, Moved }

fn variant(count: u32, hands: bool, receiver: Receiver) -> u32 {
    let base = match receiver { Receiver::None => 0, Receiver::Copied => RECEIVES, Receiver::Moved => TAKES };
    base + count + if hands { HANDS } else { 0 }
}

/// The helper for calls with `count` arguments, defined on first use. It makes the call as
/// [`Service::CallSite`] does and returns its status. With `hands` it moves the closure and the
/// arguments out of the caller's registers, which nothing reads after the call.
pub(super) fn helper(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, count: u32, hands: bool, receiver: Receiver,
) -> Result<FuncRef, String> {
    let id = DIRECT + variant(count, hands, receiver);
    build.reference(b, refs, id, signature(), |build, _| define(build, count, hands, receiver, None, Shape::default(), id))
}

/// The function a call is expected to reach, whether it has an entry without an activation, and whether the callee is
/// proven to be a closure of it or no object at all.
#[derive(Clone, Copy, Debug)]
pub(super) struct Target { pub unit: u32, pub quick: bool, pub sure: bool }

impl Target {
    /// [`variant`] for this target.
    fn variant(self, count: u32, hands: bool, receiver: Receiver) -> u32 {
        variant(count, hands, receiver) + if self.sure { SURE } else { 0 }
    }
}

/// What a call hands over as machine values: the arguments that are numbers, those that are words with an owner of
/// their own, both by their position from the lowest bit, and with `number` a result that is a number. The registers of
/// the caller for these arguments hold no reference and are not read, nor written while the call goes the usual way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Shape { pub numbers: u8, pub words: u8, pub number: bool }

impl Shape {
    fn signature(self, count: u32) -> Signature {
        let mut sig = signature();
        for i in 0..count {
            if self.numbers >> i & 1 != 0 { sig.params.push(Type::F64); }
            if self.words >> i & 1 != 0 { sig.params.extend([Type::I64; 2]); }
        }
        if self.number { sig.results.push(Type::F64); }
        sig
    }
}

/// The status of a call with [`Shape::number`] that gives a number: it is the second result, and the register of the
/// closure is NIL. With any other status that result says nothing, and all is as after a call without a shape.
pub(super) const NUMBER: u32 = abi::NO_RESULT - 1;

/// Helpers for calls with a shape, in the order in which they are first used, and how many a program gets.
const VALUED: u32 = 1 << 29;
const MOST_VALUED: usize = 1000;
/// The expected function, the variant and the shape.
pub(super) type Valued = (Option<u32>, u32, Shape);

/// An argument that is a machine value.
#[derive(Clone, Copy)]
enum Passed { Number(Value), Word(Value, Value) }

/// Helpers for calls of an expected function, [`VARIANTS`] numbers for each.
const EXPECTED: u32 = 1 << 28;
const VARIANTS: u32 = 256;
const SURE: u32 = 128;
const MOST_UNITS: u32 = 1 << 20;

/// [`helper`] for a call that `target` is expected to take. When another function or none is there, or the
/// activation needs the runtime, the helper of any call makes it. None when `target` never takes such a call.
pub(super) fn expected(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, count: u32, hands: bool, receiver: Receiver, target: Target,
) -> Result<Option<FuncRef>, String> {
    if !takes(build, count, receiver, target) { return Ok(None); }
    let id = EXPECTED + target.unit * VARIANTS + target.variant(count, hands, receiver);
    build.reference(b, refs, id, signature(), |build, _| define(build, count, hands, receiver, Some(target), Shape::default(), id)).map(Some)
}

/// [`expected`], or [`helper`] where no function is, for a call that hands values over. After the operands of these come
/// the values in the order of the arguments. None when the program has too many already.
#[allow(clippy::too_many_arguments)]
pub(super) fn valued(
    build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, count: u32, hands: bool, receiver: Receiver, target: Option<Target>, shape: Shape,
) -> Result<Option<FuncRef>, String> {
    let target = target.filter(|&t| takes(build, count, receiver, t));
    let key = (target.map(|t| t.unit), target.map_or(variant(count, hands, receiver), |t| t.variant(count, hands, receiver)), shape);
    let next = build.valued.len();
    let id = match build.valued.get(&key) {
        Some(&id) => id,
        None if next >= MOST_VALUED => return Ok(None),
        None => {
            build.valued.insert(key, VALUED + next as u32);
            VALUED + next as u32
        }
    };
    build.reference(b, refs, id, shape.signature(count), |build, _| define(build, count, hands, receiver, target, shape, id)).map(Some)
}

/// Whether the function can be entered directly by such a call.
fn takes(build: &Build<'_>, count: u32, receiver: Receiver, target: Target) -> bool {
    let f = &build.ir.functions[target.unit as usize];
    if target.unit >= MOST_UNITS || f.traits.elsewhere || u16::try_from(f.captures).is_err() { return false; }
    let given = count + u32::from(receiver != Receiver::None && f.traits.method);
    let checked = build.sets.iter().any(|rules| rules.has(abi::Rules::CHECKED_ARITY));
    let flags = super::program::function_flags(f);
    let arity = abi::Callee::arity(
        flags, f.params as u32, f.required as u32, f.only_named as u32, f.defaults.iter().any(Option::is_some), checked,
    );
    arity.is_some_and(|(least, span)| given >= least && (given <= least + span || abi::Callee::drops_surplus(flags, checked)))
}

/// Put the arguments that are machine values in the registers behind the closure at `callee`, as a call without a shape
/// has them.
fn settle(b: &mut FunctionBuilder<'_>, callee: Value, passed: &[Option<Passed>]) {
    for (i, value) in passed.iter().enumerate() {
        let at = ((i as u32 + 1) * abi::WORD_BYTES) as i32;
        match *value {
            Some(Passed::Number(v)) => {
                let (tag, none) = (b.iconst(Type::I32, i64::from(abi::NUM)), b.iconst(Type::I32, 0));
                b.store(MemKind::I32, callee, tag, at + abi::TAG_OFFSET as i32);
                b.store(MemKind::I32, callee, none, at + abi::AUX_OFFSET as i32);
                b.store(MemKind::F64, callee, v, at + abi::BITS_OFFSET as i32);
            }
            Some(Passed::Word(head, bits)) => {
                b.store_halves(callee, head, at);
                b.store(MemKind::I64, callee, bits, at + abi::BITS_OFFSET as i32);
            }
            None => {}
        }
    }
}

/// Return the status of a call that left its result where any call does.
fn answer(b: &mut FunctionBuilder<'_>, number: bool, status: Value) {
    if !number { return b.ret(&[status]); }
    let nothing = b.f64const(0.0);
    b.ret(&[status, nothing]);
}

/// Return a result that is a number as [`NUMBER`] says, where the register at `callee` holds no reference any more. Any
/// other one goes on here.
fn give_number(b: &mut FunctionBuilder<'_>, callee: Value, tag: Value, bits: Value) {
    let expected = b.iconst(Type::I32, i64::from(abi::NUM));
    let fits = b.icmp(IntCC::Eq, tag, expected);
    let (number, other) = (b.create_block(), b.create_block());
    b.brif(fits, number, &[], other, &[]);
    b.switch_to_block(number);
    let zero = b.iconst(Type::I64, 0);
    b.store(MemKind::I64, callee, zero, 0);
    b.store(MemKind::I64, callee, zero, abi::BITS_OFFSET as i32);
    let status = b.iconst(Type::I32, i64::from(NUMBER as i32));
    let v = b.convert(ConvOp::Bitcast, Type::F64, bits);
    b.ret(&[status, v]);
    b.switch_to_block(other);
}

/// The helper for constructions with `count` arguments, defined on first use. It makes the
/// construction as [`Service::Construct`] does and returns its status. Its `c` is a scratch
/// register, its `imm` unused.
pub(super) fn construction(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, count: u32) -> Result<FuncRef, String> {
    let variant = MAKES + count;
    let id = DIRECT + variant;
    build.reference(b, refs, id, signature(), |build, _| define_construction(build, count, false, id))
}

/// The helper that runs the initializer of a class on an object with `count` arguments, defined on first use. Its
/// operands but the count are those of [`Service::InitializeEnter`]. Its status is [`abi::NO_RESULT`], with nothing
/// done, when it does not run one.
pub(super) fn initialization(build: &mut Build<'_>, b: &mut FunctionBuilder<'_>, refs: &mut Refs, count: u32) -> Result<FuncRef, String> {
    let id = DIRECT + INITIALIZES + count;
    build.reference(b, refs, id, signature(), |build, _| define_construction(build, count, true, id))
}

/// Do what `then` does for a word whose tag says that it owns a count.
pub(super) fn when_counted(b: &mut FunctionBuilder<'_>, tag: Value, then: impl FnOnce(&mut FunctionBuilder<'_>)) {
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let counted = b.icmp(IntCC::Uge, tag, reference);
    let (yes, done) = (b.create_block(), b.create_block());
    b.brif(counted, yes, &[], done, &[]);
    b.switch_to_block(yes);
    then(b);
    b.jump(done, &[]);
    b.switch_to_block(done);
}

/// Change the count of what `bits` points to by one, unless it is sticky.
fn count_by(b: &mut FunctionBuilder<'_>, bits: Value, op: Bin) {
    let count = b.load(MemKind::I32, bits, abi::STRONG_OFFSET);
    let sticky = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
    let below = b.icmp(IntCC::Ne, count, sticky);
    let new = b.binary(op, count, below);
    b.store(MemKind::I32, bits, new, abi::STRONG_OFFSET);
}

/// Add 1 to the count of what `bits` points to when `tag` is counted.
pub(super) fn retain(b: &mut FunctionBuilder<'_>, tag: Value, bits: Value) {
    when_counted(b, tag, |b| count_by(b, bits, Bin::Iadd));
}

/// Take 1 from the count of something that others own, too.
pub(super) fn drop_other(b: &mut FunctionBuilder<'_>, bits: Value) { count_by(b, bits, Bin::Isub); }

/// Whether an object with `count` owners has others besides one, so that one can let go of it
/// inline. False for the last owner and a sticky count.
pub(super) fn shared(b: &mut FunctionBuilder<'_>, count: Value) -> Value {
    let two = b.iconst(Type::I32, 2);
    let others = b.binary(Bin::Isub, count, two);
    let limit = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY.wrapping_sub(2) as i32));
    b.icmp(IntCC::Ult, others, limit)
}

fn check(b: &mut FunctionBuilder<'_>, test: Value, otherwise: Block) {
    let next = b.create_block();
    b.brif(test, next, &[], otherwise, &[]);
    b.switch_to_block(next);
}

fn field(offset: usize) -> i32 { offset as i32 }

/// Whether no handler marked the activation at `depth` for the trace of an exception, in a program that has traces.
fn unmarked(build: &Build<'_>, b: &mut FunctionBuilder<'_>, stack: Value, depth: Value) -> Option<Value> {
    if !build.sets.iter().any(|rules| rules.has(abi::Rules::TRACE_FRAMES)) { return None; }
    let marked = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, marked)));
    Some(b.icmp(IntCC::Ule, marked, depth))
}

/// Consume one owner without invoking the runtime. Branch before changing
/// the count when this word is the last owner or the count is sticky.
pub(super) fn drop_shared(b: &mut FunctionBuilder<'_>, handle: Value, last: Block) {
    let count = b.load(MemKind::I32, handle, abi::STRONG_OFFSET);
    let fine = shared(b, count);
    check(b, fine, last);
    let one = b.iconst(Type::I32, 1);
    let fewer = b.binary(Bin::Isub, count, one);
    b.store(MemKind::I32, handle, fewer, abi::STRONG_OFFSET);
}

/// A machine register will hold a result while its old slot stays in the
/// activation. Leave plain words alone. Remove a counted handle completely
/// after releasing it so a spill or frame teardown cannot release it again.
pub(super) fn vacate(b: &mut FunctionBuilder<'_>, slot: Value, done: Block, last: Block) {
    let tag = b.load(MemKind::I32, slot, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let held = b.icmp(IntCC::Uge, tag, reference);
    check(b, held, done);
    let handle = b.load(MemKind::I64, slot, abi::BITS_OFFSET as i32);
    drop_shared(b, handle, last);
    let zero = b.iconst(Type::I64, 0);
    b.store(MemKind::I64, slot, zero, abi::TAG_OFFSET as i32);
    b.store(MemKind::I64, slot, zero, abi::BITS_OFFSET as i32);
    b.jump(done, &[]);
}

/// Let go of the word `index` (an I32) of the registers at `regs`, whose address is `cell`, for
/// it to be overwritten. The last owner of an object goes to [`Service::Clear`].
pub(super) fn release(b: &mut FunctionBuilder<'_>, clear: FuncRef, ctx: Value, regs: Value, index: Value, cell: Value) {
    let [counted, last, done] = std::array::from_fn(|_| b.create_block());
    let tag = b.load(MemKind::I32, cell, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let plain = b.icmp(IntCC::Ult, tag, reference);
    b.brif(plain, done, &[], counted, &[]);
    b.switch_to_block(counted);
    let handle = b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32);
    drop_shared(b, handle, last);
    b.jump(done, &[]);
    b.switch_to_block(last);
    b.mark_cold();
    let zero = b.iconst(Type::I32, 0);
    b.call_fn(clear, &[ctx, regs, index, zero, zero, zero]);
    b.jump(done, &[]);
    b.switch_to_block(done);
}

/// The function index of the closure `bits`. Control goes to `other` when it is another object, or
/// a closure with something bound to it or defaults of its own.
pub(super) fn function_of(b: &mut FunctionBuilder<'_>, bits: Value, other: Block) -> Value {
    let view = b.load(MemKind::I64, bits, abi::VIEW_OFFSET as i32);
    // A cell has an odd view, which is no address.
    let (one, zero) = (b.iconst(Type::I64, 1), b.iconst(Type::I64, 0));
    let odd = b.binary(Bin::Band, view, one);
    let aligned = b.icmp(IntCC::Eq, odd, zero);
    check(b, aligned, other);
    let marker = b.load(MemKind::I64, view, field(offset_of!(abi::Direct, length)));
    let low = b.convert(ConvOp::Wrap, Type::I32, marker);
    let mask = b.iconst(Type::I32, i64::from(0xffff_u32));
    let low = b.binary(Bin::Band, low, mask);
    let expected = b.iconst(Type::I32, i64::from(abi::closure_marker(0, 0) as u32));
    let closure = b.icmp(IntCC::Eq, low, expected);
    check(b, closure, other);
    let half = b.iconst(Type::I64, 32);
    b.binary(Bin::Ushr, marker, half)
}

/// Whether `given` arguments (an I32) fill the parameters of the function `record` describes: at
/// least as many as it asks for and no more than it has, in one comparison.
pub(super) fn accepts(b: &mut FunctionBuilder<'_>, record: Value, given: Value) -> Value {
    let least = b.load(MemKind::I32, record, field(offset_of!(abi::Callee, least)));
    let span = b.load(MemKind::I32, record, field(offset_of!(abi::Callee, span)));
    let over = b.binary(Bin::Isub, given, least);
    b.icmp(IntCC::Ule, over, span)
}

/// The [`abi::Site`] record of call site `site`. Control goes to `missed` when it has none.
fn site_record(b: &mut FunctionBuilder<'_>, stack: Value, site: Value, missed: Block) -> Value {
    let known = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, site_count)));
    let index = b.convert(ConvOp::Uext, Type::I64, site);
    let one = b.iconst(Type::I64, 1);
    let index = b.binary(Bin::Isub, index, one);
    let kept = b.icmp(IntCC::Ult, index, known);
    check(b, kept, missed);
    let sites = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, sites)));
    let bytes = b.iconst(Type::I64, size_of::<abi::Site>() as i64);
    let skip = b.binary(Bin::Imul, index, bytes);
    b.binary(Bin::Iadd, sites, skip)
}

/// A call whose closure is plain and whose function `record` describes.
struct Quick<'a> {
    ctx: Value, regs: Value, stack: Value, record: Value, a: Value, c: Value,
    callee: Value, clear: FuncRef, count: u32, hands: bool, receiver: Receiver, surplus: bool,
    /// For an expected function: its entry, whether it takes the receiver, and how many arguments it wants.
    entry: Option<(FuncRef, u32, u32)>,
    passed: &'a [Option<Passed>],
    number: bool,
}

/// Try the [`abi::Callee::quick`] entry, and finish the call when it gives a result. Otherwise everything is as
/// before, and control goes on.
fn quick_call(b: &mut FunctionBuilder<'_>, q: &Quick<'_>) {
    let [usual, finish] = std::array::from_fn(|_| b.create_block());
    let word = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
    let (zero, none) = (b.iconst(Type::I64, 0), b.iconst(Type::I32, 0));
    let (entry, passes) = if let Some((_, passes, _)) = q.entry {
        (None, b.iconst(Type::I32, i64::from(passes)))
    } else {
        let entry = b.load(MemKind::I64, q.record, field(offset_of!(abi::Callee, quick)));
        let exists = b.icmp(IntCC::Ne, entry, zero);
        check(b, exists, usual);
        (Some(entry), b.load(MemKind::I32, q.record, field(offset_of!(abi::Callee, passes))))
    };
    // The entry reads its arguments from words.
    settle(b, q.callee, q.passed);
    let takes = b.icmp(IntCC::Ne, passes, none);
    let given = b.iconst(Type::I32, i64::from(q.count));
    let given = b.binary(Bin::Iadd, given, takes);
    let wanted = match q.entry {
        Some((_, _, wanted)) => b.iconst(Type::I32, i64::from(wanted)),
        None => b.load(MemKind::I32, q.record, field(offset_of!(abi::Callee, quick_given))),
    };
    // An argument past the parameters goes unread where nothing counts them.
    let fills = b.icmp(if q.surplus { IntCC::Uge } else { IntCC::Eq }, given, wanted);
    check(b, fills, usual);
    let before = b.binary(Bin::Isub, q.callee, word);
    let after = b.binary(Bin::Iadd, q.callee, word);
    let first = if q.receiver == Receiver::None {
        let alone = b.icmp(IntCC::Eq, passes, none);
        check(b, alone, usual);
        after
    } else {
        // The closure goes before the receiver, which is then next to the arguments.
        exchange(b, takes, before, q.callee);
        b.select(takes, q.callee, after)
    };
    let tag = match (q.entry, entry) {
        (Some((f, ..)), _) => b.call_fn(f, &[q.ctx, first])[0],
        (None, Some(entry)) => {
            let sig = b.func.import_signature(super::body::quick_signature());
            b.call_indirect(sig, entry, &[q.ctx, first])[0]
        }
        (None, None) => unreachable!(),
    };
    if q.receiver != Receiver::None { exchange(b, takes, before, q.callee); }
    let no = b.iconst(Type::I32, i64::from(abi::NO_RESULT as i32));
    let hit = b.icmp(IntCC::Ne, tag, no);
    b.brif(hit, finish, &[], usual, &[]);

    b.switch_to_block(finish);
    let bits = b.load(MemKind::I64, q.stack, field(offset_of!(abi::CallStack, result)));
    let let_go = |b: &mut FunctionBuilder<'_>, at: i64| {
        let (index, offset) = (b.iconst(Type::I32, at), b.iconst(Type::I64, at * i64::from(abi::WORD_BYTES)));
        let (index, cell) = (b.binary(Bin::Iadd, q.a, index), b.binary(Bin::Iadd, q.callee, offset));
        release(b, q.clear, q.ctx, q.regs, index, cell);
        b.store(MemKind::I64, cell, zero, 0);
        b.store(MemKind::I64, cell, zero, abi::BITS_OFFSET as i32);
    };
    if q.hands { for i in 1..=q.count { let_go(b, i64::from(i)); } }
    if q.receiver == Receiver::Moved {
        // Only a callee that takes the receiver takes it out of its register.
        let (yes, done) = (b.create_block(), b.create_block());
        b.brif(takes, yes, &[], done, &[]);
        b.switch_to_block(yes);
        let_go(b, -1);
        b.jump(done, &[]);
        b.switch_to_block(done);
    }
    let mask = b.iconst(Type::I32, i64::from(abi::RECEIVER - 1));
    let want = b.binary(Bin::Band, q.c, mask);
    let two = b.iconst(Type::I32, 2);
    let wants = b.icmp(IntCC::Eq, want, two);
    let (put, drop, done) = (b.create_block(), b.create_block(), b.create_block());
    b.brif(wants, put, &[], drop, &[]);
    b.switch_to_block(drop);
    if q.hands { let_go(b, 0); }
    b.jump(done, &[]);
    b.switch_to_block(put);
    release(b, q.clear, q.ctx, q.regs, q.a, q.callee);
    if q.number { give_number(b, q.callee, tag, bits); }
    b.store(MemKind::I32, q.callee, tag, abi::TAG_OFFSET as i32);
    b.store(MemKind::I32, q.callee, none, abi::AUX_OFFSET as i32);
    b.store(MemKind::I64, q.callee, bits, abi::BITS_OFFSET as i32);
    b.jump(done, &[]);
    b.switch_to_block(done);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    answer(b, q.number, ok);
    b.switch_to_block(usual);
}

/// Whether the callee has a parameter for an argument. After one that it has none for, it has none for the others.
#[derive(Clone, Copy)]
enum Kept { Always, Never, When(Value) }

/// Let go of argument `i` of a call that nothing can keep from being made, whose callee has no parameter for it.
fn forgo(
    b: &mut FunctionBuilder<'_>, clear: FuncRef, (ctx, regs, a, callee): (Value, Value, Value, Value), i: u32, passed: Option<Passed>, hands: bool,
) {
    let at = (i * abi::WORD_BYTES) as i32;
    match passed {
        Some(Passed::Number(_)) => return,
        Some(Passed::Word(head, bits)) => {
            b.store_halves(callee, head, at);
            b.store(MemKind::I64, callee, bits, at + abi::BITS_OFFSET as i32);
        }
        None if !hands => return,
        None => {}
    }
    let (i, offset) = (b.iconst(Type::I32, i64::from(i)), b.iconst(Type::I64, i64::from(at)));
    let (index, cell) = (b.binary(Bin::Iadd, a, i), b.binary(Bin::Iadd, callee, offset));
    release(b, clear, ctx, regs, index, cell);
    let zero = b.iconst(Type::I64, 0);
    b.store(MemKind::I64, callee, zero, at);
    b.store(MemKind::I64, callee, zero, at + abi::BITS_OFFSET as i32);
}

/// Exchange the words at `x` and `y` when `when` holds.
fn exchange(b: &mut FunctionBuilder<'_>, when: Value, x: Value, y: Value) {
    let (yes, done) = (b.create_block(), b.create_block());
    b.brif(when, yes, &[], done, &[]);
    b.switch_to_block(yes);
    for offset in [0, abi::BITS_OFFSET as i32] {
        let (p, q) = (b.load(MemKind::I64, x, offset), b.load(MemKind::I64, y, offset));
        b.store(MemKind::I64, x, q, offset);
        b.store(MemKind::I64, y, p, offset);
    }
    b.jump(done, &[]);
    b.switch_to_block(done);
}

#[allow(clippy::too_many_arguments)]
fn define(
    build: &mut Build<'_>, count: u32, hands: bool, receiver: Receiver, target: Option<Target>, shape: Shape, id: u32,
) -> Result<(), String> {
    let receives = receiver != Receiver::None;
    let surplus = build.sets.iter().all(|rules| !rules.has(abi::Rules::CHECKED_ARITY));
    let suffix = match receiver { Receiver::None => "", Receiver::Copied => "_received", Receiver::Moved => "_given" };
    let to = target.map_or(String::new(), |t| format!("_to_{}{}", t.unit, if t.sure { "_sure" } else { "" }));
    let values = if shape == Shape::default() { String::new() } else { format!("_values_{}_{}_{}", shape.numbers, shape.words, u8::from(shape.number)) };
    let name = format!("direct_call_{count}{}{suffix}{to}{values}", if hands { "_moved" } else { "" });
    let mut f = Function::new(&name, shape.signature(count));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, a, c, site) = (p[0], p[1], p[2], p[3], p[4]);
    let mut more = p[5..].iter().copied();
    let passed: Vec<Option<Passed>> = (0..count).map(|i| {
        if shape.numbers >> i & 1 != 0 { return more.next().map(Passed::Number); }
        if shape.words >> i & 1 != 0 { return more.next().zip(more.next()).map(|(head, bits)| Passed::Word(head, bits)); }
        None
    }).collect();
    let mut refs = Refs::new();
    let clear = build.service(&mut b, &mut refs, Service::Clear)?;
    let leave = build.service(&mut b, &mut refs, Service::Leave)?;
    let missed = b.create_block();
    let (zero, one) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1));
    let operands = b.iconst(Type::I32, i64::from(count + 1));
    let word = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));

    // The closure, its arguments and the record of its function.
    let wide = b.convert(ConvOp::Uext, Type::I64, a);
    let skip = b.binary(Bin::Imul, wide, word);
    let callee = b.binary(Bin::Iadd, regs, skip);
    let tag = b.load(MemKind::I32, callee, abi::TAG_OFFSET as i32);
    let reference = b.iconst(Type::I32, i64::from(abi::REF));
    let mut tests = vec![b.icmp(IntCC::Eq, tag, reference)];
    let hole = b.iconst(Type::I32, i64::from(abi::HOLE));
    let mut tags = Vec::new();
    for i in 1..=count {
        // What is handed over is no hole.
        match passed[i as usize - 1] {
            Some(Passed::Number(_)) => { tags.push(b.iconst(Type::I32, i64::from(abi::NUM))); continue; }
            Some(Passed::Word(head, _)) => { tags.push(b.convert(ConvOp::Wrap, Type::I32, head)); continue; }
            None => {}
        }
        let tag = b.load(MemKind::I32, callee, (i * abi::WORD_BYTES + abi::TAG_OFFSET) as i32);
        tests.push(b.icmp(IntCC::Ne, tag, hole));
        tags.push(tag);
    }
    let stack = b.load(MemKind::I64, ctx, 0);
    let guard = emit::all(&mut b, &tests);
    check(&mut b, guard, missed);

    let bits = b.load(MemKind::I64, callee, abi::BITS_OFFSET as i32);
    let used = [abi::Intrinsic::NumberOf, abi::Intrinsic::ToNumber].into_iter().any(|id| build.uses.has(id));
    let numbers = used && build.sets.iter().all(|rules| rules.has(abi::Rules::COERCES_TO_NUMBER));
    let extension: Option<super::native::Conversion> = if build.sets.iter().all(|rules| rules.has(abi::Rules::DISTINCT_BIGINTS))
        && (used || build.uses.has(abi::Intrinsic::ToBig)) {
        Some(super::big::convert_argument)
    } else { None };
    let which = if let Some(Target { unit, sure, .. }) = target {
        let captures = u16::try_from(build.ir.functions[unit as usize].captures).map_err(|_| "too many closure captures")?;
        if !sure { super::body::borrowed::closure(&mut b, bits, unit, captures, missed); }
        b.iconst(Type::I64, i64::from(unit))
    } else if count == 1 && !shape.number && (numbers || extension.is_some()) {
        // An object that is no plain closure can stand for a conversion, which the site knows.
        let (closure, other) = (b.create_block(), b.create_block());
        let which = function_of(&mut b, bits, other);
        b.jump(closure, &[]);
        b.switch_to_block(other);
        settle(&mut b, callee, &passed);
        let record = site_record(&mut b, stack, site, missed);
        super::native::convert_call(&mut b, stack, record, callee, bits, c, tags[0], numbers, extension, missed);
        b.switch_to_block(closure);
        which
    } else {
        function_of(&mut b, bits, missed)
    };
    let callees = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, callees)));
    let record_bytes = b.iconst(Type::I64, size_of::<abi::Callee>() as i64);
    let skip = b.binary(Bin::Imul, which, record_bytes);
    let record = b.binary(Bin::Iadd, callees, skip);
    let expected = target.map(|t| {
        let f = &build.ir.functions[t.unit as usize];
        (t, u32::from(f.traits.method), f.params as u32)
    });
    let entry = match expected {
        Some((t, passes, params)) if t.quick => Some((build.quick(&mut b, &mut refs, t.unit)?, passes, params)),
        _ => None,
    };
    // It can leave what was handed over in the registers of the caller.
    let tried = entry.is_some() || expected.is_none();
    if tried {
        let q = Quick { ctx, regs, stack, record, a, c, callee, clear, count, hands, receiver, surplus, entry, passed: &passed, number: shape.number };
        quick_call(&mut b, &q);
    }
    let top = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, top)));
    let size = b.load(MemKind::I32, record, field(offset_of!(abi::Callee, size)));
    let size = b.convert(ConvOp::Uext, Type::I64, size);
    let next = b.binary(Bin::Iadd, top, size);
    let end = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, end)));
    let fits = b.icmp(IntCC::Ule, next, end);
    let depth = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, depth)));
    let limit = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, limit)));
    let spare = b.icmp(IntCC::Ult, depth, limit);
    let none32 = b.iconst(Type::I32, 0);
    let before = b.binary(Bin::Isub, callee, word);
    let given = b.iconst(Type::I32, i64::from(count));
    let mut tests = vec![fits, spare];
    // A callee takes the receiver only from a call that has one, which is no hole.
    let (passes, given) = if receives {
        let passes = match expected {
            Some((_, passes, _)) => b.iconst(Type::I32, i64::from(passes)),
            None => b.load(MemKind::I32, record, field(offset_of!(abi::Callee, passes))),
        };
        let tag = b.load(MemKind::I32, before, abi::TAG_OFFSET as i32);
        let (absent, present) = (b.icmp(IntCC::Eq, passes, none32), b.icmp(IntCC::Ne, tag, hole));
        tests.push(b.binary(Bin::Bor, absent, present));
        (Some(passes), b.binary(Bin::Iadd, given, passes))
    } else {
        (None, given)
    };
    let guard = emit::all(&mut b, &tests);
    check(&mut b, guard, missed);
    // Whether the callee has a parameter for each argument: `expected` checked their number.
    let kept: Vec<Kept> = match expected {
        Some((_, passes, params)) => (1..=count).map(|i| if i + if receives { passes } else { 0 } <= params { Kept::Always } else { Kept::Never }).collect(),
        None if surplus && count != 0 => {
            let accepted = accepts(&mut b, record, given);
            let [enter, over] = std::array::from_fn(|_| b.create_block());
            let kept = (1..=count).map(|_| Kept::When(b.append_block_param(enter, Type::I32))).collect();
            let all = vec![b.iconst(Type::I32, 1); count as usize];
            b.brif(accepted, enter, &all, over, &[]);
            b.switch_to_block(over);
            let least = b.load(MemKind::I32, record, field(offset_of!(abi::Callee, least)));
            let span = b.load(MemKind::I32, record, field(offset_of!(abi::Callee, span)));
            let drops = b.load(MemKind::I32, record, field(offset_of!(abi::Callee, drops)));
            let enough = b.icmp(IntCC::Uge, given, least);
            let fine = b.binary(Bin::Band, enough, drops);
            check(&mut b, fine, missed);
            let params = b.binary(Bin::Iadd, least, span);
            let first = b.iconst(Type::I32, i64::from(count));
            let first = b.binary(Bin::Isub, given, first);
            let mut some = Vec::new();
            for i in 1..=count {
                let n = b.iconst(Type::I32, i64::from(i));
                let at = b.binary(Bin::Iadd, first, n);
                let kept = b.icmp(IntCC::Ule, at, params);
                let [drop, done] = std::array::from_fn(|_| b.create_block());
                b.brif(kept, done, &[], drop, &[]);
                b.switch_to_block(drop);
                forgo(&mut b, clear, (ctx, regs, a, callee), i, passed[i as usize - 1], hands);
                b.jump(done, &[]);
                b.switch_to_block(done);
                some.push(kept);
            }
            b.jump(enter, &some);
            b.switch_to_block(enter);
            kept
        }
        None => {
            let accepted = accepts(&mut b, record, given);
            check(&mut b, accepted, missed);
            vec![Kept::Always; count as usize]
        }
    };
    for (i, kept) in (1..=count).zip(&kept) {
        if matches!(kept, Kept::Never) { forgo(&mut b, clear, (ctx, regs, a, callee), i, passed[i as usize - 1], hands); }
    }

    // Push the activation. The caller's record says where the results go, for a callee that
    // suspends. No callee does in a program without suspensions inside a call.
    let frames = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, frames)));
    let frame_bytes = b.iconst(Type::I64, size_of::<abi::Frame>() as i64);
    let skip = b.binary(Bin::Imul, depth, frame_bytes);
    let frame = b.binary(Bin::Iadd, frames, skip);
    let mask = b.iconst(Type::I32, i64::from(abi::RECEIVER - 1));
    let want = b.binary(Bin::Band, c, mask);
    if build.ir.suspends {
        let caller = b.binary(Bin::Isub, frame, frame_bytes);
        b.store(MemKind::I32, caller, a, field(offset_of!(abi::Frame, dest)));
        b.store(MemKind::I32, caller, want, field(offset_of!(abi::Frame, want)));
    }
    let head = b.load_halves(callee, 0);
    // The register of the caller keeps the closure alive until its result comes there. Only an activation that the
    // runtime pops or keeps needs an owner of its own.
    let lent = !build.ir.suspends;
    let own_closure = |b: &mut FunctionBuilder<'_>| if hands {
        b.store(MemKind::I64, callee, zero, 0);
        b.store(MemKind::I64, callee, zero, abi::BITS_OFFSET as i32);
    } else {
        retain(b, reference, bits);
    };
    if !lent { own_closure(&mut b); }
    let held = field(offset_of!(abi::Frame, function));
    b.store_halves(frame, head, held);
    b.store(MemKind::I64, frame, bits, held + abi::BITS_OFFSET as i32);
    let class = field(offset_of!(abi::Frame, target));
    b.store(MemKind::I64, frame, zero, class);
    b.store(MemKind::I64, frame, zero, class + abi::BITS_OFFSET as i32);
    let base = b.convert(ConvOp::Wrap, Type::I32, top);
    let none = b.iconst(Type::I32, 0);
    let info = b.convert(ConvOp::Wrap, Type::I32, which);
    for (offset, value) in [
        (offset_of!(abi::Frame, base), base), (offset_of!(abi::Frame, varargs), none), (offset_of!(abi::Frame, given), given),
        (offset_of!(abi::Frame, info), info), (offset_of!(abi::Frame, dest), none), (offset_of!(abi::Frame, want), none),
    ] {
        b.store(MemKind::I32, frame, value, field(offset));
    }
    let deeper = b.binary(Bin::Iadd, depth, one);
    b.store(MemKind::I64, stack, deeper, field(offset_of!(abi::CallStack, depth)));
    b.store(MemKind::I64, stack, next, field(offset_of!(abi::CallStack, top)));

    let cells = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, cells)));
    let skip = b.binary(Bin::Imul, top, word);
    let own = b.binary(Bin::Iadd, cells, skip);
    // The receiver goes first, and the arguments after it.
    let into = if let Some(passes) = passes {
        let (copy, copied) = (b.create_block(), b.create_block());
        let takes = b.icmp(IntCC::Ne, passes, none32);
        b.brif(takes, copy, &[], copied, &[]);
        b.switch_to_block(copy);
        let (head, bits) = (b.load_halves(before, 0), b.load(MemKind::I64, before, abi::BITS_OFFSET as i32));
        if receiver == Receiver::Moved {
            b.store(MemKind::I64, before, zero, 0);
            b.store(MemKind::I64, before, zero, abi::BITS_OFFSET as i32);
        } else {
            let tag = b.load(MemKind::I32, before, abi::TAG_OFFSET as i32);
            retain(&mut b, tag, bits);
        }
        b.store_halves(own, head, 0);
        b.store(MemKind::I64, own, bits, abi::BITS_OFFSET as i32);
        b.jump(copied, &[]);
        b.switch_to_block(copied);
        let wide = b.convert(ConvOp::Uext, Type::I64, passes);
        let shift = b.binary(Bin::Imul, wide, word);
        b.binary(Bin::Iadd, own, shift)
    } else {
        own
    };
    for ((i, tag), kept) in (1..=count).zip(tags.iter().copied()).zip(kept) {
        let after = match kept {
            Kept::Never => break,
            Kept::Always => None,
            Kept::When(kept) => {
                let (yes, after) = (b.create_block(), b.create_block());
                b.brif(kept, yes, &[], after, &[]);
                b.switch_to_block(yes);
                Some(after)
            }
        };
        let from = (i * abi::WORD_BYTES) as i32;
        let to = ((i - 1) * abi::WORD_BYTES) as i32;
        match passed[i as usize - 1] {
            Some(Passed::Number(v)) => {
                // The registers of a new activation are NIL, which leaves the rest of the word as it has to be.
                b.store(MemKind::I32, into, tag, to + abi::TAG_OFFSET as i32);
                b.store(MemKind::F64, into, v, to + abi::BITS_OFFSET as i32);
            }
            Some(Passed::Word(head, bits)) => {
                if tried {
                    b.store(MemKind::I64, callee, zero, from);
                    b.store(MemKind::I64, callee, zero, from + abi::BITS_OFFSET as i32);
                }
                b.store_halves(into, head, to);
                b.store(MemKind::I64, into, bits, to + abi::BITS_OFFSET as i32);
            }
            None => {
                let (head, bits) = (b.load_halves(callee, from), b.load(MemKind::I64, callee, from + abi::BITS_OFFSET as i32));
                if hands {
                    b.store(MemKind::I64, callee, zero, from);
                    b.store(MemKind::I64, callee, zero, from + abi::BITS_OFFSET as i32);
                } else {
                    retain(&mut b, tag, bits);
                }
                b.store_halves(into, head, to);
                b.store(MemKind::I64, into, bits, to + abi::BITS_OFFSET as i32);
            }
        }
        if let Some(after) = after {
            b.jump(after, &[]);
            b.switch_to_block(after);
        }
    }

    let start = b.iconst(Type::I32, 0);
    // The callee records its own rule set; the caller's is back for what follows here and after.
    let rules = field(offset_of!(abi::CallStack, rules));
    let saved = (build.sets.len() > 1).then(|| b.load(MemKind::I64, stack, rules));
    let status = if let Some(t) = target {
        let body = build.body(&mut b, &mut refs, t.unit)?;
        b.call_fn(body, &[ctx, own, start])[0]
    } else {
        let body = b.load(MemKind::I64, record, field(offset_of!(abi::Callee, body)));
        let body_sig = b.func.import_signature(body_signature());
        b.call_indirect(body_sig, body, &[ctx, own, start])[0]
    };
    if let Some(saved) = saved { b.store(MemKind::I64, stack, saved, rules); }

    // A body that returned one value is popped here, unless its activation is marked for a trace
    // or its record owns the closure as the last one.
    let [quick, take, keep, popped, put, drop, done, other] = std::array::from_fn(|_| b.create_block());
    let returned = b.iconst(Type::I32, i64::from(aot_abi::RETURNED));
    let returned = b.icmp(IntCC::Eq, status, returned);
    let mut tests = vec![returned];
    tests.extend(unmarked(build, &mut b, stack, depth));
    let owned = (!lent).then(|| {
        let owners = b.load(MemKind::I32, bits, abi::STRONG_OFFSET);
        let others = shared(&mut b, owners);
        let sticky = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
        let sticky = b.icmp(IntCC::Eq, owners, sticky);
        tests.push(b.binary(Bin::Bor, others, sticky));
        (owners, others)
    });
    let guard = emit::all(&mut b, &tests);
    b.brif(guard, quick, &[], other, &[]);

    // The body left its other registers NIL (see `aot_abi::RETURNED`): only register 0 is left.
    b.switch_to_block(quick);
    let two = b.iconst(Type::I32, 2);
    let wants = b.icmp(IntCC::Eq, want, two);
    let result = (b.load_halves(own, 0), b.load(MemKind::I64, own, abi::BITS_OFFSET as i32));
    b.brif(wants, take, &[], keep, &[]);
    b.switch_to_block(keep);
    let none = b.iconst(Type::I32, 0);
    release(&mut b, clear, ctx, own, none, own);
    b.jump(take, &[]);
    b.switch_to_block(take);
    b.store(MemKind::I64, own, zero, 0);
    b.store(MemKind::I64, own, zero, abi::BITS_OFFSET as i32);
    b.jump(popped, &[]);

    // Then its record.
    b.switch_to_block(popped);
    if let Some((owners, others)) = owned {
        let fewer = b.binary(Bin::Isub, owners, others);
        b.store(MemKind::I32, bits, fewer, abi::STRONG_OFFSET);
    }
    b.store(MemKind::I64, stack, depth, field(offset_of!(abi::CallStack, depth)));
    b.store(MemKind::I64, stack, top, field(offset_of!(abi::CallStack, top)));
    b.brif(wants, put, &[], drop, &[]);

    // The register still has the closure, which nothing reads after a call that takes it.
    b.switch_to_block(drop);
    if hands && lent {
        release(&mut b, clear, ctx, regs, a, callee);
        b.store(MemKind::I64, callee, zero, 0);
        b.store(MemKind::I64, callee, zero, abi::BITS_OFFSET as i32);
    }
    b.jump(done, &[]);

    b.switch_to_block(put);
    if !hands || lent { release(&mut b, clear, ctx, regs, a, callee); }
    if shape.number {
        let tag = b.convert(ConvOp::Wrap, Type::I32, result.0);
        give_number(&mut b, callee, tag, result.1);
    }
    b.store_halves(callee, result.0, 0);
    b.store(MemKind::I64, callee, result.1, abi::BITS_OFFSET as i32);
    b.jump(done, &[]);
    b.switch_to_block(done);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    answer(&mut b, shape.number, ok);

    b.switch_to_block(other);
    if lent { own_closure(&mut b); }
    let status = b.call_fn(leave, &[ctx, regs, a, operands, c, status])[0];
    answer(&mut b, shape.number, status);

    b.switch_to_block(missed);
    settle(&mut b, callee, &passed);
    if target.is_some() {
        // Nothing moved yet.
        b.mark_cold();
        let any = helper(build, &mut b, &mut refs, count, hands, receiver)?;
        let status = b.call_fn(any, &[ctx, regs, a, c, site])[0];
        answer(&mut b, shape.number, status);
        b.finish();
        return build.module.define_local(id, &f, &[0, 1], &[], 0, true);
    }
    // A built-in runs without the site.
    let general = build.service(&mut b, &mut refs, Service::CallSite)?;
    let native = build.service(&mut b, &mut refs, Service::CallNative)?;
    let [builtin, closure] = std::array::from_fn(|_| b.create_block());
    let tag = b.load(MemKind::I32, callee, abi::TAG_OFFSET as i32);
    let builtin_tag = b.iconst(Type::I32, i64::from(abi::NATIVE));
    let is_native = b.icmp(IntCC::Eq, tag, builtin_tag);
    b.brif(is_native, builtin, &[], closure, &[]);
    b.switch_to_block(builtin);
    // Its ways give a status alone.
    if !shape.number { super::native::lower(build, &mut b, &mut refs, ctx, callee, c, &tags, receives)?; }
    let status = b.call_fn(native, &[ctx, regs, a, operands, c, site])[0];
    answer(&mut b, shape.number, status);
    b.switch_to_block(closure);
    let status = b.call_fn(general, &[ctx, regs, a, operands, c, site])[0];
    answer(&mut b, shape.number, status);
    b.finish();
    build.module.define_local(id, &f, &[0, 1], &[], 0, true)
}

/// [`Service::ConstructEnter`] makes the instance and pushes the activation of the initializer, where `births.rs`
/// cannot do it from what that kept;
/// the helper runs its body, and pops the activation when the body returned a value that is no
/// reference, or the instance itself, and that activation holds nothing compiled code cannot let go of. With
/// `given` the object is there already, and [`Service::InitializeEnter`] pushes the activation.
fn define_construction(build: &mut Build<'_>, count: u32, given: bool, id: u32) -> Result<(), String> {
    let mut f = Function::new(&format!("{}_{count}", if given { "initialize" } else { "construct" }), signature());
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let p = b.block_params(entry).to_vec();
    let (ctx, regs, a, scratch, imm) = (p[0], p[1], p[2], p[3], p[4]);
    let mut refs = Refs::new();
    let enter = build.service(&mut b, &mut refs, if given { Service::InitializeEnter } else { Service::ConstructEnter })?;
    let leave = build.service(&mut b, &mut refs, Service::ConstructLeave)?;
    let [entered, run, quick, other, failed, missed] = std::array::from_fn(|_| b.create_block());
    let zero = b.iconst(Type::I64, 0);
    let (operands, none) = (b.iconst(Type::I32, i64::from(count + 1)), b.iconst(Type::I32, 0));
    let word = b.iconst(Type::I64, i64::from(abi::WORD_BYTES));
    let reference = b.iconst(Type::I32, i64::from(abi::REF));

    let stack = b.load(MemKind::I64, ctx, 0);
    let top = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, top)));
    let depth = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, depth)));
    let limit = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, limit)));
    let spare = b.icmp(IntCC::Ult, depth, limit);
    check(&mut b, spare, missed);
    let (body, base) = (b.append_block_param(run, Type::I64), b.append_block_param(run, Type::I64));
    let frame_bytes = b.iconst(Type::I64, size_of::<abi::Frame>() as i64);
    let before = b.binary(Bin::Imul, depth, frame_bytes);
    if !build.ir.suspends {
        let slow = b.create_block();
        let at = super::births::At { stack, regs, a, top, depth, count };
        let body = if given { super::births::initialize(&mut b, ctx, &at, scratch, imm, slow) } else { super::births::construct(&mut b, &at, slow) };
        b.jump(run, &[body, top]);
        b.switch_to_block(slow);
    }
    let begun = b.call_fn(enter, &[ctx, regs, a, operands, scratch, if given { imm } else { none }])[0];
    let unsupported = b.iconst(Type::I32, i64::from(aot_abi::UNSUPPORTED));
    let declined = b.icmp(IntCC::Eq, begun, unsupported);
    b.brif(declined, missed, &[], entered, &[]);
    b.switch_to_block(entered);
    let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
    let began = b.icmp(IntCC::Eq, begun, ok);
    let pushed = b.create_block();
    b.brif(began, pushed, &[], failed, &[]);

    b.switch_to_block(pushed);
    let entry = if given {
        b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, result)))
    } else {
        let index = b.convert(ConvOp::Uext, Type::I64, scratch);
        let skip = b.binary(Bin::Imul, index, word);
        let cell = b.binary(Bin::Iadd, regs, skip);
        b.load(MemKind::I64, cell, abi::BITS_OFFSET as i32)
    };
    // The arguments that no parameter takes come before its registers.
    let frames = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, frames)));
    let frame = b.binary(Bin::Iadd, frames, before);
    let begins = b.load(MemKind::I64U32, frame, field(offset_of!(abi::Frame, base)));
    b.jump(run, &[entry, begins]);

    b.switch_to_block(run);
    let cells = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, cells)));
    let skip = b.binary(Bin::Imul, base, word);
    let own = b.binary(Bin::Iadd, cells, skip);
    let body_sig = b.func.import_signature(body_signature());
    let start = b.iconst(Type::I32, 0);
    let rules = field(offset_of!(abi::CallStack, rules));
    let saved = (build.sets.len() > 1).then(|| b.load(MemKind::I64, stack, rules));
    let status = b.call_indirect(body_sig, body, &[ctx, own, start])[0];
    if let Some(saved) = saved { b.store(MemKind::I64, stack, saved, rules); }

    // What the body returned stays out of the instance unless it is a reference or a function of the library.
    let returned = b.iconst(Type::I32, i64::from(aot_abi::RETURNED));
    let returned = b.icmp(IntCC::Eq, status, returned);
    let result = b.load(MemKind::I32, own, abi::TAG_OFFSET as i32);
    let native = b.iconst(Type::I32, i64::from(abi::NATIVE));
    let (small, other_kind) = (b.icmp(IntCC::Ult, result, reference), b.icmp(IntCC::Ne, result, native));
    let plain = b.binary(Bin::Band, small, other_kind);
    // The instance itself, which `R(a)` holds too.
    let index = b.convert(ConvOp::Uext, Type::I64, a);
    let instance = b.scaled_addr(regs, index, i64::from(abi::WORD_BYTES));
    let instance = b.load(MemKind::I64, instance, abi::BITS_OFFSET as i32);
    let bits = b.load(MemKind::I64, own, abi::BITS_OFFSET as i32);
    let (object, same) = (b.icmp(IntCC::Eq, result, reference), b.icmp(IntCC::Eq, bits, instance));
    let itself = b.binary(Bin::Band, object, same);
    let plain = b.binary(Bin::Bor, plain, itself);
    // They can lie elsewhere after the body.
    let frames = b.load(MemKind::I64, stack, field(offset_of!(abi::CallStack, frames)));
    let frame = b.binary(Bin::Iadd, frames, before);
    let held = field(offset_of!(abi::Frame, function)) + abi::BITS_OFFSET as i32;
    let function = b.load(MemKind::I64, frame, held);
    let target = b.load(MemKind::I32, frame, field(offset_of!(abi::Frame, target)) + abi::TAG_OFFSET as i32);
    // The class that the initializer asked for has other owners, or the runtime lets go of it.
    let untargeted = b.icmp(IntCC::Ult, target, reference);
    let (look, looked) = (b.create_block(), b.create_block());
    let released = b.append_block_param(looked, Type::I32);
    let yes = b.iconst(Type::I32, 1);
    b.brif(untargeted, looked, &[yes], look, &[]);
    b.switch_to_block(look);
    let class = b.load(MemKind::I64, frame, field(offset_of!(abi::Frame, target)) + abi::BITS_OFFSET as i32);
    let class_owners = b.load(MemKind::I32, class, abi::STRONG_OFFSET);
    // A function that is its own class has two owners here.
    let twice = b.icmp(IntCC::Eq, class, function);
    let class_owners = b.binary(Bin::Isub, class_owners, twice);
    let kept = shared(&mut b, class_owners);
    b.jump(looked, &[kept]);
    b.switch_to_block(looked);
    let owners = b.load(MemKind::I32, function, abi::STRONG_OFFSET);
    let others = shared(&mut b, owners);
    let sticky = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
    let sticky = b.icmp(IntCC::Eq, owners, sticky);
    let kept = b.binary(Bin::Bor, others, sticky);
    let alone = b.icmp(IntCC::Eq, base, top);
    let mut tests = vec![returned, plain, released, kept, alone];
    tests.extend(unmarked(build, &mut b, stack, depth));
    let guard = emit::all(&mut b, &tests);
    b.brif(guard, quick, &[], other, &[]);

    // The body left its other registers NIL (see `aot_abi::RETURNED`), and register 0 owns nothing but maybe the
    // instance.
    b.switch_to_block(quick);
    let (owned, rest) = (b.create_block(), b.create_block());
    b.brif(itself, owned, &[], rest, &[]);
    b.switch_to_block(owned);
    let count = b.load(MemKind::I32, instance, abi::STRONG_OFFSET);
    let most = b.iconst(Type::I32, i64::from(abi::STRONG_STICKY as i32));
    let counts = b.icmp(IntCC::Ne, count, most);
    let one_less = b.binary(Bin::Isub, count, counts);
    b.store(MemKind::I32, instance, one_less, abi::STRONG_OFFSET);
    b.jump(rest, &[]);
    b.switch_to_block(rest);
    let (drop, dropped) = (b.create_block(), b.create_block());
    b.brif(untargeted, dropped, &[], drop, &[]);
    b.switch_to_block(drop);
    let class = b.load(MemKind::I64, frame, field(offset_of!(abi::Frame, target)) + abi::BITS_OFFSET as i32);
    drop_other(&mut b, class);
    b.jump(dropped, &[]);
    b.switch_to_block(dropped);
    b.store(MemKind::I64, own, zero, 0);
    b.store(MemKind::I64, own, zero, abi::BITS_OFFSET as i32);
    let owners = b.load(MemKind::I32, function, abi::STRONG_OFFSET);
    let fewer = b.binary(Bin::Isub, owners, others);
    b.store(MemKind::I32, function, fewer, abi::STRONG_OFFSET);
    b.store(MemKind::I64, stack, depth, field(offset_of!(abi::CallStack, depth)));
    b.store(MemKind::I64, stack, top, field(offset_of!(abi::CallStack, top)));
    b.ret(&[ok]);

    b.switch_to_block(other);
    let status = b.call_fn(leave, &[ctx, regs, a, operands, none, status])[0];
    b.ret(&[status]);

    b.switch_to_block(failed);
    b.ret(&[begun]);

    b.switch_to_block(missed);
    let status = if given {
        b.iconst(Type::I32, i64::from(abi::NO_RESULT as i32))
    } else {
        let general = build.service(&mut b, &mut refs, Service::Construct)?;
        b.call_fn(general, &[ctx, regs, a, operands, none, none])[0]
    };
    b.ret(&[status]);
    b.finish();
    build.module.define_local(id, &f, &[0, 1], &[], 0, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_codegen::interp::{run, BufferEnv, Env};

    #[test]
    fn helpers_of_every_kind_of_call_have_their_own_number() {
        let mut seen = std::collections::BTreeSet::new();
        for count in 0..=ARGS {
            assert!(seen.insert(MAKES + count) && seen.insert(INITIALIZES + count));
            for hands in [false, true] {
                for receiver in [Receiver::None, Receiver::Copied, Receiver::Moved] {
                    assert!(variant(count, hands, receiver) < SURE);
                    assert!(seen.insert(variant(count, hands, receiver)), "{count} {hands} {receiver:?}");
                }
            }
        }
    }

    #[test]
    fn a_proven_callee_has_helpers_of_its_own() {
        let ids = |sure| {
            let target = Target { unit: MOST_UNITS - 1, quick: false, sure };
            EXPECTED + target.unit * VARIANTS + target.variant(ARGS, true, Receiver::Moved)
        };
        assert_eq!(ids(true) - ids(false), SURE);
        assert!(ids(true) < VALUED);
    }

    #[test]
    fn a_shape_adds_its_values_behind_the_operands() {
        let sig = Shape { numbers: 0b101, words: 0b010, number: true }.signature(3);
        assert_eq!(sig.params[5..], [Type::F64, Type::I64, Type::I64, Type::F64]);
        assert_eq!(sig.results, [Type::I32, Type::F64]);
        assert_eq!(Shape::default().signature(3), signature());
        assert!(NUMBER != abi::NO_RESULT && NUMBER != aot_abi::OK && NUMBER != aot_abi::RETURNED);
    }

    #[test]
    fn values_are_put_where_a_call_without_a_shape_has_them() {
        let mut f = Function::new("settle", Signature::new(vec![Type::I64, Type::F64, Type::I64, Type::I64], vec![]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        settle(&mut b, p[0], &[Some(Passed::Number(p[1])), None, Some(Passed::Word(p[2], p[3]))]);
        b.ret(&[]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0xff; 128] };
        run(&f, &mut env, &[16, 2.5f64.to_bits(), u64::from(abi::REF), 77]).unwrap();
        let word = |env: &mut BufferEnv, r: u64| (env.load(16 + r * 16 + u64::from(abi::TAG_OFFSET), 4) as u32, env.load(16 + r * 16 + u64::from(abi::BITS_OFFSET), 8));
        assert_eq!([word(&mut env, 1), word(&mut env, 3)], [(abi::NUM, 2.5f64.to_bits()), (abi::REF, 77)]);
        assert_eq!(env.load(32 + u64::from(abi::AUX_OFFSET), 4), 0);
        // The closure and an argument that is in its register stay.
        assert!(env.mem[16..32].iter().chain(&env.mem[48..64]).all(|&x| x == 0xff));
    }

    #[test]
    fn a_number_is_given_in_a_register_and_nothing_else_is() {
        let mut f = Function::new("give", Signature::new(vec![Type::I64, Type::I32, Type::I64], vec![Type::I32, Type::F64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let p = b.block_params(entry).to_vec();
        give_number(&mut b, p[0], p[1], p[2]);
        let ok = b.iconst(Type::I32, i64::from(aot_abi::OK));
        answer(&mut b, true, ok);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        for tag in [abi::NUM, abi::NIL, abi::INT, abi::REF, abi::HOLE] {
            for v in [1.5f64, -0.0, f64::NAN] {
                let mut env = BufferEnv { mem: vec![0xff; 64] };
                let out = run(&f, &mut env, &[16, u64::from(tag), v.to_bits()]).unwrap();
                if tag == abi::NUM {
                    assert_eq!(out, [u64::from(NUMBER), v.to_bits()]);
                    assert!(env.mem[16..32].iter().all(|&x| x == 0));
                } else {
                    assert_eq!(out[0], u64::from(aot_abi::OK));
                    assert!(env.mem.iter().all(|&x| x == 0xff));
                }
            }
        }
    }

    #[test]
    fn a_direct_call_gives_what_the_runtime_would_accept() {
        let arity = abi::Callee::arity;
        assert_eq!(arity(0, 3, 1, 0, false, false), Some((0, 3)));
        assert_eq!(arity(0, 3, 1, 0, false, true), Some((1, 2)));
        assert_eq!(arity(0, 3, 1, 0, true, false), Some((3, 0)));
        assert_eq!(arity(abi::MARKS_MISSING | abi::METHOD_BODY, 2, 0, 0, false, false), Some((2, 0)));
        for flags in [abi::GENERATOR_BODY, abi::ASYNC_BODY, abi::COLLECT_NAMED] { assert_eq!(arity(flags, 1, 1, 0, false, false), None); }
        assert_eq!(arity(0, 1, 1, 1, false, false), None);
    }

    #[test]
    fn any_plain_closure_names_its_function_and_nothing_else_does() {
        let mut f = Function::new("function", Signature::new(vec![Type::I64], vec![Type::I64]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let bits = b.block_params(entry)[0];
        let other = b.create_block();
        let index = function_of(&mut b, bits, other);
        b.ret(&[index]);
        b.switch_to_block(other);
        let none = b.iconst(Type::I64, -1);
        b.ret(&[none]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 256] };
        env.store(32 + u64::from(abi::VIEW_OFFSET), 8, 96);
        let marker = 96 + offset_of!(abi::Direct, length) as u64;
        for (index, captures) in [(0, 0), (7, 2), (70_000, u16::MAX)] {
            env.store(marker, 8, abi::closure_marker(index, captures));
            assert_eq!(run(&f, &mut env, &[32]).unwrap(), [u64::from(index)]);
        }
        for invalid in [0, abi::PACKED_VIEW, 192] {
            env.store(marker, 8, invalid);
            assert_eq!(run(&f, &mut env, &[32]).unwrap(), [u64::MAX]);
        }
        // The view of a cell is odd and never read.
        env.store(32 + u64::from(abi::VIEW_OFFSET), 8, 4097);
        assert_eq!(run(&f, &mut env, &[32]).unwrap(), [u64::MAX]);
    }

    #[test]
    fn a_record_accepts_its_range_of_arguments() {
        let mut f = Function::new("accepts", Signature::new(vec![Type::I64, Type::I32], vec![Type::I32]));
        let mut b = FunctionBuilder::new(&mut f);
        let entry = b.create_entry_block();
        let (record, given) = (b.block_params(entry)[0], b.block_params(entry)[1]);
        let fits = accepts(&mut b, record, given);
        b.ret(&[fits]);
        b.finish();
        lumen_codegen::verify::verify(&f).unwrap();
        let mut env = BufferEnv { mem: vec![0; 64] };
        let none = abi::Callee::NONE;
        for (least, span) in [(0, 0), (0, 2), (1, 2), (3, 0), (none.least, none.span)] {
            env.store(8 + offset_of!(abi::Callee, least) as u64, 4, u64::from(least));
            env.store(8 + offset_of!(abi::Callee, span) as u64, 4, u64::from(span));
            for given in 0..=ARGS + 1 {
                let expected = least <= given && given - least <= span;
                assert_eq!(run(&f, &mut env, &[8, u64::from(given)]).unwrap(), [u64::from(expected)], "{given} of {least}+{span}");
            }
        }
    }
}
