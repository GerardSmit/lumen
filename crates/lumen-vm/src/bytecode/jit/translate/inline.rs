//! Callees run in place of their call (`Lang::CALL_FEEDBACK`): when the interpreter saw a call
//! site enter one prototype whose body is a short straight line of reads, arithmetic and
//! stores of numbers and booleans, native code evaluates that body on the caller's registers
//! without a frame. Its stores wait until the body's last guard, so any guard that fails
//! (another callee, a cache miss, a non-number operand) branches to the real call, which starts
//! over.
mod loops;
mod copies;
mod suspended;
mod made;
mod memory;
mod resume;
mod sorts;
mod steps;
mod stretch;
mod texts;
mod words;

pub(in crate::bytecode::jit) use stretch::Misses;
pub(super) use stretch::Stretching;
pub(super) use words::{signature, OnWords};

use loops::{computes_with, loops_of, runs_long, Ends};
use made::On;
use words::{any_on_words, called_on_words};

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_codegen::{AliasClass, AliasSet, BinaryOp, Block, CallEffects, ConvOp, FloatCC, IntCC, MemFlags, MemKind, Type, Value as V};

use super::table::ElemPath;
use super::{fcc, Fallback, Src, Tr, PAYLOAD, VS};
use crate::bytecode::jit::analyze::Kind;
use crate::bytecode::jit::frozen::{Captured, Frozen, Settled, Text};
use crate::bytecode::jit::profile::{Samples, ALL_WAYS};
use crate::bytecode::jit::{
    analyze, emit, helpers, off, Bound, EntryReg, ExtJit, FieldName, GlobalAt, Int32Op, Known, MayWrite, NativeUse, OwnUse, PackFns, RecordKind,
    RecordMake, Steady, WordGives,
};
use crate::bytecode::op::{CmpOp, Op, CMP_NEGATE, NIL_NULL};
use crate::bytecode::{ArithOp, Callee, EachOp, Lang, PassedArgs, PassedCall, Proto};
use crate::exec::native::{HANDLE_AS_I64, PTR, PTR_MEM};
use crate::kind::Kinds;
use crate::value::{PackLayoutInfo, VmValue};

/// Code words of the longest body run in place.
pub(in crate::bytecode::jit) const MAX_WORDS: usize = 144;
/// Code words of all the bodies one call runs in place.
const MAX_TREE_WORDS: usize = 192;
/// Code words of all the bodies that one compilation tries in place. One given up gives back what it took of
/// the room there is, and one that calls itself through what it is given would be tried twice as often with
/// each call deeper.
const MOST_PLACED: usize = 512;
/// The ways to one return that end each on its own.
const MOST_RETURNS: usize = 5;
/// Code words that an instruction counts for which is evaluated once more, for ways that stay apart.
const APART_COST: usize = 4;
/// How often a body evaluated in part has to get to a return that way.
const USUAL: f32 = 0.7;
/// Calls deep, counting the one run in place, that a function of any length may be. With each call more only half
/// as long a one: what runs there runs no less often, but there are more and more of them.
const MAX_DEPTH: usize = 4;
/// Code words of a function that takes less than a call of it, and how deep those may be.
const SMALL: usize = 24;
const DEEPEST: usize = 10;

/// Whether `q` may run in place `depth` calls deep.
pub(in crate::bytecode::jit) fn nests<L: Lang>(q: &Frozen<L>, depth: usize) -> bool {
    depth <= MAX_DEPTH || depth < DEEPEST && q.code.len() <= SMALL.max(MAX_WORDS >> (depth - MAX_DEPTH))
}

/// What a callee register holds while its body is evaluated.
#[derive(Clone, Copy)]
pub(super) enum Iv {
    /// The value of a caller register (in its slot: the call synced its window).
    Reg(usize),
    Nil,
    Num(V),
    Bool(V),
    /// A borrowed word read from an object.
    Word(V, PackFns),
    /// The value at an address and offset: a captured variable's cell.
    Mem(V, i32),
    /// An object that was not made: `Stretching::records` has its fields.
    Rec(usize),
    /// A cell that was not made: `State::cells` has what it holds.
    Cell(usize),
    /// A function that was not made: `Stretching::fns` has what it captures.
    Fn(usize),
    /// The list of so many words that a walk left ([`crate::bytecode::jit::EachList`]). It is made as
    /// the stretch ends, which is right behind the walk.
    List(V),
}

impl Iv {
    /// Whether both are the same value of one evaluation.
    fn same(self, other: Iv) -> bool {
        match (self, other) {
            (Iv::Reg(x), Iv::Reg(y)) => x == y,
            (Iv::Word(x, _), Iv::Word(y, _)) | (Iv::Num(x), Iv::Num(y)) | (Iv::Bool(x), Iv::Bool(y)) => x == y,
            (Iv::Mem(x, i), Iv::Mem(y, j)) => x == y && i == j,
            (Iv::Rec(x), Iv::Rec(y)) | (Iv::Cell(x), Iv::Cell(y)) | (Iv::Fn(x), Iv::Fn(y)) => x == y,
            (Iv::List(x), Iv::List(y)) => x == y,
            (Iv::Nil, Iv::Nil) => true,
            _ => false,
        }
    }

    /// Its word, if it is one.
    fn word(self) -> Option<V> {
        if let Iv::Word(w, _) = self { Some(w) } else { None }
    }

    /// Whether it is an object that was not made.
    fn unmade(self) -> bool {
        matches!(self, Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_))
    }
}

/// A callee register on one way through a body.
#[derive(Clone, Copy)]
enum Slot {
    /// What the call gave it (`Lang::jit_entry_reg`), not read yet.
    Entry,
    Val(Iv),
    /// Different on the ways that meet here: a read gives up.
    Unknown,
}

/// An element walk [`Tr::each_call`] runs.
struct Walk {
    op: EachOp,
    /// Tag and payload word of the walk's native.
    word: (u8, u64),
    len: for<'f> fn(&mut lumen_codegen::FunctionBuilder<'f>, V, Block) -> V,
    es: crate::bytecode::jit::ElemSpec,
    /// `FrameLeaves::inline`.
    bind: (usize, u64),
    fn_tag: u8,
}

/// A call whose callee runs in place.
struct Body<'a, L: Lang> {
    q: &'a Frozen<L>,
    /// The values in the register below the function and in the argument registers.
    recv: Option<Iv>,
    args: Vec<Iv>,
    /// The address of what the callee captured; none for the function's own instructions and for a
    /// function that was not made, `made` of `Stretching::fns`.
    upvals: Option<V>,
    /// Its closure, when the code is for no other.
    only: Option<&'a Captured<L>>,
    made: Option<usize>,
    /// The function itself; none: the running one of the frame that has the registers.
    func: Option<Iv>,
    /// The address of the callee's bound words (`Lang::jit_bind`).
    words: Option<Bound>,
    /// Where a failed guard goes.
    bail: Cell<Block>,
    depth: usize,
    /// The pcs of a stretch of the function's own instructions (see `stretch`).
    own: Option<(usize, usize)>,
    /// It is all of the function itself, entered on words (see `words`).
    whole: bool,
    /// The call it runs for, when a frame can be made for it (see `resume`).
    site: Option<Site<'a, L>>,
    /// [`Ways::only`].
    ways: Option<Rc<[bool]>>,
}

/// What a body is evaluated in.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Within {
    /// Code that makes the call anew when a guard fails.
    Call,
    /// A stretch.
    Stretch,
    /// One that can be left anywhere in the body, and so can make calls.
    Points,
    /// All of a function entered on words, where an instruction can also run by itself.
    Steps,
}

/// What [`Tr::run`] evaluates of a callee.
struct Ways {
    /// The code words of it.
    words: usize,
    /// By pc, the instructions of the usual ways from the entry to a return, when it is no more
    /// than those: the others are left to the call.
    only: Option<Rc<[bool]>>,
}

/// Why a function, or an instruction of one, is not evaluated on values.
enum Why {
    Long(usize),
    Back(usize),
    Endless,
    Arity(usize),
    Callees(usize),
    Deep(usize),
    Calls(Box<str>, usize, Rc<Result<Ways, Why>>),
    Op(Op, usize),
    Ext(u8, usize),
    Leaves(usize),
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Long(words) => write!(f, "is not a short fixed-arity body ({words} words)"),
            Why::Back(at) => write!(f, "jumps back at {at}"),
            Why::Endless => write!(f, "does not return"),
            Why::Arity(at) => write!(f, "has a call of no fixed arity at {at}"),
            Why::Callees(at) => write!(f, "has a call of no one callee at {at}"),
            Why::Deep(at) => write!(f, "has a call too deep at {at}"),
            Why::Calls(name, at, why) => {
                write!(f, "calls {name} at {at}, which ")?;
                why.as_ref().as_ref().err().map_or(Ok(()), |why| why.fmt(f))
            }
            Why::Op(op, at) => write!(f, "has {op:?} at {at}"),
            Why::Ext(op, at) => write!(f, "has extension op {op} at {at}"),
            Why::Leaves(at) => write!(f, "keeps leaving at {at}"),
        }
    }
}

thread_local! {
    /// [`leaf_ways`] so far in this compilation, by prototype, call depth and what in.
    static WAYS: std::cell::RefCell<lumen_common::fasthash::FastMap<(usize, usize, Within), Rc<Result<Ways, Why>>>> = Default::default();
}

/// Feedback moves on and prototypes go: what [`leaf_ways`] found holds for one compilation.
pub(super) fn forget_ways() {
    WAYS.with_borrow_mut(|w| w.clear());
    words::forget();
}

/// The call of a [`Body`], and the registers of the calling one at it.
struct Site<'a, L: Lang> {
    up: &'a Body<'a, L>,
    env: Vec<Slot>,
    pc: usize,
    len: usize,
    a: usize,
    want: i32,
    callee: Iv,
    /// What the callee fills the object for that it has for its receiver ([`RecordFill`], [`PassedCall::fills`]).
    fills: Option<Iv>,
}

impl<L: Lang> Body<'_, L> {
    /// Whether the interpreter can go on in the middle of it.
    fn resumes(&self) -> bool {
        self.own.is_some() || self.whole || self.site.as_ref().is_some_and(|s| s.up.resumes())
    }

    /// Whether its instructions are the function's own: one that does not evaluate ends evaluation.
    fn itself(&self) -> bool {
        self.own.is_some() || self.whole
    }
}

/// An exception handler that code entered.
#[derive(Clone, Copy, PartialEq)]
struct Handler {
    /// [`Body::depth`] of the one that did.
    depth: usize,
    /// The register that gets the exception, and where it goes on.
    reg: usize,
    catch: usize,
}

/// What is known on one way through a [`Body`].
#[derive(Clone)]
struct State {
    env: Vec<Slot>,
    /// The fields it read or wrote, with what they hold.
    reads: Vec<Field>,
    /// The stores to do once no guard is left, in order.
    writes: Vec<Write>,
    /// The exception handlers it entered and did not leave, and how many entered before it left.
    handlers: Vec<Handler>,
    popped: u32,
    /// What the cells hold that were not made, by the number `Iv::Cell` gives them.
    cells: Vec<Slot>,
    /// Where a failed guard goes on, of `Stretching::points`; none: at the start.
    point: Option<usize>,
    /// It had effects since: the next instruction starts with a point. No store is pending.
    fresh: bool,
    /// The unmade objects made after all, or changed, with the values that are them now; none: not
    /// known here.
    made: Vec<(Iv, Option<Iv>)>,
    /// The instruction of the function itself evaluated last on this way.
    last: usize,
    /// Words that lost their place to another value, with the references the places had: what was read
    /// from there, or from what they keep, is good as long as the stretch has these.
    owed: Vec<(V, PackFns)>,
}

impl State {
    fn new(registers: usize) -> State {
        State {
            env: vec![Slot::Entry; registers],
            reads: Vec::new(),
            writes: Vec::new(),
            handlers: Vec::new(),
            popped: 0,
            cells: Vec::new(),
            point: None,
            fresh: false,
            made: Vec::new(),
            last: 0,
            owed: Vec::new(),
        }
    }

    /// `v`, or what it is since it was made or changed.
    fn now(&self, mut v: Iv) -> Option<Iv> {
        while let Some(&(_, now)) = self.made.iter().find(|(of, _)| of.same(v)) {
            v = now?;
        }
        Some(v)
    }

    /// Have every register and cell hold what its value is now.
    fn renew(&mut self) {
        if self.made.is_empty() {
            return;
        }
        for k in 0..self.env.len() + self.cells.len() {
            let Slot::Val(v) = self.at(k) else { continue };
            let slot = self.now(v).map_or(Slot::Unknown, Slot::Val);
            match k.checked_sub(self.env.len()) {
                None => self.env[k] = slot,
                Some(c) => self.cells[c] = slot,
            }
        }
    }

    /// Register `r`, or past the registers what an unmade cell holds.
    fn at(&self, r: usize) -> Slot {
        match self.env.get(r) {
            Some(&slot) => slot,
            None => self.cells.get(r - self.env.len()).copied().unwrap_or(Slot::Unknown),
        }
    }

    /// Forget what was read that only the place it was read from keeps.
    fn forget_lent(&mut self) {
        let lent = |v: Iv| matches!(v, Iv::Word(..) | Iv::Mem(..));
        self.reads.retain(|r| !lent(r.obj) && !lent(r.value));
    }

    /// Give away the code's own reference to the value of `w`: whether there is one.
    fn give(&mut self, w: V) -> bool {
        let k = self.owed.iter().rposition(|o| o.0 == w);
        k.map(|k| self.owed.remove(k)).is_some()
    }

    fn wrote_elem(&self) -> bool {
        self.writes.iter().any(|w| matches!(w, Write::Elem { .. }))
    }
}

#[derive(Clone, Copy)]
struct Field {
    obj: Iv,
    key: Key,
    value: Iv,
    /// The value is what the place of the field has, not what some function gave for it.
    placed: bool,
}

#[derive(Clone, Copy)]
enum Write {
    /// The field `key` of `obj`, held at `at` (`FieldSet::plain_ref`).
    Field { obj: Iv, key: Key, at: V, word: V },
    /// The word of the cell in `cell`, whose handle is `ptr`.
    Cell { cell: Iv, ptr: V, word: V },
    /// The element of kind `kind` of a view, at `at` (`ElemViewRef`).
    Elem { at: V, n: V, kind: u8 },
}

impl Write {
    fn same(self, other: Write) -> bool {
        match (self, other) {
            (Write::Field { obj: x, key: k, at: a, word: v }, Write::Field { obj: y, key: l, at: b, word: w }) => {
                x.same(y) && k == l && a == b && v == w
            }
            (Write::Cell { ptr: p, word: v, .. }, Write::Cell { ptr: q, word: w, .. }) => p == q && v == w,
            (Write::Elem { at: a, n: v, kind: k }, Write::Elem { at: b, n: w, kind: l }) => a == b && v == w && k == l,
            _ => false,
        }
    }
}

/// A field's key: the constant `k` of the prototype at `q`, and the word of the name it is where that
/// is known. Without one, only keys of one prototype tell fields apart.
#[derive(Clone, Copy)]
struct Key {
    name: Option<u64>,
    q: usize,
    k: usize,
}

impl Key {
    /// The key whose payload word is `word`, which only operations on the entries of an object itself
    /// know.
    fn own(word: usize) -> Key { Key { name: None, q: 0, k: word } }
    /// Whether both may name one field.
    fn may_alias(self, other: Key) -> bool {
        match (self.name, other.name) {
            (Some(x), Some(y)) => x == y,
            _ => self.q != other.q || self.k == other.k,
        }
    }
}

impl PartialEq for Key {
    fn eq(&self, other: &Key) -> bool {
        match (self.name, other.name) {
            (Some(x), Some(y)) => x == y,
            _ => (self.q, self.k) == (other.q, other.k),
        }
    }
}

/// The field that an instruction stores to.
struct FieldAt<L: Lang> {
    /// Its inline cache.
    cells: *const Cell<L::Ic>,
    key: Key,
    /// The constant that is its name; a key of the object itself is none.
    k: Option<usize>,
}

impl<L: Lang> Clone for FieldAt<L> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<L: Lang> Copy for FieldAt<L> {}

/// A call run in place usually has one result. When a caller immediately
/// examines records of different kinds, let it do that on each return path.
enum Answer {
    One(Iv),
    Apart(Vec<(Block, State)>),
}

impl Answer {
    fn one(self) -> Option<Iv> {
        match self {
            Self::One(v) => Some(v),
            Self::Apart(_) => None,
        }
    }
}

/// Where evaluation goes after an instruction.
enum Flow {
    Next,
    Goto(usize),
    /// To `target` when `cond` (negated with `negate`) holds, else on.
    Branch(V, bool, usize),
    Ret(Iv),
    /// A step of a loop to an element, if `more`.
    Step { to: Element, more: V },
    /// Behind the instruction on each of these, which stay apart.
    Ways(Vec<(Block, State)>),
    /// Behind the instruction on each of these, which meet there.
    Meet(Vec<(Block, State)>),
    /// A step that made the following test unnecessary.
    Stepped(Vec<(usize, Block, State)>),
    /// Never past the instruction.
    Never,
}

/// The ways from instructions of a region to others.
struct Onward {
    region: std::ops::Range<usize>,
    /// The first instruction of the region, when it heads a loop.
    head: Option<usize>,
    /// What of the region is not evaluated with it.
    holes: Vec<usize>,
    /// Those to instructions of the region that evaluation did not reach yet.
    pending: BTreeMap<usize, Vec<(Block, State)>>,
    leaves: BTreeMap<usize, Vec<(Block, State)>>,
    backs: Vec<(Block, State)>,
}

impl Onward {
    fn stays_in(&self, t: usize) -> bool {
        self.region.contains(&t) && !self.holes.contains(&t)
    }

    /// `way` goes on at `t`: forward, back to the head, or back to that of a loop around the region.
    fn to(&mut self, t: usize, way: (Block, State)) {
        if self.head == Some(t) {
            self.backs.push(way);
        } else {
            let ways = if self.stays_in(t) { &mut self.pending } else { &mut self.leaves };
            ways.entry(t).or_default().push(way);
        }
    }

    fn next_reached(&self) -> Option<usize> {
        self.pending.keys().next().copied()
    }
}

/// What a step of a loop gets to.
#[derive(Clone, Copy)]
enum Element {
    /// The one in `word`, at `index`.
    At { word: V, index: V },
    /// The one with the first of `words`, or the pair with both; the loop is at `position` then.
    Entry { words: [V; 2], pair: bool, position: V },
    /// The index alone or, with a word, the pair of both. The loop is at `position` then.
    Placed { word: Option<V>, index: V, position: V },
}

/// How the unmade things of the ways into a block meet.
#[derive(Default)]
struct Met {
    /// Those that places name and that are now another value on each way.
    names: Vec<Iv>,
    /// By way, unmade objects of one kind that each place has in place of the others.
    objects: Vec<Vec<usize>>,
}

impl Met {
    /// Which of [`Met::objects`] `slots`, of one place on each way, hold.
    fn object(&self, slots: &[Slot]) -> Option<usize> {
        let is = |slot: &Slot, r: usize| matches!(slot, Slot::Val(Iv::Rec(x)) if *x == r);
        self.objects.iter().position(|recs| recs.iter().zip(slots).all(|(&r, slot)| is(slot, r)))
    }
}

/// How the values of a register on the ways into a block meet.
#[derive(Clone, Copy)]
enum Join {
    Keep(Slot),
    Num,
    Bool,
    Word(PackFns),
}

impl<'a, L: Lang> Tr<'a, '_, L> {
    /// The function to run in place of the call at `pc`, if its body qualifies.
    pub(super) fn inline_target(&self, pc: usize, c: usize) -> Option<&'a Frozen<L>> {
        if self.aot || !L::CALL_FEEDBACK || !(1..=2).contains(&c) || L::JIT_FRAME.and_then(|f| f.inline).is_none() {
            return None;
        }
        let q = self.p.jit.callee_at(pc)?;
        let ways = leaf_ways(q, 0, Within::Call);
        if crate::bytecode::jit::log_enabled() {
            let how = match &*ways {
                Ok(Ways { only: None, .. }) => "runs in place".into(),
                Ok(_) => "runs in place in part".into(),
                Err(why) => why.to_string(),
            };
            eprintln!("[vm-jit] {}@{pc}: callee {} {how}", &*self.p.name, &*q.name);
        }
        ways.is_ok().then_some(q)
    }

    /// Evaluate `q` for the call in `R(a)` with `nargs` arguments and store its result in
    /// `R(a)` (nil when `c` drops it), then jump to `join`; every guard branches to `bail`, and so does every way through
    /// the body that turns out not to qualify. `words` addresses the callee's bound words.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn inline_leaf(&mut self, pc: usize, q: &Frozen<L>, a: usize, nargs: usize, c: usize, closure: V, words: V, bail: Block, join: Block) {
        let recv = (L::CALL_RECEIVER && a > 0).then_some(Iv::Reg(a - 1));
        let args = (0..nargs).map(|k| Iv::Reg(a + 1 + k)).collect();
        let (upvals, words, bails) = (Some(self.upvals_of(closure)), Some(Bound::At(words)), Cell::new(bail));
        let Ok(ways) = &*leaf_ways(q, 0, Within::Call) else {
            self.fb.jump(bail, &[]);
            return;
        };
        let func = Some(Iv::Reg(a));
        let body = Body { q, recv, args, upvals, only: None, made: None, func, words, bail: bails, depth: 0, own: None, whole: false, site: None, ways: ways.only.clone() };
        let entry = State::new(q.max_stack as usize);
        let mut budget = MAX_TREE_WORDS.saturating_sub(ways.words);
        if let Some((v, s)) = self.walk(&body, entry, &mut budget) {
            self.count_call();
            let v = if c == 1 { Iv::Nil } else { v };
            if self.inline_result(pc, v, a, &s.writes, bail, join).is_none() && !self.fb.is_filled() {
                self.fb.jump(bail, &[]);
            }
        }
    }

    /// The call at `pc` of `R(a)` with the one argument `R(a + 1)`, when the site called one
    /// element walk ([`Lang::each_call`]) and the argument is a closure this function made of a
    /// body that runs in place: the walk over the receiver's elements with that body evaluated
    /// for each. A failed guard makes the call anew; the body stores nothing, so a walk stopped
    /// partway changed nothing.
    pub(super) fn each_call(&mut self, pc: usize, a: usize, n: usize) -> bool {
        if self.aot || !L::EACH || !L::CALL_RECEIVER || n != 1 || a == 0 || self.outer.is_some() {
            return false;
        }
        let (Some(site), Some(len), Some(es), Some((word, mask)), Some(cs)) = (
            self.p.jit.native_at(pc),
            L::JIT_EACH,
            L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8),
            L::JIT_FRAME.and_then(|f| f.inline),
            self.spec.call,
        ) else {
            return false;
        };
        let NativeUse::Each(op) = site.what else { return false };
        if op.lists() || matches!(op, EachOp::Fold | EachOp::Visit) {
            return false;
        }
        let Some(q) = self.closure_made(a + 1) else { return false };
        let refused = leaf_refusal(q, 1, Within::Call);
        if crate::bytecode::jit::log_enabled() {
            let how = refused.as_ref().map_or("runs in place".into(), |why| why.to_string());
            eprintln!("[vm-jit] {}@{pc}: walk of {} {how}", &*self.p.name, &*q.name);
        }
        if refused.is_some() || [a - 1, a, a + 1].iter().any(|&r| self.var(r).is_some()) {
            return false;
        }
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let walk = Walk { op, word: site.word, len, es, bind: (word, mask), fn_tag: cs.tag };
        self.pin(site.pin);
        if self.each_walk(pc, a, q, walk, slow, join).is_none() && !self.fb.is_filled() {
            self.fb.jump(slow, &[]);
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        if !self.skip(pc) {
            let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        true
    }

    /// The call at `pc` of a native that works on words ([`NativeUse::Word`]) with the `n` arguments
    /// after `R(a)`, for `c - 1` results; false, emitting nothing, for any other call. The usual call
    /// is its slow path.
    pub(super) fn word_native(&mut self, pc: usize, a: usize, n: usize, c: usize) -> Result<bool, String> {
        if self.aot || !L::CALL_RECEIVER || a == 0 || !(1..=2).contains(&c) || self.outer.is_some() {
            return Ok(false);
        }
        let (Some((site, f)), Some(words)) = (self.p.jit.word_at(pc), Self::words()) else { return Ok(false) };
        if !(f.least as usize..=f.args as usize).contains(&n) || self.var(a).is_some() || self.var(a - 1).is_some() {
            return Ok(false);
        }
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        let same = self.iv_is(Iv::Reg(a), site.word.0, site.word.1).ok_or("a callee of no form")?;
        self.guard_or(same, slow);
        self.pin(site.pin);
        let hole = self.i64c(words.layout.hole as i64);
        let mut given = vec![hole; 3.max(1 + n)];
        given[0] = self.word_borrowed(words, a - 1, slow);
        for k in 0..n {
            given[1 + k] = self.word_borrowed(words, a + 1 + k, slow);
        }
        let out = self.word_result(f, words, &given, slow);
        if c == 1 && f.gives != WordGives::Own {
            self.clear_args(a, n);
            self.drop_reg(a);
            self.store_tag(a, self.spec.nil_tag);
            self.fb.jump(join, &[]);
        } else {
            // The result takes its reference before the arguments lose theirs, which may be the last
            // that keep it.
            let kept = self.fb.create_block();
            self.word_in(f, words, a, out, kept, Some(n))?;
            self.fb.switch_to_block(kept);
            self.clear_args(a, n);
            if c == 1 {
                self.drop_reg(a);
                self.store_tag(a, self.spec.nil_tag);
            }
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        if !self.skip(pc) {
            let st = self.call_pc(helpers::h_call::<L> as helpers::H1<L> as usize, pc, None);
            self.status(st, pc);
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(true)
    }

    /// The extension instruction `insn` as the call of `x`; false, emitting nothing, when it is none
    /// here.
    pub(super) fn ext_words(&mut self, pc: usize, insn: &crate::bytecode::Insn, x: crate::bytecode::jit::ExtWords) -> Result<bool, String> {
        let (ExtJit::Leaf { writes, leaf }, Some(words), false) = (L::jit_ext(insn), Self::words(), self.aot) else { return Ok(false) };
        self.before_leaf(insn, writes)?;
        self.words_or(words, x, |t| t.ext_leaf(pc, insn, writes, leaf))?;
        Ok(true)
    }

    /// The `Len` `insn` through [`Lang::JIT_LEN`].
    pub(super) fn len_words(&mut self, pc: usize, insn: &crate::bytecode::Insn) -> Result<(), String> {
        let (Some(x), Some(words)) = (crate::bytecode::jit::ExtWords::length::<L>(insn), Self::words()) else {
            return self.generic(pc, insn);
        };
        self.before_leaf(insn, Some((x.dst, 1)))?;
        self.words_or(words, x, |t| t.generic(pc, insn))
    }

    /// The call `x`, and `other` when it needs the ordinary instruction.
    fn words_or(&mut self, words: PackFns, x: crate::bytecode::jit::ExtWords, other: impl FnOnce(&mut Self) -> Result<(), String>) -> Result<(), String> {
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        let mut given = [self.i64c(words.layout.hole as i64); 3];
        for (w, &r) in given.iter_mut().zip(x.reads()) {
            *w = self.word_borrowed(words, r.into(), slow);
        }
        let out = self.word_result(x.call, words, &given, slow);
        self.word_to(x.dst as usize, out, words, slow, join)?;
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        other(self)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(())
    }

    /// What the function of `f` gives for `given`: the receiver and two arguments or three, holes for those
    /// that are missing.
    pub(super) fn call_word(&mut self, f: &crate::bytecode::jit::WordFn, given: &[V], effects: CallEffects) -> V {
        let call = match f.wide {
            Some(wide) if given.len() > 3 => wide as usize,
            _ => f.call as usize,
        };
        let mut types = vec![Type::I64; 1 + given.len()];
        types[0] = PTR;
        let h = self.helper(call, &types, Some(Type::I64));
        let args: Vec<V> = std::iter::once(self.lang).chain(given.iter().copied()).collect();
        self.fb.call_fn_with(h, &args, effects)[0]
    }

    /// The word `f` gives for `given`; to `slow` when it needs the ordinary instruction.
    pub(super) fn word_result(&mut self, f: crate::bytecode::jit::WordFn, words: PackFns, given: &[V], slow: Block) -> V {
        let got = self.fb.create_block();
        let out = self.fb.append_block_param(got, Type::I64);
        let fast = f.inline.zip(self.host).and_then(|(emit, host)| {
            let few = <[V; 3]>::try_from(given).ok()?;
            let miss = self.fb.create_block();
            let w = emit(&mut self.fb, std::ptr::from_ref(host).cast(), &mut self.pins, few, miss)?;
            Some((w, miss))
        });
        if let Some((w, miss)) = fast {
            self.fb.jump(got, &[w]);
            self.fb.switch_to_block(miss);
            self.fb.mark_cold();
        }
        let w = self.call_word(&f, given, f.call_effects());
        let hole = self.i64c(words.layout.hole as i64);
        let done = self.fb.icmp(IntCC::Ne, w, hole);
        self.fb.brif(done, got, &[w], slow, &[]);
        self.fb.switch_to_block(got);
        out
    }

    /// The low bit of a packed boolean after the hole check.
    fn truth_bit(&mut self, w: V) -> V {
        let (w, one) = (self.fb.convert(ConvOp::Wrap, Type::I32, w), self.i32c(1));
        self.fb.binary(BinaryOp::Band, w, one)
    }

    /// The result `out` of `f` into `R(a)`, then to `kept`. With `n` arguments after `R(a)` a number
    /// that ends the instruction early leaves none.
    fn word_in(&mut self, f: crate::bytecode::jit::WordFn, words: PackFns, a: usize, out: V, kept: Block, n: Option<usize>) -> Result<(), String> {
        if f.gives == WordGives::Truth {
            let bit = self.truth_bit(out);
            self.drop_reg(a);
            self.raw_bool(a, bit);
            self.fb.jump(kept, &[]);
            return Ok(());
        }
        let commit = self.commit_block();
        let (numb, other) = (self.fb.create_block(), self.fb.create_block());
        if f.gives == WordGives::Number {
            self.fb.jump(numb, &[]);
        } else {
            let isn = self.word_is_num(words.layout, out);
            self.fb.brif(isn, numb, &[], other, &[]);
        }
        self.fb.switch_to_block(numb);
        if let Some(n) = n.filter(|_| self.typed.is_some_and(|(r, _)| r == a)) {
            self.clear_args(a, n);
        }
        self.num_word_to(a, out, kept, commit)?;
        if f.gives != WordGives::Number {
            self.fb.switch_to_block(other);
            let own = std::mem::replace(&mut self.own_word, f.gives == WordGives::Own);
            self.store_word_with(words, a, out, kept, commit);
            self.own_word = own;
        }
        self.leave_commit(commit, a, kept);
        Ok(())
    }

    /// An isolated field read can use the same guarded getter as a whole
    /// stretch. There is no call window at this instruction: keep the actual
    /// receiver register, and defer all stores until the last guard succeeds.
    fn getter_body(&mut self, pc: usize, i: &crate::bytecode::Insn, slow: Block, join: Block) -> Option<()> {
        let body = Body {
            q: self.p,
            recv: None,
            args: Vec::new(),
            upvals: None,
            only: self.only,
            made: None,
            func: None,
            words: None,
            bail: Cell::new(slow),
            depth: 0,
            own: None,
            whole: false,
            site: None,
            ways: None,
        };
        let obj = Iv::Reg(i.b());
        let known = self.sorted_getter(body.q, pc, obj, slow);
        let mut s = State::new(i.a() + 1);
        let mut budget = MAX_TREE_WORDS;
        if known.is_none() {
            if let Some(Flow::Meet(ways)) = self.split_getters(&body, &s, (pc, *i), obj, &mut budget) {
                let (facts, clean) = (self.facts.clone(), self.clean);
                for (b, way) in ways {
                    self.fb.switch_to_block(b);
                    (self.facts, self.clean) = (facts.clone(), clean);
                    let Slot::Val(v) = way.env[i.a()] else { return None };
                    self.inline_result(pc, way.now(v)?, i.a(), &way.writes, slow, join)?;
                }
                return Some(());
            }
        }
        let Flow::Next = self.computed_field(&body, &mut s, pc, i, obj, known, &mut budget)? else { return None };
        let Slot::Val(v) = s.env[i.a()] else { return None };
        self.inline_result(pc, s.now(v)?, i.a(), &s.writes, slow, join)
    }

    /// `GetField a, b, k` at a site with a known native or a getter body.
    pub(super) fn computed_get(&mut self, pc: usize, insn: &crate::bytecode::Insn) -> Result<bool, String> {
        let (Some(fs), Some(words)) = (L::JIT_FIELD, Self::words()) else { return Ok(false) };
        let Some(getter) = fs.getter else { return Ok(false) };
        if self.aot || self.outer.is_some() {
            return Ok(false);
        }
        let (a, b) = (insn.a(), insn.b());
        let last = pc + insn.len as usize - 1;
        let native = self.p.jit.word_at(last);
        if native.is_none()
            && (self.stretch.on || !L::CALL_FEEDBACK || !(fs.calls)(self.p.ic(insn.ic()))
                || self.p.jit.callee_at(last).is_none() && self.p.settled_at(pc).next().is_none())
        {
            return Ok(false);
        }
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        if let Some((site, f)) = native {
            let obj = self.slot_addr(b);
            let cells = self.p.ic(insn.ic()) as *const std::cell::Cell<L::Ic>;
            let Some(w) = getter(&mut self.fb, cells, obj, slow) else { return Ok(false) };
            let same = self.iv_is(Iv::Word(w, words), site.word.0, site.word.1).ok_or("a getter of no form")?;
            self.guard_or(same, slow);
            self.pin(site.pin);
            let hole = self.i64c(words.layout.hole as i64);
            let given = [self.word_borrowed(words, b, slow), hole, hole];
            let out = self.word_result(f, words, &given, slow);
            self.word_in(f, words, a, out, join, None)?;
        } else {
            let (mark, kept) = (self.fb.mark(), self.stretch.kept());
            let (facts, clean) = (self.facts.clone(), self.clean);
            let placed = self.getter_body(pc, insn, slow, join);
            // The slow read did not pass the getter's guards.
            (self.facts, self.clean) = (facts, clean);
            if placed.is_none() {
                self.fb.abandon(mark);
                self.stretch.back_to(kept);
                self.stretch.unstick();
                return Ok(false);
            }
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(true)
    }

    /// `GetIndex a, b, c` of a site that saw texts only.
    pub(super) fn text_index(&mut self, pc: usize, insn: &crate::bytecode::Insn) -> Result<bool, String> {
        let (Some(f), Some(words)) = (L::JIT_ELEM.and_then(|e| e.text), Self::words()) else { return Ok(false) };
        if self.aot || self.outer.is_some() || !self.p.jit.elem_text(pc + insn.len as usize - 1) {
            return Ok(false);
        }
        let (a, b, c) = (insn.a(), insn.b(), insn.c());
        self.boxed(a)?;
        let (slow, join) = (self.fb.create_block(), self.fb.create_block());
        let hole = self.i64c(words.layout.hole as i64);
        let given = [self.word_borrowed(words, b, slow), self.word_borrowed(words, c, slow), hole];
        let out = self.word_result(f, words, &given, slow);
        self.word_in(f, words, a, out, join, None)?;
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        self.generic(pc, insn)?;
        if !self.fb.is_filled() {
            self.fb.jump(join, &[]);
        }
        self.fb.switch_to_block(join);
        Ok(true)
    }

    /// Release the `n` arguments after `R(a)`, as the return from a call does.
    fn clear_args(&mut self, a: usize, n: usize) {
        for r in a + 1..=a + n {
            self.drop_reg(r);
            self.store_tag(r, self.spec.nil_tag);
        }
    }

    /// The prototype of the closure in `R(r)` before the current instruction, when the straight
    /// line of code leading here made it (moves followed).
    fn closure_made(&self, mut r: usize) -> Option<&'a Frozen<L>> {
        let targets: Vec<usize> = self.an.insns.iter().filter_map(|&(pc, i)| i.target(pc)).collect();
        let mut k = self.cur;
        loop {
            if k == 0 || targets.contains(&self.an.insns[k].0) {
                return None;
            }
            k -= 1;
            let (pc, i) = self.an.insns[k];
            if i.op().is_none_or(|op| op.has(crate::bytecode::op::flags::BACK)) || i.target(pc).is_some() {
                return None;
            }
            if !self.an.defs[k].contains(r) {
                continue;
            }
            let i = self.an.insns[k].1;
            match i.op()? {
                Op::Move => r = i.b(),
                Op::NewClosure => return self.p.child(i.du()),
                _ => return None,
            }
        }
    }

    fn each_walk(&mut self, pc: usize, a: usize, q: &Frozen<L>, w: Walk, bail: Block, join: Block) -> Option<()> {
        let (callee, recv, f) = (Iv::Reg(a), Iv::Reg(a - 1), Iv::Reg(a + 1));
        let same = self.iv_is(callee, w.word.0, w.word.1)?;
        self.guard_or(same, bail);
        let is_fn = self.iv_tag_is(f, w.fn_tag)?;
        self.guard_or(is_fn, bail);
        let key = self.value_handle(f)?;
        let caller = self.ptrc(self.p.at() as i64);
        let pcv = self.i32c(pc as i64);
        let (cl, cell) = self.bound_way(key, bail, (self.p.at(), pc), |t, sitep| {
            let vp = t.value_addr(f, 1 << w.fn_tag, bail).unwrap_or_else(|| t.ptrc(0));
            let h = t.helper(
                helpers::h_bind_at::<L> as helpers::HBindAt<L> as usize,
                &[PTR, PTR, PTR, PTR, Type::I32],
                Some(PTR),
            );
            t.fb.call_fn(h, &[t.frame, sitep, vp, caller, pcv])[0]
        });
        let z = self.ptrc(0);
        let bound = self.fb.icmp(IntCC::Ne, cell, z);
        self.guard_or(bound, bail);
        let (cl_proto, rc_value) = (self.lay.cl_proto, self.lay.rc_value);
        let rcw = self.fb.load_with(PTR_MEM, cl, cl_proto, super::CLOSURE_PROTO);
        let ro = self.ptrc(rc_value as i64);
        let p = self.fb.binary(BinaryOp::Iadd, rcw, ro);
        let want = self.ptrc(q.at() as i64);
        let same = self.fb.icmp(IntCC::Eq, p, want);
        self.guard_or(same, bail);
        let bits = self.fb.load_with(MemKind::I64, cell, self.lay.c_words + 8 * w.bind.0 as i32, super::SITE_WORDS);
        let m = self.i64c(w.bind.1 as i64);
        let bits = self.fb.binary(BinaryOp::Band, bits, m);
        let z64 = self.i64c(0);
        let allowed = self.fb.icmp(IntCC::Ne, bits, z64);
        self.guard_or(allowed, bail);
        let wo = self.ptrc(self.lay.c_words as i64);
        let words = self.fb.binary(BinaryOp::Iadd, cell, wo);
        self.inlined.push(q);

        let obj = self.value_addr(recv, w.es.tags, bail)?;
        let count = (w.len)(&mut self.fb, obj, bail);
        let head = self.fb.create_block();
        self.fb.head_block(head);
        let k = self.fb.append_block_param(head, Type::F64);
        let zero = self.fb.f64const(0.0);
        self.fb.jump(head, &[zero]);
        self.fb.switch_to_block(head);
        let more = self.fb.fcmp(FloatCC::Lt, k, count);
        let each = self.fb.create_block();
        let end = self.fb.create_block();
        self.fb.brif(more, each, &[], end, &[]);
        self.fb.switch_to_block(each);
        let body = Body {
            q,
            recv: Some(Iv::Nil),
            args: Vec::new(),
            upvals: Some(self.upvals_of(cl)),
            only: None,
            made: None,
            func: Some(f),
            words: Some(Bound::At(words)),
            bail: Cell::new(bail),
            depth: 1,
            own: None,
            whole: false,
            site: None,
            ways: None,
        };
        let ran = self.each_step(pc, a, q, &w, obj, k, (head, join), body);
        if ran.is_none() && !self.fb.is_filled() {
            self.fb.jump(bail, &[]);
        }
        self.fb.switch_to_block(end);
        let miss = match w.op {
            EachOp::Any => Iv::Bool(self.i32c(0)),
            EachOp::All => Iv::Bool(self.i32c(1)),
            EachOp::Find => Iv::Nil,
            EachOp::FindIndex => Iv::Num(self.fb.f64const(-1.0)),
            EachOp::Filter | EachOp::Map | EachOp::Fold | EachOp::Visit => return None,
        };
        if self.inline_result(pc, miss, a, &[], bail, join).is_none() && !self.fb.is_filled() {
            self.fb.jump(bail, &[]);
        }
        Some(())
    }

    /// One element of [`Tr::each_walk`]: index `k` of the list at `obj`, on to `head` with the
    /// next index or to `join` with the walk's result.
    #[allow(clippy::too_many_arguments)]
    fn each_step(&mut self, pc: usize, a: usize, q: &Frozen<L>, w: &Walk, obj: V, k: V, (head, join): (Block, Block), mut body: Body<'_, L>) -> Option<()> {
        let bail = body.bail.get();
        let get = w.es.get_fn(self.aot);
        let elem = Iv::Word(get(&mut self.fb, obj, k, bail), w.es.words);
        body.args = vec![elem, Iv::Num(k), Iv::Reg(a - 1)];
        let entry = State::new(q.max_stack as usize);
        let mut budget = MAX_TREE_WORDS.saturating_sub(q.code.len());
        let (v, after) = self.walk(&body, entry, &mut budget)?;
        self.count_call();
        if !after.writes.is_empty() {
            return None;
        }
        let t = self.iv_truth(v, bail)?;
        let found = self.fb.create_block();
        let next = self.fb.create_block();
        if w.op == EachOp::All {
            self.fb.brif(t, next, &[], found, &[]);
        } else {
            self.fb.brif(t, found, &[], next, &[]);
        }
        self.fb.switch_to_block(next);
        let one = self.fb.f64const(1.0);
        let k1 = self.fb.binary(BinaryOp::Fadd, k, one);
        self.fb.jump(head, &[k1]);
        self.fb.switch_to_block(found);
        let hit = match w.op {
            EachOp::Any => Iv::Bool(self.i32c(1)),
            EachOp::All => Iv::Bool(self.i32c(0)),
            EachOp::Find => elem,
            EachOp::FindIndex => Iv::Num(k),
            EachOp::Filter | EachOp::Map | EachOp::Fold | EachOp::Visit => return None,
        };
        self.inline_result(pc, hit, a, &[], bail, join)
    }

    /// Evaluate `body` from `entry` to its returns: the value it returns and the state after,
    /// with the builder in the block where they meet; `None` when every way bails.
    fn walk(&mut self, body: &Body<'_, L>, entry: State, budget: &mut usize) -> Option<(Iv, State)> {
        let rets = self.run(body, entry, budget);
        self.join_returns(body, rets)
    }

    fn join_returns(&mut self, body: &Body<'_, L>, rets: Vec<(Block, State)>) -> Option<(Iv, State)> {
        if rets.is_empty() {
            return None;
        }
        let s = self.merge(body, rets, None)?;
        match s.env[0] {
            Slot::Val(v) => Some((v, State { env: Vec::new(), ..s })),
            _ => {
                self.fb.jump(body.bail.get(), &[]);
                None
            }
        }
    }

    /// Evaluate `body` from `entry`: the ways that return, each with the value in register 0 of
    /// its state. The ways out of a stretch go on in the function's code (`Tr::leave`).
    fn run(&mut self, body: &Body<'_, L>, entry: State, budget: &mut usize) -> Vec<(Block, State)> {
        self.region(body, body.own.unwrap_or((0, usize::MAX)), None, entry, budget).rets
    }

    /// Whether the ways `a` and `b` have unmade objects of two kinds in register `r`, or one has something else there:
    /// they would have to be made where the ways meet.
    fn unlike_made(&self, a: &State, b: &State, r: usize) -> bool {
        let now = |s: &State| if let Slot::Val(v) = s.at(r) { s.now(v) } else { None };
        match (now(a), now(b)) {
            (Some(Iv::Rec(x)), Some(Iv::Rec(y))) => !self.stretch.one_kind(x, y),
            (Some(x), Some(y)) => matches!(x, Iv::Rec(_)) != matches!(y, Iv::Rec(_)),
            _ => false,
        }
    }

    /// Take out of `edges`, the ways into the instruction at `at` of `body`, those that are to stay apart from the first
    /// one, with unmade objects of other kinds in registers that are read there or later.
    fn others(&mut self, body: &Body<'_, L>, at: usize, edges: &mut Vec<(Block, State)>) -> Vec<(Block, State)> {
        if edges.len() < 2 || !(0..edges[0].1.env.len()).any(|r| edges[1..].iter().any(|e| self.unlike_made(&edges[0].1, &e.1, r))) {
            return Vec::new();
        }
        let live = self.live_at(body, at);
        let first = edges[0].1.clone();
        let apart = |t: &Self, s: &State| (0..s.env.len()).any(|r| live.contains(r) && t.unlike_made(&first, s, r));
        let (other, like) = std::mem::take(edges).into_iter().partition(|(_, s)| apart(self, s));
        *edges = like;
        other
    }

    /// Evaluate the instructions `first..end` of `body` from `entry`, the state before the first, which
    /// heads a loop if it is `head`. Jumps only go forward but for those of loops, which are evaluated
    /// as one (`Tr::looped`), so every way into an instruction is known when evaluation reaches it.
    fn region(&mut self, body: &Body<'_, L>, range: (usize, usize), head: Option<usize>, entry: State, budget: &mut usize) -> Ends {
        self.region_from(body, range, head, entry, budget, None)
    }

    /// In a suspension, start at a continuation and stop at every yield. A
    /// backedge can go to an earlier instruction, but every cycle must yield.
    fn region_from(
        &mut self, body: &Body<'_, L>, (first, end): (usize, usize), head: Option<usize>,
        entry: State, budget: &mut usize, resumed: Option<(usize, &[usize])>,
    ) -> Ends {
        let q = body.q;
        let mut deciding = std::mem::take(&mut self.stretch.deciding);
        let stays = |to: usize| (first..end).contains(&analyze::leads(|at| q.insn(at), to));
        let leaves_it = |at: usize, len: usize, target: usize| stays(target) != stays(at + len);
        let (own, itself) = (body.own.is_some(), body.itself());
        let consumer = itself && head.is_some() && self.stretch.suspended.is_some();
        let loops = if own || consumer || resumed.is_some() || !self.stretch.on { Vec::new() } else { loops_of(q).unwrap_or_default() };
        let holes = match resumed {
            Some((_, yields)) => yields.to_vec(),
            None => self.stretch.holes.iter().filter(|_| own).map(|&k| self.an.insns[k].0).collect(),
        };
        let mut ways = Onward { region: first..end, head, holes, pending: BTreeMap::new(), leaves: BTreeMap::new(), backs: Vec::new() };
        let mut rets: Vec<(Block, State)> = Vec::new();
        let mut cur = Some(entry);
        let mut at = resumed.map_or(first, |(pc, _)| pc);
        let around = (!itself).then(|| self.stretch.enter(q));
        loop {
            if resumed.is_some() {
                if *budget == 0 {
                    self.stretch.fail(self.stretch.step);
                    break;
                }
                *budget -= 1;
                if !ways.stays_in(at) {
                    let b = self.fb.create_block();
                    self.fb.jump(b, &[]);
                    ways.to(at, (b, cur.take().expect("an entry at a yield")));
                    break;
                }
            }
            self.begin_at(body, at);
            let mut edges = ways.pending.remove(&at).unwrap_or_default();
            // Planning does not get to a return behind a way that is rare as a rule. A stretch ends there.
            if own && !consumer && q.insn(at).is_some_and(|i| i.op() == Some(Op::Return)) {
                if let Some(s) = cur.take() {
                    let b = self.fb.create_block();
                    self.fb.jump(b, &[]);
                    edges.push((b, s));
                }
                self.stretch.holes.push(self.an.index(at));
                ways.leaves.entry(at).or_default().extend(edges);
                match ways.next_reached() {
                    Some(t) => at = t,
                    None => break,
                }
                continue;
            }
            if !consumer && !edges.is_empty() && edges.len() < MOST_RETURNS && q.insn(at).is_some_and(|i| i.op() == Some(Op::Return)) {
                if let Some(s) = cur.take() {
                    let b = self.fb.create_block();
                    self.fb.jump(b, &[]);
                    edges.insert(0, (b, s));
                }
                for (b, s) in edges {
                    self.fb.switch_to_block(b);
                    rets.extend(self.return_way(body, s, at, budget));
                }
                if itself && self.stretch.stuck() {
                    break;
                }
                match ways.next_reached() {
                    Some(t) => at = t,
                    None => break,
                }
                continue;
            }
            let mut apart = false;
            let state = match cur.take().and_then(|s| self.ready(body, s, at)) {
                Some(s) if edges.is_empty() => Some(s),
                fall => {
                    if let Some(s) = fall {
                        let b = self.fb.create_block();
                        self.fb.jump(b, &[]);
                        edges.insert(0, (b, s));
                    }
                    // The others wait here, while what follows the instruction waits at its own pc. Never have a
                    // loop twice, or spend beyond the budget.
                    if self.stretch.on && body.resumes() && !deciding && *budget >= APART_COST
                        && head != Some(at) && !loops.iter().any(|l| l.0 == at)
                    {
                        let other = self.others(body, at, &mut edges);
                        if !other.is_empty() {
                            *budget -= APART_COST;
                            ways.pending.insert(at, other);
                            apart = true;
                        }
                    }
                    if edges.is_empty() { None } else { self.merge(body, edges, Some(at)) }
                }
            };
            let mut state = state.and_then(|s| self.ready(body, s, at));
            if let Some(&(_, over)) = loops.iter().find(|l| l.0 == at && head != Some(at)) {
                if let Some(s) = state.take() {
                    let Some(ends) = self.looped(body, s, at, over, budget) else {
                        crate::bytecode::jit::log_with(|| format!("{}: the loop at {at} does not run in place", q.name));
                        self.stretch.fail(self.stretch.step);
                        break;
                    };
                    rets.extend(ends.rets);
                    for (t, out) in ends.leaves {
                        out.into_iter().for_each(|way| ways.to(t, way));
                    }
                }
                match ways.next_reached() {
                    Some(t) => at = t,
                    None => break,
                }
                continue;
            }
            if let Some(s) = &state {
                let b = self.bail(body, s);
                body.bail.set(b);
            }
            let flow = state.and_then(|mut s| {
                let i = q.insn(at)?;
                if itself {
                    s.last = at;
                }
                let before = (!itself).then(|| (self.fb.mark(), self.stretch.kept(), body.bail.get()));
                let flow = if consumer {
                    self.consumer_step(body, &mut s, at, i, budget)
                } else if body.whole {
                    self.any_step(body, &mut s, at, i, budget)
                } else if !itself && self.stretch.is_worn() {
                    None
                } else {
                    self.leaf_step(body, &mut s, at, i, budget)
                };
                if flow.is_none() {
                    if let Some((mark, kept, bail)) = before {
                        // What it did so far may lead nowhere.
                        self.fb.abandon(mark);
                        self.stretch.back_to(kept);
                        body.bail.set(bail);
                    }
                    if itself {
                        self.stretch.fail(at);
                    } else {
                        crate::bytecode::jit::log_with(|| format!("{}: {:?} at {at} does not run in place", q.name, i.op().ok_or(i.opcode())));
                    }
                    if !self.fb.is_filled() {
                        self.fb.jump(body.bail.get(), &[]);
                    }
                }
                Some((flow?, s, i))
            });
            if itself && self.stretch.stuck() {
                break;
            }
            // One way of a branch whose condition is known.
            let flow = flow.map(|(flow, s, i)| {
                let Flow::Branch(cond, negate, target) = flow else { return (flow, s, i) };
                let Some(bits) = self.fb.func.const_bits(cond) else {
                    self.stretch.undecided |= deciding && leaves_it(at, i.len as usize, target);
                    return (flow, s, i);
                };
                deciding &= !leaves_it(at, i.len as usize, target);
                let taken = (bits as u32 != 0) != negate;
                let goes = if taken { target } else { at + i.len as usize };
                let out = body.ways.as_ref().is_some_and(|ways| !ways[goes]);
                (if out { flow } else if taken { Flow::Goto(target) } else { Flow::Next }, s, i)
            });
            if self.stretch.undecided {
                break;
            }
            let mut on = None;
            match flow {
                Some((Flow::Next, s, i)) => on = Some((at + i.len as usize, s)),
                Some((Flow::Goto(t), s, _)) => {
                    let b = self.fb.create_block();
                    self.fb.jump(b, &[]);
                    ways.to(t, (b, s));
                }
                Some((Flow::Branch(cond, negate, target), s, i)) => {
                    let next = at + i.len as usize;
                    let rare = if !self.stretch.wide() && self.on_words.guard_branch(|| q.jit.ways(at, i)) {
                        q.rare_way(at, i)
                    } else {
                        None
                    };
                    let out = |t: usize| body.ways.as_ref().is_some_and(|ways| !ways[t]);
                    let (yes, no) = (self.fb.create_block(), self.fb.create_block());
                    self.fb.brif(cond, yes, &[], no, &[]);
                    if let Some((jumped, fell)) = q.jit.ways(at, i) {
                        let (then, other) = if negate { (fell, jumped) } else { (jumped, fell) };
                        self.fb.mark_odds(then, other);
                    }
                    let (taken, fall) = if negate { (no, yes) } else { (yes, no) };
                    self.fb.switch_to_block(taken);
                    self.went(cond, !negate);
                    if out(target) {
                        self.end_unusual(body, &s, target);
                    } else if rare != Some(target) || !self.end_strange(body, &s, (at, i), target, true) {
                        ways.to(target, (taken, s.clone()));
                    }
                    self.fb.switch_to_block(fall);
                    self.went(cond, negate);
                    if out(next) {
                        self.end_unusual(body, &s, next);
                    } else if rare != Some(next) || !self.end_strange(body, &s, (at, i), next, false) {
                        on = Some((next, s));
                    }
                }
                Some((Flow::Ret(v), mut s, _)) => {
                    let b = self.fb.create_block();
                    self.fb.jump(b, &[]);
                    s.env = vec![Slot::Val(v)];
                    rets.push((b, s));
                }
                Some((Flow::Step { to: element, more }, s, i)) => {
                    let next = at + i.len as usize;
                    // The planner made sure of the test of the flag.
                    let j = q.insn(next);
                    let test = j.and_then(|j| Self::step_ways(&j, next));
                    let (step, done) = (self.fb.create_block(), self.fb.create_block());
                    self.fb.brif(more, step, &[], done, &[]);
                    // A value that never came, and does, is the fault of the test.
                    let mut stays = true;
                    if test.is_some_and(|(stay, _)| j.and_then(|j| q.jit.rare_edge(next, j)) == Some(stay)) {
                        self.begin_at(body, next);
                        if !self.stretch.wide() {
                            stays = false;
                            let bail = self.bail(body, &s);
                            self.fb.switch_to_block(step);
                            self.fb.jump(bail, &[]);
                        }
                        self.begin_at(body, at);
                    }
                    if let Some((_, out)) = test {
                        ways.to(out, (done, self.sequence_end(s.clone(), &i)));
                    }
                    let stepped = stays.then(|| {
                        self.fb.switch_to_block(step);
                        self.sequence_next(s, &i, element)
                    });
                    match (test, stepped) {
                        (_, None) => {}
                        (Some((stay, out)), Some(Some(s))) if stay < out => on = Some((stay, s)),
                        (Some((stay, _)), Some(Some(s))) => {
                            let b = self.fb.create_block();
                            self.fb.jump(b, &[]);
                            ways.to(stay, (b, s));
                        }
                        _ => {
                            self.stretch.fail(at);
                            break;
                        }
                    }
                }
                Some((Flow::Ways(apart), _, i)) => {
                    for (b, s) in apart {
                        self.fb.switch_to_block(b);
                        self.stretch.deciding = deciding;
                        let ends = self.region(body, (at + i.len as usize, end), None, s, budget);
                        if self.stretch.undecided {
                            break;
                        }
                        rets.extend(ends.rets);
                        for (t, out) in ends.leaves {
                            out.into_iter().for_each(|way| ways.to(t, way));
                        }
                    }
                }
                Some((Flow::Meet(all), _, i)) => {
                    for (b, s) in all {
                        ways.to(at + i.len as usize, (self.left(b), s));
                    }
                }
                Some((Flow::Stepped(all), ..)) => {
                    for (t, b, s) in all {
                        ways.to(t, (self.left(b), s));
                    }
                }
                Some((Flow::Never, ..)) | None => {}
            }
            match on {
                Some((next, s)) if !apart && ways.stays_in(next) => {
                    cur = Some(s);
                    at = next;
                    continue;
                }
                Some((next, s)) => {
                    let b = self.fb.create_block();
                    self.fb.jump(b, &[]);
                    ways.to(next, (b, s));
                }
                None => {}
            }
            match ways.next_reached() {
                Some(t) => at = t,
                None => break,
            }
        }
        let Onward { pending, mut leaves, backs, .. } = ways;
        if own && !consumer {
            if !self.fb.is_filled() {
                self.fb.jump(body.bail.get(), &[]);
            }
            for (t, ways) in std::mem::take(&mut leaves) {
                self.leave(body, t, ways);
            }
            for (b, _) in pending.into_values().flatten() {
                self.fb.switch_to_block(b);
                self.fb.jump(body.bail.get(), &[]);
            }
        }
        if let Some(around) = around {
            self.stretch.leave(around);
        }
        Ends { rets, leaves, backs }
    }

    /// Where the way that got to the end of `b` waits: never in the block that the builder is in, which is
    /// ended there when nothing else comes.
    fn left(&mut self, b: Block) -> Block {
        if self.fb.is_filled() || self.fb.current_block() != Some(b) {
            return b;
        }
        let on = self.fb.create_block();
        self.fb.jump(on, &[]);
        on
    }

    /// The instruction at `at` of `body` is evaluated next.
    fn begin_at(&mut self, body: &Body<'_, L>, at: usize) {
        if body.itself() {
            self.stretch.step = at;
        } else if !self.stretch.on {
            return;
        }
        self.stretch.begin(at, body.q.worn(at));
    }

    /// The end of the way that is here with the state `s` before the return at `at` of `body`; none: it
    /// bails. What one way returns and owes does not have to be found out again where it meets others.
    fn return_way(&mut self, body: &Body<'_, L>, s: State, at: usize, budget: &mut usize) -> Option<(Block, State)> {
        let mut s = self.ready(body, s, at)?;
        let bail = self.bail(body, &s);
        body.bail.set(bail);
        if body.itself() {
            s.last = at;
        }
        let i = body.q.insn(at)?;
        let flow = if body.whole { self.any_step(body, &mut s, at, i, budget) } else { self.leaf_step(body, &mut s, at, i, budget) };
        let Some(Flow::Ret(v)) = flow else {
            if body.itself() && flow.is_none() {
                self.stretch.fail(at);
            }
            if !self.fb.is_filled() {
                self.fb.jump(body.bail.get(), &[]);
            }
            return None;
        };
        let b = self.fb.create_block();
        self.fb.jump(b, &[]);
        s.env = vec![Slot::Val(v)];
        Some((b, s))
    }

    /// Evaluate the instruction `i` at `at` of `body`, all of a function entered on words. Where that does
    /// not do, now or as often as it was tried, it runs by itself, and where it cannot either the
    /// interpreter goes on. `None` when none of that will do.
    fn any_step(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: crate::bytecode::Insn, budget: &mut usize) -> Option<Flow> {
        let (tried, alone) = (self.stretch.is_worn(), steps::runs_alone(body.q, at, &i));
        let (before, bail) = ((s.clone(), *budget), body.bail.get());
        for by_itself in [false, true] {
            // A call goes on in a function that has guards of its own.
            if if by_itself { !alone } else { tried && alone && i.op() == Some(Op::Call) } {
                continue;
            }
            let (mark, kept) = (self.fb.mark(), self.stretch.kept());
            let flow = if by_itself {
                self.by_itself(body, s, at, &i)
            } else if let Some(plan) = self.words_loop(s, at, &i) {
                self.suspension_on_words(body, plan, s.clone(), budget)
            } else {
                self.leaf_step(body, s, at, i, budget)
            };
            // Worn out, it is evaluated only where nothing it assumes can fail.
            let sure = by_itself || !(tried && alone) || !self.may_fail(&kept);
            if flow.is_some() && sure {
                if by_itself {
                    crate::bytecode::jit::log_with(|| format!("{}: {:?} at {at} runs by itself", body.q.name, i.op().ok_or(i.opcode())));
                }
                return flow;
            }
            self.fb.abandon(mark);
            self.stretch.back_to(kept);
            self.stretch.unstick();
            body.bail.set(bail);
            (*s, *budget) = before.clone();
        }
        if self.stretch.wants || tried {
            return None;
        }
        crate::bytecode::jit::log_with(|| format!("{}: {:?} at {at} is left to the interpreter", body.q.name, i.op().ok_or(i.opcode())));
        self.fb.jump(bail, &[]);
        Some(Flow::Never)
    }

    /// End the way that is here with the state `s`, which the branch `i` at `at` of `body` never went, to
    /// the instruction at `to`: whether that can be done.
    fn end_strange(&mut self, body: &Body<'_, L>, s: &State, (at, i): (usize, crate::bytecode::Insn), to: usize, jumped: bool) -> bool {
        let mut s = s.clone();
        // What the branch did is not to be done again.
        if s.fresh && self.point(body, &mut s, to).is_none() {
            return false;
        }
        let away = self.strange_way(body, &s, at, i, jumped);
        self.fb.jump(away, &[]);
        true
    }

    /// End the way that is here with the state `s`, which is none of those `body` is evaluated for, before the
    /// instruction at `to`.
    fn end_unusual(&mut self, body: &Body<'_, L>, s: &State, to: usize) {
        let mut s = s.clone();
        let known = !s.fresh || self.point(body, &mut s, to).is_some();
        let away = if known { self.unusual_way(body, &s) } else { body.bail.get() };
        if !self.fb.is_filled() {
            self.fb.jump(away, &[]);
        }
    }

    /// `s` before the instruction at `at` of `body`, with a point there if it had effects; `None`,
    /// the way given up, when there cannot be one.
    fn ready(&mut self, body: &Body<'_, L>, mut s: State, at: usize) -> Option<State> {
        // A return has no guard. What it was given may be gone by now ([`On::Past`]).
        let plain = |r: usize| matches!(s.env.get(r), Some(&Slot::Val(v)) if s.now(v).is_some());
        if !body.itself() && made::returns(body.q, at, plain) {
            return Some(s);
        }
        if s.fresh && self.point(body, &mut s, at).is_none() {
            if body.itself() {
                self.stretch.fail(at);
            }
            if !self.fb.is_filled() {
                self.fb.jump(body.bail.get(), &[]);
            }
            return None;
        }
        Some(s)
    }

    /// Where a guard of the instruction evaluated goes that fails in state `s`.
    fn bail(&mut self, body: &Body<'_, L>, s: &State) -> Block {
        if self.stretch.on { self.blame(s.point) } else { body.bail.get() }
    }

    /// Join the ways `edges` (blocks not yet ended, with their states) into one block, the
    /// builder left in it, before the instruction at `at`, or as those that return without one; `None`,
    /// every way bailing, when that, in a stretch, needs a register they left with values of no one form.
    /// Where they had different effects, the pending stores are done.
    fn merge(&mut self, body: &Body<'_, L>, mut edges: Vec<(Block, State)>, at: Option<usize>) -> Option<State> {
        if edges.len() == 1 {
            let (b, s) = edges.pop()?;
            self.fb.switch_to_block(b);
            return Some(s);
        }
        for (b, s) in &mut edges {
            // What is known at its end is asked for below.
            self.fb.switch_to_block(*b);
            s.renew();
        }
        self.forget_dead(body, &mut edges, at);
        for r in 0..edges[0].1.env.len() {
            let entry = |s: &State| matches!(s.env[r], Slot::Entry);
            if edges.iter().any(|(_, s)| entry(s)) && !edges.iter().all(|(_, s)| entry(s)) {
                for (b, s) in edges.iter_mut().filter(|(_, s)| matches!(s.env[r], Slot::Entry)) {
                    self.fb.switch_to_block(*b);
                    let bail = self.bail(body, s);
                    body.bail.set(bail);
                    if self.entry_value(body, &mut s.env, r).is_none() {
                        s.env[r] = Slot::Unknown;
                    }
                    *b = self.fb.current_block()?;
                }
            }
        }
        // What each way made to be like the others.
        let mut new: Vec<Vec<(V, PackFns)>> = vec![Vec::new(); edges.len()];
        let met = self.alike(body, &mut edges, at, &mut new);
        let cleared = self.clear_ways(body, &mut edges, at);
        let apart = met.as_ref().and_then(|met| self.merges(body, &mut edges, at, Some(met)));
        let (Some(met), Some(apart)) = (met, apart) else {
            if let Some(at) = at.filter(|_| body.itself()) {
                self.stretch.unjoined(at);
            }
            for (b, _) in edges {
                self.fb.switch_to_block(b);
                if !self.fb.is_filled() {
                    self.fb.jump(body.bail.get(), &[]);
                }
            }
            return None;
        };
        let one = &edges[0].1;
        let (handlers, popped) = (one.handlers.clone(), one.popped);
        let writes = if apart { Vec::new() } else { one.writes.clone() };
        let point = one.point.filter(|_| !apart);
        let mut made: Vec<(Iv, Option<Iv>)> = Vec::new();
        for &(of, _) in edges.iter().flat_map(|(_, s)| &s.made) {
            if !made.iter().any(|(x, _)| x.same(of)) && !met.names.iter().any(|x| x.same(of)) {
                let now = one.now(of).filter(|now| edges.iter().all(|(_, s)| s.now(of).is_some_and(|x| x.same(*now))));
                made.push((of, now));
            }
        }
        let n = one.env.len();
        let cells = edges.iter().map(|(_, s)| s.cells.len()).max().unwrap_or(0);
        // The registers of a stretch nothing reads again are gone by now.
        let words = Self::words().filter(|_| self.stretch.on || n == 1);
        let merged = self.fb.create_block();
        let mut env = Vec::with_capacity(n + cells);
        let (mut params, mut objects) = (Vec::new(), Vec::new());
        for r in 0..n + cells {
            let slots: Vec<Slot> = edges.iter().map(|(_, s)| s.at(r)).collect();
            let slots = self.as_numbers(&edges, slots);
            env.push(self.join_values(&edges, &met, slots, words, merged, &mut params, &mut objects)?);
        }
        for &of in &met.names {
            let slots = edges.iter().map(|(_, s)| s.now(of).map_or(Slot::Unknown, Slot::Val)).collect();
            let joined = self.join_values(&edges, &met, slots, words, merged, &mut params, &mut objects)?;
            made.push((of, if let Slot::Val(v) = joined { Some(v) } else { None }));
        }
        let reads = edges[0]
            .1
            .reads
            .iter()
            .filter(|f| {
                edges[1..].iter().all(|(_, s)| s.reads.iter().any(|g| g.key == f.key && g.obj.same(f.obj) && g.value.same(f.value)))
            })
            .copied()
            .collect();
        // What all of them owe stays in its place: a loop around finds its own there.
        let same = |k: usize| edges[0].1.owed.get(k).is_some_and(|&(w, _)| edges.iter().all(|(_, s)| s.owed.get(k).is_some_and(|o| o.0 == w)));
        let all = (0..).find(|&k| !same(k)).unwrap_or(0);
        let mut owed: Vec<(V, PackFns)> = edges[0].1.owed[..all].to_vec();
        for (b, s) in &mut edges {
            let own = s.owed.split_off(all);
            s.owed.extend(own.into_iter().filter(|&(w, words)| !self.is_plain_at(&words.layout, w, *b)));
        }
        // A value of their own on each way stays that, as does one that needs no reference on some of them.
        for (joined, given) in &params {
            let Iv::Word(w, words) = *joined else { continue };
            let find = |(v, (b, s)): (&Iv, &(Block, State))| {
                let own = s.owed[all..].iter().position(|o| Some(o.0) == v.word());
                let bare = || match *v {
                    Iv::Word(w, words) => self.is_plain_at(&words.layout, w, *b),
                    v => matches!(v, Iv::Num(_) | Iv::Nil | Iv::Bool(_)),
                };
                if own.is_some() || bare() { Some(own) } else { None }
            };
            let Some(at) = given.iter().zip(&edges).map(find).collect::<Option<Vec<_>>>() else { continue };
            if at.iter().all(Option::is_none) {
                continue;
            }
            for ((_, s), k) in edges.iter_mut().zip(at) {
                if let Some(k) = k {
                    s.owed.remove(all + k);
                }
            }
            owed.push((w, words));
        }
        // A way that owes less than another owes nil.
        let most = edges.iter().map(|(_, s)| s.owed.len()).max().unwrap_or(0);
        let mut unlike = Vec::new();
        for k in all..most {
            let of = |s: &State| s.owed.get(k).copied();
            let (first, words) = edges.iter().find_map(|(_, s)| of(s))?;
            if edges.iter().all(|(_, s)| of(s).is_some_and(|o| o.0 == first)) {
                owed.push((first, words));
                continue;
            }
            owed.push((self.fb.append_block_param(merged, Type::I64), words));
            unlike.push((k, words));
        }
        let kinds: Vec<(V, u64)> = params
            .iter()
            .filter_map(|(joined, given)| {
                let Iv::Word(w, _) = *joined else { return None };
                let tags = given.iter().zip(&edges).map(|(&v, (b, _))| self.tags_at(v, *b));
                Some((w, tags.reduce(|x, y| Some(x? | y?))??))
            })
            .collect();
        for (way, (b, s)) in edges.iter().enumerate() {
            self.fb.switch_to_block(*b);
            let before = self.bail(body, s);
            let bail = if new[way].is_empty() { before } else { self.fb.create_block() };
            let mut args = Vec::with_capacity(params.len() + unlike.len());
            for (joined, given) in &params {
                args.push(match (*joined, given[way]) {
                    (Iv::Word(_, words), v) => self.word_of(v, words, bail)?,
                    (_, Iv::Num(x) | Iv::Bool(x)) => x,
                    _ => return None,
                });
            }
            for &(k, words) in &unlike {
                args.push(match s.owed.get(k) {
                    Some(o) => o.0,
                    None => self.nil_word(Iv::Nil, words)?,
                });
            }
            let (gone, lost) = &cleared[way];
            for &w in lost {
                let (counted, handle) = self.counted_word(words?.layout, w)?;
                self.retain(counted, handle);
            }
            if apart {
                self.commit(&s.writes)?;
            }
            self.give_up(gone);
            self.fb.jump(merged, &args);
            self.undo(bail, &new[way], before);
        }
        self.fb.switch_to_block(merged);
        kinds.into_iter().for_each(|(w, tags)| self.learn_tags(w, tags));
        let cells = env.split_off(n);
        let last = edges.iter().map(|(_, s)| s.last).max()?;
        Some(State { env, reads, writes, handlers, popped, cells, point, fresh: apart, made, last, owed })
    }

    /// The block `at`, unless nothing goes there: give up the references `made` and go on at `to`.
    fn undo(&mut self, at: Block, made: &[(V, PackFns)], to: Block) {
        if made.is_empty() || !self.fb.is_reached(at) {
            return;
        }
        self.fb.switch_to_block(at);
        self.fb.mark_cold();
        self.give_up(made);
        self.fb.jump(to, &[]);
    }

    /// How the unmade things meet that places read later name on the ways `edges`, in the registers `live`
    /// of `body` and, where it goes `on`, in what it was given; and what cannot meet, of each way.
    fn meet(&mut self, body: &Body<'_, L>, edges: &[(Block, State)], live: &analyze::RegSet, on: On) -> (Met, Vec<Vec<Iv>>) {
        let one = |all: &[Iv]| all.iter().all(|v| v.same(all[0]));
        // Places that are the same on each way name one thing, which may be another there by now.
        let (mut met, mut shared) = (Met::default(), self.given_places(body, on, &edges[0].1.handlers));
        let mut ways: Vec<Vec<Iv>> = Vec::new();
        for r in (0..edges[0].1.env.len()).filter(|&r| live.contains(r)) {
            let at = |s: &State| if let Slot::Val(v) = s.at(r) { s.now(v) } else { None };
            ways.extend(edges.iter().map(|(_, s)| at(s)).collect::<Option<Vec<_>>>());
        }
        let (mut stay, mut apart): (Vec<Iv>, Vec<Vec<Iv>>) = (Vec::new(), Vec::new());
        let mut k = 0;
        loop {
            for v in shared.drain(..).filter(|v| v.unmade()) {
                if met.names.iter().chain(&stay).any(|x| x.same(v)) {
                    continue;
                }
                let Some(now) = edges.iter().map(|(_, s)| s.now(v)).collect::<Option<Vec<_>>>() else { continue };
                if !one(&now) {
                    met.names.push(v);
                }
                ways.push(now);
            }
            let Some(now) = ways.get(k).cloned() else { break };
            k += 1;
            let known = |all: &[Vec<Iv>]| all.iter().any(|x| x.iter().zip(&now).all(|(x, y)| x.same(*y)));
            if !now.iter().any(|v| v.unmade()) || known(&ways[..k - 1]) {
                continue;
            }
            if one(&now) {
                stay.push(now[0]);
                match now[0] {
                    Iv::Rec(r) => shared.extend(&self.stretch.records[r].fields),
                    Iv::Fn(f) => shared.extend(self.stretch.fns[f].upvals.iter().chain(&self.stretch.fns[f].maker)),
                    Iv::Cell(c) => {
                        let held = |s: &State| if let Some(Slot::Val(v)) = s.cells.get(c) { s.now(*v) } else { None };
                        ways.extend(edges.iter().map(|(_, s)| held(s)).collect::<Option<Vec<_>>>());
                    }
                    _ => {}
                }
                continue;
            }
            let recs: Option<Vec<usize>> = now.iter().map(|v| if let Iv::Rec(r) = v { Some(*r) } else { None }).collect();
            let Some(recs) = recs.filter(|recs| Self::words().is_some() && recs[1..].iter().all(|&r| self.stretch.one_kind(recs[0], r))) else {
                apart.push(now);
                continue;
            };
            let fields = (0..self.stretch.records[recs[0]].fields.len()).map(|k| self.fields_of(edges, &recs, k)).collect::<Option<Vec<_>>>();
            match fields {
                Some(fields) => ways.extend(fields),
                None => apart.push(now),
            }
            met.objects.push(recs);
        }
        // One that is two on another way cannot be one of theirs.
        let twice = |way: usize, r: usize| {
            met.objects.iter().filter(|o| o[way] == r).count() > 1 || stay.iter().any(|v| matches!(v, Iv::Rec(x) if *x == r))
        };
        for recs in &met.objects {
            if (0..edges.len()).any(|way| twice(way, recs[way])) {
                apart.push(recs.iter().map(|&r| Iv::Rec(r)).collect());
            }
        }
        met.objects.retain(|recs| !apart.iter().any(|all| all.iter().zip(recs).all(|(v, r)| matches!(v, Iv::Rec(x) if x == r))));
        let mut todo: Vec<Vec<Iv>> = vec![Vec::new(); edges.len()];
        for all in apart {
            for (to, v) in todo.iter_mut().zip(all) {
                if v.unmade() && !to.iter().any(|x| x.same(v)) {
                    to.push(v);
                }
            }
        }
        (met, todo)
    }

    /// Have what the ways `edges` of [`Tr::merge`] did not make exist where others of them have something
    /// else in its place, if it is read later. `new` gets the references each of them has of it.
    fn alike(&mut self, body: &Body<'_, L>, edges: &mut [(Block, State)], at: Option<usize>, new: &mut [Vec<(V, PackFns)>]) -> Option<Met> {
        if !self.stretch.on {
            return Some(Met::default());
        }
        let live = match at {
            Some(at) => self.live_at(body, at),
            None => {
                let mut result = analyze::RegSet::default();
                result.insert(0);
                result
            }
        };
        loop {
            let (met, todo) = self.meet(body, edges, &live, Self::met_on(body, edges, at));
            let Some(words) = Self::words().filter(|_| body.resumes() && todo.iter().any(|all| !all.is_empty())) else {
                return Some(met);
            };
            if !self.takes() {
                return None;
            }
            for (((b, s), new), todo) in edges.iter_mut().zip(new.iter_mut()).zip(todo).filter(|(_, todo)| !todo.is_empty()) {
                self.fb.switch_to_block(*b);
                let before = self.bail(body, s);
                let bail = if new.is_empty() { before } else { self.fb.create_block() };
                let mut lent = made::Lent::default();
                for &v in &todo {
                    self.lend(s, v, words, bail, &mut lent)?;
                }
                let (mut way, had) = (Some(bail), s.owed.len());
                for &v in &todo {
                    self.exist(s, v, words, &lent, &mut way)?;
                }
                s.renew();
                *b = self.fb.current_block()?;
                self.undo(bail, new, before);
                new.extend_from_slice(&s.owed[had..]);
            }
        }
    }

    /// [`Tr::on_from`] for the ways `edges`: a frame is made of a function that returns something else than a
    /// value each of them has.
    fn met_on(body: &Body<'_, L>, edges: &[(Block, State)], at: Option<usize>) -> On {
        let has = |s: &State, r: usize| matches!(s.env.get(r), Some(&Slot::Val(v)) if s.now(v).is_some());
        match Self::on_from(body, at) {
            On::Past(_, Some(r)) if !edges.iter().all(|(_, s)| has(s, r)) => On::Here,
            on => on,
        }
    }

    /// The references that each of the ways `edges` of [`Tr::merge`] gives up at its end, as the others do not
    /// have them and nothing reads the values later: it knows what they are, and where the ways meet nothing
    /// has to stand for them. And the words that need one of their own then.
    fn clear_ways(&mut self, body: &Body<'_, L>, edges: &mut [(Block, State)], at: Option<usize>) -> Vec<(Vec<(V, PackFns)>, Vec<V>)> {
        let mut all: Vec<(Vec<(V, PackFns)>, Vec<V>)> = vec![Default::default(); edges.len()];
        let quiet = self.stretch.on && body.resumes() && self.spec.rc.is_some_and(|rc| rc.quiet) && self.stretch.gives_back();
        let Some(words) = Self::words().filter(|_| quiet) else { return all };
        let first: Vec<V> = edges[0].1.owed.iter().map(|o| o.0).collect();
        let alike = |s: &State| s.owed.iter().zip(&first).take_while(|(o, w)| o.0 == **w).count();
        let same = edges.iter().map(|(_, s)| alike(s)).min().unwrap_or(0);
        let (live, on) = (at.map_or_else(Default::default, |at| self.live_at(body, at)), Self::met_on(body, edges, at));
        let result = |s: &State| match s.env.first() {
            Some(&Slot::Val(v)) if at.is_none() => Some(v),
            _ => None,
        };
        let owns = |s: &State| result(s).and_then(|v| s.now(v)?.word()).is_some_and(|w| s.owed.iter().any(|o| o.0 == w));
        let some = edges.iter().any(|(_, s)| owns(s));
        for ((b, s), (gone, lost)) in edges.iter_mut().zip(&mut all) {
            // Another way may know that a word is of a number which is of an object on this one.
            self.fb.switch_to_block(*b);
            let more: Vec<Iv> = result(s).into_iter().collect();
            let Some(later) = self.read_later(body, s, live, on, &more) else { continue };
            if later.iter().any(|v| matches!(v, Iv::Mem(p, _) if *p != self.upvals) || matches!(v, Iv::List(_))) {
                continue;
            }
            let read = |w: V| later.iter().any(|v| v.word() == Some(w));
            let (goes, stay): (Vec<_>, Vec<_>) = s.owed[same..].iter().copied().partition(|o| !read(o.0));
            let mut needs: Vec<V> = Vec::new();
            for w in later.iter().filter_map(|v| v.word()).filter(|&w| !self.stays(s, w)) {
                if !needs.contains(&w) {
                    needs.push(w);
                }
            }
            // (To pass on what goes takes a test of it later, a reference of what stays two counts.)
            if goes.is_empty() && !(some && !needs.is_empty()) || 2 * needs.len() > goes.len() + 2 * usize::from(some) {
                continue;
            }
            s.owed.truncate(same);
            s.owed.extend(stay);
            s.owed.extend(needs.iter().map(|&w| (w, words)));
            let kept = |v: Iv| match v {
                Iv::Word(w, _) => self.stays(s, w),
                Iv::Mem(..) => false,
                _ => true,
            };
            let reads: Vec<Field> = s.reads.iter().filter(|r| kept(r.obj) && kept(r.value)).copied().collect();
            s.reads = reads;
            // A place to go back to has what goes.
            s.fresh = true;
            (*gone, *lost) = (goes, needs);
        }
        all
    }

    /// `slots`, of one register on each of the ways `edges`, as numbers where all are known to be such and
    /// differ.
    fn as_numbers(&mut self, edges: &[(Block, State)], mut slots: Vec<Slot>) -> Vec<Slot> {
        let word = |slot: &Slot, b: Block| match *slot {
            Slot::Val(Iv::Num(_)) => Some(None),
            Slot::Val(Iv::Word(w, words)) if self.word_tag_at(&words.layout, w, b) == Some(words.layout.num_tag) => Some(Some(w)),
            _ => None,
        };
        let Some(words) = slots.iter().zip(edges).map(|(slot, (b, _))| word(slot, *b)).collect::<Option<Vec<_>>>() else { return slots };
        if words[0].is_some() && words.iter().all(|w| *w == words[0]) {
            return slots;
        }
        for ((slot, w), (b, _)) in slots.iter_mut().zip(words).zip(edges) {
            let Some(w) = w else { continue };
            self.fb.switch_to_block(*b);
            *slot = Slot::Val(Iv::Num(self.number_of(w)));
        }
        slots
    }

    /// What `slots`, of one register on each way into the block `merged`, are there: the values that
    /// differ become its parameters, `params` keeping what each way gives for them.
    fn join_slots(&mut self, slots: Vec<Slot>, words: Option<PackFns>, merged: Block, params: &mut Vec<(Iv, Vec<Iv>)>) -> Slot {
        let given: Vec<Iv> = slots.iter().filter_map(|s| if let Slot::Val(v) = s { Some(*v) } else { None }).collect();
        let join = join_of(slots, words);
        if let Join::Keep(s) = join {
            return s;
        }
        let like = |v: Iv| matches!((v, &join), (Iv::Num(_), Join::Num) | (Iv::Bool(_), Join::Bool) | (Iv::Word(..), Join::Word(_)));
        let known = params.iter().find(|(v, of)| like(*v) && of.len() == given.len() && of.iter().zip(&given).all(|(x, y)| x.same(*y)));
        if let Some(&(v, _)) = known {
            return Slot::Val(v);
        }
        let v = match join {
            Join::Keep(s) => return s,
            Join::Num => Iv::Num(self.fb.append_block_param(merged, Type::F64)),
            Join::Bool => Iv::Bool(self.fb.append_block_param(merged, Type::I32)),
            Join::Word(words) => Iv::Word(self.fb.append_block_param(merged, Type::I64), words),
        };
        params.push((v, given));
        Slot::Val(v)
    }

    /// [`Tr::join_slots`], where one unmade object takes the place of those of [`Met::objects`]: `objects`
    /// are the ones so far.
    #[allow(clippy::too_many_arguments)]
    fn join_values(
        &mut self, edges: &[(Block, State)], met: &Met, slots: Vec<Slot>, words: Option<PackFns>, merged: Block, params: &mut Vec<(Iv, Vec<Iv>)>,
        objects: &mut Vec<(usize, Iv)>,
    ) -> Option<Slot> {
        let Some(at) = met.object(&slots) else { return Some(self.join_slots(slots, words, merged, params)) };
        if let Some(&(_, v)) = objects.iter().find(|o| o.0 == at) {
            return Some(Slot::Val(v));
        }
        let recs = &met.objects[at];
        let count = self.stretch.records[recs[0]].fields.len();
        let mut fields = Vec::with_capacity(count);
        for k in 0..count {
            let slots = self.fields_of(edges, recs, k)?.into_iter().map(Slot::Val).collect();
            let Slot::Val(v) = self.join_values(edges, met, slots, words, merged, params, objects)? else { return None };
            fields.push(v);
        }
        let v = self.stretch.like(recs[0], fields);
        objects.push((at, v));
        Some(Slot::Val(v))
    }

    /// Field `k` of the unmade objects `recs`, each on its way of `edges`.
    fn fields_of(&self, edges: &[(Block, State)], recs: &[usize], k: usize) -> Option<Vec<Iv>> {
        recs.iter().zip(edges).map(|(&r, (_, s))| s.now(*self.stretch.records[r].fields.get(k)?)).collect()
    }

    /// Callee register `r`, from the body or from the call.
    fn read(&mut self, body: &Body<'_, L>, s: &mut State, r: usize) -> Option<Iv> {
        let v = match *s.env.get(r)? {
            Slot::Val(v) => v,
            Slot::Unknown => return None,
            Slot::Entry => self.entry_value(body, &mut s.env, r)?,
        };
        s.now(v)
    }

    /// What the call gave callee register `r` (`Lang::jit_entry_reg`).
    fn entry_value(&mut self, body: &Body<'_, L>, env: &mut [Slot], r: usize) -> Option<Iv> {
        if body.own.is_some() {
            let v = self.own_value(r);
            *env.get_mut(r)? = Slot::Val(v);
            return Some(v);
        }
        let v = match L::jit_entry_reg(body.q.whole(), r, body.args.len()) {
            EntryReg::Arg(k) => *body.args.get(k)?,
            EntryReg::Receiver => body.recv?,
            // The entry of the function made sure.
            EntryReg::ReceiverTagged(_) if body.whole => body.recv?,
            EntryReg::ReceiverTagged(tag) => {
                let v = body.recv?;
                let ok = self.iv_tag_is(v, tag)?;
                self.guard_or(ok, body.bail.get());
                v
            }
            EntryReg::Nil => Iv::Nil,
            // See `Tr::descend`.
            EntryReg::List { .. } | EntryReg::Unknown => return None,
        };
        *env.get_mut(r)? = Slot::Val(v);
        Some(v)
    }

    fn set(s: &mut State, r: usize, v: Iv) -> Option<()> {
        *s.env.get_mut(r)? = Slot::Val(v);
        Some(())
    }

    /// Evaluate the instruction `i` at `at` of `body`, the call `x`.
    fn words_step(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &crate::bytecode::Insn, x: crate::bytecode::jit::ExtWords) -> Option<Flow> {
        let given = x.reads().iter().map(|&r| self.read(body, s, r.into())).collect::<Option<Vec<_>>>()?;
        let dst = x.dst.into();
        let v = self.word_call(body, s, (at, at + i.len as usize, Some(dst)), x.call, Some(given[0]), &given[1..])?;
        Self::set(s, dst, v)?;
        Some(Flow::Next)
    }

    /// Evaluate the instruction `i` at `at` of `body`; `None` when it does not qualify (the
    /// way bails).
    fn leaf_step(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: crate::bytecode::Insn, budget: &mut usize) -> Option<Flow> {
        let (q, mut bail) = (body.q, body.bail.get());
        let (ia, ib, ic) = (i.a(), i.b(), i.c());
        let Some(op) = i.op() else {
            if L::ext_raises(&i) {
                if body.whole && steps::runs_alone(q, at, &i) {
                    return None;
                }
                self.fb.jump(bail, &[]);
                return Some(Flow::Never);
            }
            if let Some((dst, src)) = self.joins().and_then(|j| (j.text)(&i)) {
                let v = self.read(body, s, src as usize)?;
                let v = if self.unmade_text(v) { v } else { self.join_texts(s, &[v], false, bail)? };
                Self::set(s, dst as usize, v)?;
                return Some(Flow::Next);
            }
            if let Some(make) = q.record(at, &i) {
                return match make.fill {
                    Some(fill) => self.make_filled(body, s, make, fill, budget),
                    None => self.make_record(body, s, make),
                };
            }
            if let Some((x, site, f)) = q.native_maker(at, &i) {
                let r = x.by as usize;
                let by = self.read(body, s, r)?;
                let args = (1..=x.count as usize).map(|k| self.read(body, s, r + k)).collect::<Option<Vec<_>>>()?;
                let same = self.iv_is(by, site.word.0, site.word.1)?;
                self.guard_or(same, bail);
                self.pin(site.pin);
                let v = self.word_call(body, s, (at, x.next, Some(r)), f, Some(by), &args)?;
                for k in 1..=x.count as usize {
                    Self::set(s, r + k, Iv::Nil)?;
                }
                Self::set(s, r, v)?;
                return Some(Flow::Goto(x.next));
            }
            if let Some(x) = L::JIT_COPY.and_then(|c| (c.of)(&i)) {
                if let Some(flow) = self.copy_fields(body, s, at, &i, x)? {
                    return Some(flow);
                }
            }
            if let Some(x) = L::jit_ext_words(&i) {
                return self.words_step(body, s, at, &i, x);
            }
            if let Some((seq, (first, count, src))) = L::JIT_SEQUENCE.and_then(|seq| (seq.unpack)(&i).map(|to| (seq, to))) {
                let host = self.host?;
                let v = self.read(body, s, src as usize)?;
                if let Some((over, from)) = self.stretch.unmade_loop(v) {
                    // The values come from what it goes over: nothing may ask later how far it got.
                    let mut gone = analyze::RegSet::default();
                    gone.range(first as usize, first as usize + count as usize);
                    let live = self.live_past(body, (at, at + i.len as usize), gone);
                    if self.stretch.wide() || self.places(body, s, &live, On::Here, &[]).iter().any(|&x| s.now(x).is_none_or(|x| x.same(v))) {
                        return None;
                    }
                    (seq.usual_entries)(&mut self.fb, host, &mut self.pins, bail)?;
                    (seq.closes)(&mut self.fb, host, &mut self.pins, bail)?;
                    self.unpack_unmade(s, over, from, first as usize, count as usize, bail)?;
                    return Some(Flow::Next);
                }
                self.steps_by_index(&seq, host, v, bail)?;
                (seq.closes)(&mut self.fb, host, &mut self.pins, bail)?;
                let made = if let Iv::Rec(r) = v { Some(self.stretch.records[r].fields.clone()) } else { None };
                if made.is_none() && self.stretch.wide() {
                    self.unpack_short(&seq, s, v, first as usize, count as usize, bail)?;
                    return Some(Flow::Next);
                }
                for k in 0..count as usize {
                    let v = match &made {
                        Some(all) => all.get(k).copied().unwrap_or(Iv::Nil),
                        None => {
                            let es = L::JIT_ELEM?;
                            let on = self.value_addr(v, es.tags, bail)?;
                            let index = self.fb.f64const(k as f64);
                            Iv::Word((es.get)(&mut self.fb, on, index, bail), es.words)
                        }
                    };
                    Self::set(s, first as usize + k, v)?;
                }
                return Some(Flow::Next);
            }
            if self.adds_unmade(body, s, at, &i, bail)? {
                return Some(Flow::Next);
            }
            if let (Some(seq), Some(host)) = (L::JIT_SEQUENCE.filter(|_| body.itself()), self.host) {
                if let Some((dst, src)) = (seq.start)(&i) {
                    let v = self.read(body, s, src as usize)?;
                    if let Some((over, first)) = self.stretch.unmade_loop(v) {
                        // The loop takes the place of the iterator: nothing may ask later how far it got.
                        let mut live = self.live_at(body, at + i.len as usize);
                        live.remove(dst.into());
                        live.remove(dst as usize + 1);
                        if self.places(body, s, &live, On::Here, &[]).iter().any(|&x| s.now(x).is_none_or(|x| x.same(v))) {
                            return None;
                        }
                        (seq.usual_entries)(&mut self.fb, host, &mut self.pins, bail)?;
                        let first = self.fb.f64const(first);
                        Self::set(s, dst as usize, over)?;
                        Self::set(s, dst as usize + 1, Iv::Num(first))?;
                        return Some(Flow::Next);
                    }
                    let last = at + i.len as usize - 1;
                    if q.jit.steps_asked(last) {
                        Self::set(s, dst as usize, v)?;
                        Self::set(s, dst as usize + 1, Iv::Nil)?;
                        return Some(Flow::Next);
                    }
                    if q.jit.steps_placed(last).is_some() {
                        return None;
                    }
                    if let (Some(start), true) = (seq.start_entries, q.jit.steps_text(last) || q.jit.steps_entries(last).is_some()) {
                        if self.stretch.wide() {
                            return None;
                        }
                        let words = Self::words()?;
                        let over = self.word_of(v, words, bail)?;
                        let f = self.helper(start as usize, &[PTR, Type::I64], Some(Type::F64));
                        let first = self.fb.call_fn_with(f, &[self.lang, over], CallEffects::READONLY)[0];
                        let known = self.fb.fcmp(FloatCC::Eq, first, first);
                        self.guard_or(known, bail);
                        Self::set(s, dst as usize, v)?;
                        Self::set(s, dst as usize + 1, Iv::Num(first))?;
                        return Some(Flow::Next);
                    }
                    self.steps_by_index(&seq, host, v, bail)?;
                    let first = self.fb.f64const(0.0);
                    Self::set(s, dst as usize, v)?;
                    Self::set(s, dst as usize + 1, Iv::Num(first))?;
                    return Some(Flow::Next);
                }
                if let Some(r) = (seq.close)(&i) {
                    let position = self.read(body, s, r as usize + 1)?;
                    // One that is done holds a boolean there.
                    if !matches!(position, Iv::Num(_) | Iv::Bool(_)) {
                        self.sequence_position(position, bail)?;
                    }
                    (seq.closes)(&mut self.fb, host, &mut self.pins, bail)?;
                    let done = self.i32c(1);
                    Self::set(s, r as usize + 1, Iv::Bool(done))?;
                    return Some(Flow::Next);
                }
            }
            if let Some(v) = self.found(body, s, at) {
                Self::set(s, ia, v)?;
                return Some(Flow::Next);
            }
            if let Some(dst) = L::jit_fill_target(&i).filter(|_| !body.itself()) {
                let target = body.site.as_ref().and_then(|site| site.fills);
                Self::set(s, dst, target.unwrap_or(Iv::Nil))?;
                return Some(Flow::Next);
            }
            match L::jit_ext(&i) {
                ExtJit::Int32 { op, dst, x, y } => {
                    let x = self.read(body, s, x as usize)?;
                    let x = self.operand(x, false, bail)?;
                    let y = self.read(body, s, y as usize)?;
                    let y = self.operand(y, false, bail)?;
                    let (x, y) = (emit::to_int32(&mut self.fb, x), emit::to_int32(&mut self.fb, y));
                    let z = self.fb.binary(emit::bits_op(op), x, y);
                    let conv = if op == Int32Op::UShr { ConvOp::FromUint } else { ConvOp::FromSint };
                    let z = self.fb.convert(conv, Type::F64, z);
                    Self::set(s, dst as usize, Iv::Num(z))?;
                }
                ExtJit::LeafBranch { idle: Some((x, y)), .. } => {
                    let x = self.read(body, s, x as usize)?;
                    if !matches!(x, Iv::Num(_)) {
                        let v = self.read(body, s, y as usize)?;
                        let n = self.value_num(v, bail)?;
                        Self::set(s, y as usize, Iv::Num(n))?;
                    }
                }
                ExtJit::LeafRead { writes, read, .. } => {
                    // What it reads may be a field with a store to come.
                    if !s.writes.is_empty() {
                        bail = self.flush(body, s, at)?;
                    }
                    let qp = q.at().cast();
                    let w = (read.get)(&mut self.fb, self.lang, qp, at, bail)?;
                    if let Some((first, count)) = writes {
                        for r in first as usize..first as usize + count as usize {
                            Self::set(s, r, Iv::Nil)?;
                        }
                    }
                    Self::set(s, read.reg as usize, Iv::Word(w, read.words))?;
                }
                ExtJit::Own { dst, on, how, site, .. } => {
                    let fs = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8)?;
                    let own = q.own_key(at)?;
                    let on = on as usize;
                    let (mut obj, name) = (self.read(body, s, on)?, self.read(body, s, on + 1)?);
                    self.value_is(name, own, bail)?;
                    let (key, cells, name) = (Key::own(own.1), self.cells_of(q, site as usize), FieldName::Own(own.1));
                    let v = if how == OwnUse::Get { None } else { Some(self.read(body, s, on + 2)?) };
                    if let Iv::Rec(rec) = obj {
                        // It raises when an entry is not there, or is there already.
                        if self.stretch.records[rec].of.field(name).is_some() == (how == OwnUse::Add) {
                            return None;
                        }
                        let result = match v {
                            None => Some(self.record_field(s, rec, name, bail)?),
                            Some(v) => self.set_record_field(s, rec, name, cells, v, bail).map(|()| Iv::Nil),
                        };
                        if let Some(result) = result {
                            Self::set(s, dst as usize, result)?;
                            return Some(Flow::Next);
                        }
                        if how == OwnUse::Put {
                            if self.aot || !body.resumes() {
                                return None;
                            }
                            obj = Iv::Word(self.given(body, s, at, obj, fs.words)?, fs.words);
                            bail = body.bail.get();
                        }
                    }
                    if how == OwnUse::Add {
                        return self.leaf_out(body, s, at, &i);
                    }
                    let result = if let Some(v) = v {
                        let any = v.unmade() || !matches!(v, Iv::Num(_) | Iv::Nil | Iv::Bool(_)) && self.stretch.wide();
                        if any {
                            self.put_field(body, s, (at, &i), FieldAt { cells, key, k: None }, obj, v)?;
                        } else {
                            let v = match v {
                                Iv::Nil | Iv::Bool(_) => v,
                                v => Iv::Num(self.value_num(v, bail)?),
                            };
                            self.put_plain(s, obj, key, cells, v, bail)?;
                        }
                        Iv::Nil
                    } else if let Some(known) = s.reads.iter().find(|r| r.key == key && r.obj.same(obj)) {
                        known.value
                    } else {
                        self.unwritten(s, obj, key, bail)?;
                        let addr = self.value_addr(obj, fs.tags, bail)?;
                        let read = |tr: &mut Self| tr.fb.name_field(key.name, |fb| (fs.get)(fb, cells, addr, bail));
                        let v = Iv::Word(self.field_word(cells, false, bail, read)?.0, fs.words);
                        s.reads.push(Field { obj, key, value: v, placed: true });
                        v
                    };
                    Self::set(s, dst as usize, result)?;
                }
                ExtJit::Equal { dst, x, y, negate, identity, alike, loose } => {
                    let x = self.read(body, s, x as usize)?;
                    let y = self.read(body, s, y as usize)?;
                    if loose.is_some() && x.unmade() != y.unmade() {
                        return None;
                    }
                    let e = match self.numbers_equal(q, at + i.len as usize - 1, x, y, bail) {
                        Some(e) => e,
                        None if alike == 0 => self.value_equal(x, y, identity, loose.is_none(), bail)?,
                        None => self.value_alike(x, y, identity, (alike, loose), bail)?,
                    };
                    let v = if negate {
                        let one = self.i32c(1);
                        let not = self.fb.binary(BinaryOp::Bxor, e, one);
                        self.negates(not, e);
                        not
                    } else {
                        e
                    };
                    Self::set(s, dst as usize, Iv::Bool(v))?;
                }
                ExtJit::Move { dst, src, deny, .. } => {
                    let v = self.read(body, s, src as usize)?;
                    self.deny_tags(v, deny, bail)?;
                    Self::set(s, dst as usize, v)?;
                }
                _ => return self.leaf_out(body, s, at, &i),
            }
            return Some(Flow::Next);
        };
        match op {
            Op::Nop | Op::Capture => {}
            Op::Jump | Op::JumpX => return Some(Flow::Goto(i.target(at).filter(|&t| t > at)?)),
            Op::JumpBack => return Some(Flow::Goto(i.target(at).filter(|&t| t <= at)?)),
            Op::JumpIf | Op::JumpIfNot => {
                let target = i.target(at).filter(|&t| t > at)?;
                let v = self.read(body, s, ia)?;
                let cond = self.iv_truth(v, bail)?;
                return Some(Flow::Branch(cond, op == Op::JumpIfNot, target));
            }
            Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
                let target = i.target(at).filter(|&t| t > at)?;
                let x = self.read(body, s, ia)?;
                let y = self.read(body, s, (i.aux & 0xff) as usize)?;
                let negate = i.aux & CMP_NEGATE != 0;
                if let (Op::JumpIfEq | Op::JumpIfNe, Some(eq)) = (op, L::JIT_EQ) {
                    let e = match self.numbers_equal(q, at + i.len as usize - 1, x, y, bail) {
                        Some(e) => e,
                        None => self.value_equal(x, y, eq.identity, true, bail)?,
                    };
                    return Some(Flow::Branch(e, negate != (op == Op::JumpIfNe), target));
                }
                let cond = self.ordered(CmpOp::of(op)?, x, y, bail)?;
                return Some(Flow::Branch(cond, negate, target));
            }
            Op::JumpIfNil => {
                let target = i.target(at).filter(|&t| t > at)?;
                let negate = i.aux & CMP_NEGATE != 0;
                let tag = match self.read(body, s, ia)? {
                    Iv::Nil => None,
                    Iv::Num(_) | Iv::Bool(_) | Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => Some(None),
                    Iv::Reg(r) => Some(Some(self.tag(r))),
                    Iv::Mem(p, o) => Some(Some(self.fb.load(MemKind::I32U8, p, o))),
                    Iv::Word(w, words) => {
                        let null = self.spec.null_tag.filter(|_| i.aux & NIL_NULL != 0);
                        let nils = 1 << self.spec.nil_tag | null.map_or(0, |t| 1 << t);
                        if let Some(is) = self.among(&words.layout, w, nils) {
                            return Some(Flow::Branch(is, negate, target));
                        }
                        let nilw = self.nil_word(Iv::Nil, words)?;
                        let mut nil = self.fb.icmp(IntCC::Eq, w, nilw);
                        if let (true, Some(null)) = (i.aux & NIL_NULL != 0, self.spec.null_tag) {
                            let &nb = words.layout.by_tag.get(null as usize).filter(|_| null != words.layout.num_tag)?;
                            let c = self.i64c(nb as i64);
                            let is_null = self.fb.icmp(IntCC::Eq, w, c);
                            nil = self.fb.binary(BinaryOp::Bor, nil, is_null);
                        }
                        self.decides(nil, w, nils);
                        return Some(Flow::Branch(nil, negate, target));
                    }
                };
                let Some(Some(t)) = tag else {
                    return Some(if tag.is_none() != negate { Flow::Goto(target) } else { Flow::Next });
                };
                let mut nil = self.is_tag(t, self.spec.nil_tag);
                if let (true, Some(null)) = (i.aux & NIL_NULL != 0, self.spec.null_tag) {
                    let is_null = self.is_tag(t, null);
                    nil = self.fb.select(nil, nil, is_null);
                }
                return Some(Flow::Branch(nil, negate, target));
            }
            Op::GetUpval => {
                let v = self.upvalue(body, s, ib)?;
                Self::set(s, ia, v)?;
            }
            Op::Running => {
                let v = self.running(body)?;
                Self::set(s, ia, v)?;
            }
            Op::GetUpvalCell => {
                let c = self.upvalue(body, s, ib)?;
                let v = self.cell_value(c, s, bail)?;
                Self::set(s, ia, v)?;
            }
            Op::GetCell => {
                let c = self.read(body, s, ib)?;
                let v = self.cell_value(c, s, bail)?;
                Self::set(s, ia, v)?;
            }
            Op::NewCell => {
                let v = self.read(body, s, ib)?;
                let c = self.make_cell(s, v)?;
                Self::set(s, ia, c)?;
            }
            Op::NewClosure => {
                let (f, next) = self.make_fn(body, s, at, &i)?;
                Self::set(s, ia, f)?;
                return Some(Flow::Goto(next));
            }
            Op::SetUpvalCell | Op::SetCell => {
                let (c, v) = if op == Op::SetCell {
                    (self.read(body, s, ia)?, self.read(body, s, ib)?)
                } else {
                    (self.upvalue(body, s, ib)?, self.read(body, s, ia)?)
                };
                if let Iv::Cell(k) = c {
                    *s.cells.get_mut(k)? = Slot::Val(v);
                    return Some(Flow::Next);
                }
                let kept = |w: V, words: PackFns| self.word_tag(&words.layout, w).is_some_and(|t| self.inline_handles_of(words.layout) >> t & 1 != 0);
                let any = v.unmade() || matches!(v, Iv::Word(w, words) if kept(w, words)) || body.resumes() && self.stretch.wide();
                if any {
                    self.put_cell(body, s, (at, at + i.len as usize), c, v)?;
                    return Some(Flow::Next);
                }
                let w = self.cell_store(c, v, bail)?;
                s.writes.push(w);
            }
            Op::PushHandler if body.itself() => s.handlers.push(Handler { depth: body.depth, reg: ia, catch: i.target(at)? }),
            Op::PopHandler if body.itself() => {
                if s.handlers.pop().is_none() {
                    s.popped += 1;
                }
            }
            Op::IterNext if body.itself() => {
                let (seq, position) = (self.read(body, s, ib)?, self.read(body, s, ib + 1)?);
                // The receiver can itself be an unmade record with a saved
                // method. Only an indexed position calls for a list element.
                let asked = q.jit.steps_asked(at);
                if let Iv::Rec(r) = seq {
                    if !asked || matches!(position, Iv::Num(_)) {
                        self.unmade_next(s, &i, r, position)?;
                        return Some(Flow::Next);
                    }
                }
                if asked {
                    match position {
                        Iv::Rec(_) | Iv::Fn(_) => {}
                        position => {
                            let words = Self::words()?;
                            let function = Iv::Word(self.word_of(position, words, bail)?, words);
                            self.value_addr(function, L::JIT_ELEM?.tags, bail)?;
                        }
                    }
                    Self::set(s, ia, Iv::Nil)?;
                    Self::set(s, ic, Iv::Nil)?;
                    return Some(Flow::Next);
                }
                let entries = q.jit.steps_entries(at);
                if let Some(pair) = entries.or_else(|| q.jit.steps_placed(at)) {
                    let (to, more) = match entries {
                        Some(_) => self.next_entry(seq, position, pair, bail)?,
                        None => self.next_placed(seq, position, pair, bail)?,
                    };
                    if self.tested(at, &i) {
                        return Some(Flow::Step { to, more });
                    }
                    self.guard_or(more, bail);
                    *s = self.sequence_next(s.clone(), &i, to)?;
                    return Some(Flow::Next);
                }
                if q.jit.steps_text(at) {
                    let (to, more) = self.next_character(seq, position, bail)?;
                    if self.tested(at, &i) {
                        return Some(Flow::Step { to, more });
                    }
                    self.guard_or(more, bail);
                    *s = self.sequence_next(s.clone(), &i, to)?;
                    return Some(Flow::Next);
                }
                if self.stretch.wide() && !self.tested(at, &i) {
                    let on = self.value_addr(seq, L::JIT_ELEM?.tags, bail)?;
                    *s = self.sequence_either(body, s.clone(), &i, on, position)?;
                    return Some(Flow::Next);
                }
                let index = self.value_num(position, bail)?;
                let on = self.value_addr(seq, L::JIT_ELEM?.tags, bail)?;
                let (word, more) = self.next_element(on, index, bail)?;
                if self.tested(at, &i) {
                    return Some(Flow::Step { to: Element::At { word, index }, more });
                }
                // Nothing asks whether there was one: a missing one is as rare as a hole.
                self.guard_or(more, bail);
                *s = self.sequence_next(s.clone(), &i, Element::At { word, index })?;
            }
            Op::SetIndex if self.stretch.on => {
                let v = self.read(body, s, ia)?;
                let index = self.read(body, s, ic)?;
                let obj = self.read(body, s, ib)?;
                let es = L::JIT_ELEM?;
                let (last, next) = (at + i.len as usize - 1, at + i.len as usize);
                let path = self.seen_path(q, at, &i);
                let grew = !self.aot && body.resumes() && q.jit.elem_grew(last);
                let puts = !self.aot && body.resumes() && !matches!(path, ElemPath::View(_)) && es.put.is_some();
                let likely = puts && self.likely_number(q, last, index);
                if !likely && self.any_key(q, at, &i, index) && body.resumes() {
                    let put = es.put.filter(|_| v.unmade() || self.stretch.wide());
                    if let Some(f) = put.or(es.set_key) {
                        self.word_call(body, s, (at, next, None), f, Some(obj), &[v, index])?;
                        return Some(Flow::Next);
                    }
                }
                let index = if likely { index } else { Iv::Num(self.value_num(index, bail)?) };
                if puts && (grew && v.unmade() || self.stretch.wide()) {
                    self.put_elem(body, s, (at, next), obj, index, v, grew)?;
                    return Some(Flow::Next);
                }
                let Iv::Num(index) = index else { return None };
                if let Some(f) = es.append.filter(|_| grew && !v.unmade()) {
                    self.word_call(body, s, (at, next, None), f, Some(obj), &[v, Iv::Num(index)])?;
                    return Some(Flow::Next);
                }
                let any = match v {
                    Iv::Num(_) => false,
                    Iv::Word(..) | Iv::Reg(_) | Iv::Mem(..) => !matches!(path, ElemPath::View(_)) && es.plain.is_some() && body.resumes(),
                    _ => true,
                };
                if any {
                    self.place(body, s, (at, next), obj, index, v)?;
                    return Some(Flow::Next);
                }
                let n = self.value_num(v, bail)?;
                let one = if let ElemPath::View(kinds) = path { kinds.only() } else { None };
                if let (Some(kind), Some(r)) = (one, es.view_ref) {
                    let whole = obj;
                    let obj = self.value_addr(obj, es.tags, bail)?;
                    let to = match L::JIT_LEAF_ELEM.filter(|_| !self.aot) {
                        Some(leaf) => {
                            let miss = self.fb.create_block();
                            let to = (r.at)(&mut self.fb, obj, index, kind, miss);
                            self.or_leaf(PTR, to, miss, |t| {
                                if t.view_filled(leaf, whole, bail) {
                                    return None;
                                }
                                let site = t.elem_misses(q, at, &i, path);
                                let f = stretch::other_elem_at::<L> as *const () as usize;
                                let f = t.helper(f, &[PTR, PTR, PTR, Type::F64, Type::I32], Some(PTR));
                                let k = t.i32c(kind.into());
                                let r = t.fb.call_fn_with(f, &[t.frame, site, obj, index, k], leaf.effects())[0];
                                let null = t.ptrc(0);
                                let found = t.fb.icmp(IntCC::Ne, r, null);
                                t.guard_or(found, bail);
                                Some(r)
                            })?
                        }
                        None => (r.at)(&mut self.fb, obj, index, kind, bail),
                    };
                    s.writes.push(Write::Elem { at: to, n, kind });
                    return Some(Flow::Next);
                }
                if !body.resumes() {
                    return None;
                }
                if !s.writes.is_empty() {
                    bail = self.flush(body, s, at)?;
                }
                let obj = self.value_addr(obj, es.tags, bail)?;
                match (path, es.set_num_view, es.set_num) {
                    (ElemPath::View(kinds), Some(view), _) => view(&mut self.fb, obj, index, n, kinds, bail),
                    (ElemPath::Ordinary, _, Some(set)) => set(&mut self.fb, obj, index, n, bail),
                    _ => es.set_num_fn(false)?(&mut self.fb, obj, index, n, bail),
                }
                s.fresh = true;
            }
            Op::GetGlobal => {
                let words = L::JIT_FIELD?.words;
                let inline = L::JIT_GLOBAL_GET.filter(|_| !self.aot);
                let host = self.host;
                let w = match inline.zip(host).and_then(|(g, host)| g(&mut self.fb, host, &mut self.pins, q.whole(), at, self.lang, body.words, bail)) {
                    Some(GlobalAt::Known(what)) => self.known_value(s, what, bail)?,
                    Some(GlobalAt::Word(w)) => Iv::Word(w, words),
                    Some(GlobalAt::At(p, o)) => {
                        self.global_at(p);
                        // Another read of it may be of another value.
                        let p = self.fb.func.const_bits(p).map_or(p, |at| self.fb.iconst_unique(PTR, at as i64));
                        Iv::Mem(p, o)
                    }
                    None => {
                        let f = L::JIT_LEAF_GLOBAL?;
                        let bound = match body.words? {
                            Bound::At(words) => words,
                            Bound::Known(words) => self.ptrc(words as i64),
                            Bound::First(_) => return None,
                        };
                        let h = self.helper(f as usize, &[PTR, PTR, PTR, Type::I32], Some(Type::I64));
                        let qp = self.ptrc(q.at() as i64);
                        let pcv = self.i32c(at as i64);
                        let w = self.fb.call_fn_with(h, &[self.lang, bound, qp, pcv], CallEffects::reads(AliasSet::of(AliasClass::HEAP)))[0];
                        let hole = self.i64c(words.layout.hole as i64);
                        let ok = self.fb.icmp(IntCC::Ne, w, hole);
                        self.guard_or(ok, bail);
                        Iv::Word(w, words)
                    }
                };
                Self::set(s, ia, w)?;
            }
            Op::SetGlobal => {
                let v = self.read(body, s, ia)?;
                self.put_global(body, s, (at, at + i.len as usize), v)?;
            }
            Op::Call => return self.leaf_call(body, s, at, i, budget),
            Op::IsKind => {
                let v = self.read(body, s, ib)?;
                let is = self.iv_kind(v, Kinds(i.aux), bail)?;
                let negate = self.i32c((ic != 0).into());
                let is = self.fb.binary(BinaryOp::Bxor, is, negate);
                Self::set(s, ia, Iv::Bool(is))?;
            }
            Op::Not => {
                let v = self.read(body, s, ib)?;
                let t = self.iv_truth(v, bail)?;
                let one = self.i32c(1);
                let n = self.fb.binary(BinaryOp::Bxor, t, one);
                Self::set(s, ia, Iv::Bool(n))?;
            }
            Op::Move => {
                let v = self.read(body, s, ib)?;
                Self::set(s, ia, v)?;
            }
            Op::LoadNil => {
                for r in ia..=ia + ib {
                    Self::set(s, r, Iv::Nil)?;
                }
            }
            Op::LoadBool if ic == 0 => {
                let v = self.i32c((ib != 0) as i64);
                Self::set(s, ia, Iv::Bool(v))?;
            }
            Op::LoadK => {
                let k = q.consts.get(i.du())?;
                let v = match L::num(k) {
                    Some(n) => Iv::Num(self.fb.f64const(n)),
                    None => {
                        // The code will keep a copy, so its word stays valid.
                        let copy = Rc::new(Cell::new(L::Value::default()));
                        let words = L::JIT_FIELD.map(|f| f.words).filter(|w| w.layout.word_size == 8);
                        let v = match words.and_then(|words| Some((words, words.word?))) {
                            // SAFETY: `k` is a live value.
                            Some((words, word)) => {
                                let w = self.i64c(unsafe { word(std::ptr::from_ref(k).cast()) } as i64);
                                self.on_words.stay.push(w);
                                Iv::Word(w, words)
                            }
                            None => Iv::Mem(self.ptrc(copy.as_ptr() as i64), 0),
                        };
                        self.consts_used.push(super::Const { of: q, k: i.du(), at: copy });
                        v
                    }
                };
                Self::set(s, ia, v)?;
            }
            // Only where every number has one tag: elsewhere the constant is an integer.
            Op::LoadInt if self.spec.int_tag.is_none() => {
                let k = L::num(&L::from_int(i.d() as i64))?;
                let v = self.fb.f64const(k);
                Self::set(s, ia, Iv::Num(v))?;
            }
            op @ (Op::Mod | Op::ModK) => {
                let fm = self.spec.float_mod?;
                let x = self.read(body, s, ib)?;
                let x = self.value_num(x, bail)?;
                let y = if op == Op::ModK {
                    let k = L::num(q.consts.get(ic)?)?;
                    self.fb.f64const(k)
                } else {
                    let y = self.read(body, s, ic)?;
                    self.value_num(y, bail)?
                };
                let v = self.float_mod(fm, x, y);
                Self::set(s, ia, Iv::Num(v))?;
            }
            op @ (Op::Eq | Op::Ne) => {
                let eq = L::JIT_EQ?;
                let x = self.read(body, s, ib)?;
                let y = self.read(body, s, ic)?;
                let e = match self.numbers_equal(q, at + i.len as usize - 1, x, y, bail) {
                    Some(e) => e,
                    None => self.value_equal(x, y, eq.identity, true, bail)?,
                };
                let v = if op == Op::Ne {
                    let one = self.i32c(1);
                    self.fb.binary(BinaryOp::Bxor, e, one)
                } else {
                    e
                };
                Self::set(s, ia, Iv::Bool(v))?;
            }
            Op::GetField => {
                let fs = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8)?;
                let mut obj = self.read(body, s, ib)?;
                if self.unmade_text(obj) {
                    if let Some(n) = self.unmade_length(obj, (q.at().cast(), i.k()), bail) {
                        Self::set(s, ia, Iv::Num(n))?;
                        return Some(Flow::Next);
                    }
                    obj = self.made_text(body, s, at, obj, fs.words)?;
                    bail = body.bail.get();
                }
                let getter = match self.known_getter(q, i.k(), obj) {
                    None => self.sorted_getter(q, at, obj, bail),
                    getter => getter,
                };
                if getter.is_some() {
                    return self.computed_field(body, s, at, &i, obj, getter, budget);
                }
                if let Some(flow) = self.split_getters(body, s, (at, i), obj, budget) {
                    return Some(flow);
                }
                if let Iv::Rec(rec) = obj {
                    let v = self.record_field(s, rec, q.names(i.k()), bail)?;
                    Self::set(s, ia, v)?;
                    return Some(Flow::Next);
                }
                if let Some(v) = self.steady_field(s, q, i.k(), obj, bail) {
                    Self::set(s, ia, v)?;
                    return Some(Flow::Next);
                }
                if let Some(v) = self.kind_field(s, q, at, obj, bail) {
                    Self::set(s, ia, v)?;
                    return Some(Flow::Next);
                }
                if let Some(v) = self.sorted_field(s, q, at, obj, bail) {
                    Self::set(s, ia, v)?;
                    return Some(Flow::Next);
                }
                if gets(q, at + i.len as usize - 1, true) {
                    return self.computed_field(body, s, at, &i, obj, None, budget);
                }
                let key = self.key_of(q, i.k());
                let known = s.reads.iter().find(|r| r.key == key && r.obj.same(obj)).map(|r| r.value);
                let v = match known {
                    Some(v) => v,
                    None => {
                        // It may read what was written, also from what the object inherits from.
                        if s.writes.iter().any(|w| matches!(w, Write::Field { key: at, .. } if at.may_alias(key))) {
                            bail = self.flush(body, s, at)?;
                        }
                        let (qp, cells) = (q.at().cast(), self.cells_of(q, i.ic()));
                        // A second way that never runs would keep the loop around it from being versioned.
                        let seen = match () {
                            () if self.aot => None,
                            () if self.stretch.wide() => Some(crate::bytecode::jit::Receivers::ANY),
                            () => Some(q.jit.receivers(at + i.len as usize - 1)),
                        };
                        let (number, tags) = fs.number(qp, i.k(), seen).map_or((None, fs.tags), |(get, tags)| (Some(get), tags));
                        // Of receivers without an address in place, the leaf finds the field too.
                        let any = !self.aot && self.stretch.wide() && L::JIT_LEAF_FIELD.is_some() && matches!(obj, Iv::Word(..)) && !(fs.full)(cells);
                        let other = any.then(|| self.fb.create_block());
                        let addr = self.value_addr(obj, tags, other.unwrap_or(bail))?;
                        let mut placed = true;
                        let v = match number {
                            Some(get) if (fs.kinds)(cells) == 0 => Iv::Num(self.leaf_num(get, cells, addr, qp, at, bail)?),
                            _ => match self.any_field(fs, cells, qp, i.k()) {
                                Some((f, key)) => {
                                    placed = false;
                                    self.word_call(body, s, (at, at + i.len as usize, Some(ia)), f, Some(obj), &[key])?
                                }
                                None => Iv::Word(self.leaf_field(number, (cells, key.name), addr, qp, at, bail)?, fs.words),
                            },
                        };
                        let v = match (other, obj) {
                            (Some(other), Iv::Word(w, _)) => self.or_field_of(v, other, w, (qp, at, cells), bail)?,
                            _ => v,
                        };
                        s.reads.push(Field { obj, key, value: v, placed });
                        v
                    }
                };
                Self::set(s, ia, v)?;
            }
            Op::Len => return self.words_step(body, s, at, &i, crate::bytecode::jit::ExtWords::length::<L>(&i)?),
            Op::GetIndex => {
                let es = L::JIT_ELEM.filter(|e| e.words.layout.word_size == 8)?;
                let mut obj = self.read(body, s, ib)?;
                if self.unmade_text(obj) {
                    obj = self.made_text(body, s, at, obj, es.words)?;
                    bail = body.bail.get();
                }
                let idx = self.read(body, s, ic)?;
                if let Iv::Rec(r) = obj {
                    let v = match self.unmade_element(r, idx) {
                        Some(v) => v,
                        None => self.unmade_choice(s, r, idx, es.words, bail),
                    };
                    if let Some(v) = v {
                        Self::set(s, ia, v)?;
                        return Some(Flow::Next);
                    }
                    if self.aot || !body.resumes() {
                        return None;
                    }
                    obj = Iv::Word(self.given(body, s, at, obj, es.words)?, es.words);
                    bail = body.bail.get();
                }
                let last = at + i.len as usize - 1;
                if let Some(f) = es.get_key.filter(|_| self.likely_number(q, last, idx)) {
                    let w = self.elem_by_word(body, s, at, f, obj, idx)?;
                    Self::set(s, ia, Iv::Word(w, es.words))?;
                    return Some(Flow::Next);
                }
                let text = es.text.filter(|_| !self.aot && !self.stretch.wide() && q.jit.elem_text(last));
                if let Some(f) = text.or(es.get_key.filter(|_| self.any_key(q, at, &i, idx))) {
                    let v = self.word_call(body, s, (at, at + i.len as usize, Some(ia)), f, Some(obj), &[idx])?;
                    Self::set(s, ia, v)?;
                    return Some(Flow::Next);
                }
                let idx = self.value_num(idx, bail)?;
                let leaf = L::JIT_LEAF_ELEM.filter(|_| !self.aot);
                let path = self.seen_path(q, at, &i);
                if path != ElemPath::Ordinary && s.wrote_elem() {
                    // It may read what was written.
                    bail = self.flush(body, s, at)?;
                }
                let whole = obj;
                let obj = self.value_addr(obj, es.tags, bail)?;
                let other = q.jit.gave_other(at + i.len as usize - 1) || self.stretch.wide();
                let numbers = !other && analyze::read_numbers(q, at, &i);
                let leaf = leaf.filter(|_| !self.trusts());
                let miss = if leaf.is_some() { self.fb.create_block() } else { bail };
                let w = match (path, es.get_view) {
                    (ElemPath::View(kinds), Some(view)) => view(&mut self.fb, obj, idx, kinds, miss),
                    (ElemPath::Ordinary, _) => (es.get)(&mut self.fb, obj, idx, miss),
                    _ => es.get_fn(self.aot)(&mut self.fb, obj, idx, miss),
                };
                let Some(leaf) = leaf else {
                    let number = matches!(path, ElemPath::View(_));
                    let v = if number { Iv::Num(self.fb.convert(ConvOp::Bitcast, Type::F64, w)) } else { self.element_read(Iv::Word(w, es.words), numbers, bail)? };
                    Self::set(s, ia, v)?;
                    return Some(Flow::Next);
                };
                if other {
                    self.stretch.loosen();
                }
                // The elements of a view are numbers, what it has instead of one need not be.
                let number = matches!(path, ElemPath::View(_)) && !other;
                let lay = es.words.layout;
                let read = |t: &mut Self| {
                    if matches!(path, ElemPath::View(_)) && t.view_filled(leaf, whole, bail) {
                        return None;
                    }
                    let site = t.elem_misses(q, at, &i, path);
                    let r = if path == ElemPath::Ordinary {
                        let f = t.helper(stretch::other_plain::<L> as *const () as usize, &[PTR, PTR, PTR, Type::F64], Some(Type::I64));
                        t.fb.call_fn_with(f, &[t.frame, site, obj, idx], CallEffects::READONLY)[0]
                    } else {
                        let f = stretch::other_elem::<L> as *const () as usize;
                        let f = t.helper(f, &[PTR, PTR, PTR, Type::F64, Type::I32], Some(Type::I64));
                        let one = if let ElemPath::View(kinds) = path { kinds.only() } else { None };
                        let kind = t.i32c(one.map_or(crate::bytecode::jit::ElemLeaf::ANY as i32 as i64, i64::from));
                        t.fb.call_fn_with(f, &[t.frame, site, obj, idx, kind], leaf.effects())[0]
                    };
                    let ok = if number {
                        t.word_is_num(lay, r)
                    } else {
                        let hole = t.i64c(lay.hole as i64);
                        t.fb.icmp(IntCC::Ne, r, hole)
                    };
                    t.guard_or(ok, bail);
                    Some(if number { t.fb.convert(ConvOp::Bitcast, Type::F64, r) } else { r })
                };
                let v = if number {
                    let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                    Iv::Num(self.or_leaf(Type::F64, x, miss, read)?)
                } else {
                    let w = self.or_leaf(Type::I64, w, miss, read)?;
                    self.element_read(Iv::Word(w, es.words), numbers, bail)?
                };
                Self::set(s, ia, v)?;
            }
            Op::Concat if self.joins().is_some() => {
                let of = (ib..=ic).map(|r| self.read(body, s, r)).collect::<Option<Vec<_>>>()?;
                let v = self.join_texts(s, &of, false, bail)?;
                Self::set(s, ia, v)?;
            }
            op @ (Op::Add | Op::Sub | Op::Mul | Op::Div | Op::AddK | Op::SubK | Op::MulK | Op::DivK) => {
                let x = self.read(body, s, ib)?;
                if matches!(op, Op::Add | Op::AddK) {
                    let y = match op {
                        Op::Add => self.read(body, s, ic)?,
                        _ => Iv::Num(self.fb.f64const(L::num(q.consts.get(ic)?)?)),
                    };
                    if self.adds_text(q, at + i.len as usize, x, y) {
                        let v = self.join_texts(s, &[x, y], true, bail)?;
                        Self::set(s, ia, v)?;
                        return Some(Flow::Next);
                    }
                }
                let adds = matches!(op, Op::Add | Op::AddK);
                let x = self.operand(x, adds, bail)?;
                let y = if matches!(op, Op::AddK | Op::SubK | Op::MulK | Op::DivK) {
                    let k = L::num(q.consts.get(ic)?)?;
                    self.fb.f64const(k)
                } else {
                    let y = self.read(body, s, ic)?;
                    self.operand(y, adds, bail)?
                };
                let v = emit::float_arith(&mut self.fb, ArithOp::of(op)?, x, y)?;
                Self::set(s, ia, Iv::Num(v))?;
            }
            Op::PowK if analyze::squares(q, &i) => {
                let x = self.read(body, s, ib)?;
                let x = self.value_num(x, bail)?;
                let v = self.fb.binary(BinaryOp::Fmul, x, x);
                Self::set(s, ia, Iv::Num(v))?;
            }
            Op::Neg => {
                let x = self.read(body, s, ib)?;
                let x = self.operand(x, false, bail)?;
                // `-0.0 - x` is the negation of every number, zeros and NaN included.
                let zero = self.fb.f64const(-0.0);
                let v = self.fb.binary(BinaryOp::Fsub, zero, x);
                Self::set(s, ia, Iv::Num(v))?;
            }
            op @ (Op::Lt | Op::Le | Op::Gt | Op::Ge) => {
                let (x, y) = (self.read(body, s, ib)?, self.read(body, s, ic)?);
                let v = self.ordered(CmpOp::of(op)?, x, y, bail)?;
                Self::set(s, ia, Iv::Bool(v))?;
            }
            Op::SetField => {
                let fs = L::JIT_FIELD.filter(|f| f.words.layout.word_size == 8)?;
                let (v, mut obj) = (self.read(body, s, ia)?, self.read(body, s, ib)?);
                if let Iv::Rec(rec) = obj {
                    if self.set_record_field(s, rec, q.names(i.k()), q.ic(i.ic()), v, bail).is_some() {
                        return Some(Flow::Next);
                    }
                    if self.aot || !body.resumes() {
                        return None;
                    }
                    obj = Iv::Word(self.given(body, s, at, obj, fs.words)?, fs.words);
                    bail = body.bail.get();
                }
                if (fs.calls)(q.ic(i.ic())) && q.jit.callee_at(at + i.len as usize - 1).is_some() {
                    return self.computed_put(body, s, at, &i, obj, v, budget);
                }
                // A value over one that need no release, unless other ones were stored here, storing one
                // failed or objects get the field here.
                let last = at + i.len as usize - 1;
                let other = !self.aot && body.resumes() && (q.jit.gave_other(last) || self.adds_field(q.ic(i.ic())));
                let any = match v {
                    Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => true,
                    Iv::Num(_) | Iv::Bool(_) => body.resumes() && (self.adds_field(q.ic(i.ic())) || self.stretch.wide()),
                    _ => other || self.stretch.wide(),
                };
                if any {
                    let to = FieldAt { cells: self.cells_of(q, i.ic()), key: self.key_of(q, i.k()), k: Some(i.k()) };
                    self.put_field(body, s, (at, &i), to, obj, v)?;
                    return Some(Flow::Next);
                }
                let v = match v {
                    Iv::Nil | Iv::Bool(_) => v,
                    v => Iv::Num(self.value_num(v, bail)?),
                };
                let key = self.key_of(q, i.k());
                let cells = self.cells_of(q, i.ic());
                self.put_plain(s, obj, key, cells, v, bail)?;
            }
            Op::Return => {
                return Some(Flow::Ret(match ib {
                    1 => Iv::Nil,
                    2 => self.read(body, s, ia)?,
                    _ => return None,
                }));
            }
            _ => return None,
        }
        Some(Flow::Next)
    }

    /// The states of the inline cache `slot` of `q` to make code for.
    fn cells_of(&self, q: &Frozen<L>, slot: usize) -> *const std::cell::Cell<L::Ic> {
        match q.usual_ic(slot) {
            Some(usual) if self.stretch.on && !self.aot && !self.stretch.wide() => usual,
            _ => q.ic(slot),
        }
    }

    /// The key that constant `k` of `q` is.
    fn key_of(&self, q: &Frozen<L>, k: usize) -> Key {
        let find = L::JIT_FIELD.and_then(|f| f.key).zip(self.host.filter(|_| !self.aot));
        let name = find.and_then(|(find, host)| find(std::ptr::from_ref(host).cast(), q.at().cast(), k)).map(|n| n.0);
        Key { name, q: q.at() as usize, k }
    }

    /// The class of the values of fields with the key `key`, which are of `class`.
    fn class_of(&mut self, class: AliasClass, key: Key) -> AliasClass {
        match key.name {
            Some(name) if class == AliasClass::FIELDS => self.fb.field_part(name),
            _ => class,
        }
    }

    /// What field `k` of `q` of the object `obj` holds, when both are known while compiling.
    fn steady_field(&mut self, s: &State, q: &Frozen<L>, k: usize, obj: Iv, bail: Block) -> Option<Iv> {
        let Iv::Word(w, _) = obj else { return None };
        let steady = L::JIT_STEADY_FIELD?(self.host?, self.fb.func.const_bits(w)?, q.whole(), k)?;
        // What this code writes does not stay, whatever it was when it was looked at.
        let key = self.key_of(q, k);
        let waits = s.writes.iter().any(|w| matches!(w, Write::Field { key: at, .. } if at.may_alias(key)));
        if waits || q.insns().any(|(_, i)| i.op() == Some(Op::SetField) && i.k() == k) {
            return None;
        }
        self.steady_value(s, steady, bail)
    }

    /// The value of the place that `steady` is of.
    fn steady_value(&mut self, s: &State, steady: Steady, bail: Block) -> Option<Iv> {
        steady.guard(&mut self.fb, bail);
        self.known_value(s, steady.what, bail)
    }

    fn known_value(&mut self, s: &State, what: Known, bail: Block) -> Option<Iv> {
        let words = L::JIT_FIELD?.words;
        match what {
            Known::Getter(_) => return None,
            Known::Word(w) => {
                let unit = self.unit;
                if let Some(v) = unit.value(w) {
                    return self.constant(v, Some(w));
                }
            }
            Known::Place(at) => {
                let at = self.ptrc(at as i64);
                for w in &s.writes {
                    let Write::Field { at: written, .. } = *w else { continue };
                    let other = self.fb.icmp(IntCC::Ne, written, at);
                    self.guard_or(other, bail);
                }
            }
        }
        Some(Iv::Word(self.known_word(what), words))
    }

    /// The word of the value of a place, past the guard of what is known of that.
    pub(super) fn known_word(&mut self, what: Known) -> V {
        match what {
            Known::Word(w) | Known::Getter(w) => self.i64c(w as i64),
            Known::Place(at) => {
                let at = self.ptrc(at as i64);
                let class = L::JIT_SLOT_FIELD.map_or(AliasClass::HEAP, |f| f.class);
                self.fb.load_with(MemKind::I64, at, 0, MemFlags::new(class))
            }
        }
    }

    /// What the `GetField` at `at` of `q` reads from any value of the kind its site saw
    /// ([`Lang::JIT_KIND_FIELD`]).
    fn kind_field(&mut self, s: &State, q: &Frozen<L>, at: usize, obj: Iv, bail: Block) -> Option<Iv> {
        let host = self.host.filter(|_| !self.aot)?;
        let (tag, steady) = L::JIT_KIND_FIELD?(host, q.whole(), at)?;
        if self.stretch.wide() {
            return None;
        }
        let is = self.iv_tag_is(obj, tag)?;
        self.guard_or(is, bail);
        self.steady_value(s, steady, bail)
    }

    /// The call at `at` of `body` for one result or none: a math function or another native the site
    /// called, or a callee that runs in place in its turn.
    fn leaf_call(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: crate::bytecode::Insn, budget: &mut usize) -> Option<Flow> {
        let (q, a, b) = (body.q, i.a(), i.b());
        if b == 0 || !(1..=2).contains(&i.c()) {
            return None;
        }
        if let Some(call) = q.passes_fill(at) {
            return self.fill_call(body, s, (at, &i), call, budget);
        }
        if !only_calls(q, at) {
            return None;
        }
        let callee = self.read(body, s, a)?;
        let args = (a + 1..a + b).map(|r| self.read(body, s, r)).collect::<Option<Vec<_>>>()?;
        let recv = if L::CALL_RECEIVER && a > 0 { Some(self.read(body, s, a - 1)?) } else { None };
        match self.split_call(body, s, (at, i), callee, recv, &args, budget) {
            None => self.call_of(body, s, (at, i), callee, recv, args, budget),
            flow => flow,
        }
    }

    /// Take the `words` of a body to run in place from `budget`, if there is room for it.
    fn place_words(&mut self, words: usize, budget: &mut usize) -> bool {
        // A regular entry and the entry on words can cover the same callees.
        // Spend less on the first tier, which also handles loop entries.
        let limit = if self.counted.is_some() && L::JIT_LATE.is_some() { MOST_PLACED / 4 } else { MOST_PLACED };
        if words > *budget || self.placed + words > limit {
            return false;
        }
        self.placed += words;
        *budget -= words;
        true
    }

    /// Evaluate the call `i` at `at` of `body`, which is of `callee`.
    #[allow(clippy::too_many_arguments)]
    fn call_of(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, i): (usize, crate::bytecode::Insn), mut callee: Iv, mut recv: Option<Iv>,
        mut args: Vec<Iv>, budget: &mut usize,
    ) -> Option<Flow> {
        let (q, bail, a, c) = (body.q, body.bail.get(), i.a(), i.c());
        if let Some(call) = self.passed(body, at, callee)? {
            let Some(given) = self.passed_values(body, s, at, (call, callee), recv, &args)? else {
                if let Some(v) = self.listed_native(body, s, (at, &i), call, recv, &args)? {
                    return self.called(s, &i, v);
                }
                if !self.may_call(body) || args.len() > crate::bytecode::jit::words::MOST_ARGS || !self.takes() {
                    return None;
                }
                return self.call_words(body, s, words::Call { at, i, to: None, callee, sure: false, passes: true, recv, args });
            };
            (callee, recv, args) = given;
        }
        let nargs = args.len();
        let site = |s: &State| Site { up: body, env: s.env.clone(), pc: at, len: i.len as usize, a, want: c as i32 - 1, callee, fills: None };
        let v = if let Iv::Fn(f) = callee {
            let before = (self.fb.mark(), self.stretch.kept(), s.clone(), *budget);
            let of = site(s);
            match self.made_call(s, f, recv, args.clone(), of, budget) {
                Some(answer) => return self.answered(s, &i, answer),
                None => {
                    // It is made for the call.
                    let to = q.jit.callee_at(at).filter(|r| self.stretch.fns[f].f == Some(std::ptr::from_ref(*r).cast()))?;
                    if !self.may_call(body) || !called_on_words(q, at, nargs, to) || !self.takes() {
                        return None;
                    }
                    let (mark, kept, state, left) = before;
                    self.fb.abandon(mark);
                    self.stretch.back_to(kept);
                    self.stretch.unstick();
                    body.bail.set(bail);
                    (*s, *budget) = (state, left);
                    return self.call_words(body, s, words::Call { at, i, to: Some(to), callee, sure: false, passes: false, recv, args });
                }
            }
        } else if let Some(site) = q.jit.native_at(at) {
            let same = self.iv_is(callee, site.word.0, site.word.1)?;
            self.guard_or(same, bail);
            self.pin(site.pin);
            match site.what {
                NativeUse::Word(f) => {
                    let next = at + i.len as usize;
                    let f = f.counting().filter(|f| args.len() <= f.args as usize && self.only_counts(body, next, a)).unwrap_or(f);
                    self.word_call(body, s, (at, next, Some(a)), f, recv, &args)?
                }
                NativeUse::Each(op) if args.len() == op.args() => {
                    let mut recv = recv?;
                    if let Iv::Rec(r) = recv {
                        self.stretch.records[r].of.elements()?;
                        if !self.may_call(body) {
                            return None;
                        }
                        // Both the element guards and the callback's list argument need the same
                        // object. Keep its ownership and resume point across retries of the walk.
                        recv = self.exists_now(body, s, at, recv, Self::words()?)?;
                        for arg in &mut args {
                            *arg = s.now(*arg)?;
                        }
                    }
                    let bail = body.bail.get();
                    let before = (self.fb.mark(), self.stretch.kept(), s.clone(), *budget);
                    match self.walk_in_place(body, s, at, op, recv, &args, budget) {
                        Some(v) => v,
                        None if self.never_ran(body, at, args[0]) => {
                            let (mark, kept, state, left) = before;
                            self.fb.abandon(mark);
                            self.stretch.back_to(kept);
                            self.stretch.unstick();
                            body.bail.set(bail);
                            (*s, *budget) = (state, left);
                            self.empty_walk(body, s, at, op, recv, args.get(1).copied())?
                        }
                        None => {
                            let stand = q.jit.stand_in_at(at)?;
                            if !self.may_call(body) || !called_on_words(q, at, nargs + 1, stand.function()) || !self.takes() {
                                return None;
                            }
                            let (mark, kept, state, left) = before;
                            self.fb.abandon(mark);
                            self.stretch.back_to(kept);
                            self.stretch.unstick();
                            body.bail.set(bail);
                            (*s, *budget) = (state, left);
                            return self.call_stand_in(body, s, (at, i), stand, [callee, recv], 0, args);
                        }
                    }
                }
                NativeUse::Body(call) if args.len() == usize::from(call.args) => {
                    let stand = q.jit.stand_in_at(at)?;
                    if !self.may_call(body) || !called_on_words(q, at, nargs + 1, stand.function()) || !self.takes() {
                        return None;
                    }
                    return self.call_stand_in(body, s, (at, i), stand, [callee, callee], call.callback.into(), args);
                }
                _ => return None,
            }
        } else if let Some(site) = q.jit.math_at(at) {
            let f = site.call.f;
            let takes = f.takes(nargs)?;
            if site.call.at != 0 || (f.to_int && self.spec.int_tag.is_some()) {
                return None;
            }
            let (tag, word) = site.words[0];
            let same = self.iv_is(callee, tag, word)?;
            self.guard_or(same, bail);
            self.pin(site.pin);
            let mut xs = Vec::with_capacity(2);
            for &v in &args[..takes] {
                xs.push(match v {
                    v if f.bools => self.num_or_bool(v, bail)?,
                    v => self.value_num(v, bail)?,
                });
            }
            let (x, y) = (xs[0], xs[(xs.len() - 1).min(1)]);
            let z = match f.op {
                crate::bytecode::math::MathOp::Call(g) => {
                    let g = self.helper(g as usize, &[Type::F64], Some(Type::F64));
                    self.fb.call_fn_with(g, &[x], CallEffects::READNONE)[0]
                }
                crate::bytecode::math::MathOp::Call2(g) => {
                    let g = self.helper(g as usize, &[Type::F64, Type::F64], Some(Type::F64));
                    self.fb.call_fn_with(g, &[x, y], CallEffects::READNONE)[0]
                }
                _ => {
                    let mut z = super::math::math_inline(&mut self.fb, &f.op, x, y)?;
                    for &y in xs.iter().skip(2) {
                        z = super::math::math_inline(&mut self.fb, &f.op, z, y)?;
                    }
                    z
                }
            };
            if f.finite {
                let d = self.fb.binary(BinaryOp::Fsub, z, z);
                let ok = self.fb.fcmp(FloatCC::Eq, d, d);
                self.guard_or(ok, bail);
            }
            if f.boolean {
                let zero = self.fb.f64const(0.0);
                Iv::Bool(self.fb.fcmp(FloatCC::Ne, z, zero))
            } else {
                Iv::Num(z)
            }
        } else {
            let known = self.known_call(body, at, callee);
            let Some(r) = known.map(|known| known.function()).or_else(|| q.jit.callee_at(at)) else {
                if !self.may_call(body) || !any_on_words(q, at, nargs) || !self.takes() {
                    return None;
                }
                return self.call_words(body, s, words::Call { at, i, to: None, callee, sure: false, passes: false, recv, args });
            };
            if !self.may_call(body) || !called_on_words(q, at, nargs, r) {
                let site = site(s);
                let answer = self.in_place(body, s, at, r, callee, recv, args, Some(site), budget)?;
                return self.answered(s, &i, answer);
            } else {
                // One in place that keeps failing is called.
                // Keep a substantial or unstable callee on its own guarded entry
                // instead of compiling it again in each caller. As with loops,
                // still inline for scalar replacement and constant arguments.
                // Keep guard failures in the callee instead of speculating on
                // the same unstable body in each caller. A large callee with
                // an entry of its own can also be shared, unless inlining can
                // specialize its arguments or keep an allocation virtual.
                let share = self.on_words.background_version != 0 && !r.lists;
                let unstable = share && r.has_wear();
                let large = share && r.packed && r.code.len() >= MAX_INLINE_WORDS;
                let alone = self.stretch.wider()
                    || !recv.iter().chain(&args).any(|v| v.unmade())
                        && (unstable || (large || runs_long(r))
                            && !(self.on_words.entered && self.gives_constants(r, &args)));
                let before = (!alone).then(|| (self.fb.mark(), self.stretch.kept(), s.clone(), *budget));
                let placed = before.and_then(|(mark, kept, state, left)| {
                    let site = site(s);
                    let v = self.in_place(body, s, at, r, callee, recv, args.clone(), Some(site), budget);
                    if v.is_none() {
                        self.fb.abandon(mark);
                        self.stretch.back_to(kept);
                        self.stretch.unstick();
                        body.bail.set(bail);
                        (*s, *budget) = (state, left);
                    }
                    v
                });
                match placed {
                    Some(answer) => return self.answered(s, &i, answer),
                    None if !self.takes() => return None,
                    None => return self.call_words(body, s, words::Call { at, i, to: Some(r), callee, sure: false, passes: false, recv, args }),
                }
            }
        };
        self.called(s, &i, v)
    }

    /// The call `i` at `at` of `body`, which is passed on as `call` says to a function that fills an object:
    /// that runs in place, and the object stays unmade as far as it can.
    fn fill_call(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, i): (usize, &crate::bytecode::Insn), call: PassedCall, budget: &mut usize,
    ) -> Option<Flow> {
        let (a, bail) = (i.a(), body.bail.get());
        let callee = self.read(body, s, a)?;
        let args = (a + 1..a + i.b()).map(|r| self.read(body, s, r)).collect::<Option<Vec<_>>>()?;
        let recv = if L::CALL_RECEIVER && a > 0 { Some(self.read(body, s, a - 1)?) } else { None };
        if self.passed(body, at, callee)? != Some(call) {
            return None;
        }
        let target = args.get(usize::from(call.fills?).checked_sub(1)?).copied()?;
        let (callee, object, args) = self.passed_values(body, s, at, (call, callee), recv, &args)??;
        let object = object.filter(|v| matches!(v, Iv::Rec(_)))?;
        let r = self.known_call(body, at, callee)?.function();
        let site = Site { up: body, env: s.env.clone(), pc: at, len: i.len as usize, a, want: i.c() as i32 - 1, callee, fills: Some(target) };
        let v = self.in_place(body, s, at, r, callee, Some(object), args, Some(site), budget)?.one()?;
        let v = self.filled(s, v, object, bail)?;
        self.called(s, i, v)
    }

    /// The object that a function gave which filled `object` in place and returned `v`.
    fn filled(&mut self, s: &State, v: Iv, object: Iv, bail: Block) -> Option<Iv> {
        let (v, object) = (s.now(v)?, s.now(object)?);
        let Some(tag) = L::JIT_FRAME.and_then(|f| f.fills)?.result else { return Some(object) };
        Some(match v {
            Iv::Nil | Iv::Num(_) | Iv::Bool(_) => object,
            v if v.unmade() => if self.unmade_tag(v)? == tag { v } else { object },
            Iv::Word(w, words) if self.word_tag(&words.layout, w).is_some() => {
                if self.word_tag(&words.layout, w) == Some(tag) { v } else { object }
            }
            // The guard would have the function run again.
            _ if s.fresh => return None,
            v => {
                let takes = self.iv_tag_is(v, tag)?;
                let no = self.i32c(0);
                let ok = self.fb.icmp(IntCC::Eq, takes, no);
                self.guard_or(ok, bail);
                object
            }
        })
    }

    /// What the extension instruction at `at` of `body` was found to give for what registers hold, if they
    /// hold that.
    fn found(&mut self, body: &Body<'_, L>, s: &mut State, at: usize) -> Option<Iv> {
        for gives in body.q.gives(at) {
            let mut holds = true;
            for &(r, word) in &gives.from {
                let v = self.read(body, s, r)?;
                holds &= matches!(v, Iv::Word(w, _) if self.fb.func.const_bits(w) == Some(word));
            }
            if holds {
                let what = self.unit.given.steady(gives.what);
                return self.steady_value(s, what, body.bail.get());
            }
        }
        None
    }

    fn answered(&self, s: &mut State, i: &crate::bytecode::Insn, answer: Answer) -> Option<Flow> {
        match answer {
            Answer::One(v) => self.called(s, i, v),
            Answer::Apart(mut ways) => {
                for (_, way) in &mut ways {
                    let Slot::Val(v) = way.env[0] else { return None };
                    way.env.clone_from(&s.env);
                    self.called(way, i, v)?;
                }
                Some(Flow::Meet(ways))
            }
        }
    }

    /// Go on behind the call `i`, which gave `v`.
    fn called(&self, s: &mut State, i: &crate::bytecode::Insn, v: Iv) -> Option<Flow> {
        for k in i.a() + 1..i.a() + i.b() {
            *s.env.get_mut(k)? = Slot::Unknown;
        }
        Self::set(s, i.a(), if i.c() == 1 { Iv::Nil } else { v })?;
        Some(Flow::Next)
    }

    /// What the native on words that the call `i` at `at` is passed to gives for the elements of a list,
    /// if it takes any number of them.
    fn listed_native(
        &mut self, body: &Body<'_, L>, s: &mut State, (at, i): (usize, &crate::bytecode::Insn), call: PassedCall, recv: Option<Iv>, args: &[Iv],
    ) -> Option<Option<Iv>> {
        let place = |k: u8| if k == 0 { recv } else { args.get(k as usize - 1).copied() };
        let (PassedArgs::List { .. }, Some((site, f))) = (call.how, body.q.jit.word_at(at)) else { return Some(None) };
        let (Some(callee), Some(list)) = (place(call.callee), place(call.args)) else { return Some(None) };
        if f.many.is_none() || f.releases || list.unmade() || callee.unmade() {
            return Some(None);
        }
        let same = self.iv_is(callee, site.word.0, site.word.1)?;
        self.guard_or(same, body.bail.get());
        self.pin(site.pin);
        let to = (at, at + i.len as usize, Some(i.a()));
        self.word_call_with(body, s, to, f, Some(place(call.receiver).unwrap_or(Iv::Nil)), &[list], true).map(Some)
    }

    /// How `callee` passes the call at `at` of `body` on, if it does ([`Lang::passes_call`]): past a guard
    /// that it is what did so before, unless that is known.
    fn passed(&mut self, body: &Body<'_, L>, at: usize, callee: Iv) -> Option<Option<PassedCall>> {
        let q = body.q;
        let word = match callee {
            Iv::Word(w, _) => self.fb.func.const_bits(w),
            _ => None,
        };
        if let Some(call) = word.and_then(|w| q.passes(at, w)) {
            return Some(Some(call));
        }
        if callee.unmade() || !q.jit.passed_on(at) || word.is_some_and(|w| q.settled(at, w).is_some()) {
            return Some(None);
        }
        let (site, call) = q.jit.passes_at(at)?;
        if site.several {
            return Some(Some(call));
        }
        let same = self.iv_is(callee, site.word.0, site.word.1)?;
        self.guard_or(same, body.bail.get());
        self.pin(site.pin.clone());
        Some(Some(call))
    }

    /// What the call at `at` of `body` with the receiver `recv` and `args` calls, with what receiver and
    /// arguments, when it is passed on as `call` says; no value when code does not have all of them.
    #[allow(clippy::type_complexity)]
    fn passed_values(
        &mut self, body: &Body<'_, L>, s: &State, at: usize, (call, callee): (PassedCall, Iv), recv: Option<Iv>, args: &[Iv],
    ) -> Option<Option<(Iv, Option<Iv>, Vec<Iv>)>> {
        let place = |k: u8| if k == 0 { recv } else { args.get(k as usize - 1).copied() };
        let given = match call.how {
            PassedArgs::Held => {
                let word = if let Iv::Word(w, _) = callee { self.fb.func.const_bits(w) } else { None };
                let Some(held) = body.q.held(at, word) else {
                    let several = body.q.jit.passes_at(at).filter(|(site, _)| site.several);
                    let count = several.and_then(|(site, _)| site.held.as_ref()).map(|all| all.len() - 2);
                    let (Some(count), Some(read)) = (count, L::JIT_HELD) else { return Some(None) };
                    let (words, bail) = (Self::words()?, body.bail.get());
                    let of = self.word_of(callee, words, bail)?;
                    let [called, receiver, first] = read(&mut self.fb, of, count, bail)?;
                    let mut all = vec![self.word_of(Iv::Mem(receiver, 0), words, bail)?];
                    for k in 0..count {
                        all.push(self.word_of(Iv::Mem(first, (k * size_of::<L::Value>()) as i32), words, bail)?);
                    }
                    let mut all = all.into_iter().map(|w| Iv::Word(w, words));
                    let receiver = all.next();
                    return Some(Some((Iv::Word(called, words), receiver, all.chain(args.iter().copied()).collect())));
                };
                let mut all = Vec::with_capacity(held.len() + args.len());
                for &w in held {
                    all.push(self.known_value(s, Known::Word(w), body.bail.get())?);
                }
                let given = all.split_off(2);
                return Some(Some((all[0], Some(all[1]), given.into_iter().chain(args.iter().copied()).collect())));
            }
            PassedArgs::Each => args.get(call.args as usize - 1..).unwrap_or_default().to_vec(),
            PassedArgs::List { optional } => match place(call.args).unwrap_or(Iv::Nil) {
                Iv::Nil if optional => Vec::new(),
                Iv::Rec(r) => {
                    let list = &self.stretch.records[r];
                    let fields = list.of.elements().and_then(|n| list.fields.get(..n));
                    let Some(given) = fields.and_then(|all| all.iter().map(|&v| s.now(v)).collect()) else { return Some(None) };
                    given
                }
                list => {
                    let count = body.q.jit.passes_at(at).and_then(|(site, _)| site.count).filter(|&n| n <= crate::bytecode::jit::MOST_VALUES);
                    let Some(count) = count.filter(|_| self.stretch.on && !self.aot && !list.unmade() && !self.stretch.wide()) else { return Some(None) };
                    self.elements_of(list, count, body.bail.get())?
                }
            },
        };
        let Some(callee) = place(call.callee) else { return Some(None) };
        Some(Some((callee, Some(place(call.receiver).unwrap_or(Iv::Nil)), given)))
    }

    /// Whether instructions of `body` can make calls.
    fn calls(&self, body: &Body<'_, L>) -> bool {
        self.may_call(body) && self.stretch.gives_back()
    }

    /// Whether they can once the loop around them gives back the references they take.
    fn may_call(&self, body: &Body<'_, L>) -> bool {
        self.stretch.on && !self.aot && body.resumes()
    }

    /// Whether an instruction may take references that code gives back later. Otherwise the loop around it
    /// is evaluated anew, as one that does so.
    fn takes(&mut self) -> bool {
        let may = self.stretch.gives_back();
        self.stretch.wants |= !may;
        may
    }

    /// Whether one of `args`, for a call of `q`, is a constant that a loop there computes with.
    fn gives_constants(&self, q: &Frozen<L>, args: &[Iv]) -> bool {
        let constant = |v: &Iv| matches!(v, Iv::Num(v) | Iv::Word(v, _) if self.fb.func.const_bits(*v).is_some());
        args.iter().any(constant) && (0..q.max_stack as usize).any(|r| {
            matches!(L::jit_entry_reg(q.whole(), r, args.len()), EntryReg::Arg(k) if args.get(k).is_some_and(constant)) && computes_with(q, r)
        })
    }

    /// The value of the call that the instruction at `at` of `body` makes of `callee`, whose prototype
    /// was `r`, run in place. Without a `site` it has no effects.
    #[allow(clippy::too_many_arguments)]
    fn in_place(
        &mut self, body: &Body<'_, L>, s: &mut State, at: usize, r: &Frozen<L>, callee: Iv, recv: Option<Iv>, args: Vec<Iv>,
        site: Option<Site<'_, L>>, budget: &mut usize,
    ) -> Option<Answer> {
        let (q, bail) = (body.q, body.bail.get());
        let (word, mask) = L::JIT_FRAME.and_then(|f| f.inline)?;
        let (mut b, mut twice) = (body, std::ptr::eq(body.q, r));
        while let Some(site) = &b.site {
            b = site.up;
            twice |= std::ptr::eq(b.q, r);
        }
        // One that lists its arguments mostly passes them on, each time to another function, and in place
        // it makes no list.
        if twice && r.on_words != 0 && !r.lists || !nests(r, body.depth + 1) {
            crate::bytecode::jit::log_with(|| format!("{}: callee {} is too deep", q.name, r.name));
            return None;
        }
        let within = match site {
            Some(_) if self.calls(body) => Within::Points,
            Some(_) if self.stretch.on => Within::Stretch,
            _ => Within::Call,
        };
        let found = leaf_ways(r, body.depth + 1, within);
        let ways = match found.as_ref() {
            Ok(ways) if self.place_words(ways.words, budget) => ways,
            Ok(ways) => {
                crate::bytecode::jit::log_with(|| format!("{}: callee {} takes {} words of {budget} left", q.name, r.name, ways.words));
                return None;
            }
            Err(why) => {
                crate::bytecode::jit::log_with(|| format!("{}: callee {} does not run in place: it {why}", q.name, r.name));
                return None;
            }
        };
        let cs = self.spec.call?;
        let fills = site.as_ref().is_some_and(|s| s.fills.is_some());
        if let Some(known) = self.known_call(body, at, callee) {
            let words = self.bind_known(known, fills)?;
            self.guard_epoch(bail);
            self.inlined.push(r);
            let inner = Body {
                q: r,
                recv,
                args,
                upvals: None,
                only: r.captured(),
                made: None,
                func: Some(callee),
                words: Some(words),
                bail: Cell::new(bail),
                depth: body.depth + 1,
                own: None,
                whole: false,
                site,
                ways: ways.only.clone(),
            };
            return self.descend(&inner, s, budget);
        }
        if fills {
            return None;
        }
        let is_fn = self.iv_tag_is(callee, cs.tag)?;
        self.guard_or(is_fn, bail);
        let key = self.value_handle(callee)?;
        if L::JIT_LATE.is_some_and(|late| (late.site)(q.whole(), at)) {
            if let Some((closure, scope)) = self.function_of(key, r, bail) {
                self.inlined.push(r);
                let inner = Body {
                    q: r,
                    recv,
                    args,
                    upvals: Some(self.upvals_of(closure)),
                    only: None,
                    made: None,
                    func: Some(callee),
                    words: Some(Bound::First(scope)),
                    bail: Cell::new(bail),
                    depth: body.depth + 1,
                    own: None,
                    whole: false,
                    site,
                    ways: ways.only.clone(),
                };
                return self.descend(&inner, s, budget);
            }
        }
        let qp = self.ptrc(q.at() as i64);
        let pcv = self.i32c(at as i64);
        let (cl, cell) = self.bound_way(key, bail, (q.at(), at), |t, sitep| {
            let vp = t.value_addr(callee, 1 << cs.tag, bail).unwrap_or_else(|| t.ptrc(0));
            let f = t.helper(
                helpers::h_bind_at::<L> as helpers::HBindAt<L> as usize,
                &[PTR, PTR, PTR, PTR, Type::I32],
                Some(PTR),
            );
            t.fb.call_fn(f, &[t.frame, sitep, vp, qp, pcv])[0]
        });
        let z = self.ptrc(0);
        let bound = self.fb.icmp(IntCC::Ne, cell, z);
        self.guard_or(bound, bail);
        let (cl_proto, rc_value) = (self.lay.cl_proto, self.lay.rc_value);
        let rcw = self.fb.load_with(PTR_MEM, cl, cl_proto, super::CLOSURE_PROTO);
        let ro = self.ptrc(rc_value as i64);
        let p = self.fb.binary(BinaryOp::Iadd, rcw, ro);
        let want = self.ptrc(r.at() as i64);
        let same = self.fb.icmp(IntCC::Eq, p, want);
        self.guard_or(same, bail);
        let w = self.fb.load_with(MemKind::I64, cell, self.lay.c_words + 8 * word as i32, super::SITE_WORDS);
        let m = self.i64c(mask as i64);
        let bits = self.fb.binary(BinaryOp::Band, w, m);
        let z64 = self.i64c(0);
        let allowed = self.fb.icmp(IntCC::Ne, bits, z64);
        self.guard_or(allowed, bail);
        let wo = self.ptrc(self.lay.c_words as i64);
        let words = self.fb.binary(BinaryOp::Iadd, cell, wo);
        self.inlined.push(r);
        let inner = Body {
            q: r,
            recv,
            args,
            upvals: Some(self.upvals_of(cl)),
            only: None,
            made: None,
            func: Some(callee),
            words: Some(Bound::At(words)),
            bail: Cell::new(bail),
            depth: body.depth + 1,
            own: None,
            whole: false,
            site,
            ways: ways.only.clone(),
        };
        self.descend(&inner, s, budget)
    }

    /// What the call `known` binds, if its callee may run in place, to fill an object or as any other.
    fn bind_known(&mut self, known: &Settled<L>, fills: bool) -> Option<Bound> {
        let (word, mask) = L::JIT_FRAME.and_then(|f| if fills { f.fills.map(|f| (f.word, f.mask)) } else { f.inline })?;
        let bound = known.bound.clone();
        if bound[word] & mask == 0 {
            return None;
        }
        let words = Bound::Known(std::sync::Arc::as_ptr(&bound));
        self.pin(bound);
        Some(words)
    }

    /// The word of the function that reading field `k` of `q` of `obj` calls when that is known while compiling,
    /// with what tells that it is still.
    fn known_getter(&self, q: &Frozen<L>, k: usize, obj: Iv) -> Option<(u64, Steady)> {
        let host = self.host.filter(|_| !self.aot)?;
        let steady = match obj {
            Iv::Rec(r) => {
                let (of, host) = (&self.stretch.records[r].of, std::ptr::from_ref(host).cast());
                if of.field(q.names(k)).is_some() {
                    return None;
                }
                of.inherited(host, q.names(k))?
            }
            Iv::Word(w, _) => L::JIT_STEADY_FIELD?(host, self.fb.func.const_bits(w)?, q.whole(), k)?,
            _ => return None,
        };
        let Known::Getter(word) = steady.what else { return None };
        Some((word, steady))
    }

    /// Evaluate the instruction `i` at `at` of `body`, which reads a field of `obj` by calling a function: the
    /// one that is `known`, or the one that its site found.
    #[allow(clippy::too_many_arguments)]
    fn computed_field(
        &mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &crate::bytecode::Insn, obj: Iv, known: Option<(u64, Steady)>,
        budget: &mut usize,
    ) -> Option<Flow> {
        let fs = L::JIT_FIELD?;
        let getter = fs.getter.filter(|_| !self.aot)?;
        let (last, bail) = (at + i.len as usize - 1, body.bail.get());
        let native = body.q.jit.word_at(last);
        let settled = known.as_ref().and_then(|known| body.q.settled(at, known.0)).map(|known| known.function());
        let to = settled.or_else(|| body.q.jit.callee_at(last));
        if native.is_none() && to.is_none() {
            return None;
        }
        let f = match known {
            Some((word, steady)) => {
                steady.guard(&mut self.fb, bail);
                self.i64c(word as i64)
            }
            None => {
                let addr = self.value_addr(obj, fs.tags, bail)?;
                let cells = self.cells_of(body.q, i.ic());
                getter(&mut self.fb, cells, addr, bail)?
            }
        };
        let f = Iv::Word(f, fs.words);
        if let Some((site, native)) = native.filter(|_| settled.is_none()) {
            let same = self.iv_is(f, site.word.0, site.word.1)?;
            self.guard_or(same, bail);
            self.pin(site.pin);
            let v = self.word_call(body, s, (at, last + 1, Some(i.a())), native, Some(obj), &[])?;
            Self::set(s, i.a(), v)?;
            return Some(Flow::Next);
        }
        let to = to?;
        if leaf_ways(to, body.depth + 1, Within::Call).as_ref().as_ref().is_ok_and(|ways| ways.words <= *budget) {
            let before = (self.fb.mark(), self.stretch.kept(), s.clone(), *budget);
            if let Some(Answer::One(v)) = self.in_place(body, s, at, to, f, Some(obj), Vec::new(), None, budget) {
                Self::set(s, i.a(), v)?;
                return Some(Flow::Next);
            }
            let (mark, kept, state, left) = before;
            self.fb.abandon(mark);
            self.stretch.back_to(kept);
            self.stretch.unstick();
            body.bail.set(bail);
            (*s, *budget) = (state, left);
        }
        if !self.may_call(body) || !called_on_words(body.q, at, 0, to) || !self.takes() {
            return None;
        }
        let call = crate::bytecode::Insn { word: crate::bytecode::insn::abc(Op::Call as u8, i.a() as u8, 1, 2), aux: 0, aux2: 0, len: i.len };
        self.call_words(body, s, words::Call { at, i: call, to: Some(to), callee: f, sure: false, passes: false, recv: Some(obj), args: Vec::new() })
    }

    /// Evaluate the instruction `i` at `at` of `body`, which stores `v` in a field of `obj` by calling the
    /// function that its site found.
    #[allow(clippy::too_many_arguments)]
    fn computed_put(
        &mut self, body: &Body<'_, L>, s: &mut State, at: usize, i: &crate::bytecode::Insn, obj: Iv, v: Iv, budget: &mut usize,
    ) -> Option<Flow> {
        let (fs, q, bail) = (L::JIT_FIELD?, body.q, body.bail.get());
        let setter = fs.set?.setter.filter(|_| !self.aot)?;
        let to = q.jit.callee_at(at + i.len as usize - 1)?;
        // Behind the registers, with the receiver before it, where no instruction reads what it gives.
        let a = u8::try_from(q.max_stack as usize + 1).ok()?;
        let addr = self.value_addr(obj, fs.tags, bail)?;
        let cells = self.cells_of(q, i.ic());
        let f = setter(&mut self.fb, cells, addr, bail)?;
        let f = Iv::Word(f, fs.words);
        let called = self.may_call(body) && called_on_words(q, at, 1, to);
        if !(called && (self.stretch.wider() || !obj.unmade() && !v.unmade() && runs_long(to))) {
            let before = (self.fb.mark(), self.stretch.kept(), s.clone(), *budget);
            let site = Site { up: body, env: s.env.clone(), pc: at, len: i.len as usize, a: a.into(), want: 0, callee: f, fills: None };
            if self.in_place(body, s, at, to, f, Some(obj), vec![v], Some(site), budget).is_some() {
                return Some(Flow::Next);
            }
            let (mark, kept, state, left) = before;
            self.fb.abandon(mark);
            self.stretch.back_to(kept);
            self.stretch.unstick();
            body.bail.set(bail);
            (*s, *budget) = (state, left);
        }
        if !called || !self.takes() {
            return None;
        }
        let call = crate::bytecode::Insn { word: crate::bytecode::insn::abc(Op::Call as u8, a, 2, 1), aux: 0, aux2: 0, len: i.len };
        self.call_words(body, s, words::Call { at, i: call, to: Some(to), callee: f, sure: false, passes: false, recv: Some(obj), args: vec![v] })
    }

    /// How to read the field that constant `k` of the prototype at `q` names by its name, for a site
    /// that saw more receivers than its `cells` keep.
    fn any_field(&mut self, fs: crate::bytecode::jit::IcFieldSpec<L::Ic>, cells: *const std::cell::Cell<L::Ic>, q: *const u8, k: usize) -> Option<(crate::bytecode::jit::WordFn, Iv)> {
        let host = self.host.filter(|_| !self.aot && (fs.full)(cells))?;
        let by_key = L::JIT_ELEM?.get_key?;
        let (key, keep) = (fs.key?)(std::ptr::from_ref(host).cast(), q, k)?;
        self.pin(keep);
        Some((by_key, Iv::Word(self.i64c(key as i64), fs.words)))
    }

    /// The word of the field the `GetField` at `at` of `q` reads from the value at `addr`: through
    /// the site's cache, else through `Lang::JIT_LEAF_FIELD`, else to `bail`.
    #[allow(clippy::too_many_arguments)]
    fn leaf_field(
        &mut self,
        number: Option<crate::bytecode::jit::FieldNumFn>,
        (cells, name): (*const std::cell::Cell<L::Ic>, Option<u64>),
        addr: V,
        qp: *const u8,
        at: usize,
        bail: Block,
    ) -> Option<V> {
        let fs = L::JIT_FIELD?;
        let read = |tr: &mut Self, miss: Block| {
            tr.field_word(cells, number.is_some(), miss, |tr| tr.fb.name_field(name, |fb| fs.read(fb, cells, number, addr, miss)))
        };
        if L::JIT_LEAF_FIELD.is_none() || self.trusts() && (fs.kinds)(cells) <= 1 {
            return read(self, bail).map(|got| got.0);
        }
        let got = self.fb.create_block();
        let w = self.fb.append_block_param(got, Type::I64);
        let miss = self.fb.create_block();
        let mut tags = None;
        let whole = number.is_none() && self.field_values(cells).whole;
        if let Some((cached, of)) = read(self, miss) {
            tags = of.filter(|_| self.trusts());
            self.fb.jump(got, &[cached]);
        } else if !self.fb.is_filled() {
            self.fb.jump(miss, &[]);
        }
        self.fb.switch_to_block(miss);
        let full = (fs.full)(cells);
        if !full {
            self.fb.mark_cold();
        }
        let site = self.field_misses(qp, at, cells, full);
        // It may write the site's cache, which only the building of code reads.
        let f = self.helper(stretch::other_field::<L> as *const () as usize, &[PTR, PTR, PTR], Some(Type::I64));
        let r = self.fb.call_fn_with(f, &[self.frame, site, addr], CallEffects::READONLY)[0];
        let hole = self.i64c(fs.words.layout.hole as i64);
        let found = self.fb.icmp(IntCC::Ne, r, hole);
        self.guard_or(found, bail);
        if let Some(tags) = tags {
            self.guard_write(Iv::Word(r, fs.words), &MayWrite { tags, whole, now: Vec::new() }, bail)?;
        }
        self.fb.jump(got, &[r]);
        self.fb.switch_to_block(got);
        if let Some(tags) = tags {
            self.learn_tags(w, tags);
            if whole {
                self.learn_whole(w);
            }
        }
        Some(w)
    }

    /// `v`, or from `other` what `Lang::JIT_LEAF_FIELD` finds for the `GetField` at `at` of `q` in the value
    /// of `w`.
    fn or_field_of(
        &mut self, v: Iv, other: Block, w: V, (q, at, cells): (*const u8, usize, *const std::cell::Cell<L::Ic>), bail: Block,
    ) -> Option<Iv> {
        let words = L::JIT_FIELD?.words;
        let got = self.fb.create_block();
        let all = self.fb.append_block_param(got, Type::I64);
        let usual = self.word_of(v, words, bail)?;
        self.fb.jump(got, &[usual]);
        self.fb.switch_to_block(other);
        let site = self.field_misses(q, at, cells, true);
        let f = self.helper(stretch::field_of_word::<L> as *const () as usize, &[PTR, PTR, Type::I64], Some(Type::I64));
        let found = self.fb.call_fn_with(f, &[self.lang, site, w], CallEffects::READONLY)[0];
        let hole = self.i64c(words.layout.hole as i64);
        let some = self.fb.icmp(IntCC::Ne, found, hole);
        self.guard_or(some, bail);
        self.fb.jump(got, &[found]);
        self.fb.switch_to_block(got);
        Some(Iv::Word(all, words))
    }

    /// Whether the instruction evaluated goes by what its site saw alone: no guard of it was found to
    /// fail, which has the function compiled again.
    fn trusts(&self) -> bool {
        self.stretch.on && !self.aot && !self.stretch.wide()
    }

    /// The number that the `GetField` at `at` of `q` computes from the value at `addr`: by `get`, else
    /// through `Lang::JIT_LEAF_FIELD`, else to `bail`.
    fn leaf_num(
        &mut self, get: crate::bytecode::jit::FieldNumFn, cells: *const std::cell::Cell<L::Ic>, addr: V, qp: *const u8, at: usize, bail: Block,
    ) -> Option<V> {
        let words = L::JIT_FIELD?.words;
        if L::JIT_LEAF_FIELD.is_none() || self.aot || !self.stretch.wide() {
            return Some(get(&mut self.fb, addr, bail));
        }
        let (got, miss) = (self.fb.create_block(), self.fb.create_block());
        let n = self.fb.append_block_param(got, Type::F64);
        let x = get(&mut self.fb, addr, miss);
        self.fb.jump(got, &[x]);
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        let site = self.field_misses(qp, at, cells, false);
        let f = self.helper(stretch::other_field::<L> as *const () as usize, &[PTR, PTR, PTR], Some(Type::I64));
        let w = self.fb.call_fn_with(f, &[self.frame, site, addr], CallEffects::READONLY)[0];
        let number = self.word_is_num(words.layout, w);
        self.guard_or(number, bail);
        let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
        self.fb.jump(got, &[x]);
        self.fb.switch_to_block(got);
        Some(n)
    }

    /// Whether the access of the view `v` that missed leaves from here, by `bail`: only its caches
    /// are brought up to date then.
    fn view_filled(&mut self, leaf: crate::bytecode::jit::ElemLeaf, v: Iv, bail: Block) -> bool {
        if !self.stretch.on || !self.leaves_here() || self.stretch.wide() {
            return false;
        }
        let Some(word) = self.value_handle(v) else { return false };
        let f = self.helper(leaf.fill as *const () as usize, &[PTR, Type::I64], None);
        self.fb.call_fn_with(f, &[self.lang, word], leaf.effects().early());
        self.fb.jump(bail, &[]);
        true
    }

    /// The element `v` that was read, as a number where all were `numbers` so far: asked at once, that is one
    /// question with whether there is an element.
    fn element_read(&mut self, v: Iv, numbers: bool, bail: Block) -> Option<Iv> {
        Some(if numbers { Iv::Num(self.value_num(v, bail)?) } else { v })
    }

    /// `v` (of type `ty`), or from `miss` what `leaf` finds instead off the usual way, unless it
    /// leaves.
    fn or_leaf(&mut self, ty: Type, v: V, miss: Block, leaf: impl FnOnce(&mut Self) -> Option<V>) -> Option<V> {
        let got = self.fb.create_block();
        let out = self.fb.append_block_param(got, ty);
        self.fb.jump(got, &[v]);
        self.fb.switch_to_block(miss);
        self.fb.mark_cold();
        let v = leaf(self);
        if !self.fb.is_filled() {
            self.fb.jump(got, &[v?]);
        }
        self.fb.switch_to_block(got);
        Some(out)
    }

    /// Whether the element access `i` at `at` of `q` is to take the key `key` for what it is: the
    /// site had keys that are no numbers, or one failed here.
    fn any_key(&self, q: &Frozen<L>, at: usize, i: &crate::bytecode::Insn, key: Iv) -> bool {
        !self.aot && !matches!(key, Iv::Num(_)) && (self.unmade_text(key) || q.jit.elem_named(at + i.len as usize - 1) || self.stretch.wide())
    }

    /// Whether code that is to take any key for the element access ending at `last` of `q` had better see
    /// first whether `key` is a number: it is not known, and all there were are numbers.
    fn likely_number(&self, q: &Frozen<L>, last: usize, key: Iv) -> bool {
        !self.aot && self.stretch.wide() && !matches!(key, Iv::Num(_)) && !key.unmade() && !q.jit.elem_named(last)
    }

    /// The word `w` as a number, on to `other` when it is none.
    fn number_or(&mut self, words: PackFns, w: V, other: Block) -> V {
        let number = self.word_is_num(words.layout, w);
        let on = self.fb.create_block();
        self.fb.brif(number, on, &[], other, &[]);
        self.fb.switch_to_block(on);
        self.fb.convert(ConvOp::Bitcast, Type::F64, w)
    }

    /// The word of the element of `obj` under `key`, which `likely_number` says something about, for the
    /// instruction at `at` of `body`. `f` gives those that code finds not at once.
    fn elem_by_word(&mut self, body: &Body<'_, L>, s: &mut State, at: usize, f: crate::bytecode::jit::WordFn, obj: Iv, key: Iv) -> Option<V> {
        let es = L::JIT_ELEM?;
        let mut bail = body.bail.get();
        if !s.writes.is_empty() {
            bail = self.flush(body, s, at)?;
        }
        let hole = self.i64c(es.words.layout.hole as i64);
        let given = [self.word_of(obj, es.words, bail)?, self.word_of(key, es.words, bail)?, hole];
        let addr = self.value_addr(obj, es.tags, bail)?;
        let miss = self.fb.create_block();
        let index = self.number_or(es.words, given[1], miss);
        let w = es.get_fn(false)(&mut self.fb, addr, index, miss);
        self.or_leaf(Type::I64, w, miss, |t| {
            let w = t.call_word(&f, &given, f.call_effects());
            let found = t.fb.icmp(IntCC::Ne, w, hole);
            t.guard_or(found, bail);
            Some(w)
        })
    }

    /// The path of an element access of `q` by what it saw, unless the instruction evaluated is
    /// to assume nothing.
    fn seen_path(&self, q: &Frozen<L>, at: usize, i: &crate::bytecode::Insn) -> ElemPath {
        match self.elem_path_in(q, at, i) {
            _ if self.stretch.wider() => ElemPath::Both,
            path => path,
        }
    }

    /// The number `v` is, or 1 or 0 for the boolean it is.
    fn num_or_bool(&mut self, v: Iv, bail: Block) -> Option<V> {
        match v {
            Iv::Num(x) => return Some(x),
            Iv::Bool(b) => return Some(self.fb.convert(ConvOp::FromUint, Type::F64, b)),
            _ => {}
        }
        let words = Self::words()?;
        let w = self.word_of(v, words, bail)?;
        let number = self.word_is_num(words.layout, w);
        let truth = self.iv_tag_is(Iv::Word(w, words), <L::Value as VmValue>::BOOL_TAG)?;
        let ok = self.fb.binary(BinaryOp::Bor, number, truth);
        self.guard_or(ok, bail);
        let b = self.fb.convert(ConvOp::Wrap, Type::I32, w);
        let one = self.i32c(1);
        let b = self.fb.binary(BinaryOp::Band, b, one);
        let b = self.fb.convert(ConvOp::FromUint, Type::F64, b);
        let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
        Some(self.fb.select(number, x, b))
    }

    /// The function that `body` is of.
    fn running(&mut self, body: &Body<'_, L>) -> Option<Iv> {
        if body.func.is_some() || self.p.vararg {
            return body.func;
        }
        let (words, slots) = (Self::words()?, self.slots());
        let w = self.word_of(Iv::Mem(slots, -VS), words, body.bail.get())?;
        self.on_words.stay.push(w);
        Some(Iv::Word(w, words))
    }

    /// Captured variable `k` of `body`.
    fn upvalue(&mut self, body: &Body<'_, L>, s: &State, k: usize) -> Option<Iv> {
        if let Some(f) = body.made {
            return s.now(*self.stretch.fns[f].upvals.get(k)?);
        }
        if let Some(c) = body.only {
            if let Some(v) = self.constant(c.values.get(k)?, c.words[k]) {
                return Some(v);
            }
            if body.upvals.is_none() && body.own.is_none() {
                return None;
            }
        }
        let up = body.upvals.unwrap_or(self.upvals);
        Some(Iv::Mem(up, k as i32 * VS))
    }

    /// `v`, which outlives the code, as a constant; `word`: see [`Captured::words`].
    fn constant(&mut self, v: &L::Value, word: Option<u64>) -> Option<Iv> {
        if let Some(n) = L::num(v) {
            return Some(Iv::Num(self.fb.f64const(n)));
        }
        let (at, bool_tag) = (std::ptr::from_ref(v).cast::<u8>(), <L::Value as VmValue>::BOOL_TAG);
        // SAFETY: a `VmValue` has its tag at byte zero and a boolean at `BOOL`.
        unsafe {
            match *at {
                t if t == self.spec.nil_tag => return Some(Iv::Nil),
                t if t == bool_tag => return Some(Iv::Bool(self.i32c(*at.add(Self::BOOL as usize) as i64))),
                _ => {}
            }
        }
        Some(Iv::Word(self.i64c(word? as i64), L::JIT_FIELD?.words))
    }

    /// The call at `at` of `body`, when its callee is a constant.
    fn known_call<'b>(&self, body: &Body<'b, L>, at: usize, callee: Iv) -> Option<&'b Settled<L>> {
        let Iv::Word(w, _) = callee else { return None };
        body.q.settled(at, self.fb.func.const_bits(w)?)
    }

    /// Bail when functions may enter other closures than while this code was built.
    pub(super) fn guard_epoch(&mut self, bail: Block) {
        if self.call_epoch == 0 {
            return;
        }
        if self.unit.epoch == 0 && self.guard_given(bail) {
            return;
        }
        let at = self.ptrc(self.call_epoch as i64);
        let now = self.fb.load_with(MemKind::I32, at, 0, super::SITE);
        let then = self.i32c(self.unit.epoch as i64);
        let same = self.fb.icmp(IntCC::Eq, now, then);
        self.guard_or(same, bail);
    }

    /// The address of what the closure at `closure` captured.
    fn upvals_of(&mut self, closure: V) -> V {
        self.fb.load_with(PTR_MEM, closure, self.lay.cl_upvals, MemFlags::new(super::CLOSURE_CLASS).readonly().stable())
    }

    /// The handle of the cell in `c` ([`JitSpec::cell`](crate::bytecode::jit::JitSpec)).
    fn cell_handle(&mut self, c: Iv, bail: Block) -> Option<V> {
        let cell = self.spec.cell?;
        let ok = self.iv_tag_is(c, cell.tag)?;
        self.guard_or(ok, bail);
        let ptr = self.value_handle(c)?;
        if let Some(kind) = cell.kind {
            let (at, byte) = kind();
            let known = match c {
                Iv::Word(w, _) => self.fb.func.const_bits(w).filter(|w| self.unit.value(*w).is_some()).and(self.fb.func.const_bits(ptr)),
                _ => None,
            };
            // SAFETY: the unit has the cell, which stays one.
            if !known.is_some_and(|p| unsafe { *(p as *const u8).offset(at as isize) } == byte) {
                let k = self.fb.load_with(MemKind::I32U8, ptr, at, MemFlags::new(cell.kind_class).stable());
                let ok = self.is_tag(k, byte);
                self.guard_or(ok, bail);
            }
        }
        Some(ptr)
    }

    /// The value the cell in `c` holds in state `s`.
    fn cell_value(&mut self, c: Iv, s: &State, bail: Block) -> Option<Iv> {
        if let Iv::Cell(k) = c {
            return match *s.cells.get(k)? {
                Slot::Val(v) => s.now(v),
                _ => None,
            };
        }
        if let (Iv::Word(w, _), Some(find), Some(host)) = (c, L::JIT_STEADY_CELL, self.host) {
            if let Some(steady) = self.fb.func.const_bits(w).and_then(|w| find(host, w)) {
                return self.steady_value(s, steady, bail);
            }
        }
        let cell = self.spec.cell?;
        let written = s.writes.iter().enumerate().rev().find_map(|(k, w)| match *w {
            Write::Cell { cell, ptr, word } if cell.same(c) => Some((k + 1, ptr, word)),
            _ => None,
        });
        let (since, ptr, written) = match written {
            Some((k, ptr, word)) => (k, ptr, Some(word)),
            None => (0, self.cell_handle(c, bail)?, None),
        };
        // Two values may be the same cell.
        let others: Vec<(V, V)> = s.writes[since..]
            .iter()
            .filter_map(|w| if let Write::Cell { ptr: other, word, .. } = *w { Some((other, word)) } else { None })
            .collect();
        let Some(words) = cell.packed else {
            for &(other, _) in &others {
                let apart = self.fb.icmp(IntCC::Ne, ptr, other);
                self.guard_or(apart, bail);
            }
            return written.is_none().then(|| Iv::Mem(ptr, (cell.offset)()));
        };
        let mut held = match written {
            Some(word) => word,
            None => self.fb.load_with(MemKind::I64, ptr, (cell.offset)(), MemFlags::new(cell.class).stable()),
        };
        for (other, word) in others {
            held = if other == ptr {
                word
            } else {
                let same = self.fb.icmp(IntCC::Eq, ptr, other);
                self.fb.select(same, word, held)
            };
        }
        Some(Iv::Word(held, words))
    }

    /// The tag of an object that was not made.
    pub(super) fn unmade_tag(&self, v: Iv) -> Option<u8> {
        match v {
            Iv::Rec(r) => Some(self.stretch.records[r].of.tag()),
            Iv::Cell(_) => self.spec.cell.map(|c| c.tag),
            Iv::Fn(_) => self.spec.call.as_ref().map(|c| c.tag),
            _ => None,
        }
    }

    /// Whether `v` has tag `tag`, as an `I32` truth value.
    pub(super) fn iv_tag_is(&mut self, v: Iv, tag: u8) -> Option<V> {
        Some(match v {
            Iv::Reg(r) => {
                let t = self.tag(r);
                self.is_tag(t, tag)
            }
            Iv::Mem(p, o) => {
                let t = self.fb.load(MemKind::I32U8, p, o);
                self.is_tag(t, tag)
            }
            Iv::Word(w, words) => {
                let lay = words.layout;
                if let Some(is) = self.among(&lay, w, 1 << tag) {
                    return Some(is);
                }
                if tag == lay.num_tag {
                    return Some(self.word_is_num(lay, w));
                }
                let bw = *lay.by_tag.get(tag as usize)?;
                if lay.by_tag.iter().filter(|&&x| x == bw).count() != 1 || bw == lay.hole {
                    return None;
                }
                if let Some(from) = lay.from(1 << tag) {
                    let from = self.i64c(from as i64);
                    return Some(self.fb.icmp(IntCC::Uge, w, from));
                }
                let npm = self.i64c(!lay.payload_mask as i64);
                let hi = self.fb.binary(BinaryOp::Band, w, npm);
                let c = self.i64c(bw as i64);
                let is = self.fb.icmp(IntCC::Eq, hi, c);
                self.tells(is, w, tag, false);
                is
            }
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => {
                let own = self.unmade_tag(v)?;
                self.i32c((tag == own) as i64)
            }
            Iv::Num(_) => self.i32c((tag == self.spec.num_tag) as i64),
            Iv::Bool(_) => self.i32c((tag == <L::Value as VmValue>::BOOL_TAG) as i64),
            Iv::Nil => self.i32c((tag == self.spec.nil_tag) as i64),
        })
    }

    /// Whether `v` is the value of tag `tag` and payload word `word`.
    pub(super) fn iv_is(&mut self, v: Iv, tag: u8, word: u64) -> Option<V> {
        let t = self.iv_tag_is(v, tag)?;
        let h = self.value_handle(v)?;
        let w = self.i64c(word as i64);
        let e = self.fb.icmp(IntCC::Eq, h, w);
        Some(self.fb.binary(BinaryOp::Band, t, e))
    }

    /// Bail unless `v`'s tag is outside `deny`.
    fn deny_tags(&mut self, v: Iv, deny: u64, bail: Block) -> Option<()> {
        let t = match v {
            Iv::Reg(r) => self.tag(r),
            Iv::Mem(p, o) => self.fb.load(MemKind::I32U8, p, o),
            Iv::Word(w, words) => {
                let lay = words.layout;
                for t in 0..64u8 {
                    if deny >> t & 1 == 0 {
                        continue;
                    }
                    let ok = if lay.by_tag.get(t as usize) == Some(&lay.hole) {
                        let hole = self.i64c(lay.hole as i64);
                        self.fb.icmp(IntCC::Ne, w, hole)
                    } else {
                        let is = self.iv_tag_is(v, t)?;
                        let one = self.i32c(1);
                        self.fb.binary(BinaryOp::Bxor, is, one)
                    };
                    self.guard_or(ok, bail);
                }
                return Some(());
            }
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => return (deny >> self.unmade_tag(v)? & 1 == 0).then_some(()),
            Iv::Num(_) => return (deny >> self.spec.num_tag & 1 == 0).then_some(()),
            Iv::Bool(_) => return (deny >> <L::Value as VmValue>::BOOL_TAG & 1 == 0).then_some(()),
            Iv::Nil => return (deny >> self.spec.nil_tag & 1 == 0).then_some(()),
        };
        let bad = self.in_mask(deny, t);
        let one = self.i32c(1);
        let ok = self.fb.binary(BinaryOp::Bxor, bad, one);
        self.guard_or(ok, bail);
        Some(())
    }

    /// Whether `v` is of one of `kinds` ([`Op::IsKind`]), as an `I32` 0 / 1; a value whose tag and object
    /// do not tell bails.
    fn iv_kind(&mut self, v: Iv, kinds: Kinds, bail: Block) -> Option<V> {
        use crate::kind::ON_FUNCTION;
        use crate::bytecode::jit::TagKind;
        if let Iv::Fn(_) = v {
            return Some(self.i32c(kinds.has(ON_FUNCTION).into()));
        }
        let test = self.spec.kind_test(kinds);
        if let Some(tag) = self.unmade_tag(v) {
            let one = |k: u8| kinds.has(k);
            let is = match self.spec.kinds.get(tag as usize)? {
                TagKind::Is(k) => one(*k),
                // What code makes that is no function.
                TagKind::Byte { kinds: of, .. } => {
                    let mut of = of.iter().copied().filter(|&k| k != ON_FUNCTION);
                    let is = of.next().map(one)?;
                    if of.any(|k| one(k) != is) {
                        return None;
                    }
                    is
                }
                TagKind::Ask => return None,
            };
            return Some(self.i32c(is.into()));
        }
        let own = match v {
            Iv::Num(_) => Some(self.spec.num_tag),
            Iv::Bool(_) => Some(<L::Value as VmValue>::BOOL_TAG),
            Iv::Nil => Some(self.spec.nil_tag),
            Iv::Word(w, words) => self.word_tag(&words.layout, w),
            _ => None,
        };
        if let Some(tag) = own.filter(|&t| (test.yes | test.no) >> t & 1 != 0) {
            return Some(self.i32c((test.yes >> tag & 1) as i64));
        }
        let hole = |t: u8| matches!(v, Iv::Word(_, words) if words.layout.by_tag.get(t as usize) == Some(&words.layout.hole));
        let mut is = match v {
            Iv::Reg(_) | Iv::Mem(..) => {
                let t = match v {
                    Iv::Reg(r) => self.tag(r),
                    Iv::Mem(p, o) => self.fb.load(MemKind::I32U8, p, o),
                    _ => return None,
                };
                self.in_mask(test.yes, t)
            }
            _ => {
                let mut is = self.i32c(0);
                for tag in (0..64).filter(|&t| test.yes >> t & 1 != 0 && !hole(t)) {
                    let this = self.iv_tag_is(v, tag)?;
                    is = self.fb.binary(BinaryOp::Bor, is, this);
                }
                is
            }
        };
        if !test.whole {
            for tag in (0..self.spec.kinds.len().min(64) as u8).filter(|&t| self.spec.kinds[t as usize] == TagKind::Ask && !hole(t)) {
                let (asks, one) = (self.iv_tag_is(v, tag)?, self.i32c(1));
                let ok = self.fb.binary(BinaryOp::Bxor, asks, one);
                self.guard_or(ok, bail);
            }
        }
        for &(tag, byte) in &test.some {
            let of_tag = self.iv_tag_is(v, tag)?;
            let (hit, join) = (self.fb.create_block(), self.fb.create_block());
            let res = self.fb.append_block_param(join, Type::I32);
            self.fb.brif(of_tag, hit, &[], join, &[is]);
            self.fb.switch_to_block(hit);
            let h = self.value_handle(v)?;
            let ptr = if PTR == Type::I64 { h } else { self.fb.convert(ConvOp::Wrap, PTR, h) };
            let by_byte = self.kind_by_byte(ptr, byte, bail);
            self.fb.jump(join, &[by_byte]);
            self.fb.switch_to_block(join);
            is = res;
        }
        Some(is)
    }

    /// The truthiness of the word `w`, which has one of the tags `may`, where those alone decide it: `yes` are
    /// true and `no` are false, as are handles with a switch while that is off.
    fn known_truth(&mut self, w: V, words: PackFns, may: u64, (mut yes, no): (u64, u64), bail: Block) -> Option<V> {
        use crate::bytecode::jit::Truth;
        let v = Iv::Word(w, words);
        if may == 1 << self.spec.num_tag && words.layout.nans() {
            let x = self.number_of(w);
            return self.num_truth(x);
        }
        let mut given = false;
        for t in (0..64).filter(|t| may >> t & 1 != 0) {
            if let Truth::Flag(_, switch) = self.spec.truth_of(t) {
                self.take_off(switch)?;
                yes |= 1 << t;
                given = true;
            }
        }
        if may & !(yes | no) != 0 {
            return None;
        }
        if given {
            self.guard_given(bail);
        }
        if let Some(is) = self.among(&words.layout, w, yes & may) {
            return Some(is);
        }
        let is = self.in_tags(v, yes & may)?;
        self.decides(is, w, yes & may);
        Some(is)
    }

    /// The truthiness of `v` as an `I32` 0 / 1 when its tag decides it (`JitSpec::truth`);
    /// another value bails.
    fn iv_truth(&mut self, v: Iv, bail: Block) -> Option<V> {
        use crate::bytecode::jit::Truth;
        let spec = self.spec;
        let bool_tag = <L::Value as VmValue>::BOOL_TAG;
        let (mut tmask, mut fmask) = (0u64, 0u64);
        for (t, rule) in spec.truth.iter().enumerate().take(64) {
            match rule {
                Truth::True => tmask |= 1 << t,
                Truth::False => fmask |= 1 << t,
                _ => {}
            }
        }
        let fixed = |t: u8| match spec.truth_of(t) {
            Truth::True => Some(1),
            Truth::False => Some(0),
            _ => None,
        };
        match v {
            Iv::Bool(b) if spec.truth_of(bool_tag) == Truth::Bool => return Some(b),
            Iv::Num(x) => return self.num_truth(x),
            Iv::Nil => return Some(self.i32c(fixed(spec.nil_tag)?)),
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => return Some(self.i32c(fixed(self.unmade_tag(v)?)?)),
            Iv::Bool(_) => return None,
            _ => {}
        }
        let may = self.fb.current_block().and_then(|b| self.tags_at(v, b)).unwrap_or(u64::MAX);
        if let Iv::Word(w, words) = v {
            if let Some(is) = self.known_truth(w, words, may, (tmask, fmask), bail) {
                return Some(is);
            }
        }
        let join = self.fb.create_block();
        let res = self.fb.append_block_param(join, Type::I32);
        match v {
            Iv::Word(w, words) => {
                let lay = words.layout;
                let numb = self.fb.create_block();
                let other = self.fb.create_block();
                let isn = self.word_is_num(lay, w);
                self.fb.brif(isn, numb, &[], other, &[]);
                self.fb.switch_to_block(numb);
                let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                let t = self.num_truth(x)?;
                self.fb.jump(join, &[t]);
                self.fb.switch_to_block(other);
                let npm = self.i64c(!lay.payload_mask as i64);
                let hi = self.fb.binary(BinaryOp::Band, w, npm);
                for (t, &bw) in lay.by_tag.iter().enumerate().take(64) {
                    let t = t as u8;
                    if may >> t & 1 == 0 || t == lay.num_tag || bw == lay.hole || lay.by_tag.iter().filter(|&&x| x == bw).count() != 1 {
                        continue;
                    }
                    let val = if t == bool_tag && spec.truth_of(t) == Truth::Bool {
                        let one = self.i64c(1);
                        let b = self.fb.binary(BinaryOp::Band, w, one);
                        self.fb.convert(ConvOp::Wrap, Type::I32, b)
                    } else {
                        match fixed(t) {
                            Some(k) => self.i32c(k),
                            None => continue,
                        }
                    };
                    let c = self.i64c(bw as i64);
                    let is = self.fb.icmp(IntCC::Eq, hi, c);
                    let next = self.fb.create_block();
                    self.fb.brif(is, join, &[val], next, &[]);
                    self.fb.switch_to_block(next);
                }
                for (t, &bw) in lay.by_tag.iter().enumerate().take(64) {
                    let (off, flag) = match spec.truth_of(t as u8) {
                        Truth::Flag(off, switch) => (off, Some(switch)),
                        Truth::Len(off) => (off, None),
                        _ => continue,
                    };
                    if may >> t & 1 == 0 || bw == lay.hole || lay.by_tag.iter().filter(|&&x| x == bw).count() != 1 {
                        continue;
                    }
                    let c = self.i64c(bw as i64);
                    let is = self.fb.icmp(IntCC::Eq, hi, c);
                    let hit = self.fb.create_block();
                    let next = self.fb.create_block();
                    self.fb.brif(is, hit, &[], next, &[]);
                    self.fb.switch_to_block(hit);
                    let pm = self.i64c(lay.payload_mask as i64);
                    let pay = self.fb.binary(BinaryOp::Band, w, pm);
                    let ptr = if PTR == Type::I64 { pay } else { self.fb.convert(ConvOp::Wrap, PTR, pay) };
                    self.handle_truth_at(ptr, off, flag, join, next);
                    self.fb.switch_to_block(next);
                }
            }
            Iv::Reg(_) | Iv::Mem(..) => {
                let (base, o) = match v {
                    Iv::Reg(r) => (self.slots(), Self::roff(r)),
                    Iv::Mem(p, o) => (p, o),
                    _ => return None,
                };
                let t = self.fb.load(MemKind::I32U8, base, o);
                if spec.truth_of(bool_tag) == Truth::Bool {
                    let is_b = self.is_tag(t, bool_tag);
                    let bb = self.fb.create_block();
                    let next = self.fb.create_block();
                    self.fb.brif(is_b, bb, &[], next, &[]);
                    self.fb.switch_to_block(bb);
                    let byte = self.fb.load(MemKind::I32U8, base, o + Self::BOOL);
                    self.fb.jump(join, &[byte]);
                    self.fb.switch_to_block(next);
                }
                for (mask, val) in [(tmask, 1), (fmask, 0)] {
                    if mask != 0 {
                        let hit = self.in_mask(mask, t);
                        let next = self.fb.create_block();
                        let k = self.i32c(val);
                        self.fb.brif(hit, join, &[k], next, &[]);
                        self.fb.switch_to_block(next);
                    }
                }
                self.handle_truth(t, base, o, join);
                if matches!(spec.truth_of(spec.num_tag), Truth::Nonzero | Truth::NonzeroNotNan) {
                    let is_n = self.is_tag(t, spec.num_tag);
                    let nb = self.fb.create_block();
                    let next = self.fb.create_block();
                    self.fb.brif(is_n, nb, &[], next, &[]);
                    self.fb.switch_to_block(nb);
                    let x = self.fb.load(MemKind::F64, base, o + PAYLOAD);
                    let k = self.num_truth(x)?;
                    self.fb.jump(join, &[k]);
                    self.fb.switch_to_block(next);
                }
            }
            _ => return None,
        }
        self.fb.jump(bail, &[]);
        self.fb.switch_to_block(join);
        Some(res)
    }


    fn value_num(&mut self, v: Iv, bail: Block) -> Option<V> {
        match v {
            Iv::Num(x) => Some(x),
            Iv::Reg(r) => match (self.var(r), self.kind(r)) {
                (Some(var), Kind::Num) => Some(self.fb.use_var(var)),
                _ => {
                    let t = self.tag(r);
                    let ok = self.is_tag(t, self.spec.num_tag);
                    self.guard_or(ok, bail);
                    Some(self.payload_f64(r))
                }
            },
            Iv::Word(w, words) => {
                let known = self.word_tag(&words.layout, w);
                if known == Some(words.layout.num_tag) {
                    return Some(self.number_of(w));
                }
                let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                if self.aot || !words.layout.nans() || known.is_some() {
                    let ok = self.word_is_num(words.layout, w);
                    self.guard_or(ok, bail);
                    return Some(x);
                }
                // Every other word is none as a number either.
                let ok = self.fb.fcmp(FloatCC::Eq, x, x);
                if self.trusts() {
                    self.tells(ok, w, words.layout.num_tag, true);
                    self.guard_or(ok, bail);
                } else {
                    let (other, on) = (self.fb.create_block(), self.fb.create_block());
                    self.fb.brif(ok, on, &[], other, &[]);
                    self.fb.switch_to_block(other);
                    self.fb.mark_cold();
                    let ok = self.word_is_num(words.layout, w);
                    self.guard_or(ok, bail);
                    self.fb.jump(on, &[]);
                    self.fb.switch_to_block(on);
                    self.fb.learn(w, words.layout.num_tag.into());
                }
                Some(x)
            }
            Iv::Mem(p, o) => {
                let t = self.fb.load(MemKind::I32U8, p, o);
                let ok = self.is_tag(t, self.spec.num_tag);
                self.guard_or(ok, bail);
                Some(self.fb.load(MemKind::F64, p, o + PAYLOAD))
            }
            Iv::Nil | Iv::Bool(_) | Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => None,
        }
    }

    /// The number that `v` counts as, whatever it is.
    fn counted(&mut self, v: Iv, words: PackFns, adds: bool, bail: Block) -> Option<V> {
        let w = self.word_of(v, words, bail)?;
        let (other, on) = (self.fb.create_block(), self.fb.create_block());
        let n = self.fb.append_block_param(on, Type::F64);
        // Every other word is none as a number either.
        let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
        let number = self.fb.fcmp(FloatCC::Eq, x, x);
        self.fb.brif(number, on, &[x], other, &[]);
        self.fb.switch_to_block(other);
        self.fb.mark_cold();
        let f = self.helper(crate::bytecode::jit::words::h_counts::<L> as *const () as usize, &[PTR, Type::I64, Type::I32], Some(Type::I64));
        let adds = self.i32c(adds.into());
        let got = self.fb.call_fn_with(f, &[self.lang, w, adds], CallEffects::READONLY)[0];
        let hole = self.i64c(words.layout.hole as i64);
        let some = self.fb.icmp(IntCC::Ne, got, hole);
        self.guard_or(some, bail);
        let x = self.fb.convert(ConvOp::Bitcast, Type::F64, got);
        self.fb.jump(on, &[x]);
        self.fb.switch_to_block(on);
        Some(n)
    }

    /// Whether `op`, which orders values, holds for `x` and `y` (an `I32` truth value). Where not only
    /// numbers were seen, what are none compare by [`Lang::compare_fast`].
    fn ordered(&mut self, op: CmpOp, x: Iv, y: Iv, bail: Block) -> Option<V> {
        let numbers = matches!((x, y), (Iv::Num(_), Iv::Num(_)));
        let words = Self::words().filter(|words| !self.aot && words.layout.nans() && !numbers && !x.unmade() && !y.unmade());
        let Some(words) = words.filter(|_| self.stretch.wide()) else {
            let (x, y) = (self.operand(x, false, bail)?, self.operand(y, false, bail)?);
            return Some(self.fb.fcmp(fcc(op), x, y));
        };
        let (wx, wy) = (self.word_of(x, words, bail)?, self.word_of(y, words, bail)?);
        let (other, on) = (self.fb.create_block(), self.fb.create_block());
        let is = self.fb.append_block_param(on, Type::I32);
        let [a, b] = [(x, wx), (y, wy)].map(|(v, w)| match v {
            Iv::Num(n) => n,
            _ => {
                // Every other word is none as a number either.
                let n = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                let number = self.fb.fcmp(FloatCC::Eq, n, n);
                self.guard_or(number, other);
                n
            }
        });
        let holds = self.fb.fcmp(fcc(op), a, b);
        self.fb.jump(on, &[holds]);
        self.fb.switch_to_block(other);
        let f = self.helper(crate::bytecode::jit::words::h_ordered::<L> as *const () as usize, &[Type::I64, Type::I64, Type::I32], Some(Type::I32));
        let which = self.i32c(op as i64);
        let got = self.fb.call_fn_with(f, &[wx, wy, which], CallEffects::READONLY)[0];
        let two = self.i32c(2);
        let told = self.fb.icmp(IntCC::Ne, got, two);
        self.guard_or(told, bail);
        self.fb.jump(on, &[got]);
        self.fb.switch_to_block(on);
        Some(is)
    }

    /// The number `v` is or counts as for an operator on numbers ([`Lang::NIL_NUM`], [`Lang::counts_as`]).
    fn operand(&mut self, v: Iv, adds: bool, bail: Block) -> Option<V> {
        if let Some(words) = Self::words().filter(|words| !self.aot && words.layout.nans() && !v.unmade() && !matches!(v, Iv::Nil | Iv::Num(_))) {
            let number = matches!(v, Iv::Word(w, words) if self.word_tag(&words.layout, w) == Some(words.layout.num_tag));
            if !number && L::COUNTS && self.stretch.wide() {
                return self.counted(v, words, adds, bail);
            }
        }
        let Some(nil) = L::NIL_NUM.filter(|_| matches!(v, Iv::Nil) || !matches!(v, Iv::Num(_)) && self.stretch.loose()) else { return self.value_num(v, bail) };
        let (number, none, x) = match v {
            Iv::Nil => return Some(self.fb.f64const(nil)),
            Iv::Word(w, words) if self.word_tag(&words.layout, w) == Some(words.layout.num_tag) => return Some(self.number_of(w)),
            Iv::Word(w, words) if !self.aot && words.layout.nans() => {
                let x = self.fb.convert(ConvOp::Bitcast, Type::F64, w);
                let ok = self.fb.fcmp(FloatCC::Eq, x, x);
                let (other, on) = (self.fb.create_block(), self.fb.create_block());
                let n = self.fb.append_block_param(on, Type::F64);
                self.fb.brif(ok, on, &[x], other, &[]);
                self.fb.switch_to_block(other);
                self.fb.mark_cold();
                let number = self.word_is_num(words.layout, w);
                let empty = self.nil_word(Iv::Nil, words)?;
                let none = self.fb.icmp(IntCC::Eq, w, empty);
                let either = self.fb.binary(BinaryOp::Bor, number, none);
                self.guard_or(either, bail);
                let nil = self.fb.f64const(nil);
                let given = self.fb.select(number, x, nil);
                self.fb.jump(on, &[given]);
                self.fb.switch_to_block(on);
                return Some(n);
            }
            Iv::Word(w, words) => {
                let empty = self.nil_word(Iv::Nil, words)?;
                let none = self.fb.icmp(IntCC::Eq, w, empty);
                (self.word_is_num(words.layout, w), none, self.fb.convert(ConvOp::Bitcast, Type::F64, w))
            }
            Iv::Mem(p, o) => {
                let t = self.fb.load(MemKind::I32U8, p, o);
                (self.is_tag(t, self.spec.num_tag), self.is_tag(t, self.spec.nil_tag), self.fb.load(MemKind::F64, p, o + PAYLOAD))
            }
            Iv::Reg(r) if self.var(r).is_none() => {
                let t = self.tag(r);
                (self.is_tag(t, self.spec.num_tag), self.is_tag(t, self.spec.nil_tag), self.payload_f64(r))
            }
            _ => return self.value_num(v, bail),
        };
        let (other, on) = (self.fb.create_block(), self.fb.create_block());
        let n = self.fb.append_block_param(on, Type::F64);
        self.fb.brif(number, on, &[x], other, &[]);
        self.fb.switch_to_block(other);
        self.fb.mark_cold();
        self.guard_or(none, bail);
        let nil = self.fb.f64const(nil);
        self.fb.jump(on, &[nil]);
        self.fb.switch_to_block(on);
        Some(n)
    }

    /// Whether the word `w` is a number equal to `n`, by its bits, if `n` is a constant for which they tell.
    fn is_word_of(&mut self, lay: PackLayoutInfo, w: V, n: V) -> Option<V> {
        let bits = self.fb.func.const_bits(n)?;
        let x = f64::from_bits(bits);
        if !lay.nans() || self.spec.int_tag.is_some() || x.is_nan() {
            return None;
        }
        if x != 0.0 {
            let n = self.i64c(bits as i64);
            return Some(self.fb.icmp(IntCC::Eq, w, n));
        }
        // Either of the zeros, without its sign.
        let (unsigned, zero) = (self.fb.binary(BinaryOp::Iadd, w, w), self.i64c(0));
        Some(self.fb.icmp(IntCC::Eq, unsigned, zero))
    }

    /// Whether the word `w` equals the number that `same` says it is ([`Tr::is_word_of`]). No other number
    /// does, and none of the tags `unlike`; the values of others go to `bail`.
    fn equals_word(&mut self, w: V, same: V, words: PackFns, unlike: u64, bail: Block) -> Option<V> {
        if self.word_tag(&words.layout, w) == Some(words.layout.num_tag) {
            return Some(same);
        }
        let done = self.fb.create_block();
        let e = self.fb.append_block_param(done, Type::I32);
        let (yes, no) = (self.i32c(1), self.i32c(0));
        let differ = self.fb.create_block();
        self.fb.brif(same, done, &[yes], differ, &[]);
        self.fb.switch_to_block(differ);
        let number = self.word_is_num(words.layout, w);
        if unlike == 0 {
            self.guard_or(number, bail);
        } else {
            let other = self.fb.create_block();
            self.fb.brif(number, done, &[no], other, &[]);
            self.fb.switch_to_block(other);
            let is = self.in_tags(Iv::Word(w, words), unlike)?;
            self.guard_or(is, bail);
        }
        self.fb.jump(done, &[no]);
        self.fb.switch_to_block(done);
        Some(e)
    }

    /// Whether `v` equals the number `n`, which no other value does.
    fn equals_num(&mut self, v: Iv, n: V) -> Option<V> {
        let (number, x) = match v {
            Iv::Nil | Iv::Bool(_) => return Some(self.i32c(0)),
            Iv::Word(w, words) => {
                let lay = words.layout;
                if let Some(same) = self.is_word_of(lay, w, n) {
                    return Some(same);
                }
                let x = if self.word_tag(&lay, w) == Some(lay.num_tag) { self.number_of(w) } else { self.fb.convert(ConvOp::Bitcast, Type::F64, w) };
                if lay.nans() {
                    return Some(self.fb.fcmp(FloatCC::Eq, x, n));
                }
                (self.word_is_num(lay, w), x)
            }
            Iv::Mem(p, o) => {
                let t = self.fb.load(MemKind::I32U8, p, o);
                (self.is_tag(t, self.spec.num_tag), self.fb.load(MemKind::F64, p, o + PAYLOAD))
            }
            Iv::Reg(r) if self.var(r).is_none() => {
                let t = self.tag(r);
                (self.is_tag(t, self.spec.num_tag), self.payload_f64(r))
            }
            _ => return None,
        };
        let e = self.fb.fcmp(FloatCC::Eq, x, n);
        Some(self.fb.binary(BinaryOp::Band, number, e))
    }

    /// Whether `x` equals `y`, where the compare ending at `last` of `q` had two numbers each time; any other
    /// pair goes to `bail`. `None`, with nothing done, where it had others or one of these is known to be none.
    fn numbers_equal(&mut self, q: &Frozen<L>, last: usize, x: Iv, y: Iv, bail: Block) -> Option<V> {
        let number = |v: Iv| match v {
            Iv::Reg(_) | Iv::Mem(..) => true,
            Iv::Word(w, words) => {
                self.fb.func.const_bits(w).is_none() && self.word_tag(&words.layout, w).is_none_or(|tag| tag == words.layout.num_tag)
            }
            _ => false,
        };
        if self.aot || self.stretch.wide() || !q.jit.compared_numbers(last) || !number(x) || !number(y) {
            return None;
        }
        let (a, b) = (self.value_num(x, bail)?, self.value_num(y, bail)?);
        Some(self.fb.fcmp(FloatCC::Eq, a, b))
    }

    /// Whether `x` equals `y` under an `ExtJit::Equal` (an `I32` truth value): two numbers, or
    /// two words that are the same bits or differ within one tag of `identity`, or (`strict`)
    /// of two tags one of which is distinct; any other pair goes to `bail`.
    fn value_equal(&mut self, x: Iv, y: Iv, identity: u64, strict: bool, bail: Block) -> Option<V> {
        if self.unmade_text(x) || self.unmade_text(y) {
            return None;
        }
        if x.unmade() || y.unmade() {
            return Some(self.i32c(x.same(y) as i64));
        }
        let apart = strict && self.spec.int_tag.is_none() && L::JIT_EQ.is_some_and(|e| e.distinct >> self.spec.num_tag & 1 != 0);
        if let (Iv::Num(n), v) | (v, Iv::Num(n)) = (x, y) {
            if let Some(e) = apart.then(|| self.equals_num(v, n)).flatten() {
                return Some(e);
            }
        }
        if let (Iv::Num(n), Iv::Word(w, words)) | (Iv::Word(w, words), Iv::Num(n)) = (x, y) {
            if let Some(same) = self.is_word_of(words.layout, w, n) {
                return self.equals_word(w, same, words, 0, bail);
            }
        }
        if matches!(x, Iv::Num(_)) || matches!(y, Iv::Num(_)) {
            let (a, b) = (self.value_num(x, bail)?, self.value_num(y, bail)?);
            return Some(self.fb.fcmp(FloatCC::Eq, a, b));
        }
        let words = match (x, y) {
            (Iv::Word(_, words), _) | (_, Iv::Word(_, words)) => words,
            _ => Self::words()?,
        };
        // Only nil equals nil.
        if strict && L::JIT_EQ.is_some_and(|e| e.distinct >> self.spec.nil_tag & 1 != 0) && (matches!(x, Iv::Nil) || matches!(y, Iv::Nil)) {
            let lay = words.layout;
            let nil = lay.by_tag.get(self.spec.nil_tag as usize)?;
            if lay.by_tag.iter().filter(|&w| w == nil).count() == 1 {
                let (x, y) = (self.word_of(x, words, bail)?, self.word_of(y, words, bail)?);
                return Some(self.fb.icmp(IntCC::Eq, x, y));
            }
        }
        let (x, y) = (self.word_of(x, words, bail)?, self.word_of(y, words, bail)?);
        self.word_equal(x, y, words, identity, strict, bail)
    }

    /// [`Tr::value_equal`] where the values of the tags `alike` equal each other and, while `loose` is
    /// off, nothing else.
    fn value_alike(&mut self, x: Iv, y: Iv, identity: u64, (alike, loose): (u64, Option<&'static crate::bytecode::jit::Switch>), bail: Block) -> Option<V> {
        let fixed = |t: &Self, v: Iv| match v {
            Iv::Word(w, _) => t.fb.func.const_bits(w).is_some(),
            Iv::Reg(_) | Iv::Mem(..) => false,
            _ => true,
        };
        let (one, other) = if fixed(self, x) { (x, y) } else { (y, x) };
        if let (Iv::Word(w, words), true, false) = (other, fixed(self, one), fixed(self, other)) {
            let is = self.in_tags(one, alike)?;
            let sure = one.unmade() || loose.is_none_or(|switch| self.take_off(switch).is_some());
            if sure && self.fb.func.const_bits(is).is_some_and(|k| k != 0) {
                if loose.is_some() && !one.unmade() {
                    self.guard_given(bail);
                }
                if let Some(is) = self.among(&words.layout, w, alike) {
                    return Some(is);
                }
                let is = self.unless_top(w, words, alike, |t| t.in_tags(other, alike))?;
                self.decides(is, w, alike);
                return Some(is);
            }
        }
        if let (Iv::Num(n), Iv::Word(w, words)) | (Iv::Word(w, words), Iv::Num(n)) = (x, y) {
            let known = |t: &Self| t.fb.func.const_bits(w).is_some();
            if alike >> self.spec.num_tag & 1 == 0 && !known(self) {
                if let Some(same) = self.is_word_of(words.layout, w, n) {
                    return self.equals_word(w, same, words, alike, bail);
                }
            }
        }
        let both = match (x, y) {
            (Iv::Word(wx, words), Iv::Word(wy, _)) if !fixed(self, x) && !fixed(self, y) && self.tells_same(words.layout) => Some((wx, wy, words)),
            _ => None,
        };
        if let Some((wx, wy, words)) = both {
            let done = self.fb.create_block();
            let e = self.fb.append_block_param(done, Type::I32);
            self.same_words(wx, wy, words.layout, identity, done);
            let (ax, ay) = (self.in_tags(x, alike)?, self.in_tags(y, alike)?);
            let (some, none) = (self.fb.create_block(), self.fb.create_block());
            let any = self.fb.binary(BinaryOp::Bor, ax, ay);
            self.fb.brif(any, some, &[], none, &[]);
            self.fb.switch_to_block(some);
            let both = self.fb.binary(BinaryOp::Band, ax, ay);
            self.guard_unlike(both, false, loose, bail);
            self.fb.jump(done, &[both]);
            self.fb.switch_to_block(none);
            self.other_equal(wx, wy, words, identity, false, (done, bail));
            self.fb.switch_to_block(done);
            return Some(e);
        }
        let (ax, ay) = (self.in_tags(x, alike)?, self.in_tags(y, alike)?);
        match (self.fb.func.const_bits(ax), self.fb.func.const_bits(ay)) {
            (Some(0), Some(0)) => return self.value_equal(x, y, identity, false, bail),
            (Some(kx), Some(ky)) if kx != 0 && ky != 0 => return Some(self.i32c(1)),
            (Some(k), _) | (_, Some(k)) if k != 0 => {
                let both = self.fb.binary(BinaryOp::Band, ax, ay);
                self.guard_unlike(both, x.unmade() || y.unmade(), loose, bail);
                return Some(both);
            }
            _ => {}
        }
        let (some, none, done) = (self.fb.create_block(), self.fb.create_block(), self.fb.create_block());
        let e = self.fb.append_block_param(done, Type::I32);
        let any = self.fb.binary(BinaryOp::Bor, ax, ay);
        self.fb.brif(any, some, &[], none, &[]);
        self.fb.switch_to_block(some);
        let both = self.fb.binary(BinaryOp::Band, ax, ay);
        self.guard_unlike(both, false, loose, bail);
        self.fb.jump(done, &[both]);
        self.fb.switch_to_block(none);
        let same = self.value_equal(x, y, identity, false, bail)?;
        self.fb.jump(done, &[same]);
        self.fb.switch_to_block(done);
        Some(e)
    }

    /// Whether [`Tr::same_words`] works with words encoded so.
    fn tells_same(&self, lay: PackLayoutInfo) -> bool {
        lay.nans() && self.spec.int_tag.is_none()
    }

    /// Go to `done` with whether the words `wx` and `wy` are equal where both are numbers, they are the same or
    /// both have the highest tag, one of `identity`.
    fn same_words(&mut self, wx: V, wy: V, lay: PackLayoutInfo, identity: u64, done: Block) {
        let [numbers, others, same, differ] = std::array::from_fn(|_| self.fb.create_block());
        let (x, y) = (self.fb.convert(ConvOp::Bitcast, Type::F64, wx), self.fb.convert(ConvOp::Bitcast, Type::F64, wy));
        let (is_x, is_y) = (self.fb.fcmp(FloatCC::Eq, x, x), self.fb.fcmp(FloatCC::Eq, y, y));
        let both = self.fb.binary(BinaryOp::Band, is_x, is_y);
        self.fb.brif(both, numbers, &[], others, &[]);
        self.fb.switch_to_block(numbers);
        let e = self.fb.fcmp(FloatCC::Eq, x, y);
        self.fb.jump(done, &[e]);
        self.fb.switch_to_block(others);
        let is = self.fb.icmp(IntCC::Eq, wx, wy);
        self.fb.brif(is, same, &[], differ, &[]);
        self.fb.switch_to_block(same);
        let nan = self.i64c(lay.canon_nan as i64);
        let e = self.fb.icmp(IntCC::Ne, wx, nan);
        self.fb.jump(done, &[e]);
        self.fb.switch_to_block(differ);
        // What both have of a tag of ones at the top, down to one bit, they have in common.
        let top = lay.top().map(|(shift, top)| top << shift).filter(|&from| from != 0 && from.wrapping_neg().is_power_of_two());
        let of = |from: u64| (0..64).filter(|&t| lay.by_tag.get(t) == Some(&from)).all(|t| identity >> t & 1 != 0);
        if let Some(from) = top.filter(|&from| from != lay.hole && of(from)) {
            let next = self.fb.create_block();
            let (from, no) = (self.i64c(from as i64), self.i32c(0));
            let common = self.fb.binary(BinaryOp::Band, wx, wy);
            let both = self.fb.icmp(IntCC::Uge, common, from);
            self.fb.brif(both, done, &[no], next, &[]);
            self.fb.switch_to_block(next);
        }
    }

    /// Guard that a value of [`Tr::value_alike`] equals no other one, unless `both` are alike or one is an
    /// object that was not made.
    fn guard_unlike(&mut self, both: V, unmade: bool, loose: Option<&'static crate::bytecode::jit::Switch>, bail: Block) {
        let Some(switch) = loose.filter(|_| !unmade) else { return };
        if self.take_off(switch).is_some() {
            self.guard_given(bail);
            return;
        }
        let off = self.is_off(switch);
        let sure = self.fb.binary(BinaryOp::Bor, both, off);
        self.guard_or(sure, bail);
    }

    /// `is`, which says whether the tag of `w` is in `tags`, asked only of words without the tag above all
    /// others. What is compared to nil mostly has that, and is asked for it next.
    fn unless_top(&mut self, w: V, words: PackFns, tags: u64, is: impl FnOnce(&mut Self) -> Option<V>) -> Option<V> {
        let lay = words.layout;
        let Some((shift, top)) = lay.top() else { return is(self) };
        let from = top << shift;
        if (0..64).any(|t| tags >> t & 1 != 0 && lay.by_tag.get(t) == Some(&from)) {
            return is(self);
        }
        let from = self.i64c(from as i64);
        let has = self.fb.icmp(IntCC::Uge, w, from);
        let (other, done) = (self.fb.create_block(), self.fb.create_block());
        let e = self.fb.append_block_param(done, Type::I32);
        let no = self.i32c(0);
        self.fb.brif(has, done, &[no], other, &[]);
        self.fb.switch_to_block(other);
        let is = is(self)?;
        self.fb.jump(done, &[is]);
        self.fb.switch_to_block(done);
        Some(e)
    }

    /// Whether the tag of `v` is in `tags`, as an `I32` truth value.
    pub(super) fn in_tags(&mut self, v: Iv, tags: u64) -> Option<V> {
        let known = |t: u8| (tags >> t & 1) as i64;
        Some(match v {
            Iv::Num(_) => self.i32c(known(self.spec.num_tag)),
            Iv::Bool(_) => self.i32c(known(<L::Value as VmValue>::BOOL_TAG)),
            Iv::Nil => self.i32c(known(self.spec.nil_tag)),
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => {
                let t = self.unmade_tag(v)?;
                self.i32c(known(t))
            }
            Iv::Reg(r) => {
                let t = self.tag(r);
                self.in_mask(tags, t)
            }
            Iv::Mem(p, o) => {
                let t = self.fb.load(MemKind::I32U8, p, o);
                self.in_mask(tags, t)
            }
            Iv::Word(w, words) => {
                let lay = words.layout;
                if let Some(is) = self.among(&lay, w, tags) {
                    return Some(is);
                }
                let told = |w: u64| w != lay.hole && lay.by_tag.iter().filter(|&&o| o == w).count() == 1;
                let of: Vec<u64> = (0..64).filter(|t| tags >> t & 1 != 0).map(|t| lay.by_tag.get(t).copied().filter(|&w| told(w))).collect::<Option<_>>()?;
                let head = !lay.payload_mask;
                if let Some(bits) = self.fb.func.const_bits(w) {
                    return Some(self.i32c(of.contains(&(bits & head)) as i64));
                }
                // Two tags of which one bit tells take one test.
                let (first, bit) = match of[..] {
                    [one] => (one, 0),
                    [x, y] if (x ^ y).is_power_of_two() => (x & y, x ^ y),
                    _ => {
                        let mut any = self.i32c(0);
                        let hm = self.i64c(head as i64);
                        let hi = self.fb.binary(BinaryOp::Band, w, hm);
                        for t in of {
                            let c = self.i64c(t as i64);
                            let is = self.fb.icmp(IntCC::Eq, hi, c);
                            any = self.fb.binary(BinaryOp::Bor, any, is);
                        }
                        return Some(any);
                    }
                };
                let hm = self.i64c((head & !bit) as i64);
                let hi = self.fb.binary(BinaryOp::Band, w, hm);
                let c = self.i64c(first as i64);
                self.fb.icmp(IntCC::Eq, hi, c)
            }
        })
    }

    /// The word of `v` when it is one or nil.
    fn nil_word(&mut self, v: Iv, words: PackFns) -> Option<V> {
        match v {
            Iv::Word(w, _) => Some(w),
            Iv::Nil => {
                let t = self.spec.nil_tag;
                let &bits = words.layout.by_tag.get(t as usize).filter(|_| t != words.layout.num_tag)?;
                Some(self.i64c(bits as i64))
            }
            _ => None,
        }
    }

    fn word_equal(&mut self, wx: V, wy: V, words: PackFns, identity: u64, strict: bool, bail: Block) -> Option<V> {
        let lay = words.layout;
        let eq = L::JIT_EQ;
        let distinct = if strict { eq.map_or(0, |e| e.distinct) } else { 0 };
        let sized = eq.and_then(|e| e.sized);
        // The tags whose words tell them, and of those the ones equal to no value of another tag.
        let tags: Vec<(usize, u64)> = lay.by_tag.iter().copied().enumerate().take(64).filter(|&(t, w)| t as u8 != lay.num_tag && w != lay.hole && w != 0).collect();
        let told = |t: usize, w: u64| lay.by_tag.iter().filter(|&&o| o == w).count() == 1 && distinct >> t & 1 != 0;
        let head = !lay.payload_mask;
        for (x, y) in [(wx, wy), (wy, wx)] {
            let Some(bits) = self.fb.func.const_bits(y) else { continue };
            if strict && bits == lay.hole {
                return Some(self.fb.icmp(IntCC::Eq, x, y));
            }
            let Some(&(t, bw)) = tags.iter().find(|&&(t, w)| bits & head == w && told(t, w)) else { continue };
            if identity >> t & 1 != 0 || eq.is_some_and(|e| e.unit >> t & 1 != 0) {
                return Some(self.fb.icmp(IntCC::Eq, x, y));
            }
            if let Some(sz) = sized.filter(|s| s.tags >> t & 1 != 0) {
                let done = self.fb.create_block();
                let e = self.fb.append_block_param(done, Type::I32);
                let (one, zero) = (self.i32c(1), self.i32c(0));
                let same = self.fb.icmp(IntCC::Eq, x, y);
                let differ = self.fb.create_block();
                self.fb.brif(same, done, &[one], differ, &[]);
                self.fb.switch_to_block(differ);
                let npm = self.i64c(head as i64);
                let hx = self.fb.binary(BinaryOp::Band, x, npm);
                let c = self.i64c(bw as i64);
                let is = self.fb.icmp(IntCC::Eq, hx, c);
                let both = self.fb.create_block();
                self.fb.brif(is, both, &[], done, &[zero]);
                self.fb.switch_to_block(both);
                self.sized_equal(x, y, bw, lay, sz, done, bail);
                self.fb.switch_to_block(done);
                return Some(e);
            }
        }
        let done = self.fb.create_block();
        let e = self.fb.append_block_param(done, Type::I32);
        if self.tells_same(lay) {
            self.same_words(wx, wy, lay, identity, done);
        }
        self.other_equal(wx, wy, words, identity, strict, (done, bail));
        self.fb.switch_to_block(done);
        Some(e)
    }

    /// [`Tr::word_equal`] of words that may be any, to `done`.
    fn other_equal(&mut self, wx: V, wy: V, words: PackFns, identity: u64, strict: bool, (done, bail): (Block, Block)) {
        let lay = words.layout;
        let distinct = if strict { L::JIT_EQ.map_or(0, |e| e.distinct) } else { 0 };
        let sized = L::JIT_EQ.and_then(|e| e.sized);
        let tags: Vec<(usize, u64)> = lay.by_tag.iter().copied().enumerate().take(64).filter(|&(t, w)| t as u8 != lay.num_tag && w != lay.hole && w != 0).collect();
        let told = |t: usize, w: u64| lay.by_tag.iter().filter(|&&o| o == w).count() == 1 && distinct >> t & 1 != 0;
        let head = !lay.payload_mask;
        let (nx, ny) = (self.word_is_num(lay, wx), self.word_is_num(lay, wy));
        let any = self.fb.binary(BinaryOp::Bor, nx, ny);
        let nums = self.fb.create_block();
        let others = self.fb.create_block();
        self.fb.brif(any, nums, &[], others, &[]);
        self.fb.switch_to_block(nums);
        let both = self.fb.binary(BinaryOp::Band, nx, ny);
        let apart = self.spec.int_tag.is_none() && distinct >> self.spec.num_tag & 1 != 0;
        if !apart {
            self.guard_or(both, bail);
        }
        let (a, b) = (self.fb.convert(ConvOp::Bitcast, Type::F64, wx), self.fb.convert(ConvOp::Bitcast, Type::F64, wy));
        let mut r = self.fb.fcmp(FloatCC::Eq, a, b);
        if apart {
            r = self.fb.binary(BinaryOp::Band, both, r);
        }
        self.fb.jump(done, &[r]);
        self.fb.switch_to_block(others);
        let same = self.fb.icmp(IntCC::Eq, wx, wy);
        let differ = self.fb.create_block();
        let one = self.i32c(1);
        self.fb.brif(same, done, &[one], differ, &[]);
        self.fb.switch_to_block(differ);
        let npm = self.i64c(head as i64);
        let (hx, hy) = (self.fb.binary(BinaryOp::Band, wx, npm), self.fb.binary(BinaryOp::Band, wy, npm));
        let one_tag = self.fb.icmp(IntCC::Eq, hx, hy);
        let zero = self.i32c(0);
        let alike = self.fb.create_block();
        let apart = self.fb.create_block();
        self.fb.brif(one_tag, alike, &[], apart, &[]);
        self.fb.switch_to_block(apart);
        let mut unsure: Vec<u64> = tags.iter().filter(|&&(t, w)| !told(t, w)).map(|t| t.1).chain([lay.hole]).collect();
        unsure.sort_unstable();
        unsure.dedup();
        for w in unsure {
            let c = self.i64c(w as i64);
            let sure = self.fb.icmp(IntCC::Ne, hx, c);
            self.guard_or(sure, bail);
        }
        self.fb.jump(done, &[zero]);
        self.fb.switch_to_block(alike);
        // Values compared by contents differ when their lengths do.
        if let Some(sz) = sized {
            for &(_, bw) in tags.iter().filter(|&&(t, w)| sz.tags >> t & 1 != 0 && lay.by_tag.iter().filter(|&&o| o == w).count() == 1) {
                let c = self.i64c(bw as i64);
                let is = self.fb.icmp(IntCC::Eq, hx, c);
                let content = self.fb.create_block();
                let next = self.fb.create_block();
                self.fb.brif(is, content, &[], next, &[]);
                self.fb.switch_to_block(content);
                // Each pointer is behind a check of its own word: a load of one that does not
                // change in a loop moves out of it with the conditions on that word alone.
                let own = self.fb.icmp(IntCC::Eq, hy, c);
                self.guard_or(own, bail);
                self.sized_equal(wx, wy, bw, lay, sz, done, bail);
                self.fb.switch_to_block(next);
            }
        }
        let by_word: Vec<u64> = tags.iter().filter(|&&(t, w)| identity >> t & 1 != 0 && lay.by_tag.iter().filter(|&&o| o == w).count() == 1).map(|t| t.1).collect();
        let mut sure = None;
        for w in by_word {
            let c = self.i64c(w as i64);
            let is = self.fb.icmp(IntCC::Eq, hx, c);
            sure = Some(match sure {
                Some(sure) => self.fb.binary(BinaryOp::Bor, sure, is),
                None => is,
            });
        }
        match sure {
            Some(sure) => self.fb.brif(sure, done, &[zero], bail, &[]),
            None => self.fb.jump(bail, &[]),
        }
    }

    /// Whether the contents of the values behind the words `wx` and `wy`, both of the tag whose words
    /// have the high bits `top`, are the same: to `done`.
    #[allow(clippy::too_many_arguments)]
    fn sized_equal(&mut self, wx: V, wy: V, top: u64, lay: PackLayoutInfo, sz: crate::bytecode::jit::SizedEq, done: Block, bail: Block) {
        let pm = self.i64c(lay.payload_mask as i64);
        let (px, py) = (self.fb.binary(BinaryOp::Band, wx, pm), self.fb.binary(BinaryOp::Band, wy, pm));
        let (px, py) = (self.i64_to_ptr(px), self.i64_to_ptr(py));
        if let (false, Some(y), Some((at, least)), Some(hash)) = (self.aot, self.fb.func.const_bits(wy).filter(|y| y & !lay.payload_mask == top), sz.hash, sz.hash_of) {
            // SAFETY: the word of a constant, which the code keeps.
            let hash = unsafe { hash((y & lay.payload_mask) as *const u8) };
            let (hash, least) = (self.i32c(i64::from(hash)), self.i32c(i64::from(least)));
            let h = self.fb.load(MemKind::I32, px, at);
            let same = self.fb.icmp(IntCC::Eq, h, hash);
            let none = self.fb.icmp(IntCC::Ult, h, least);
            let maybe = self.fb.binary(BinaryOp::Bor, same, none);
            let (look, zero) = (self.fb.create_block(), self.i32c(0));
            self.fb.brif(maybe, look, &[], done, &[zero]);
            self.fb.switch_to_block(look);
        }
        let (lx, ly) = (self.fb.load(MemKind::I32, px, sz.len), self.fb.load(MemKind::I32, py, sz.len));
        let differ = self.fb.icmp(IntCC::Ne, lx, ly);
        let zero = self.i32c(0);
        match sz.eq {
            Some(eq) => {
                let bytes = self.fb.create_block();
                self.fb.brif(differ, done, &[zero], bytes, &[]);
                self.fb.switch_to_block(bytes);
                self.apart_by_hash(px, py, sz, done);
                let f = self.helper(eq as usize, &[PTR, PTR], Some(Type::I32));
                let r = self.fb.call_fn_with(f, &[px, py], CallEffects::reads(AliasSet::of(AliasClass::HEAP)))[0];
                self.fb.jump(done, &[r]);
            }
            None => self.fb.brif(differ, done, &[zero], bail, &[]),
        }
    }

    /// The address of a value holding `v` (for the language's access emitters): a register's
    /// slot, or the frame's scratch value given the handle a word names (not retained), which
    /// goes to `bail` unless its tag is in `tags`.
    pub(super) fn value_addr(&mut self, v: Iv, tags: u64, bail: Block) -> Option<V> {
        match v {
            Iv::Reg(r) => Some(self.slot_addr(r)),
            Iv::Mem(p, o) => {
                let o = self.ptrc(o as i64);
                Some(self.fb.binary(BinaryOp::Iadd, p, o))
            }
            Iv::Word(w, words) => {
                let lay = words.layout;
                let handles = self.inline_handles_of(lay) & tags;
                if handles == 0 {
                    return None;
                }
                let npm = self.i64c(!lay.payload_mask as i64);
                let hi = self.fb.binary(BinaryOp::Band, w, npm);
                let pm = self.i64c(lay.payload_mask as i64);
                let mut pay = self.fb.binary(BinaryOp::Band, w, pm);
                let tag = if handles.is_power_of_two() {
                    let t = handles.trailing_zeros();
                    if self.word_tag(&lay, w) != Some(t as u8) {
                        let ok = match self.among(&lay, w, handles) {
                            Some(ok) => ok,
                            None => {
                                let c = self.i64c(*lay.by_tag.get(t as usize)? as i64);
                                self.fb.icmp(IntCC::Eq, hi, c)
                            }
                        };
                        self.tells(ok, w, t as u8, false);
                        self.guard_or(ok, bail);
                    }
                    if self.word_tag(&lay, w) == Some(t as u8) {
                        pay = self.handle_of_word(&lay, w);
                    }
                    self.i64c(t as i64)
                } else {
                    let have = self.fb.create_block();
                    let tag = self.fb.append_block_param(have, Type::I64);
                    for (t, &bw) in lay.by_tag.iter().enumerate().take(64) {
                        if handles >> t & 1 == 0 {
                            continue;
                        }
                        let c = self.i64c(bw as i64);
                        let eq = self.fb.icmp(IntCC::Eq, hi, c);
                        let next = self.fb.create_block();
                        let t = self.i64c(t as i64);
                        self.fb.brif(eq, have, &[t], next, &[]);
                        self.fb.switch_to_block(next);
                    }
                    self.fb.jump(bail, &[]);
                    self.fb.switch_to_block(have);
                    tag
                };
                Some(self.fb.known_cell(self.frame, off::SCRATCH, [tag, pay]))
            }
            _ => None,
        }
    }

    /// The handle `v` holds, when it is one (any bits otherwise).
    pub(super) fn value_handle(&mut self, v: Iv) -> Option<V> {
        match v {
            Iv::Reg(r) => {
                let s = self.slots();
                Some(self.fb.load(HANDLE_AS_I64, s, Self::roff(r) + PAYLOAD))
            }
            Iv::Mem(p, o) => Some(self.fb.load(HANDLE_AS_I64, p, o + PAYLOAD)),
            Iv::Word(w, words) => {
                let lay = words.layout;
                if self.word_tag(&lay, w).is_some() {
                    return Some(self.handle_of_word(&lay, w));
                }
                Some(lay.emit_payload(&mut self.fb, w))
            }
            _ => None,
        }
    }

    /// Guard that `v` is the counted value with this tag and payload.
    fn value_is(&mut self, v: Iv, (tag, payload): (u8, usize), bail: Block) -> Option<()> {
        let same = match v {
            Iv::Word(w, words) => {
                let expected = self.i64c((*words.layout.by_tag.get(tag as usize)? | payload as u64) as i64);
                self.fb.icmp(IntCC::Eq, w, expected)
            }
            Iv::Reg(_) | Iv::Mem(..) => {
                let addr = self.value_addr(v, u64::MAX, bail)?;
                let (t, expected) = (self.fb.load(MemKind::I32U8, addr, 0), self.i32c(tag as i64));
                let kind = self.fb.icmp(IntCC::Eq, t, expected);
                self.guard_or(kind, bail);
                let (at, expected) = (self.fb.load(HANDLE_AS_I64, addr, PAYLOAD), self.i64c(payload as i64));
                self.fb.icmp(IntCC::Eq, at, expected)
            }
            _ => return None,
        };
        self.guard_or(same, bail);
        Some(())
    }

    /// Guard that no store to come is to the field `key` of `obj`.
    fn unwritten(&mut self, s: &State, obj: Iv, key: Key, bail: Block) -> Option<()> {
        for w in &s.writes {
            let Write::Field { obj: written, key: at, .. } = *w else { continue };
            if !at.may_alias(key) {
                continue;
            }
            let (x, y) = (self.value_handle(written)?, self.value_handle(obj)?);
            let other = self.fb.icmp(IntCC::Ne, x, y);
            self.guard_or(other, bail);
        }
        Some(())
    }

    /// Note that the field `key` of `obj`, which `cells` find, gets the number, boolean or nil `v`.
    fn put_plain(&mut self, s: &mut State, obj: Iv, key: Key, cells: *const std::cell::Cell<L::Ic>, v: Iv, bail: Block) -> Option<()> {
        let fs = L::JIT_FIELD?;
        let word = self.plain_word(fs.words.layout, v)?;
        let addr = self.value_addr(obj, fs.tags, bail)?;
        let (set, values) = (fs.set?, self.field_values(cells));
        self.guard_write(v, &values.writes, bail)?;
        // Any value that needs a release would have been told of.
        let plain = values.reads.is_some_and(|tags| tags & !(self.spec.trivial | 1 << self.spec.num_tag) == 0);
        let find = L::JIT_SLOT_FIELD.and_then(|f| f.set).filter(|_| plain && self.guard_given(bail));
        let at = self.fb.name_field(key.name, |fb| match find {
            Some(find) => find(fb, cells, std::ptr::null(), addr, bail),
            None => (set.plain_ref)(fb, cells, addr, bail),
        })?;
        s.reads.retain(|r| !r.key.may_alias(key));
        s.reads.push(Field { obj, key, value: v, placed: true });
        s.writes.push(Write::Field { obj, key, at, word });
        Some(())
    }

    /// The word of a number, a boolean or nil.
    fn plain_word(&mut self, lay: PackLayoutInfo, v: Iv) -> Option<V> {
        match v {
            Iv::Num(n) => Some(self.num_word_of(lay, n)),
            Iv::Nil => Some(self.i64c(*lay.by_tag.get(self.spec.nil_tag as usize)? as i64)),
            Iv::Bool(b) => {
                let tag = self.i64c(*lay.by_tag.get(<L::Value as VmValue>::BOOL_TAG as usize)? as i64);
                let b = self.fb.convert(ConvOp::Uext, Type::I64, b);
                Some(self.fb.binary(BinaryOp::Bor, tag, b))
            }
            Iv::Reg(_) | Iv::Word(..) | Iv::Mem(..) | Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => None,
        }
    }

    /// Store the body's `writes` and its result `v`, past its last guard.
    fn inline_result(&mut self, pc: usize, v: Iv, a: usize, writes: &[Write], bail: Block, join: Block) -> Option<()> {
        if let Iv::Word(w, words) = v {
            let hole = self.i64c(words.layout.hole as i64);
            let ok = self.fb.icmp(IntCC::Ne, w, hole);
            self.guard_or(ok, bail);
        }
        // A copy needs nothing but a count for its value, which the copy below then takes inline.
        if let Iv::Mem(p, o) = v {
            let t = self.fb.load(MemKind::I32U8, p, o);
            let inline = self.spec.trivial | self.spec.rc.map_or(0, |rc| rc.tags);
            let ok = self.in_mask(inline, t);
            self.guard_or(ok, bail);
        }
        if v.unmade() {
            return None;
        }
        self.commit(writes)?;
        match v {
            Iv::Rec(_) | Iv::Cell(_) | Iv::Fn(_) | Iv::List(_) => return None,
            Iv::Nil => {
                self.drop_reg(a);
                self.store_tag(a, self.spec.nil_tag);
            }
            Iv::Num(x) => {
                if let Some((r, done)) = self.typed.filter(|&(r, _)| r == a) {
                    // A call typed as a number takes the number as it is.
                    self.def_unboxed(r, Kind::Num, x).ok()?;
                    self.fb.jump(done, &[]);
                    return Some(());
                }
                self.drop_reg(a);
                self.raw_num(a, x);
            }
            Iv::Bool(b) => {
                self.drop_reg(a);
                self.bool_word(a, b);
            }
            Iv::Reg(r) => self.move_boxed(a, Src::Reg(r), pc, Fallback::Move(a, r)),
            Iv::Mem(p, o) => self.move_boxed(a, Src::Mem(p, o), pc, Fallback::Op),
            Iv::Word(w, words) => {
                let numb = self.fb.create_block();
                let other = self.fb.create_block();
                let commit = self.commit_block();
                let isn = self.word_is_num(words.layout, w);
                self.fb.brif(isn, numb, &[], other, &[]);
                self.fb.switch_to_block(numb);
                let tag = self.i64c(self.spec.num_tag as i64);
                self.fb.jump(commit, &[tag, w]);
                self.fb.switch_to_block(other);
                self.store_word_with(words, a, w, join, commit);
                self.leave_commit(commit, a, join);
                return Some(());
            }
        }
        self.fb.jump(join, &[]);
        Some(())
    }
}

/// What of `q` [`Tr::run`] may evaluate at call depth `depth`: all that feedback saw run, or at
/// least its usual ways to a return.
fn leaf_ways<L: Lang>(q: &Frozen<L>, depth: usize, within: Within) -> Rc<Result<Ways, Why>> {
    let key = (std::ptr::from_ref(q) as usize, depth, within);
    if let Some(known) = WAYS.with_borrow(|w| w.get(&key).cloned()) {
        return known;
    }
    let ways = Rc::new(match leaf_refusal(q, depth, within) {
        None => Ok(Ways { words: q.code.len(), only: None }),
        Some(why) => usual_ways(q, depth, within).ok_or(why),
    });
    WAYS.with_borrow_mut(|w| w.insert(key, ways.clone()));
    ways
}

/// The short ways from the entry of `q` to its returns that evaluate, when most of its calls take
/// them: what a function does that finds its work done before.
fn usual_ways<L: Lang>(q: &Frozen<L>, depth: usize, within: Within) -> Option<Ways> {
    if q.vararg || q.bind || q.worn(ALL_WAYS as usize) != 0 {
        return None;
    }
    // The instructions near the entry in order, with what follows them and how often.
    let mut near: BTreeMap<usize, usize> = BTreeMap::from([(0, 0)]);
    let mut seen: Vec<(usize, usize, Vec<(usize, f32)>)> = Vec::new();
    let mut good = vec![0f32; q.code.len() + 1];
    while let Some((at, words)) = near.pop_first() {
        let i = q.insn(at)?;
        let words = words + i.len as usize;
        if words > MAX_WORDS {
            continue;
        }
        if i.op() == Some(Op::Return) {
            good[at] = 1.0;
            seen.push((at, i.len as usize, Vec::new()));
            continue;
        }
        let native = || q.native_maker(at, &i).map(|m| m.0.next);
        let to: Vec<usize> = match made_by(q, at, &i, depth, within).and_then(|m| m.next).or_else(native) {
            Some(t) => vec![t],
            None => analyze::flow(q, at, &i).0.into_iter().collect(),
        };
        if to.iter().any(|&t| t <= at) || op_refusal(q, at, i, depth, within).is_some() {
            continue;
        }
        let share = 1.0 / to.len().max(1) as f32;
        let jumped = q.jit.jumped(at, i);
        let next = at + i.len as usize;
        let to: Vec<(usize, f32)> = to
            .into_iter()
            .map(|t| (t, jumped.map_or(share, |j| if t == next { 1.0 - j } else { j })))
            .filter(|&(_, often)| often > 0.0)
            .collect();
        for &(t, _) in &to {
            let far = near.entry(t).or_insert(words);
            *far = words.min(*far);
        }
        seen.push((at, i.len as usize, to));
    }
    for (at, _, to) in seen.iter().rev().filter(|(_, _, to)| !to.is_empty()) {
        good[*at] = to.iter().map(|&(t, often)| often * good[t]).sum();
    }
    if good[0] < USUAL {
        return None;
    }
    let mut only = vec![false; good.len()];
    only[0] = true;
    let mut words = 0;
    for (at, len, to) in &seen {
        if only[*at] {
            words += len;
            to.iter().filter(|&&(t, _)| good[t] >= 0.5).for_each(|&(t, _)| only[t] = true);
        }
    }
    (words <= MAX_WORDS).then_some(Ways { words, only: Some(only.into()) })
}

/// Why `q` is not a body [`Tr::inline_leaf`] may evaluate at call depth `depth` (short,
/// jumping only forward, made of the ops it knows on every way branch feedback has seen taken,
/// calling only math functions and such bodies; more in a stretch); `None` when it is.
fn leaf_refusal<L: Lang>(q: &Frozen<L>, depth: usize, within: Within) -> Option<Why> {
    if q.vararg || q.bind || q.code.len() > MAX_WORDS {
        return Some(Why::Long(q.code.len()));
    }
    body_refusal(q, depth, within)
}

/// Why the body of `q` does not evaluate at call depth `depth` in `within`.
fn body_refusal<L: Lang>(q: &Frozen<L>, depth: usize, within: Within) -> Option<Why> {
    let loops = within != Within::Call && loops_of(q).is_some();
    let mut live = vec![false; q.code.len() + 1];
    live[0] = true;
    let (mut at, mut returns) = (0, false);
    while let Some(i) = q.insn(at) {
        let next = at + i.len as usize;
        if !live[at] {
            at = next;
            continue;
        }
        let falls = !matches!(i.op(), Some(Op::Return | Op::Jump | Op::JumpX | Op::JumpBack));
        if i.op() == Some(Op::Return) {
            returns = true;
        } else if i.op() == Some(Op::JumpBack) {
            if !loops {
                return Some(Why::Back(at));
            }
        } else if let Some(why) = op_refusal(q, at, i, depth, within) {
            return Some(why);
        }
        // A function that does not fill its object in place after all runs by itself.
        let sure = |m: &RecordMake<L>| m.fill.is_none() || within != Within::Steps;
        let native = || q.native_maker(at, &i).filter(|_| within != Within::Steps).map(|m| m.0.next);
        if let Some(t) = made_by(q, at, &i, depth, within).filter(sure).and_then(|m| m.next).or_else(native) {
            if t <= at || t >= live.len() {
                return Some(Why::Back(at));
            }
            live[t] = true;
            at = next;
            continue;
        }
        let jumps = matches!(
            i.op(),
            Some(
                Op::Jump | Op::JumpX | Op::JumpIf | Op::JumpIfNot | Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe
                | Op::JumpIfGt | Op::JumpIfGe | Op::JumpIfNil
            )
        );
        let rare = q.rare_way(at, i);
        if let Some(t) = i.target(at).filter(|&t| jumps && rare != Some(t)) {
            if t <= at || t >= live.len() {
                return Some(Why::Back(at));
            }
            live[t] = true;
        }
        if within == Within::Steps && i.op().is_none() {
            for t in analyze::flow(q, at, &i).0 {
                if t <= at || t >= live.len() {
                    return Some(Why::Back(at));
                }
                live[t] = true;
            }
        }
        if falls && rare != Some(next) && next < live.len() {
            live[next] = true;
        }
        at = next;
    }
    (!returns).then_some(Why::Endless)
}


/// The object that the instruction `i` at `at` of `q` makes, when code at call depth `depth` can do
/// without: a function that fills it runs in place.
fn made_by<L: Lang>(q: &Frozen<L>, at: usize, i: &crate::bytecode::Insn, depth: usize, within: Within) -> Option<RecordMake<L>> {
    let make = q.record(at, i)?;
    let fits = make.fill.as_ref().is_none_or(|fill| fills_in_place(q, fill.call, depth, within));
    fits.then_some(make)
}

/// Whether what the call at `at` of `q`, in code at call depth `depth`, calls fills an object in place.
fn fills_in_place<L: Lang>(q: &Frozen<L>, at: usize, depth: usize, within: Within) -> bool {
    let within = match within {
        Within::Call => return false,
        Within::Steps => Within::Points,
        within => within,
    };
    let Some((known, fills)) = q.filling(at).zip(L::JIT_FRAME.and_then(|f| f.fills)) else { return false };
    let r = known.function();
    if !nests(r, depth + 1) || std::ptr::eq(r, q) || known.bound[fills.word] & fills.mask == 0 {
        return false;
    }
    let ways = leaf_ways(r, depth + 1, within);
    if let Err(why) = &*ways {
        crate::bytecode::jit::log_with(|| format!("{}@{at}: {} does not fill in place: it {why}", q.name, r.name));
    }
    ways.is_ok()
}

/// Whether register `r` has no number at `at` of `q`, by the instructions just before: a constant, or
/// a sum with one. Sums on values are of numbers.
fn no_number<L: Lang>(q: &Frozen<L>, at: usize, r: usize, sums: usize) -> bool {
    const NEAR: usize = 32;
    let near = (at.saturating_sub(NEAR)..at).rev().filter(|&pc| q.is_start(pc));
    for (pc, i) in near.filter_map(|pc| Some((pc, q.insn(pc)?))) {
        let Some(sets) = super::facts::written::<L>(&i) else { return false };
        if !sets.iter().any(|&(first, n)| (first..first + n).contains(&r)) {
            continue;
        }
        return match i.op() {
            Some(Op::LoadK) => q.consts.get(i.du()).is_some_and(|k| L::num(k).is_none()),
            Some(Op::Move) => no_number(q, pc, i.b(), sums),
            Some(Op::Add) if sums > 0 => no_number(q, pc, i.b(), sums - 1) || no_number(q, pc, i.c(), sums - 1),
            _ => false,
        };
    }
    false
}

/// Whether evaluation may do what the `GetField` of `q` whose last word is at `last` calls.
fn gets<L: Lang>(q: &Frozen<L>, last: usize, stretch: bool) -> bool {
    q.jit.callee_at(last).is_some() || stretch && q.jit.word_at(last).is_some()
}

/// Whether the call at `at` of `q` does no more than call.
fn only_calls<L: Lang>(q: &Frozen<L>, at: usize) -> bool {
    L::JIT_LATE.is_none_or(|late| (late.site)(q.whole(), at))
}

/// Whether the `Add` at `at` of `q` has an operand that is no number.
fn adds_no_numbers<L: Lang>(q: &Frozen<L>, at: usize, i: &crate::bytecode::Insn) -> bool {
    no_number(q, at, i.b(), 3) || no_number(q, at, i.c(), 3)
}

/// Why instruction `i` at `at` of `q` cannot be evaluated on values at call depth `depth`.
fn op_refusal<L: Lang>(q: &Frozen<L>, at: usize, i: crate::bytecode::Insn, depth: usize, within: Within) -> Option<Why> {
    if within == Within::Steps && steps::fits_alone(q, at, &i) {
        return None;
    }
    if within != Within::Steps && q.worn(at) >= stretch::TRIES {
        return Some(Why::Leaves(at));
    }
    let stretch = within != Within::Call;
    match i.op() {
        Some(Op::Jump | Op::JumpX) => {}
        // It is no operation on numbers.
        Some(op @ (Op::Add | Op::AddK)) if q.jit.gave_other(at + i.len as usize - 1) && !(stretch && L::JIT_JOIN.is_some()) => {
            return Some(Why::Op(op, at));
        }
        Some(Op::Concat) if stretch && L::JIT_JOIN.is_some() => {}
        Some(Op::Call) => {
            if i.b() == 0 || !(1..=2).contains(&i.c()) {
                return Some(Why::Arity(at));
            }
            if q.passes_fill(at).is_some() {
                return (!fills_in_place(q, at, depth, within)).then_some(Why::Callees(at));
            }
            if !only_calls(q, at) {
                return Some(Why::Callees(at));
            }
            // Evaluation tells whether a native, or a function the stretch does not make, will do.
            let native = stretch && q.jit.native_at(at).is_some_and(|s| !matches!(s.what, NativeUse::Raw(_)));
            if !native && q.jit.math_at(at).is_none() {
                // What it calls may be known.
                let known = |r: &Frozen<L>| {
                    nests(r, depth + 1) && !std::ptr::eq(r, q) && leaf_ways(r, depth + 1, within).is_ok()
                        || within == Within::Points && called_on_words(q, at, i.b() - 1, r)
                };
                if stretch && q.settled_at(at).any(known) || within == Within::Points && q.may_pass(at) {
                    return None;
                }
                let Some(r) = q.jit.callee_at(at) else {
                    let any = within == Within::Points && any_on_words(q, at, i.b() - 1);
                    return (!any).then_some(Why::Callees(at));
                };
                if within == Within::Points && called_on_words(q, at, i.b() - 1, r) {
                    return None;
                }
                if !nests(r, depth + 1) || std::ptr::eq(r, q) {
                    return Some(Why::Deep(at));
                }
                let ways = leaf_ways(r, depth + 1, within);
                if ways.is_err() {
                    return Some(Why::Calls((*r.name).into(), at, ways));
                }
            }
        }
        Some(Op::GetGlobal) if L::JIT_LEAF_GLOBAL.is_some() => {}
        Some(Op::Add) if !(stretch && L::JIT_JOIN.is_some()) && adds_no_numbers(q, at, &i) => return Some(Why::Op(Op::Add, at)),
        Some(Op::GetField) if L::JIT_FIELD.is_some_and(|f| {
            (f.calls)(q.ic(i.ic())) && (f.getter.is_none()
                || !(gets(q, at + i.len as usize - 1, stretch) || stretch && q.settled_at(at).next().is_some()))
        }) =>
        {
            return Some(Why::Op(Op::GetField, at));
        }
        Some(Op::SetField)
            if L::JIT_FIELD.is_some_and(|f| {
                let called = stretch && f.set.is_some_and(|s| s.setter.is_some()) && q.jit.callee_at(at + i.len as usize - 1).is_some();
                (f.calls)(q.ic(i.ic())) && !called
            }) =>
        {
            return Some(Why::Op(Op::SetField, at));
        }
        Some(Op::SetUpvalCell | Op::SetCell) if L::JIT.is_some_and(|j| j.cell.is_some_and(|c| c.packed.is_some())) => {}
        Some(Op::NewCell | Op::NewClosure | Op::SetIndex) if stretch => {}
        Some(Op::SetGlobal) if stretch && L::JIT_GLOBAL_SET.is_some() => {}
        Some(Op::PowK) if analyze::squares(q, &i) => {}
        Some(Op::Len) if stretch && L::JIT_LEN.is_some() => {}
        Some(
            Op::Nop | Op::Capture | Op::Move | Op::LoadNil | Op::LoadBool | Op::LoadK | Op::GetField | Op::GetIndex | Op::SetField
            | Op::Add | Op::Sub | Op::Mul | Op::Div | Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::Lt | Op::Le
            | Op::Gt | Op::Ge | Op::Not | Op::IsKind | Op::Neg | Op::JumpIf | Op::JumpIfNot | Op::JumpIfEq | Op::JumpIfNe
            | Op::JumpIfNil | Op::GetUpval | Op::GetUpvalCell | Op::Running | Op::GetCell | Op::LoadInt | Op::Mod | Op::ModK | Op::Eq
            | Op::Ne | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe,
        ) => {}
        Some(op) => return Some(Why::Op(op, at)),
        None if q.gives(at).next().is_some() || depth != 0 && L::jit_fill_target(&i).is_some() => {}
        None if matches!(L::jit_ext(&i), ExtJit::Own { .. }) && q.own_key(at).is_some() => {}
        None if stretch && (made_by(q, at, &i, depth, within).is_some() || L::ext_raises(&i) || L::jit_ext_words(&i).is_some()) => {}
        None if stretch && q.native_maker(at, &i).is_some() => {}
        None if stretch && L::JIT_JOIN.is_some_and(|j| (j.text)(&i).is_some()) => {}
        None if stretch && L::JIT_SEQUENCE.is_some_and(|s| (s.start)(&i).is_some() || (s.close)(&i).is_some() || (s.unpack)(&i).is_some()) => {}
        None if stretch && L::JIT_SEQUENCE.is_some_and(|s| (s.extend)(&i).is_some() || (s.append)(&i).is_some()) => {}
        None if matches!(
            L::jit_ext(&i),
            ExtJit::LeafRead { .. } | ExtJit::Equal { .. } | ExtJit::LeafBranch { idle: Some(_), .. } | ExtJit::Move { .. }
                | ExtJit::Int32 { .. }
        ) => {}
        None if within == Within::Points && steps::is_leaf::<L>(&i) => {}
        None => return Some(Why::Ext(i.opcode(), at)),
    }
    None
}

/// How the values `slots` of one register on the ways into a block meet. With `words`, values of
/// different forms become words of that encoding.
fn join_of(slots: Vec<Slot>, words: Option<PackFns>) -> Join {
    if slots.iter().all(|s| matches!(s, Slot::Entry)) {
        return Join::Keep(Slot::Entry);
    }
    let vals: Option<Vec<Iv>> = slots.iter().map(|s| if let Slot::Val(v) = s { Some(*v) } else { None }).collect();
    let Some(vals) = vals else { return Join::Keep(Slot::Unknown) };
    if vals.iter().all(|v| v.same(vals[0])) {
        return Join::Keep(Slot::Val(vals[0]));
    }
    if vals.iter().all(|v| matches!(v, Iv::Num(_))) {
        return Join::Num;
    }
    if vals.iter().all(|v| matches!(v, Iv::Bool(_))) {
        return Join::Bool;
    }
    match vals.iter().find_map(|v| if let Iv::Word(_, w) = v { Some(*w) } else { None }) {
        Some(words) if vals.iter().all(|v| matches!(v, Iv::Word(..) | Iv::Num(_) | Iv::Nil)) => Join::Word(words),
        _ => match words {
            Some(words) if !vals.iter().any(|v| v.unmade()) => Join::Word(words),
            _ => Join::Keep(Slot::Unknown),
        },
    }
}
// Constant script callees can be evaluated without frame hooks or call-site
// feedback. Flatten only small, pure expressions and exact-arity forwarders.
// Keep the original call intact until every guard has passed.
const MAX_INLINE_WORDS: usize = 32;
const MAX_INLINE_CALLS: usize = 3;
const MAX_INLINE_SITES: usize = 8;

struct Target<L: Lang> {
    proto: std::rc::Weak<Proto<L>>,
    /// It, while the code is built.
    of: *const Frozen<L>,
    generation: u32,
    /// None for the actual caller slot, otherwise (parent, constant).
    source: Option<(usize, usize)>,
}

pub(super) struct Check<L: Lang> {
    slot: usize,
    extent: usize,
    targets: Vec<Target<L>>,
    /// A pure identity or projection returns an argument by moving it.
    projection: Option<usize>,
}

impl<L: Lang> Check<L> {
    /// Hold the prototypes, of a unit that is still there.
    pub(super) unsafe fn keep(&mut self) {
        for t in &mut self.targets {
            t.proto = Rc::downgrade((*t.of).keep());
        }
    }
}

#[derive(Clone, Copy)]
enum Input {
    Arg(usize),
    Constant(usize),
    Value(usize),
}

#[derive(Clone, Copy)]
enum Calc {
    F64(f64),
    F32(f32),
    I32(i32),
    Bin(Type, BinaryOp, Input, Input),
}

struct Expression<L: Lang> {
    check: Check<L>,
    ops: Vec<Calc>,
    words: usize,
}

impl<L: Lang> Expression<L> {
    fn push(&mut self, op: Calc) -> Input {
        self.ops.push(op);
        Input::Value(self.ops.len() - 1)
    }

    fn number(&mut self, k: &L::Value) -> Option<Input> {
        if let Some(n) = L::num(k) {
            Some(self.push(Calc::F64(n)))
        } else if let Some(n) = L::int32(k).filter(|_| L::JIT_I32.is_some()) {
            Some(self.push(Calc::I32(n)))
        } else {
            Some(self.push(Calc::F32(L::float32(k).filter(|_| L::JIT_F32.is_some())?)))
        }
    }

    fn expand(&mut self, q: &Frozen<L>, args: &[Input], source: Option<(usize, usize)>, base: usize) -> Option<Input> {
        if self.check.targets.len() >= MAX_INLINE_CALLS || self.words + q.code.len() > MAX_INLINE_WORDS
            || q.vararg || q.bind || q.locked || q.nparams as usize != args.len()
            || q.max_stack > 64 || q.nupvals != 0
            || self.check.targets.iter().any(|t| std::ptr::eq(t.of, q))
        {
            return None;
        }
        let parent = self.check.targets.len();
        self.check.targets.push(Target {
            proto: std::rc::Weak::new(),
            of: q,
            generation: q.generation,
            source,
        });
        self.check.extent = self.check.extent.max(base + q.max_stack as usize);
        self.words += q.code.len();
        let mut env = vec![None; q.max_stack as usize];
        for (r, &v) in args.iter().enumerate() {
            env[r] = Some(v);
        }
        for (_, i) in q.insns() {
            let (a, b, c) = (i.a(), i.b(), i.c());
            let op = i.op()?;
            let result = match op {
                Op::Nop => continue,
                Op::Move => env[b]?,
                Op::LoadInt => self.number(&L::from_int(i.d() as i64))?,
                Op::LoadK | Op::LoadKX => {
                    let k = if op == Op::LoadK { i.du() } else { i.aux as usize };
                    self.number(q.consts.get(k)?).unwrap_or(Input::Constant(k))
                }
                Op::Call if b > 0 && c == 2 => {
                    let Input::Constant(k) = env[a]? else { return None };
                    let callee = q.function(k)?;
                    let actual: Vec<_> = env.get(a + 1..a + b)?.iter().copied().collect::<Option<_>>()?;
                    if actual.iter().any(|v| matches!(v, Input::Constant(_))) {
                        return None;
                    }
                    // A completed call clears its argument and temporary window.
                    env[a..].fill(None);
                    self.expand(callee, &actual, Some((parent, k)), base + a + 1)?
                }
                Op::Return if b == 2 => return env[a].filter(|v| !matches!(v, Input::Constant(_))),
                _ => {
                    let ty = match op {
                        Op::AddI32 | Op::SubI32 | Op::MulI32 if L::TYPED_ARITH && L::JIT_I32.is_some() => Type::I32,
                        Op::AddF32 | Op::SubF32 | Op::MulF32 | Op::DivF32 if L::TYPED_ARITH && L::JIT_F32.is_some() => Type::F32,
                        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::AddK | Op::SubK | Op::MulK | Op::DivK
                        | Op::AddF64 | Op::SubF64 | Op::MulF64 | Op::DivF64 => Type::F64,
                        _ => return None,
                    };
                    if ty == Type::F64 && !L::JIT?.ieee.contains(&ArithOp::of(op)?) {
                        return None;
                    }
                    let aop = ArithOp::of(op)?;
                    let op = if ty == Type::I32 { emit::wrapping_op(aop)? } else { emit::float_op(aop)? };
                    let y = if matches!(i.op()?, Op::AddK | Op::SubK | Op::MulK | Op::DivK) {
                        self.number(q.consts.get(c)?)?
                    } else {
                        env[c]?
                    };
                    self.push(Calc::Bin(ty, op, env[b]?, y))
                }
            };
            env[a] = Some(result);
        }
        None
    }
}

// Check every target against the live call chain. A generation change includes
// debugger patching. Keep weak references so the addresses cannot be reused.
// SAFETY: native code passes a live JIT frame and a Check owned by its payload.
unsafe extern "C" fn commit<L: Lang>(frame: *mut crate::bytecode::jit::Frame<L>, check: *const Check<L>) -> u32 {
    let check = &*check;
    let (_, th) = super::helpers::parts(frame);
    let count = check.targets.len();
    if th.attention.get() != 0 || th.frames.len() + count >= th.limit as usize
        || (L::SAFEPOINTS && th.poll_in <= count as i32)
    {
        return 0;
    }
    let func = th.frames.last().unwrap_unchecked().base as usize + check.slot;
    for target in &check.targets {
        let parent;
        let v = match target.source {
            None => &th.stack[func],
            Some((index, k)) => {
                let Some(p) = check.targets[index].proto.upgrade() else { return 0 };
                parent = p;
                &parent.consts[k]
            }
        };
        let Callee::Closure(c) = L::callee(v) else { return 0 };
        if !std::ptr::eq(Rc::as_ptr(&c.proto), target.proto.as_ptr())
            || c.proto.tier.generation.get() != target.generation || c.proto.debug.locked()
        {
            return 0;
        }
    }
    if L::SAFEPOINTS {
        th.poll_in -= count as i32;
    }
    // A real fixed-result return clears all the slots touched by the calls
    // and leaves top immediately past its result. No frame was pushed.
    let result = check.projection.map(|r| std::mem::take(&mut th.stack[func + 1 + r]));
    let hi = (func + 1 + check.extent).max(th.top).min(th.stack.len());
    th.clear(func, hi);
    th.top = func + 1;
    if let Some(v) = result {
        th.stack[func] = v;
    }
    1
}

impl<'a, L: Lang> Tr<'a, '_, L> {
    /// Resolve a candidate from the argument setup. This is only a prediction:
    /// control flow can reach the call with a different value in the same slot.
    fn constant_callee(&self, pc: usize, a: usize) -> Option<(Callee<'a, L>, Option<&'a Frozen<L>>)> {
        let mut at = pc;
        let k = loop {
            at = at.checked_sub(1)?;
            if pc - at > 16 {
                return None;
            }
            if !self.p.is_start(at) {
                continue;
            }
            let i = self.p.insn(at)?;
            match i.op()? {
                Op::LoadK if i.a() == a => break i.du(),
                Op::LoadKX if i.a() == a => break i.aux as usize,
                Op::Move | Op::LoadInt | Op::LoadK | Op::LoadKX if i.a() != a => {}
                _ => return None,
            }
        };
        Some((L::callee(self.p.consts.get(k)?), self.p.function(k)))
    }

    /// Avoid generating an entire direct-entry sequence in each Wasm module
    /// for known script targets without native entries and known host calls.
    /// The helper still resolves the live callee, including later upgrades.
    pub(super) fn compact_call(&self, pc: usize, a: usize) -> bool {
        if !cfg!(target_family = "wasm") || self.aot || L::JIT_FRAME.is_some() {
            return false;
        }
        match self.constant_callee(pc, a) {
            Some((Callee::Closure(_), q)) => q.is_none_or(|q| q.revision == 0),
            Some((Callee::Native | Callee::Other, _)) => true,
            Some((Callee::Shell, _)) => false,
            None => false,
        }
    }

    fn expression(&self, pc: usize, a: usize, n: usize) -> Option<(Expression<L>, Input)> {
        if self.aot || self.outer.is_some() || L::FRAME_HOOKS || L::CALL_RECEIVER
            || L::JIT_FRAME_VISIBLE || self.inline_checks.len() >= MAX_INLINE_SITES || n > 8
        {
            return None;
        }
        let (Callee::Closure(_), Some(q)) = self.constant_callee(pc, a)? else { return None };
        let mut expr = Expression {
            check: Check { slot: a, extent: 0, targets: Vec::new(), projection: None },
            ops: Vec::new(),
            words: 0,
        };
        let args = (0..n).map(Input::Arg).collect::<Vec<_>>();
        let output = expr.expand(q, &args, None, 0)?;
        if let Input::Arg(i) = output {
            expr.check.projection = Some(i);
        }
        Some((expr, output))
    }

    fn scalar_input(&mut self, a: usize, input: Input, ty: Type, values: &[(Type, V)], slow: Block) -> Option<V> {
        match input {
            Input::Value(index) => Some(values[index].1).filter(|_| values[index].0 == ty),
            Input::Constant(_) => None,
            Input::Arg(i) => {
                let r = a + 1 + i;
                let (tag, kind) = match ty {
                    Type::I32 => (L::JIT_I32?, MemKind::I32),
                    Type::F32 => (L::JIT_F32?, MemKind::F32),
                    _ => (self.spec.num_tag, MemKind::F64),
                };
                let actual = self.tag(r);
                let ok = self.is_tag(actual, tag);
                self.guard_or(ok, slow);
                let slots = self.slots();
                Some(self.fb.load(kind, slots, Self::roff(r) + PAYLOAD))
            }
        }
    }

    fn emit_expression(&mut self, expr: Expression<L>, output: Input, slow: Block, join: Block) -> Option<()> {
        let a = expr.check.slot;
        let mut values = Vec::new();
        for op in expr.ops {
            let item = match op {
                Calc::F64(v) => (Type::F64, self.fb.f64const(v)),
                Calc::F32(v) => (Type::F32, self.fb.f32const(v)),
                Calc::I32(v) => (Type::I32, self.i32c(v as i64)),
                Calc::Bin(ty, op, x, y) => {
                    let x = self.scalar_input(a, x, ty, &values, slow)?;
                    let y = self.scalar_input(a, y, ty, &values, slow)?;
                    (ty, self.fb.binary(op, x, y))
                }
            };
            values.push(item);
        }
        let check = Box::new(expr.check);
        let ptr = self.ptrc(&*check as *const Check<L> as i64);
        self.inline_checks.push(check);
        let helper = self.helper(commit::<L> as *const () as usize, &[PTR, PTR], Some(Type::I32));
        let ok = self.fb.call_fn(helper, &[self.frame, ptr])[0];
        self.guard_or(ok, slow);
        if let Input::Value(index) = output {
            let (ty, v) = values[index];
            let (tag, kind) = match ty {
                Type::I32 => (L::JIT_I32.expect("guarded i32"), MemKind::I32),
                Type::F32 => (L::JIT_F32.expect("guarded f32"), MemKind::F32),
                _ => (self.spec.num_tag, MemKind::F64),
            };
            let slots = self.slots();
            self.fb.store(kind, slots, v, Self::roff(a) + PAYLOAD);
            self.store_tag(a, tag);
        }
        self.fb.jump(join, &[]);
        Some(())
    }

    /// The caller already synced its call window. Every guard precedes
    /// mutation and can run the exact original call, including on coroutines.
    pub(super) fn inline_constant_call(&mut self, pc: usize, a: usize, n: usize) -> bool {
        let Some((expr, output)) = self.expression(pc, a, n) else { return false };
        if crate::bytecode::jit::log_enabled() {
            crate::bytecode::jit::log(format_args!("{}@{pc}: inline {} callees, {} words",
                self.p.name, expr.check.targets.len(), expr.words));
        }
        let slow = self.fb.create_block();
        let join = self.fb.create_block();
        if self.emit_expression(expr, output, slow, join).is_none() {
            self.fb.jump(slow, &[]);
        }
        self.fb.switch_to_block(slow);
        self.fb.mark_cold();
        let st = self.call_pc(super::helpers::h_call::<L> as super::helpers::H1<L> as usize, pc, None);
        self.status(st, pc);
        self.fb.jump(join, &[]);
        self.fb.switch_to_block(join);
        true
    }
}

// Fixed-arity wrappers that return a script call unchanged. The final body
// may branch, throw or call other functions. It still runs as a normal call.
impl<'a, L: Lang> Tr<'a, '_, L> {
    fn forward_target(&self, pc: usize, a: usize, n: usize) -> Option<&'a Frozen<L>> {
        if self.aot || self.outer.is_some() || L::FRAME_HOOKS || L::CALL_RECEIVER
            || L::JIT_FRAME_VISIBLE || L::UNWIND_HOOK || L::FRAME_CATCH
            || n > 8 || self.inlined.len() >= MAX_INLINE_SITES
        {
            return None;
        }
        let (Callee::Closure(_), Some(q)) = self.constant_callee(pc, a)? else { return None };
        if q.locked || q.vararg || q.bind || q.nupvals != 0 || q.nparams as usize != n
            || q.code.len() > n + 4
        {
            return None;
        }
        let mut code = q.insns().map(|(_, i)| i);
        let load = code.next()?;
        let r = load.a();
        if load.op() != Some(Op::LoadK) || r < n {
            return None;
        }
        for arg in 0..n {
            let m = code.next()?;
            if m.op() != Some(Op::Move) || m.a() != r + 1 + arg || m.b() != arg {
                return None;
            }
        }
        let call = code.next()?;
        if call.op() != Some(Op::Call) || call.a() != r || call.b() != n + 1 || call.c() != 2 {
            return None;
        }
        let mut ret = code.next()?;
        let mut result = r;
        if ret.op() == Some(Op::Move) && ret.b() == r {
            result = ret.a();
            ret = code.next()?;
        }
        if ret.op() != Some(Op::Return) || ret.a() != result || ret.b() != 2 || code.next().is_some() {
            return None;
        }
        let inner = q.function(load.du())?;
        if std::ptr::eq(inner, q) || inner.vararg || inner.bind || inner.nparams as usize != n {
            return None;
        }
        Some(q)
    }

    pub(super) fn forward_call(&mut self, pc: usize, a: usize, n: usize) -> bool {
        let Some(q) = self.forward_target(pc, a, n) else { return false };
        if crate::bytecode::jit::log_enabled() {
            crate::bytecode::jit::log(format_args!("{}@{pc}: forward through {}", &*self.p.name, &*q.name));
        }
        self.inlined.push(q);
        let target = self.ptrc(q.at() as i64);
        let generation = self.i32c(q.generation as i64);
        let pos = self.i32c(pc as i64);
        let helper = self.helper(forward::<L> as *const () as usize, &[PTR, Type::I32, PTR, Type::I32], Some(Type::I32));
        let status = self.fb.call_fn(helper, &[self.frame, pos, target, generation])[0];
        self.reload();
        self.status(status, pc);
        true
    }
}

// SAFETY: the live frame's original call at pc has the fixed shape checked
// above. The weak target only identifies the wrapper, it is never dereferenced.
unsafe extern "C" fn forward<L: Lang>(
    frame: *mut crate::bytecode::jit::Frame<L>, pc: u32, target: *const Proto<L>, generation: u32,
) -> u32 {
    let (_, th) = super::helpers::parts(frame);
    let call = super::helpers::proto(frame).insn(pc as usize).unwrap_unchecked();
    let func = th.frames.last().unwrap_unchecked().base as usize + call.a();
    let next = match L::callee(&th.stack[func]) {
        Callee::Closure(c) if std::ptr::eq(Rc::as_ptr(&c.proto), target)
            && c.proto.tier.generation.get() == generation && !c.proto.debug.locked()
            && th.frames.len() + 2 < th.limit as usize && th.attention.get() == 0 && !th.yieldable
            && (!L::SAFEPOINTS || th.poll_in > 2) => {
            let q = &c.proto;
            let load = q.insn(0).unwrap_unchecked();
            let inner = &q.consts[load.du()];
            match L::callee(inner) {
                Callee::Closure(i) if !i.proto.vararg && !i.proto.bind && i.proto.nparams == q.nparams
                    && !i.proto.debug.locked() => Some((inner.clone(), q.max_stack as usize)),
                _ => None,
            }
        }
        _ => None,
    };
    let Some((next, extent)) = next else { return super::helpers::h_call(frame, pc) };
    if L::SAFEPOINTS {
        th.poll_in -= 1;
    }
    let old = std::mem::replace(&mut th.stack[func], next);
    // Keep the skipped wrapper charged against the logical depth cap for
    // recursive calls made by the real callee.
    let max = th.max_depth;
    th.max_depth -= 1;
    th.limit -= 1;
    let status = super::helpers::h_call(frame, pc);
    let th = &mut *(*(*frame).interp).th;
    if th.max_depth == max - 1 {
        th.max_depth = max;
        if th.limit != 0 {
            th.limit = th.limit.saturating_add(1);
        }
    }
    if status == crate::bytecode::jit::STATUS_DEOPT {
        th.stack[func] = old;
        if L::SAFEPOINTS {
            th.poll_in += 1;
        }
    } else {
        th.clear(func + 1, (func + 1 + extent).min(th.stack.len()));
        // Preserve the omitted call site's contribution to the traceback.
        // Its call follows one constant load and one move per parameter.
        if status == crate::exec::STATUS_THROW {
            if let Callee::Closure(c) = L::callee(&old) {
                let lang = &mut *(*(*frame).interp).lang;
                lang.throw_at(&mut (*frame).exception, crate::bytecode::Site {
                    proto: &c.proto,
                    closure: c,
                    pc: 1 + c.proto.nparams as usize,
                    raised: (*frame).tail.raised != 0,
                });
                (*frame).tail.raised = 0;
            }
        }
    }
    status
}
