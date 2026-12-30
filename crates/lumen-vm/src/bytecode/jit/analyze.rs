//! What the translator needs to know about a prototype before emitting IR: its instructions and
//! basic blocks, the loop headers (OSR entries), register liveness under the interpreter's
//! semantics (what an exit must leave correct), and one kind per register (numbers and booleans
//! live unboxed, everything else in its slot).

use super::frozen::{Frozen, Text};
use super::profile::Samples;
use super::{ExtJit, FloatMod, Int32Op, JitSpec};
use crate::bytecode::insn::Insn;
use crate::bytecode::op::{flags, ArithOp, Op, RegType, CAPTURE_REG};
use crate::bytecode::{Lang};
use crate::value::VmValue;

/// How a register is kept in native code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// Not written anywhere (yet, during the fixpoint).
    Undef,
    Num,
    /// An integer (`JitSpec::int_tag`, or a number kept as one: `JitSpec::num_ints`).
    Int,
    Bool,
    /// In its slot.
    Boxed,
}

impl Kind {
    /// `mix`: an integer is a number (`JitSpec::num_ints`), so the two meet as a number.
    fn join(self, o: Kind, mix: bool) -> Kind {
        match (self, o) {
            (Kind::Undef, k) | (k, Kind::Undef) => k,
            (a, b) if a == b => a,
            (Kind::Int, Kind::Num) | (Kind::Num, Kind::Int) if mix => Kind::Num,
            _ => Kind::Boxed,
        }
    }
}

/// A set of registers.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub(crate) struct RegSet([u64; 4]);

impl RegSet {
    pub(crate) fn from_bits(bits: [u64; 4]) -> RegSet {
        RegSet(bits)
    }
    pub(crate) fn all(n: usize) -> RegSet {
        let mut s = RegSet::default();
        s.range(0, n);
        s
    }
    pub(super) fn from_one(r: usize) -> RegSet {
        let mut s = RegSet::default();
        s.insert(r);
        s
    }
    fn count(&self) -> u32 {
        self.0.iter().map(|w| w.count_ones()).sum()
    }
    pub(crate) fn insert(&mut self, r: usize) {
        if r < 256 {
            self.0[r / 64] |= 1 << (r % 64);
        }
    }
    pub(crate) fn remove(&mut self, r: usize) {
        if r < 256 {
            self.0[r / 64] &= !(1 << (r % 64));
        }
    }
    /// Insert `lo..hi`.
    pub(crate) fn range(&mut self, lo: usize, hi: usize) {
        let below = |r: usize| if r >= 64 { u64::MAX } else { (1 << r) - 1 };
        for (k, word) in self.0.iter_mut().enumerate() {
            *word |= below(hi.saturating_sub(64 * k)) & !below(lo.saturating_sub(64 * k));
        }
    }
    pub(crate) fn contains(&self, r: usize) -> bool {
        r < 256 && self.0[r / 64] >> (r % 64) & 1 != 0
    }
    pub(crate) fn intersect(&self, o: &RegSet) -> RegSet {
        RegSet([self.0[0] & o.0[0], self.0[1] & o.0[1], self.0[2] & o.0[2], self.0[3] & o.0[3]])
    }
    pub(crate) fn minus(&self, o: &RegSet) -> RegSet {
        RegSet([
            self.0[0] & !o.0[0],
            self.0[1] & !o.0[1],
            self.0[2] & !o.0[2],
            self.0[3] & !o.0[3],
        ])
    }
    pub(crate) fn union(&self, o: &RegSet) -> RegSet {
        RegSet([
            self.0[0] | o.0[0],
            self.0[1] | o.0[1],
            self.0[2] | o.0[2],
            self.0[3] | o.0[3],
        ])
    }
    pub(crate) fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        self.0.iter().enumerate().flat_map(|(k, &word)| {
            let mut left = word;
            std::iter::from_fn(move || {
                let r = 64 * k + left.trailing_zeros() as usize;
                (left != 0).then(|| {
                    left &= left - 1;
                    r
                })
            })
        })
    }
}

/// The kind of a value (for entry hints and entry-failure checks).
pub(crate) fn kind_of<L: Lang>(spec: &JitSpec, v: &L::Value) -> Kind {
    // SAFETY: every value starts with its tag byte (the layout contract).
    let tag = unsafe { *(v as *const L::Value as *const u8) };
    if tag == spec.num_tag {
        Kind::Num
    } else if spec.int_tag == Some(tag) {
        Kind::Int
    } else if tag == <L::Value as VmValue>::BOOL_TAG {
        Kind::Bool
    } else {
        Kind::Boxed
    }
}

/// Whether `v` is what a register of kind `kind` holds at an entry.
pub(crate) fn holds<L: Lang>(spec: &JitSpec, v: &L::Value, kind: Kind) -> bool {
    if kind == Kind::Int && spec.num_ints {
        return L::num(v).is_some_and(|x| super::num_int(x).is_some());
    }
    kind_of::<L>(spec, v) == kind
}

/// What a register holds when a compile is asked for.
#[derive(Clone, Copy)]
pub(crate) struct Held {
    kind: Kind,
    /// An integer of the language.
    int: bool,
    /// What a register of kind [`Kind::Int`] holds.
    whole: bool,
}

impl Held {
    pub fn of<L: Lang>(spec: &JitSpec, v: &L::Value) -> Held {
        Held { kind: kind_of::<L>(spec, v), int: L::int(v).is_some(), whole: holds::<L>(spec, v, Kind::Int) }
    }
}

/// Registers whose values feed an index or an [`ExtJit::Int32`], directly or through integer
/// arithmetic, those that count in whole steps, what they are compared with, the sums of such
/// numbers, and what is divided by a whole number for its remainder: the ones worth entering as integers (`JitSpec::num_ints`). A product of two
/// registers is not followed: it stays a float multiplication ([`arith_int`]).
fn int_wanted<L: Lang>(p: &Frozen<L>, spec: &JitSpec, insns: &[(usize, Insn)]) -> RegSet {
    let mut counts = RegSet::default();
    for (_, i) in insns {
        let step = || int_const::<L>(spec, &p.consts[i.c()]).is_some();
        if matches!(i.op(), Some(Op::AddK | Op::SubK)) && i.a() == i.b() && step() {
            counts.insert(i.a());
        }
    }
    let mut want = RegSet::default();
    for (_, i) in insns {
        match i.op() {
            Some(op @ (Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe)) => {
                let (x, y) = if op.has(flags::JUMP) { (i.a(), (i.aux & 0xff) as usize) } else { (i.b(), i.c()) };
                if counts.contains(x) || counts.contains(y) {
                    want.insert(x);
                    want.insert(y);
                }
            }
            Some(Op::GetIndex | Op::SetIndex) => want.insert(i.c()),
            Some(Op::ModK) if whole_mod::<L>(p, spec, i).is_some() => want.insert(i.b()),
            Some(_) => {}
            None => {
                if let ExtJit::Int32 { x, y, .. } = L::jit_ext(i) {
                    want.insert(x as usize);
                    want.insert(y as usize);
                }
            }
        }
    }
    loop {
        let before = want;
        for (_, i) in insns {
            let Some(op) = i.op() else { continue };
            if matches!(op, Op::Add | Op::Sub) && i.a() == i.b() && want.contains(i.c()) {
                want.insert(i.a());
            }
            if !want.contains(i.a()) {
                continue;
            }
            match op {
                Op::Move | Op::Neg | Op::AddK | Op::SubK | Op::MulK => want.insert(i.b()),
                Op::Add | Op::Sub => {
                    want.insert(i.b());
                    want.insert(i.c());
                }
                _ => {}
            }
        }
        if want == before {
            return want;
        }
    }
}

/// Whether the `PowK` `insn` squares its operand.
pub(crate) fn squares<L: Lang>(p: &Frozen<L>, insn: &Insn) -> bool {
    p.consts.get(insn.c()).and_then(L::num) == Some(2.0)
}

/// Whether arithmetic op `insn` at `pc` takes the inline numeric path (operand guards, a number
/// result): not widened, no boolean operand, a numeric constant. Without `speculate` only operands
/// known to be numbers qualify (no guard can fail).
pub(crate) fn arith_numeric<L: Lang>(p: &Frozen<L>, spec: &JitSpec, insn: &Insn, kinds: &[Kind], widened: bool, speculate: bool, ints: bool) -> bool {
    let Some(op) = insn.op() else { return false };
    let num_ok = |k: Kind| k != Kind::Bool && (k != Kind::Int || spec.num_ints) && (speculate || k != Kind::Boxed);
    if widened || ints || !num_ok(kinds[insn.b()]) {
        return false;
    }
    if op == Op::Neg {
        return true;
    }
    if is_k(op) {
        L::num(&p.consts[insn.c()]).is_some()
    } else {
        num_ok(kinds[insn.c()])
    }
}

/// A numeric fast path with a language helper on a tag miss. Only needed
/// for an unknown operand. The caller has already checked `arith_numeric`.
pub(super) fn split_numeric<L: Lang>(spec: &JitSpec, i: &Insn, kinds: &[Kind]) -> bool {
    let Some(op) = i.op() else { return false };
    ArithOp::of(op).is_some_and(|op| spec.is_ieee(op))
        && (kinds[i.b()] == Kind::Boxed || (!is_k(op) && kinds[i.c()] == Kind::Boxed))
        && L::jit_helper(op)
}

/// Arithmetic pcs whose register operands all hold integers in `regs` (the frame's values when
/// the compile starts) or that say so themselves: they speculate on integers rather than numbers
/// from the start.
pub(crate) fn int_seeds<L: Lang>(p: &Frozen<L>, spec: &JitSpec, regs: &[Held]) -> Vec<u32> {
    if !L::HAS_INT || spec.int_tag.is_none() {
        return Vec::new();
    }
    let int_at = |r: usize| regs.get(r).is_some_and(|v| v.int);
    p.insns()
        .filter(|(_, i)| match i.op().map(Op::untyped) {
            Some(op) if i.op().and_then(Op::reg_type) == Some(RegType::I64) => spec.int_op(op),
            Some(Op::ForNPrep | Op::ForNLoop) => int_at(i.a()) && int_at(i.a() + 1),
            Some(op) if !spec.int_op(op) => false,
            Some(op) if is_k(op) => int_at(i.b()) && L::int(&p.consts[i.c()]).is_some(),
            Some(_) => int_at(i.b()) && int_at(i.c()),
            None => false,
        })
        .map(|(pc, _)| pc as u32)
        .collect()
}

/// What the `ModK` `insn` divides by, when numbers kept as integers (`JitSpec::num_ints`) have a remainder
/// by it that is one too, but for a negative zero.
pub(crate) fn whole_mod<L: Lang>(p: &Frozen<L>, spec: &JitSpec, insn: &Insn) -> Option<i64> {
    let known = spec.num_ints && spec.float_mod.is_some();
    int_const::<L>(spec, p.consts.get(insn.c()).filter(|_| known)?).filter(|&k| k > 0)
}

/// Whether arithmetic op `insn` at `pc` takes the inline integer path (overflow checked, an
/// integer result): `Add`, `Sub`, `Mul` or `Neg` of integer registers and constants. With
/// `ints` (integer feedback for the pc) boxed operands count too, guarded to hold integers.
/// `nums`: the pc's integers left their range before (`JitSpec::num_ints`). Numbers kept as
/// integers multiply as floats unless one factor is a constant: the float product needs no
/// range or negative-zero check, the integer one needs both.
pub(crate) fn arith_int<L: Lang>(p: &Frozen<L>, spec: &JitSpec, insn: &Insn, kinds: &[Kind], widened: bool, ints: bool, nums: bool) -> bool {
    let Some(op) = insn.op() else { return false };
    let int_ok = |k: Kind| k == Kind::Int || (ints && k == Kind::Boxed);
    if widened || nums || !(spec.int_tag.is_some() || spec.num_ints) || !int_ok(kinds[insn.b()]) {
        return false;
    }
    match op {
        Op::Neg => true,
        Op::Mul if spec.int_tag.is_none() => false,
        Op::Add | Op::Sub | Op::Mul => int_ok(kinds[insn.c()]),
        Op::AddK | Op::SubK | Op::MulK => int_const::<L>(spec, &p.consts[insn.c()]).is_some(),
        Op::ModK if whole_mod(p, spec, insn).is_some() => true,
        _ if !spec.int_op(op) => false,
        _ if is_k(op) => int_const::<L>(spec, &p.consts[insn.c()]).is_some(),
        _ => int_ok(kinds[insn.c()]),
    }
}

/// Whether the interpreter saw the read `insn` at `pc` (a `GetIndex` or `GetField`) produce
/// something other than a number (`Lang::KIND_FEEDBACK`): such a read is not speculated on.
fn read_mixed<L: Lang>(p: &Frozen<L>, pc: usize, insn: &Insn) -> bool {
    L::KIND_FEEDBACK && p.jit.feedback(pc + insn.len as usize - 1) & super::FB_OTHER != 0
}

/// Whether the interpreter saw the read `insn` at `pc` produce numbers and nothing else: such a
/// read is speculated on whatever consumes it (a value kept in a variable across a loop, say).
pub(super) fn read_numbers<L: Lang>(p: &Frozen<L>, pc: usize, insn: &Insn) -> bool {
    L::KIND_FEEDBACK && p.jit.feedback(pc + insn.len as usize - 1) & (super::FB_NUM | super::FB_OTHER) == super::FB_NUM
}

/// Whether the call `insn` at `pc` returned numbers and nothing else so far, or called one math
/// function whose result is a number: native code keeps the result unboxed.
fn call_numbers<L: Lang>(p: &Frozen<L>, pc: usize, insn: &Insn) -> bool {
    let math = || {
        p.jit.math_at(pc + insn.len as usize - 1).is_some_and(|m| {
            let f = m.call.f;
            !f.boolean && !f.to_int && !(L::HAS_INT && matches!(f.ints, crate::bytecode::math::IntArgs::Own(_)))
        })
    };
    read_numbers(p, pc, insn) || L::MATH && math()
}

/// The integer `v` holds, if the JIT keeps integers unboxed.
pub(crate) fn int_const<L: Lang>(spec: &JitSpec, v: &L::Value) -> Option<i64> {
    if L::HAS_INT && spec.int_tag.is_some() {
        L::int(v)
    } else if spec.num_ints {
        L::num(v).and_then(super::num_int)
    } else {
        None
    }
}

pub(crate) fn is_k(op: Op) -> bool {
    matches!(op, Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK)
}

/// A value comparison producing an unboxed boolean: both operands are unboxed numbers (of one
/// kind, unless integers are numbers: `JitSpec::num_ints`).
pub(crate) fn cmp_unboxed(spec: &JitSpec, insn: &Insn, kinds: &[Kind]) -> bool {
    let (x, y) = (kinds[insn.b()], kinds[insn.c()]);
    (x == y || spec.num_ints) && matches!(x, Kind::Num | Kind::Int) && matches!(y, Kind::Num | Kind::Int)
}

/// The last instruction of the loop from `pc` on whose last jump back is at `back`: that of the last of
/// `loops` that starts in it, given by the same. Code can end with such a loop, which is then left by a jump
/// back.
pub(super) fn end_of((pc, mut back): (usize, usize), loops: &[(usize, usize)]) -> usize {
    while let Some(on) = loops.iter().filter(|l| pc < l.0 && l.0 <= back && l.1 > back).map(|l| l.1).max() {
        back = on;
    }
    back
}

/// Where the way to `to` leads over jumps, the first one back being the last.
pub(super) fn leads(insn: impl Fn(usize) -> Option<Insn>, mut to: usize) -> usize {
    const MOST: usize = 8;
    for _ in 0..MOST {
        let jump = insn(to).filter(|i| matches!(i.op(), Some(Op::Jump | Op::JumpX | Op::JumpBack)));
        let Some(t) = jump.and_then(|i| i.target(to)) else { break };
        let back = t <= to;
        to = t;
        if back {
            break;
        }
    }
    to
}

/// The span of a loop with one OSR entry ([`end_of`]). Computed while the
/// decoded control-flow edges are available and reused by translation.
pub(crate) struct LoopHeader {
    pub pc: usize,
    pub back: usize,
    pub exits: bool,
    /// Feedback says that it never ran.
    pub idle: bool,
}

pub(crate) struct Analysis {
    /// Every instruction, in order.
    pub insns: Vec<(usize, Insn)>,
    /// Instruction index by pc (`u32::MAX` inside an instruction).
    pub at: Vec<u32>,
    /// The handlers the frame has on the handler stack before each instruction. Empty without
    /// handlers, or when that depends on the path.
    pub handlers: Vec<u32>,
    /// Reachable in native code from an entry.
    pub reachable: Vec<bool>,
    /// Starts a basic block.
    pub leader: Vec<bool>,
    /// Entry hints for native layout. Empty without JIT branch feedback.
    pub(super) incoming: Vec<super::profile::Incoming>,
    /// Loop headers (OSR entries), by pc.
    pub headers: Vec<LoopHeader>,
    /// Where a suspended thread goes on, by pc: behind what suspends it, but for `headers`.
    pub resumes: Vec<usize>,
    /// Registers live before each instruction (interpreter semantics).
    pub live_in: Vec<RegSet>,
    /// Unboxed kinds before each instruction (`[Num, Int, Bool]`): of its live registers, or of
    /// every register when `global`.
    pub kin: Vec<[RegSet; 3]>,
    /// Registers each instruction writes, and the unboxed kinds of those writes.
    pub defs: Vec<RegSet>,
    pub kdef: Vec<[RegSet; 3]>,
    /// Slots that may hold a value with drop glue before each instruction (an unboxed write
    /// then releases it first, so the slot of a live unboxed register is always trivial).
    pub dirty: Vec<RegSet>,
    /// Per entry (pc 0, then `headers` and `resumes`): registers released and set to nil before jumping in.
    pub entry_drop: Vec<RegSet>,
    /// Per entry: dead registers whose counted values are released before jumping in (at pc 0
    /// those written in a loop, at a loop entry all), so that their slots start out trivial.
    pub entry_release: Vec<RegSet>,
    /// The unboxed kinds each register takes anywhere (`[Num, Int, Bool]`).
    pub var_kinds: [RegSet; 3],
    /// One kind per register for the whole function (a prototype with handlers: a throw may
    /// land where liveness does not say which value is needed).
    pub global: bool,
    /// Per instruction, what its integer arithmetic on numbers (`JitSpec::num_ints`) cannot do:
    /// [`INT_IN_RANGE`], [`INT_NO_NEG_ZERO`].
    pub int_safe: Vec<u8>,
    /// Per entry (pc 0, then `headers`), the bounds of each integer register live there
    /// (`JitSpec::num_ints`): what its entry guard lets in.
    pub entry_ints: Vec<Vec<(u8, (i64, i64))>>,
    /// The integer registers an instruction reads that hold one known value, as
    /// `(instruction, register, value)` in that order (see [`Analysis::int_const`]).
    pub int_consts: Vec<(u32, u8, i64)>,
    /// Per instruction: an [`ExtJit::Move`] whose source no path reaches holding a denied tag
    /// (see [`checked_moves_proven`]), so it needs no check.
    pub move_init: Vec<bool>,
    /// Per entry (pc 0, then `headers`): the boxed registers live there that a checked move
    /// reads, as `(register, denied tags)`; a loop entry fails when one holds a denied tag,
    /// which lets [`checked_moves_proven`] take them as initialized.
    pub entry_holes: Vec<Vec<(u8, u64)>>,
}

/// Whether `insn` writes a value without drop glue to `r`, one of the registers it defines,
/// given the slots that may hold such values before it (`dirty`) and its unboxed operands
/// (`kin`).
fn trivial_write<L: Lang>(p: &Frozen<L>, insn: &Insn, r: usize, dirty: &RegSet, kin: &[RegSet; 3]) -> bool {
    let numeric = |x: usize| kin[0].contains(x) || kin[1].contains(x);
    match insn.op() {
        Some(Op::LoadNil | Op::LoadInt | Op::LoadBool | Op::IsKind) => true,
        // The flag is a boolean and the position a number or that, whatever the iterator.
        Some(Op::IterNext) => r == insn.c() || r == insn.b() + 1,
        // Numbers compare natively.
        Some(Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge) => numeric(insn.b()) && numeric(insn.c()),
        Some(Op::LoadK) => p.consts.get(insn.du()).is_some_and(L::trivial),
        Some(Op::LoadKX) => p.consts.get(insn.aux as usize).is_some_and(L::trivial),
        Some(Op::Move) => {
            let b = insn.b();
            !dirty.contains(b) || kin.iter().any(|s| s.contains(b))
        }
        _ => false,
    }
}

/// The result stays an integer a number holds exactly, whatever the operands.
pub(crate) const INT_IN_RANGE: u8 = 1;
/// The result is never negative zero.
pub(crate) const INT_NO_NEG_ZERO: u8 = 2;

/// Inclusive bounds of an integer.
type Range = (i64, i64);
/// Every integer a register holds (`JitSpec::num_ints`).
const INT_FULL: Range = (-(1 << 53), 1 << 53);
const INT32: Range = (i32::MIN as i64, i32::MAX as i64);

/// The bounds of an [`ExtJit::Int32`] result from its operands' (`None`: any number).
fn int32_range(op: Int32Op, x: Option<Range>, y: Option<Range>) -> Range {
    // Operands ToInt32 leaves as they are.
    let keep = |r: Option<Range>| r.filter(|&(lo, hi)| lo >= INT32.0 && hi <= INT32.1);
    let (x, y) = (keep(x), keep(y));
    let pos = |r: Option<Range>| r.filter(|&(lo, _)| lo >= 0).map(|(_, hi)| hi);
    let shift = y.filter(|&(lo, hi)| lo == hi).map(|(s, _)| (s & 31) as u32);
    match op {
        Int32Op::And => match (pos(x), pos(y)) {
            (Some(a), Some(b)) => (0, a.min(b)),
            (Some(a), None) | (None, Some(a)) => (0, a),
            _ => INT32,
        },
        Int32Op::Or | Int32Op::Xor => match (pos(x), pos(y)) {
            (Some(a), Some(b)) => (0, ((1i64 << (64 - (a | b).leading_zeros())) - 1).max(0)),
            _ => INT32,
        },
        Int32Op::Shl => match (pos(x), shift) {
            (Some(a), Some(s)) if a << s <= INT32.1 => (0, a << s),
            _ => INT32,
        },
        Int32Op::Shr => {
            let (lo, hi) = x.unwrap_or(INT32);
            match shift {
                Some(s) => (lo >> s, hi >> s),
                None => (lo.min(0), hi.max(0)),
            }
        }
        Int32Op::UShr => match (pos(x), shift) {
            (Some(a), Some(s)) => (0, a >> s),
            (Some(a), None) => (0, a),
            (None, Some(s)) => (0, (u32::MAX >> s) as i64),
            (None, None) => (0, u32::MAX as i64),
        },
    }
}

/// The bounds of `x op y` (`Add`, `Sub`, `Mul`, their constant forms and a remainder by a constant) or of `-x`.
fn arith_range(op: Op, x: Range, y: Range) -> (i128, i128) {
    let (xl, xh, yl, yh) = (x.0 as i128, x.1 as i128, y.0 as i128, y.1 as i128);
    match op {
        Op::Neg => (-xh, -xl),
        Op::Add | Op::AddK => (xl + yl, xh + yh),
        Op::Sub | Op::SubK => (xl - yh, xh - yl),
        // Languages differ in the sign of that of a number below zero.
        Op::ModK if xl >= 0 => (0, xh.min(yh - 1)),
        Op::ModK => (1 - yh, yh - 1),
        _ => {
            let p = [xl * yl, xl * yh, xh * yl, xh * yh];
            (p.into_iter().min().unwrap_or(0), p.into_iter().max().unwrap_or(0))
        }
    }
}

const KINDS: [Kind; 3] = [Kind::Num, Kind::Int, Kind::Bool];

fn kind_index(k: Kind) -> Option<usize> {
    match k {
        Kind::Num => Some(0),
        Kind::Int => Some(1),
        Kind::Bool => Some(2),
        _ => None,
    }
}

fn kind_in_sets(s: &[RegSet; 3], r: usize) -> Kind {
    for (i, set) in s.iter().enumerate() {
        if set.contains(r) {
            return KINDS[i];
        }
    }
    Kind::Boxed
}

impl Analysis {
    /// The value integer register `r` is known to hold before instruction `k`, which reads it.
    pub fn int_const(&self, k: usize, r: usize) -> Option<i64> {
        let at = self.int_consts.binary_search_by_key(&(k as u32, r as u8), |c| (c.0, c.1)).ok()?;
        Some(self.int_consts[at].2)
    }

    /// The most handlers the frame has at once, where [`Analysis::handlers`] says how many there are.
    pub(crate) fn most_handlers(&self) -> Option<u32> {
        let pushes = self.insns.iter().zip(&self.handlers).filter(|((_, i), _)| i.op() == Some(Op::PushHandler));
        pushes.map(|(_, n)| n + 1).max()
    }

    pub(crate) fn index(&self, pc: usize) -> usize {
        self.at[pc] as usize
    }
    /// The kind of register `r` before instruction `k` (`Boxed` when dead there).
    pub(crate) fn kind_in(&self, k: usize, r: usize) -> Kind {
        kind_in_sets(&self.kin[k], r)
    }
    /// [`Analysis::kind_in`] of every register.
    pub(super) fn kinds_in(&self, k: usize, kinds: &mut [Kind]) {
        kinds.fill(Kind::Boxed);
        for (set, kind) in self.kin[k].iter().zip(KINDS).rev() {
            for r in set.iter() {
                if let Some(at) = kinds.get_mut(r) {
                    *at = kind;
                }
            }
        }
    }
    /// The kind instruction `k` writes register `r` as.
    pub(crate) fn kind_def(&self, k: usize, r: usize) -> Kind {
        kind_in_sets(&self.kdef[k], r)
    }
    /// The unboxed registers (and kinds) an exit before instruction `k` writes back.
    pub(crate) fn sig_in(&self, k: usize) -> Vec<(u8, Kind)> {
        let mut v = Vec::new();
        for (i, set) in self.kin[k].iter().enumerate() {
            v.extend(set.iter().map(|r| (r as u8, KINDS[i])));
        }
        v.sort_unstable_by_key(|e| e.0);
        v
    }
    /// The same for an exit after instruction `k` completed, at `next`.
    pub(crate) fn sig_after(&self, k: usize, next: usize) -> Vec<(u8, Kind)> {
        let live = if self.global {
            RegSet::all(256)
        } else {
            match self.at.get(next) {
                Some(&nk) if nk != u32::MAX => self.live_in[nk as usize],
                _ => RegSet::default(),
            }
        };
        let mut v = Vec::new();
        for r in live.iter() {
            let kd = if self.defs[k].contains(r) { self.kind_def(k, r) } else { self.kind_in(k, r) };
            if kd != Kind::Boxed {
                v.push((r as u8, kd));
            }
        }
        v
    }
}

/// Union-find over value ids.
struct Webs(Vec<u32>);

impl Webs {
    fn find(&mut self, mut x: u32) -> u32 {
        while self.0[x as usize] != x {
            let p = self.0[x as usize];
            self.0[x as usize] = self.0[p as usize];
            x = p;
        }
        x
    }
    fn union(&mut self, a: u32, b: u32) {
        let (a, b) = (self.find(a), self.find(b));
        if a != b {
            self.0[a.max(b) as usize] = a.min(b);
        }
    }
}

const NONE: u32 = u32::MAX;

/// The catch (an instruction index) of the innermost handler active before each instruction, or
/// [`NONE`], and how many the frame has then; `None` when two paths reach an instruction with
/// different handler stacks.
fn handler_regions(insns: &[(usize, Insn)], flows: &[(Succs, bool)], at: &[u32]) -> Option<(Vec<u32>, Vec<u32>)> {
    let count = insns.len();
    let mut stack_in: Vec<Option<Vec<u32>>> = vec![None; count];
    let mut work = Vec::new();
    let put = |stack_in: &mut Vec<Option<Vec<u32>>>, work: &mut Vec<usize>, k: usize, s: &[u32]| match &stack_in[k] {
        Some(old) => old.as_slice() == s,
        None => {
            stack_in[k] = Some(s.to_vec());
            work.push(k);
            true
        }
    };
    if count > 0 {
        put(&mut stack_in, &mut work, 0, &[]);
    }
    while let Some(k) = work.pop() {
        let s = stack_in[k].clone().expect("handler stack");
        let (pc, i) = &insns[k];
        let mut out = s.clone();
        match i.op() {
            Some(Op::PushHandler) => {
                let c = *at.get(i.target(*pc)?)? as usize;
                if c >= count || !put(&mut stack_in, &mut work, c, &s) {
                    return None;
                }
                out.push(c as u32);
            }
            Some(Op::PopHandler) => {
                out.pop();
            }
            _ => {}
        }
        for &t in &flows[k].0 {
            if !put(&mut stack_in, &mut work, at[t] as usize, &out) {
                return None;
            }
        }
    }
    Some(stack_in.iter().map(|s| s.as_ref().map_or((NONE, 0), |s| (s.last().copied().unwrap_or(NONE), s.len() as u32))).unzip())
}

/// Rank of `r` among the members of `s` (its index in iteration order).
fn rank(s: &RegSet, r: usize) -> u32 {
    let w = r / 64;
    let mut n = 0;
    for i in 0..w {
        n += s.0[i].count_ones();
    }
    n + (s.0[w] & ((1u64 << (r % 64)) - 1)).count_ones()
}

/// The instructions an instruction continues at.
#[derive(Clone, Copy, Default)]
pub(crate) struct Succs {
    pcs: [usize; 2],
    n: usize,
}

impl Succs {
    fn one(pc: usize) -> Succs {
        Succs { pcs: [pc, 0], n: 1 }
    }
    fn two(a: usize, b: usize) -> Succs {
        Succs { pcs: [a, b], n: 2 }
    }
}

impl std::ops::Deref for Succs {
    type Target = [usize];
    fn deref(&self) -> &[usize] {
        &self.pcs[..self.n]
    }
}

impl IntoIterator for Succs {
    type Item = usize;
    type IntoIter = std::iter::Take<std::array::IntoIter<usize, 2>>;
    fn into_iter(self) -> Self::IntoIter {
        self.pcs.into_iter().take(self.n)
    }
}

impl<'a> IntoIterator for &'a Succs {
    type Item = &'a usize;
    type IntoIter = std::slice::Iter<'a, usize>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Successors of the instruction at `pc` as the interpreter runs it (handlers aside), and
/// whether native code exits at it instead.
pub(super) fn flow<L: Lang>(p: &impl Text<L>, pc: usize, insn: &Insn) -> (Succs, bool) {
    let next = pc + insn.len as usize;
    let Some(op) = insn.op() else {
        return match L::jit_ext(insn) {
            ExtJit::Deopt => (Succs::one(next), true),
            ExtJit::Call { branch, .. } => {
                (branch.map_or(Succs::one(next), |b| Succs::two(next, b)), false)
            }
            ExtJit::LeafBranch { branch, .. } => (Succs::two(next, branch), false),
            ExtJit::Int32 { .. }
            | ExtJit::Equal { .. }
            | ExtJit::Pass { .. }
            | ExtJit::Clear { .. }
            | ExtJit::Leaf { .. }
            | ExtJit::State { .. }
            | ExtJit::LeafRead { .. }
            | ExtJit::Int64 { .. }
            | ExtJit::Int64K { .. }
            | ExtJit::ToNum { .. }
            | ExtJit::Move { .. }
            | ExtJit::Store { .. }
            | ExtJit::Own { .. }
            | ExtJit::Known { .. }
            | ExtJit::I32 { .. } => (Succs::one(next), false),
        };
    };
    let target = insn.target(pc);
    let succ = match op {
        Op::NewClosure => Succs::one(next + p.captures(insn.du())),
        Op::Jump | Op::JumpBack | Op::JumpX | Op::LoadBool | Op::ForGenPrep => Succs::one(target.unwrap_or(next)),
        Op::TailCall | Op::Return => Succs::default(),
        Op::PushHandler => Succs::one(next),
        _ if op.has(flags::JUMP) => Succs::two(next, target.unwrap_or(next)),
        _ => Succs::one(next),
    };
    let exits = matches!(op, Op::TailCall | Op::Return | Op::Yield);
    (succ, exits)
}

/// Registers an instruction reads and those it surely overwrites (interpreter semantics, with
/// unknowns read rather than written).
fn use_kill<L: Lang>(p: &Frozen<L>, insn: &Insn, n: usize) -> (RegSet, RegSet) {
    let (mut u, k) = op_use_kill(p, insn, n);
    if L::JIT_FRAME_VISIBLE && runs_code(insn) {
        u.range(0, L::jit_visible(p.whole()).min(n));
    }
    (u, k)
}

/// The instruction may run code that reads the frame ([`Lang::JIT_FRAME_VISIBLE`]).
fn runs_code(insn: &Insn) -> bool {
    !matches!(
        insn.op(),
        Some(
            Op::Nop
                | Op::Capture
                | Op::Jump
                | Op::JumpBack
                | Op::JumpX
                | Op::Move
                | Op::LoadNil
                | Op::LoadBool
                | Op::LoadInt
                | Op::LoadK
                | Op::LoadKX
                | Op::PushHandler
                | Op::PopHandler
                | Op::Return
        )
    )
}

pub(super) fn op_use_kill<L: Lang>(p: &Frozen<L>, insn: &Insn, n: usize) -> (RegSet, RegSet) {
    let mut u = RegSet::default();
    let mut k = RegSet::default();
    let Some(op) = insn.op() else {
        match L::jit_ext(insn) {
            ExtJit::ToNum { dst, src } | ExtJit::Move { dst, src, .. } | ExtJit::Int64K { dst, x: src, .. } => {
                u.insert(src as usize);
                k.insert(dst as usize);
                return (u, k);
            }
            ExtJit::Int32 { dst, x, y, .. }
            | ExtJit::Equal { dst, x, y, .. }
            | ExtJit::Int64 { dst, x, y, .. }
            | ExtJit::I32 { dst, x, y, .. } => {
                u.insert(x as usize);
                u.insert(y as usize);
                // The op writes its result or throws.
                k.insert(dst as usize);
                return (u, k);
            }
            ExtJit::LeafRead { writes: Some((first, count)), .. } => {
                k.range(first as usize, (first as usize + count as usize).min(n));
            }
            ExtJit::Clear { reg, .. } => {
                k.insert(reg as usize);
                return (u, k);
            }
            _ => {
                if let Some((first, count)) = L::jit_ext_sets(insn) {
                    k.range(first as usize, (first as usize + count as usize).min(n));
                }
            }
        }
        return match L::jit_ext_reads(p.whole(), insn) {
            Some(ranges) => {
                for (first, count) in ranges {
                    u.range(first as usize, (first as usize + count as usize).min(n));
                }
                (u, k)
            }
            None => (RegSet::all(n), k),
        };
    };
    let (a, b, c) = (insn.a(), insn.b(), insn.c());
    match op.untyped() {
        Op::Nop | Op::Capture | Op::Jump | Op::JumpBack | Op::JumpX | Op::PopHandler | Op::PushHandler => {}
        Op::Move => {
            u.insert(b);
            k.insert(a);
        }
        Op::LoadNil => k.range(a, a + b + 1),
        Op::LoadBool | Op::LoadInt | Op::LoadK | Op::LoadKX | Op::GetUpval | Op::GetUpvalCell | Op::GetGlobal | Op::Running => {
            k.insert(a)
        }
        Op::SetUpvalCell | Op::SetGlobal => u.insert(a),
        Op::NewCell | Op::GetCell | Op::GetField | Op::Neg | Op::Not | Op::IsKind | Op::Len => {
            u.insert(b);
            k.insert(a);
        }
        Op::IterNext => {
            u.insert(b);
            u.insert(b + 1);
            k.insert(a);
            k.insert(b + 1);
            k.insert(c);
        }
        Op::SetCell => {
            u.insert(a);
            u.insert(b);
        }
        Op::NewClosure => {
            for j in 0..p.captures(insn.du()) {
                let cw = p.code[insn_pc_after(insn) + j];
                if crate::bytecode::insn::a_of(cw) as u8 == CAPTURE_REG {
                    u.insert(crate::bytecode::insn::b_of(cw));
                }
            }
            k.insert(a);
        }
        Op::GetIndex => {
            u.insert(b);
            u.insert(c);
            k.insert(a);
        }
        Op::SetIndex => {
            u.insert(a);
            u.insert(b);
            u.insert(c);
        }
        Op::SetField => {
            u.insert(a);
            u.insert(b);
        }
        Op::Method => {
            u.insert(b);
            k.insert(a);
            k.insert(a + 1);
        }
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::Eq | Op::Ne | Op::Lt
        | Op::Le | Op::Gt | Op::Ge => {
            u.insert(b);
            u.insert(c);
            k.insert(a);
        }
        Op::AddK | Op::SubK | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK => {
            u.insert(b);
            k.insert(a);
        }
        Op::Concat => {
            u.range(b, c + 1);
            k.insert(a);
        }
        Op::JumpIf | Op::JumpIfNot | Op::JumpIfNil => u.insert(a),
        Op::JumpIfEq | Op::JumpIfNe | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe => {
            u.insert(a);
            u.insert((insn.aux & 0xff) as usize);
        }
        Op::Call | Op::CallWide | Op::TailCall => {
            if L::CALL_RECEIVER && a > 0 {
                u.insert(a - 1);
            }
            if b == 0 {
                u.range(a, n);
            } else {
                u.range(a, a + b);
            }
            if op == Op::TailCall && c > 0 {
                u.insert(c - 1);
            } else if c > 0 {
                k.range(a, a + c - 1);
            }
        }
        Op::Return | Op::Yield => {
            if b == 0 {
                u.range(a, n);
            } else {
                u.range(a, a + b - 1);
            }
            if op == Op::Yield && c > 0 {
                k.range(a, a + c - 1);
            }
        }
        Op::Varargs => {
            if b > 0 {
                k.range(a, a + b - 1);
            }
        }
        Op::ForNPrep | Op::ForNLoop | Op::ForGenPrep => u.range(a, a + 3),
        Op::ForGenCall => {
            u.range(a, a + 3);
            k.insert(a + 3);
        }
        Op::ForGenLoop => u.insert(a + 3),
        Op::MoveFrom => {
            u.insert(insn.aux as usize);
            k.insert(a);
        }
        Op::MoveTo => {
            u.insert(a);
            k.insert(insn.aux as usize);
        }
        // Native code refuses the function (see `translate`).
        Op::Raise | Op::Lower => {}
        _ => unreachable!("typed arithmetic maps to a core operation"),
    }
    (u, k)
}

/// The pc of a `NewClosure`'s first capture word, which [`Text::insn`] keeps in its `aux2` (a
/// `NewClosure` has no auxiliary words of its own).
fn insn_pc_after(insn: &Insn) -> usize {
    insn.aux2 as usize
}

/// The pc of the instruction consuming the value a `GetIndex` / `GetField` at `pc` leaves in
/// `R(A)` as a number: the first later instruction of its straight-line run that reads it
/// (following moves), when that is arithmetic, a numeric comparison, an equality test against a
/// number constant loaded in the same run, or an int32 extension op. Such a read is speculated to
/// yield a number (an unboxed `Num` web); native code exits after the read when it does not.
pub(crate) fn num_reader<L: Lang>(p: &Frozen<L>, pc: usize, insn: &Insn, n: usize) -> Option<usize> {
    let mut r = insn.a();
    let mut q = pc + insn.len as usize;
    // Registers holding a number constant loaded since the read.
    let mut nums = RegSet::default();
    for _ in 0..8 {
        let i = p.insn(q)?;
        let reads = uses(p, &i, n).contains(r);
        match i.op() {
            Some(Op::Move) if reads => r = i.a(),
            Some(Op::Eq | Op::Ne) if reads => {
                let other = if i.b() == r { i.c() } else { i.b() };
                return nums.contains(other).then_some(q);
            }
            Some(Op::JumpIfEq | Op::JumpIfNe) if reads => {
                let other = if i.a() == r { (i.aux & 0xff) as usize } else { i.a() };
                return nums.contains(other).then_some(q);
            }
            Some(op) if reads => {
                return matches!(
                    op,
                    Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
                        | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK | Op::Neg | Op::Lt | Op::Le | Op::Gt
                        | Op::Ge | Op::JumpIfLt | Op::JumpIfLe | Op::JumpIfGt | Op::JumpIfGe
                )
                .then_some(q);
            }
            Some(op) => {
                if i.a() == r || op.info().flags & (flags::JUMP | flags::TERM | flags::CALL) != 0 {
                    return None;
                }
                let constant = match op {
                    Op::LoadInt => true,
                    Op::LoadK => p.consts.get(i.k()).is_some_and(|v| L::num(v).is_some()),
                    _ => false,
                };
                if constant {
                    nums.insert(i.a());
                } else {
                    nums = nums.minus(&RegSet::from_one(i.a()));
                }
            }
            None => {
                return match L::jit_ext(&i) {
                    ExtJit::Int32 { x, y, .. } => (x as usize == r || y as usize == r).then_some(q),
                    _ => None,
                };
            }
        }
        q += i.len as usize;
    }
    None
}

/// Registers an instruction itself reads, whether or not the code it may run reads the frame.
pub(crate) fn op_uses<L: Lang>(p: &Frozen<L>, insn: &Insn, n: usize) -> RegSet {
    op_use_kill(p, insn, n).0
}

/// Where an exception goes on that comes out of each instruction, when that is one place on every way.
fn catch_of_each<L: Lang>(p: &Frozen<L>, insns: &[(usize, Insn)]) -> Option<Vec<Option<usize>>> {
    let mut at = vec![NONE; p.code.len() + 1];
    for (k, (pc, _)) in insns.iter().enumerate() {
        at[*pc] = k as u32;
    }
    let flows: Vec<(Succs, bool)> = insns.iter().map(|(pc, i)| flow(p, *pc, i)).collect();
    let (inner, _) = handler_regions(insns, &flows, &at)?;
    Some(inner.into_iter().map(|k| (k != NONE).then(|| insns[k as usize].0)).collect())
}

/// The registers of `p` read later, before the instruction at each pc: also where an exception goes on
/// that comes out of it. And those among them that are read where the exception goes on.
pub(super) fn live_before<L: Lang>(p: &Frozen<L>) -> (Vec<RegSet>, Vec<RegSet>) {
    let n = p.max_stack as usize;
    let insns: Vec<(usize, Insn)> = p.insns().collect();
    let raises = |i: &Insn| i.op().is_none() && L::ext_raises(i);
    let push = |(pc, i): &(usize, Insn)| (i.op() == Some(Op::PushHandler)).then(|| Some((i.target(*pc)?, i.a())))?;
    let catches: Vec<(usize, usize)> = insns.iter().filter_map(push).collect();
    let inner = if catches.is_empty() { None } else { catch_of_each(p, &insns) };
    let mut live = vec![RegSet::default(); p.code.len() + 1];
    let mut caught = if catches.is_empty() { Vec::new() } else { live.clone() };
    loop {
        let mut changed = false;
        for (k, (pc, i)) in insns.iter().enumerate().rev() {
            let (used, killed) = use_kill(p, i, n);
            let on = if raises(i) { Succs::default() } else { flow(p, *pc, i).0 };
            let out = on.into_iter().fold(RegSet::default(), |out, t| live.get(t).map_or(out, |l| out.union(l)));
            let mut before = used.union(&out.minus(&killed));
            for &(catch, reg) in catches.iter().filter(|c| inner.as_ref().is_none_or(|inner| inner[k] == Some(c.0))) {
                let mut there = live.get(catch).copied().unwrap_or_default();
                there.remove(reg);
                before = before.union(&there);
                caught[*pc] = caught[*pc].union(&there);
            }
            changed |= before != live[*pc];
            live[*pc] = before;
        }
        if !changed {
            return (live, caught);
        }
    }
}

/// Registers an instruction reads (of an [`Analysis`]).
pub(crate) fn uses<L: Lang>(p: &Frozen<L>, insn: &Insn, n: usize) -> RegSet {
    use_kill(p, insn, n).0
}

/// Registers an instruction surely overwrites.
pub(super) fn kills<L: Lang>(p: &Frozen<L>, insn: &Insn, n: usize) -> RegSet {
    use_kill(p, insn, n).1
}

/// Whether an [`ExtJit::LeafBranch`] with this `idle` is known to do nothing.
pub(super) fn idles(idle: Option<(u8, u8)>, kinds: &[Kind]) -> bool {
    idle.is_some_and(|(x, y)| [x, y].iter().any(|&r| matches!(kinds.get(r as usize), Some(Kind::Num | Kind::Int))))
}

fn undecided(idle: (u8, u8), kinds: &[Kind]) -> bool {
    [idle.0, idle.1].iter().any(|&r| kinds.get(r as usize) == Some(&Kind::Undef))
}

/// Register writes of an instruction with their kinds, given the current kinds.
fn writes<L: Lang>(
    p: &Frozen<L>,
    pc: usize,
    insn: &Insn,
    spec: &JitSpec,
    kinds: &[Kind],
    assume: &Assume<'_>,
    live_out: &RegSet,
    out: &mut Vec<(usize, Kind)>,
) {
    let n = kinds.len();
    let Some(op) = insn.op() else {
        match L::jit_ext(insn) {
            // Doing nothing, the registers keep what they held. While a kind that could
            // decide that is not computed yet, say nothing about them.
            ExtJit::LeafBranch { idle: Some(idle), writes: Some((first, count)), .. }
                if idles(Some(idle), kinds) || undecided(idle, kinds) =>
            {
                if idles(Some(idle), kinds) {
                    for r in first as usize..(first as usize + count as usize).min(n) {
                        out.push((r, kinds[r]));
                    }
                }
            }
            ExtJit::Call {
                writes: Some((first, count)),
                ..
            }
            | ExtJit::Leaf {
                writes: Some((first, count)),
                ..
            }
            | ExtJit::State { writes: Some((first, count)) }
            | ExtJit::LeafBranch {
                writes: Some((first, count)),
                ..
            }
            | ExtJit::LeafRead {
                writes: Some((first, count)),
                ..
            } => {
                for r in first as usize..(first as usize + count as usize).min(n) {
                    out.push((r, Kind::Boxed));
                }
            }
            ExtJit::Store { reg, .. } if (reg as usize) < n => out.push((reg as usize, Kind::Boxed)),
            ExtJit::I32 { dst, .. } | ExtJit::Own { dst, .. } | ExtJit::Known { dst, .. } if (dst as usize) < n => out.push((dst as usize, Kind::Boxed)),
            ExtJit::Int32 { dst, x, y, .. } if (dst as usize) < n => {
                let (kx, ky) = (kinds[x as usize], kinds[y as usize]);
                let k = if matches!(kx, Kind::Num | Kind::Int) || matches!(ky, Kind::Num | Kind::Int) {
                    if spec.num_ints { Kind::Int } else { Kind::Num }
                } else if kx == Kind::Undef || ky == Kind::Undef {
                    return;
                } else {
                    Kind::Boxed
                };
                out.push((dst as usize, k));
            }
            ExtJit::Int64 { dst, x, y, .. } if (dst as usize) < n => {
                let (kx, ky) = (kinds[x as usize], kinds[y as usize]);
                let k = if kx == Kind::Int && ky == Kind::Int && spec.int_tag.is_some() {
                    Kind::Int
                } else if kx == Kind::Undef || ky == Kind::Undef {
                    return;
                } else {
                    Kind::Boxed
                };
                out.push((dst as usize, k));
            }
            ExtJit::Int64K { dst, x, k, .. } if (dst as usize) < n => {
                let k = match kinds[x as usize] {
                    Kind::Undef => return,
                    Kind::Int if int_const::<L>(spec, &p.consts[k as usize]).is_some() => Kind::Int,
                    _ => Kind::Boxed,
                };
                out.push((dst as usize, k));
            }
            ExtJit::ToNum { dst, src } if (dst as usize) < n => {
                if kinds[src as usize] == Kind::Undef {
                    return;
                }
                out.push((dst as usize, Kind::Num));
            }
            ExtJit::Equal { dst, .. } if (dst as usize) < n => out.push((dst as usize, Kind::Bool)),
            ExtJit::Move { dst, src, deny, .. } if (dst as usize) < n => {
                let ks = kinds[src as usize];
                if ks == Kind::Undef {
                    return;
                }
                // An unboxed value whose tag the op accepts moves as it is.
                let keep = kind_tag::<L>(spec, ks).is_some_and(|t| deny >> t & 1 == 0);
                out.push((dst as usize, if keep { ks } else { Kind::Boxed }));
            }
            ExtJit::Clear { reg, .. } if (reg as usize) < n => out.push((reg as usize, Kind::Boxed)),
            ExtJit::Pass { reg, tags, writes: Some((first, count)) } => {
                let kr = kinds.get(reg as usize).copied().unwrap_or(Kind::Boxed);
                if kr == Kind::Undef {
                    return;
                }
                // An unboxed register whose tag passes keeps its value (and kind).
                let keep = kind_tag::<L>(spec, kr).is_some_and(|t| tags >> t & 1 != 0);
                for r in first as usize..(first as usize + count as usize).min(n) {
                    let k = match kinds[r] {
                        Kind::Undef => Kind::Boxed,
                        k if keep => k,
                        _ => Kind::Boxed,
                    };
                    out.push((r, k));
                }
            }
            _ => {}
        }
        return;
    };
    let (a, b, c) = (insn.a(), insn.b(), insn.c());
    let (widen, ints, nums) = (&*assume.widen_pcs, assume.int_pcs, assume.num_pcs);
    let speculate = assume.speculate;
    let widened = widen.binary_search(&(pc as u32)).is_ok();
    let int_fb = ints.binary_search(&(pc as u32)).is_ok();
    let num_fb = nums.binary_search(&(pc as u32)).is_ok();
    let boxed_range = |out: &mut Vec<(usize, Kind)>, lo: usize, hi: usize| {
        for r in lo..hi.min(n) {
            out.push((r, Kind::Boxed));
        }
    };
    // Registers a call leaves cleared above its results matter only where still read.
    let clobber = |out: &mut Vec<(usize, Kind)>, lo: usize| {
        for r in lo..n {
            if live_out.contains(r) {
                out.push((r, Kind::Boxed));
            }
        }
    };
    match op {
        Op::AddI32 | Op::SubI32 | Op::MulI32 | Op::DivI32 | Op::RemI32
        | Op::AddF32 | Op::SubF32 | Op::MulF32 | Op::DivF32 | Op::RemF32 => out.push((a, Kind::Boxed)),
        Op::Move => out.push((a, kinds[b])),
        Op::LoadNil => boxed_range(out, a, a + b + 1),
        Op::LoadBool | Op::Not | Op::IsKind => out.push((a, Kind::Bool)),
        Op::LoadInt => out.push((a, const_kind::<L>(spec, &L::from_int(insn.d() as i64)))),
        Op::LoadK | Op::LoadKX => {
            let k = if op == Op::LoadK { insn.du() } else { insn.aux as usize };
            out.push((a, const_kind::<L>(spec, &p.consts[k])));
        }
        Op::GetIndex | Op::GetField
            if speculate
                && !widened
                && !int_fb
                && !read_mixed(p, pc, insn)
                && match num_reader(p, pc, insn, n) {
                    Some(q) => widen.binary_search(&(q as u32)).is_err() && ints.binary_search(&(q as u32)).is_err(),
                    None => read_numbers(p, pc, insn),
                } =>
        {
            out.push((a, Kind::Num))
        }
        Op::GetUpval | Op::GetUpvalCell | Op::NewCell | Op::GetCell | Op::NewClosure | Op::GetGlobal | Op::GetIndex | Op::GetField
        | Op::Len | Op::Concat | Op::Running => out.push((a, Kind::Boxed)),
        Op::Method => boxed_range(out, a, a + 2),
        Op::Add | Op::Sub | Op::Mul | Op::Div | Op::IDiv | Op::Mod | Op::Pow | Op::AddK | Op::SubK
        | Op::MulK | Op::DivK | Op::IDivK | Op::ModK | Op::PowK | Op::Neg => {
            // An operand of a kind not known yet: decided in a later round.
            if kinds[b] == Kind::Undef || (op != Op::Neg && !is_k(op) && kinds[c] == Kind::Undef) {
                return;
            }
            let k = if arith_int(p, spec, insn, kinds, widened, int_fb, num_fb) {
                Kind::Int
            } else if arith_numeric(p, spec, insn, kinds, widened, speculate, int_fb) {
                // A direct return must box the value anyway. Let an AOT
                // callee return other types without losing its native entry
                // on a polymorphic call site. Keep intermediate values in SSA.
                if assume.aot && split_numeric::<L>(spec, insn, kinds)
                    && p.insn(pc + insn.len as usize).is_some_and(|r| r.op() == Some(Op::Return) && r.a() == a && r.b() == 2)
                {
                    Kind::Boxed
                } else {
                    Kind::Num
                }
            } else {
                Kind::Boxed
            };
            out.push((a, k));
        }
        Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge => {
            if kinds[b] == Kind::Undef || kinds[c] == Kind::Undef {
                return;
            }
            let unboxed = cmp_unboxed(spec, insn, kinds) && !widened;
            out.push((a, if unboxed { Kind::Bool } else { Kind::Boxed }));
        }
        Op::Call | Op::CallWide => {
            if c == 0 {
                boxed_range(out, a, n);
            } else {
                if op == Op::Call && c == 2 && speculate && !widened && call_numbers(p, pc, insn) {
                    out.push((a, Kind::Num));
                } else {
                    boxed_range(out, a, a + c - 1);
                }
                clobber(out, a + c - 1);
            }
        }
        Op::Varargs | Op::Yield => {
            let m = if op == Op::Varargs { b } else { c };
            if m == 0 {
                boxed_range(out, a, n);
            } else {
                boxed_range(out, a, a + m - 1);
            }
        }
        Op::ForNLoop => {
            if spec.int_tag.is_none() {
                out.push((a + 2, Kind::Num));
            } else if kinds[a] != Kind::Undef && kinds[a + 1] != Kind::Undef {
                out.push((a + 2, if int_loop(kinds, a, !widened, int_fb) { Kind::Int } else { Kind::Num }));
            }
        }
        Op::ForGenPrep => boxed_range(out, a, a + 3),
        Op::ForGenCall => {
            boxed_range(out, a + 3, a + 3 + c.max(1));
            clobber(out, a + 3 + c.max(1));
        }
        Op::ForGenLoop => out.push((a + 2, Kind::Boxed)),
        Op::IterNext => {
            out.push((a, Kind::Boxed));
            out.push((insn.b() + 1, Kind::Boxed));
            out.push((insn.c(), Kind::Boxed));
        }
        _ => {}
    }
}

/// A literal outside both numeric representations will immediately fail a
/// numeric guard. Prefer the normal language operation at its consumers,
/// including a chain of additions (commonly concatenation). This is only
/// a prediction: the generic path accepts numbers and rechecks both inputs.
/// Use the forward edges and register kills already computed for liveness.
/// Take the union at a join, since either incoming value can fail the guard.
/// No fixpoint or extra per-instruction storage is needed for a prediction.
fn predict_boxed_arithmetic<L: Lang>(
    p: &Frozen<L>,
    spec: &JitSpec,
    insns: &[(usize, Insn)],
    flows: &[(Succs, bool)],
    at: &[u32],
    use_kills: &[(RegSet, RegSet)],
    pending: &mut [RegSet],
    widen: &mut Vec<u32>,
) {
    let old = widen.len();
    let literal = |k: usize| L::num(&p.consts[k]).is_none() && int_const::<L>(spec, &p.consts[k]).is_none();
    for (k, &(pc, i)) in insns.iter().enumerate() {
        let mut boxed = std::mem::take(&mut pending[k]);
        let predict = match i.op() {
            Some(Op::LoadK) => literal(i.du()),
            Some(Op::LoadKX) => literal(i.aux as usize),
            Some(Op::Move) => boxed.contains(i.b()),
            // Even when a comparison runs through a language helper and
            // leaves a boxed result, it typically produces a boolean.
            Some(Op::LoadBool | Op::Not | Op::IsKind | Op::Eq | Op::Ne | Op::Lt | Op::Le | Op::Gt | Op::Ge | Op::Concat) => true,
            Some(op) if op == Op::Neg || ArithOp::of(op).is_some() => {
                let rhs = op != Op::Neg && if is_k(op) { literal(i.c()) } else { boxed.contains(i.c()) };
                let generic = boxed.contains(i.b()) || rhs;
                if generic {
                    widen.push(pc as u32);
                }
                generic && matches!(op, Op::Add | Op::AddK)
            }
            _ => false,
        };
        boxed = boxed.minus(&use_kills[k].1);
        if predict {
            boxed.insert(i.a());
        }
        if boxed != RegSet::default() && !flows[k].1 {
            for &succ in &flows[k].0 {
                if succ > pc {
                    let slot = &mut pending[at[succ] as usize];
                    *slot = slot.union(&boxed);
                }
            }
        }
    }
    // Both sequences are already in pc order. Only a recompile can have both.
    if old != 0 && widen.len() > old {
        widen.sort_unstable();
        widen.dedup();
    }
}

/// Entry assumptions: the registers' current values for those live at the entry that asked
/// (`header`, or pc 0), parameters by their current values, other registers live at pc 0 boxed
/// (nil), and `widen_regs` boxed, as are `widen_params` where they come in.
pub(crate) struct Assume<'a> {
    pub regs: &'a [Held],
    pub header: Option<usize>,
    /// Dynamic guard failures, extended with local arithmetic predictions.
    pub widen_pcs: &'a mut Vec<u32>,
    /// Pcs that speculate on integers (sorted).
    pub int_pcs: &'a [u32],
    /// Pcs whose integers compute as numbers (sorted; `JitSpec::num_ints`).
    pub num_pcs: &'a [u32],
    /// Registers that enter as numbers, whatever integers they hold (`JitSpec::num_ints`).
    pub num_regs: RegSet,
    pub widen_regs: RegSet,
    pub widen_params: RegSet,
    /// Registers that may hold a denied tag at a loop entry (see [`Analysis::entry_holes`]).
    pub hole_regs: RegSet,
    /// Guard operands of unknown kinds as numbers (`arith_numeric`).
    pub speculate: bool,
    /// An image has no interpreter feedback and cannot widen by recompiling.
    pub aot: bool,
    /// The code is entered where a suspended thread goes on.
    pub resumes: bool,
    /// See [`Window`].
    pub window: Option<Window>,
}

/// The registers above its parameters that hold nothing counted when a call enters the function: a
/// call that only native code knows of hands them over so, and the entry of another releases
/// `scratch`.
#[derive(Clone, Copy)]
pub(crate) struct Window {
    /// Those every call sets to nil.
    pub nil: RegSet,
    /// Those a call leaves as they are, which nothing reads before it writes them.
    pub scratch: RegSet,
}

pub(crate) fn analyze<L: Lang>(p: &Frozen<L>, spec: &JitSpec, assume: Assume<'_>) -> Result<Analysis, String> {
    let n = p.max_stack as usize;
    let mut insns: Vec<(usize, Insn)> = p.insns().collect();
    for (_, i) in &mut insns {
        // The existing 64-bit JIT already infers representations and emits
        // guards. Keep narrow ops distinct: their rounding and overflow differ.
        if let Some(op) = i.op() {
            use crate::bytecode::op::RegType;
            if matches!(op.reg_type(), Some(RegType::I64 | RegType::F64)) {
                i.word = (i.word & !0xff) | op.untyped() as u32;
            }
        }
    }
    let mut at = vec![u32::MAX; p.code.len() + 1];
    for (k, (pc, _)) in insns.iter().enumerate() {
        at[*pc] = k as u32;
    }
    let count = insns.len();
    let flows: Vec<(Succs, bool)> = insns.iter().map(|(pc, i)| flow(p, *pc, i)).collect();
    for (succ, _) in &flows {
        for &s in succ {
            if s >= p.code.len() || at[s] == u32::MAX {
                return Err(format!("branch to {s} is not an instruction"));
            }
        }
    }

    let mut headers = Vec::new();
    let mut resumes = Vec::new();
    let mut catches = Vec::new();
    // By catch: the register the exception is put in, whatever that held before.
    let mut caught: Vec<RegSet> = Vec::new();
    use super::profile::Incoming;
    let profile = L::BRANCH_FEEDBACK && !assume.aot && !p.jit.samples.is_empty();
    let mut incoming = if profile { vec![Incoming::None; count] } else { Vec::new() };
    let mut leader = vec![false; count];
    if count > 0 {
        leader[0] = true;
    }
    for (k, (pc, i)) in insns.iter().enumerate() {
        let next = pc + i.len as usize;
        let (succ, exits) = &flows[k];
        if profile {
            Incoming::observe(&mut incoming, &p.jit, *pc, *i, &at, succ);
        }
        let target = i.target(*pc);
        if i.op() == Some(Op::PushHandler) {
            let catch = target.and_then(|t| at.get(t)).copied().unwrap_or(u32::MAX) as usize;
            if catch >= count {
                return Err(format!("invalid catch target at {pc}"));
            }
            if catches.is_empty() {
                catches.resize(count, false);
                caught.resize(count, RegSet::default());
            }
            let into = RegSet::from_one(i.a() as usize);
            caught[catch] = if catches[catch] { caught[catch].intersect(&into) } else { into };
            catches[catch] = true;
        } else if i.op().is_some_and(|op| op.has(flags::BACK)) {
            if let Some(head) = target {
                // The way back of a long loop is a jump of its own, so this instruction does not say where
                // the loop starts.
                if head > *pc || insns[at[head] as usize].1.op() == Some(Op::JumpX) {
                    return Err(format!("the loop that ends at {pc} is too long"));
                }
                headers.push(LoopHeader { pc: head, back: *pc, exits: false, idle: false });
            }
        }
        let suspends = assume.resumes && i.op().map_or_else(|| L::ext_suspends(i), |op| op == Op::Yield);
        if suspends && next < p.code.len() && at[next] != u32::MAX {
            resumes.push(next);
        }
        // A jump to the next instruction still ends its block.
        let ends = suspends || *exits || succ.len() != 1 || succ.first() != Some(&next) || target.is_some();
        for &s in succ {
            if s != next || ends {
                leader[at[s] as usize] = true;
            }
        }
        if ends && next < p.code.len() && at[next] != u32::MAX {
            leader[at[next] as usize] = true;
        }
    }
    if let Some(first) = incoming.first_mut() {
        *first = Incoming::Normal;
    }
    let found = if catches.is_empty() { None } else { handler_regions(&insns, &flows, &at) };
    let (regions, handlers) = found.unzip();
    let handlers = handlers.unwrap_or_default();
    // Keep the last backedge to each header. A straight-line exit at
    // every iteration makes OSR pointless. A branch that could bypass
    // that exit means the loop remains eligible.
    headers.sort_unstable_by_key(|h| (h.pc, std::cmp::Reverse(h.back)));
    headers.dedup_by_key(|h| h.pc);
    resumes.retain(|&pc| headers.binary_search_by_key(&pc, |h| h.pc).is_err());
    for &pc in resumes.iter().filter(|_| profile) {
        incoming[at[pc] as usize] = Incoming::Normal;
    }
    let loops: Vec<_> = headers.iter().map(|h| (h.pc, h.back)).collect();
    for h in &mut headers {
        h.back = end_of((h.pc, h.back), &loops);
        let k = at[h.pc] as usize;
        for j in k..=at[h.back] as usize {
            let (succ, exits) = &flows[j];
            if *exits {
                h.exits = true;
                break;
            }
            let (pc, i) = &insns[j];
            let next = *pc + i.len as usize;
            if succ.iter().any(|&s| s != next && s > *pc && s <= h.back) {
                break;
            }
        }
        leader[k] = true;
        if profile {
            incoming[k] = Incoming::Normal;
            h.idle = p.jit.idle(&insns[k..=at[h.back] as usize]);
        }
    }

    // Native reachability from the entries.
    let mut reachable = vec![false; count];
    let entry_ks: Vec<usize> = std::iter::once(0).chain(headers.iter().map(|h| h.pc).chain(resumes.iter().copied()).map(|pc| at[pc] as usize)).collect();
    let mut work = entry_ks.clone();
    while let Some(k) = work.pop() {
        if k >= count || reachable[k] {
            continue;
        }
        reachable[k] = true;
        let (succ, exits) = &flows[k];
        if !exits {
            work.extend(succ.iter().map(|&s| at[s] as usize));
        }
    }

    // Liveness (interpreter semantics). A throw anywhere may continue at a catch pc.
    // A catch contributes to every possible throw. Its live set can
    // only grow, so accumulate each change once instead of scanning
    // every handler at every throwing instruction. A function without
    // handlers allocates no bitmap.
    let mut catch_live = RegSet::default();
    let uk: Vec<(RegSet, RegSet)> = insns.iter().map(|(_, i)| use_kill(p, i, n)).collect();
    let mut live_in = vec![RegSet::default(); count];
    if assume.speculate || !assume.int_pcs.is_empty() {
        // Forward propagation consumes each pending set, leaving this
        // buffer empty for the backwards liveness calculation.
        predict_boxed_arithmetic(p, spec, &insns, &flows, &at, &uk, &mut live_in, assume.widen_pcs);
        debug_assert!(live_in.iter().all(|s| *s == RegSet::default()));
    }
    // What the handler reads that a throw of an instruction goes on at.
    let live_thrown = |k: usize, live_in: &[RegSet], catch_live: &RegSet| {
        let i = &insns[k].1;
        match &regions {
            // Inside a handler's region any instruction may end in a throw: a native exit there
            // can resume an interpreter that throws.
            Some(h) if h[k] != NONE => {
                let h = h[k] as usize;
                live_in[h].minus(&caught[h])
            }
            None if !catches.is_empty() && i.op().is_none_or(|op| op.has(flags::SLOW) || op.has(flags::CALL)) => *catch_live,
            _ => RegSet::default(),
        }
    };
    let live_next = |k: usize, live_in: &[RegSet]| {
        flows[k].0.iter().fold(RegSet::default(), |out, &s| out.union(&live_in[at[s] as usize]))
    };
    loop {
        let mut changed = false;
        for k in (0..count).rev() {
            let (u, kill) = &uk[k];
            // An instruction that throws leaves what it would have written as it was: of what the handler
            // reads, only the register of the exception is written on the way.
            let inn = u.union(&live_next(k, &live_in).minus(kill)).union(&live_thrown(k, &live_in, &catch_live));
            if inn != live_in[k] {
                live_in[k] = inn;
                if !catches.is_empty() && catches[k] {
                    catch_live = catch_live.union(&inn.minus(&caught[k]));
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
    let live_out: Vec<RegSet> = (0..count).map(|k| live_next(k, &live_in).union(&live_thrown(k, &live_in, &catch_live))).collect();

    // Values: each register write, and each register live at an entry. Values that meet where
    // their register is live form a web; each web gets one kind.
    let all_boxed = vec![Kind::Boxed; n];
    let mut defs = vec![RegSet::default(); count];
    let mut w = Vec::new();
    for k in 0..count {
        if !reachable[k] {
            continue;
        }
        let (pc, i) = &insns[k];
        w.clear();
        writes(p, *pc, i, spec, &all_boxed, &assume, &live_out[k], &mut w);
        for &(r, _) in &w {
            if r < n {
                defs[k].insert(r);
            }
        }
    }
    let mut def_base = vec![0u32; count + 1];
    for k in 0..count {
        def_base[k + 1] = def_base[k] + defs[k].count();
    }
    let mut entry_base = Vec::with_capacity(entry_ks.len());
    let mut next_id = def_base[count];
    for &ek in &entry_ks {
        entry_base.push(next_id);
        if ek < count {
            next_id += live_in[ek].count();
        }
    }
    let def_id = |k: usize, r: usize| def_base[k] + rank(&defs[k], r);
    let entry_id = |e: usize, r: usize| entry_base[e] + rank(&live_in[entry_ks[e]], r);
    let mut webs = Webs((0..next_id).collect());
    let global = !catches.is_empty() && regions.is_none();
    if global {
        let mut first = vec![NONE; n];
        let mut tie = |webs: &mut Webs, r: usize, id: u32| {
            if first[r] == NONE {
                first[r] = id;
            } else {
                webs.union(first[r], id);
            }
        };
        for k in 0..count {
            for r in defs[k].iter() {
                tie(&mut webs, r, def_id(k, r));
            }
        }
        for (e, &ek) in entry_ks.iter().enumerate() {
            if ek < count {
                for r in live_in[ek].iter().filter(|&r| r < n) {
                    tie(&mut webs, r, entry_id(e, r));
                }
            }
        }
    }

    // The value of each live register at each block start; values meeting there are unioned.
    // They are at `st_at[k]` of `st`, `n` of them.
    let mut st: Vec<u32> = Vec::new();
    let mut st_at = vec![NONE; count];
    let mut work: Vec<usize> = Vec::new();
    let merge = |st: &mut Vec<u32>, st_at: &mut [u32], webs: &mut Webs, work: &mut Vec<usize>, ks: usize, cur: &[u32]| {
        let fresh = st_at[ks] == NONE;
        if fresh {
            st_at[ks] = st.len() as u32;
            st.resize(st.len() + n, NONE);
        }
        let slot = &mut st[st_at[ks] as usize..][..n];
        let mut changed = fresh;
        for r in live_in[ks].iter().filter(|&r| r < n) {
            let c = cur[r];
            if c == NONE {
                continue;
            }
            if slot[r] == NONE {
                slot[r] = c;
                changed = true;
            } else {
                webs.union(slot[r], c);
            }
        }
        if changed {
            work.push(ks);
        }
    };
    let mut cur = vec![NONE; n];
    for (e, &ek) in entry_ks.iter().enumerate() {
        if ek >= count {
            continue;
        }
        cur.fill(NONE);
        for r in live_in[ek].iter().filter(|&r| r < n) {
            cur[r] = entry_id(e, r);
        }
        merge(&mut st, &mut st_at, &mut webs, &mut work, ek, &cur);
    }
    // The instruction after `k` within its block, if any; else `k`'s native successors.
    let step = |k: usize| -> Result<usize, &[usize]> {
        let (succ, exits) = &flows[k];
        if *exits {
            return Err(&[]);
        }
        let next = insns[k].0 + insns[k].1.len as usize;
        if succ.len() == 1 && succ[0] == next && !leader[at[next] as usize] {
            Ok(at[next] as usize)
        } else {
            Err(succ)
        }
    };
    while let Some(lk) = work.pop() {
        cur.copy_from_slice(&st[st_at[lk] as usize..][..n]);
        let mut k = lk;
        loop {
            for r in defs[k].iter() {
                cur[r] = def_id(k, r);
            }
            match step(k) {
                Ok(nk) => k = nk,
                Err(succ) => {
                    // A register has the same value after a suspension as before it.
                    let next = insns[k].0 + insns[k].1.len as usize;
                    if let (true, Ok(at)) = (flows[k].1, resumes.binary_search(&next)) {
                        let e = 1 + headers.len() + at;
                        for r in live_in[entry_ks[e]].iter().filter(|&r| r < n && cur[r] != NONE) {
                            webs.union(cur[r], entry_id(e, r));
                        }
                    }
                    for &s in succ {
                        merge(&mut st, &mut st_at, &mut webs, &mut work, at[s] as usize, &cur);
                    }
                    break;
                }
            }
        }
    }
    // The web of each live register before each instruction, first those the instruction reads or
    // may leave as they are.
    let mut win: Vec<(u8, u32)> = Vec::with_capacity(count * 8);
    let mut win_at = vec![(0u32, 0u32, 0u32); count];
    for lk in 0..count {
        if st_at[lk] == NONE {
            continue;
        }
        cur.copy_from_slice(&st[st_at[lk] as usize..][..n]);
        let mut k = lk;
        loop {
            let first = win.len() as u32;
            let used = uk[k].0.union(&defs[k]);
            let mut list = |regs: RegSet| {
                for r in regs.iter().filter(|&r| r < n) {
                    if cur[r] != NONE {
                        win.push((r as u8, webs.find(cur[r])));
                    }
                }
                win.len() as u32
            };
            win_at[k] = (first, list(live_in[k].intersect(&used)), list(live_in[k].minus(&used)));
            for r in defs[k].iter() {
                cur[r] = def_id(k, r);
            }
            match step(k) {
                Ok(nk) => k = nk,
                Err(_) => break,
            }
        }
    }

    let read = |k: usize| &win[win_at[k].0 as usize..win_at[k].1 as usize];
    let win = |k: usize| &win[win_at[k].0 as usize..win_at[k].2 as usize];

    // Kinds: a fixpoint over every write, from the entry assumptions.
    let mix = spec.num_ints;
    let as_ints = if mix { int_wanted(p, spec, &insns).minus(&assume.num_regs) } else { RegSet::default() };
    let mut kw = vec![Kind::Undef; next_id as usize];
    for (e, &ek) in entry_ks.iter().enumerate() {
        if ek >= count {
            continue;
        }
        let assumed = e > 0 && assume.header == Some(insns[ek].0);
        // The values are the parameters only when the compile started at the entry: at a loop
        // header a parameter's register may hold anything by then.
        let params = e == 0 && assume.header.is_none();
        for r in live_in[ek].iter().filter(|&r| r < n) {
            let k = if assumed || (params && r < p.nparams as usize) {
                assume.regs.get(r).map_or(Kind::Boxed, |v| if as_ints.contains(r) && v.whole { Kind::Int } else { v.kind })
            } else if e == 0 {
                Kind::Boxed
            } else {
                continue;
            };
            let id = webs.find(entry_id(e, r)) as usize;
            kw[id] = kw[id].join(k, mix);
        }
    }
    let widen = assume.widen_regs;
    for k in 0..count {
        for r in defs[k].iter().filter(|&r| widen.contains(r)) {
            let id = webs.find(def_id(k, r)) as usize;
            kw[id] = Kind::Boxed;
        }
    }
    // A parameter the code tests for nil may be missing in a call: it enters boxed.
    let mut nil_params = assume.widen_params;
    for (_, i) in insns.iter().filter(|(_, i)| i.op() == Some(Op::JumpIfNil) && i.a() < p.nparams as usize) {
        nil_params.insert(i.a());
    }
    for (e, &ek) in entry_ks.iter().enumerate() {
        if ek < count {
            let wide = |r: usize| widen.contains(r) || (e == 0 && nil_params.contains(r));
            for r in live_in[ek].iter().filter(|&r| r < n && wide(r)) {
                let id = webs.find(entry_id(e, r)) as usize;
                kw[id] = Kind::Boxed;
            }
        }
    }
    let droot: Vec<u32> = (0..def_base[count]).map(|id| webs.find(id)).collect();
    let droot = |k: usize, j: usize| droot[def_base[k] as usize + j] as usize;
    let mut kv = vec![Kind::Undef; n];
    loop {
        let mut changed = false;
        for (k, (pc, i)) in insns.iter().enumerate() {
            if !reachable[k] {
                continue;
            }
            for &(r, id) in read(k) {
                kv[r as usize] = kw[id as usize];
            }
            w.clear();
            writes(p, *pc, i, spec, &kv, &assume, &live_out[k], &mut w);
            #[cfg(debug_assertions)]
            {
                let (mut all, mut same) = (kv.clone(), Vec::new());
                win(k).iter().for_each(|&(r, id)| all[r as usize] = kw[id as usize]);
                writes(p, *pc, i, spec, &all, &assume, &live_out[k], &mut same);
                assert_eq!(w, same, "{pc}: reads more than its registers");
            }
            for &(r, kind) in &w {
                if r < n && defs[k].contains(r) {
                    let id = droot(k, rank(&defs[k], r) as usize);
                    let j = kw[id].join(kind, mix);
                    if j != kw[id] {
                        kw[id] = j;
                        changed = true;
                    }
                }
            }
            for &(r, _) in read(k) {
                kv[r as usize] = Kind::Undef;
            }
        }
        if !changed {
            break;
        }
    }
    for k in &mut kw {
        if *k == Kind::Undef {
            *k = Kind::Boxed;
        }
    }
    // Bounds of the integer webs: arithmetic that provably stays an integer needs no check.
    let mut int_safe = vec![0u8; count];
    let mut entry_ints = Vec::new();
    let mut int_consts: Vec<(u32, u8, i64)> = Vec::new();
    if mix {
        let mut rw: Vec<Option<Range>> = vec![None; next_id as usize];
        let mut grown = vec![0u8; next_id as usize];
        // What the function is called with is unknown; a loop entry checks the bounds the
        // writes give its registers.
        if count > 0 {
            for r in live_in[0].iter().filter(|&r| r < n) {
                rw[webs.find(entry_id(0, r)) as usize] = Some(INT_FULL);
            }
        }
        let mut rv: Vec<Option<Range>> = vec![None; n];
        loop {
            let mut changed = false;
            for (k, (pc, i)) in insns.iter().enumerate() {
                if !reachable[k] {
                    continue;
                }
                for &(r, id) in read(k) {
                    kv[r as usize] = kw[id as usize];
                    rv[r as usize] = rw[id as usize];
                }
                let int_at = |r: usize| if kv[r] == Kind::Int { rv[r] } else { None };
                // `(register, bounds)` of the integer the instruction writes; `None` bounds while
                // an operand has none yet.
                let mut def: Option<(usize, Option<Range>)> = None;
                match i.op() {
                    Some(Op::Move) if kv[i.b()] == Kind::Int => def = Some((i.a(), rv[i.b()])),
                    Some(Op::LoadInt) => {
                        def = int_const::<L>(spec, &L::from_int(i.d() as i64)).map(|c| (i.a(), Some((c, c))));
                    }
                    Some(op @ (Op::LoadK | Op::LoadKX)) => {
                        let c = if op == Op::LoadK { i.du() } else { i.aux as usize };
                        def = int_const::<L>(spec, &p.consts[c]).map(|c| (i.a(), Some((c, c))));
                    }
                    Some(op @ (Op::Add | Op::Sub | Op::Mul | Op::AddK | Op::SubK | Op::MulK | Op::ModK | Op::Neg)) => {
                        let widened = assume.widen_pcs.binary_search(&(*pc as u32)).is_ok();
                        let nums = assume.num_pcs.binary_search(&(*pc as u32)).is_ok();
                        if arith_int(p, spec, i, &kv, widened, false, nums) {
                            let y = if op == Op::Neg {
                                Some((0, 0))
                            } else if is_k(op) {
                                int_const::<L>(spec, &p.consts[i.c()]).map(|c| (c, c))
                            } else {
                                rv[i.c()]
                            };
                            let bounds = rv[i.b()].zip(y).map(|(x, y)| {
                                let (lo, hi) = arith_range(op, x, y);
                                let mut safe = 0;
                                if lo >= INT_FULL.0 as i128 && hi <= INT_FULL.1 as i128 {
                                    safe |= INT_IN_RANGE;
                                }
                                let nonzero = |r: Range| r.0 > 0 || r.1 < 0;
                                let no_zero = match op {
                                    Op::Neg => nonzero(x),
                                    Op::ModK => x.0 >= 0 || spec.float_mod == Some(FloatMod::Floored),
                                    Op::Mul | Op::MulK => (x.0 >= 0 && y.0 >= 0) || (nonzero(x) && nonzero(y)),
                                    _ => true,
                                };
                                if no_zero {
                                    safe |= INT_NO_NEG_ZERO;
                                }
                                int_safe[k] = safe;
                                (lo.max(INT_FULL.0 as i128) as i64, hi.min(INT_FULL.1 as i128) as i64)
                            });
                            def = Some((i.a(), bounds));
                        }
                    }
                    Some(_) => {}
                    None => {
                        if let ExtJit::Int32 { op, dst, x, y } = L::jit_ext(i) {
                            def = Some((dst as usize, Some(int32_range(op, int_at(x as usize), int_at(y as usize)))));
                        }
                    }
                }
                for (at, r) in defs[k].iter().enumerate() {
                    let id = droot(k, at);
                    // An integer written any other way (a register an op leaves as it was).
                    let bounds = match def {
                        Some((d, b)) if d == r => b,
                        _ => (kw[id] == Kind::Int).then_some(INT_FULL),
                    };
                    if let Some(b) = bounds {
                        let j = match rw[id] {
                            None => b,
                            Some(o) => (o.0.min(b.0), o.1.max(b.1)),
                        };
                        if rw[id] != Some(j) {
                            // A web that keeps growing (a counter) takes every integer.
                            grown[id] += 1;
                            rw[id] = Some(if grown[id] > 4 { INT_FULL } else { j });
                            changed = true;
                        }
                    }
                }
                for &(r, _) in read(k) {
                    kv[r as usize] = Kind::Undef;
                    rv[r as usize] = None;
                }
            }
            if changed {
                continue;
            }
            // What an entry brings that nothing before gives bounds is any integer, also where it
            // goes from there (a counter after a yield).
            for (e, &ek) in entry_ks.iter().enumerate().filter(|&(_, &ek)| ek < count) {
                for r in live_in[ek].iter().filter(|&r| r < n) {
                    let id = webs.find(entry_id(e, r)) as usize;
                    if kw[id] == Kind::Int && rw[id].is_none() {
                        rw[id] = Some(INT_FULL);
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        for (k, (_, i)) in insns.iter().enumerate() {
            if !reachable[k] {
                continue;
            }
            let uses = op_uses(p, i, n);
            for &(r, id) in win(k) {
                if let (Kind::Int, Some((lo, hi))) = (kw[id as usize], rw[id as usize]) {
                    if lo == hi && uses.contains(r as usize) {
                        int_consts.push((k as u32, r, lo));
                    }
                }
            }
        }
        for (e, &ek) in entry_ks.iter().enumerate() {
            let mut bounds = Vec::new();
            if ek < count {
                for r in live_in[ek].iter().filter(|&r| r < n) {
                    let id = webs.find(entry_id(e, r)) as usize;
                    if kw[id] == Kind::Int {
                        bounds.push((r as u8, rw[id].unwrap_or(INT_FULL)));
                    }
                }
            }
            entry_ints.push(bounds);
        }
    }
    let mut kin = vec![[RegSet::default(); 3]; count];
    let mut kdef = vec![[RegSet::default(); 3]; count];
    if global {
        let mut reg_kind = vec![Kind::Boxed; n];
        for k in 0..count {
            for (j, r) in defs[k].iter().enumerate() {
                reg_kind[r] = kw[droot(k, j)];
            }
        }
        for (e, &ek) in entry_ks.iter().enumerate() {
            if ek < count {
                for r in live_in[ek].iter().filter(|&r| r < n) {
                    reg_kind[r] = kw[webs.find(entry_id(e, r)) as usize];
                }
            }
        }
        for k in 0..count {
            if reachable[k] {
                for (r, &kd) in reg_kind.iter().enumerate() {
                    if let Some(i) = kind_index(kd) {
                        kin[k][i].insert(r);
                    }
                }
            }
        }
    } else {
        for k in 0..count {
            for &(r, id) in win(k) {
                if let Some(i) = kind_index(kw[id as usize]) {
                    kin[k][i].insert(r as usize);
                }
            }
        }
    }
    let mut var_kinds = [RegSet::default(); 3];
    for k in 0..count {
        for (j, r) in defs[k].iter().enumerate() {
            if let Some(i) = kind_index(kw[droot(k, j)]) {
                kdef[k][i].insert(r);
            }
        }
        for i in 0..3 {
            var_kinds[i] = var_kinds[i].union(&kin[k][i]).union(&kdef[k][i]);
        }
    }

    // Slots that may hold a value with drop glue. Entries release the slots of the registers
    // unboxed later (at pc 0, only those written unboxed inside a loop; others release at the
    // write).
    let unboxed_any = var_kinds[0].union(&var_kinds[1]).union(&var_kinds[2]);
    // The spans are sorted by start. Visit their union once, including
    // the backedge instruction, even when loops overlap or nest.
    let mut loop_unboxed = RegSet::default();
    let mut loop_defs = RegSet::default();
    let mut covered = 0;
    for h in &headers {
        let start = covered.max(at[h.pc] as usize);
        let end = at[h.back] as usize + 1;
        if start < end {
            for def in &kdef[start..end] {
                loop_unboxed = loop_unboxed.union(&def[0]).union(&def[1]).union(&def[2]);
            }
            for d in &defs[start..end] {
                loop_defs = loop_defs.union(d);
            }
            covered = end;
        }
    }
    let params = RegSet::all(p.nparams as usize);
    let mut entry_drop = Vec::with_capacity(entry_ks.len());
    let mut entry_release = Vec::with_capacity(entry_ks.len());
    let mut dirty = vec![RegSet::default(); count];
    let mut seen = vec![false; count];
    let mut work: Vec<usize> = Vec::new();
    for (e, &ek) in entry_ks.iter().enumerate() {
        if ek >= count {
            entry_drop.push(RegSet::default());
            entry_release.push(RegSet::default());
            continue;
        }
        let live = live_in[ek];
        let window = assume.window.filter(|_| e == 0);
        // Without exact liveness a handler may still read a register that looks dead.
        let scratch = window.filter(|_| !global).map_or(RegSet::default(), |w| w.scratch.minus(&live));
        let empty = window.map_or(scratch, |w| scratch.union(&w.nil));
        let want = if e == 0 { loop_unboxed } else { unboxed_any };
        let drop = want.minus(&live).minus(&empty);
        let release = if global {
            RegSet::default()
        } else {
            (if e == 0 { loop_defs } else { RegSet::all(n) }).minus(&live).minus(&drop).minus(&params).minus(&empty).union(&scratch)
        };
        let guarded = kin[ek][0].union(&kin[ek][1]).union(&kin[ek][2]);
        let guarded = RegSet([
            guarded.0[0] & live.0[0],
            guarded.0[1] & live.0[1],
            guarded.0[2] & live.0[2],
            guarded.0[3] & live.0[3],
        ]);
        let d = RegSet::all(n).minus(&drop).minus(&release).minus(&guarded).minus(&empty);
        dirty[ek] = dirty[ek].union(&d);
        entry_drop.push(drop);
        entry_release.push(release);
        if !seen[ek] {
            seen[ek] = true;
        }
        work.push(ek);
    }
    while let Some(k) = work.pop() {
        let mut out = dirty[k];
        let i = &insns[k].1;
        // A call leaves the window above its results as it was (a body run in place) or nil.
        let kept = match i.op() {
            Some(Op::Call) if i.c() != 0 => i.a() + i.c() - 1,
            _ => usize::MAX,
        };
        for r in defs[k].iter() {
            if kdef[k].iter().any(|s| s.contains(r)) || trivial_write(p, i, r, &dirty[k], &kin[k]) {
                out.remove(r);
            } else if r < kept {
                out.insert(r);
            }
        }
        let (succ, exits) = &flows[k];
        if *exits {
            continue;
        }
        for &s in succ {
            let sk = at[s] as usize;
            let nd = dirty[sk].union(&out);
            if nd != dirty[sk] || !seen[sk] {
                dirty[sk] = nd;
                seen[sk] = true;
                work.push(sk);
            }
        }
    }

    let (move_init, entry_holes) = checked_moves_proven::<L>(p, &insns, &flows, &at, &reachable, &entry_ks, &defs, &live_in, &kin, &assume.hole_regs, n);

    Ok(Analysis {
        handlers,
        move_init,
        entry_holes,
        insns,
        at,
        reachable,
        leader,
        incoming,
        headers,
        resumes,
        live_in,
        kin,
        defs,
        kdef,
        dirty,
        entry_drop,
        entry_release,
        var_kinds,
        global,
        int_safe,
        entry_ints,
        int_consts,
    })
}

/// The registers `p`'s [`ExtJit::Move`]s read that check for holes, with the tags each denies.
pub(crate) fn checked_regs<L: Lang>(p: &impl Text<L>) -> impl Iterator<Item = (u8, u64)> + '_ {
    p.insns().filter(|(_, i)| i.op().is_none()).filter_map(|(_, i)| match L::jit_ext(&i) {
        ExtJit::Move { src, deny, holes: true, .. } if deny != 0 => Some((src, deny)),
        _ => None,
    })
}

/// Whether the tag of `v` is in `deny`.
pub(crate) fn denied<L: Lang>(v: &L::Value, deny: u64) -> bool {
    // SAFETY: every value starts with its tag byte (the layout contract).
    let tag = unsafe { *(v as *const L::Value as *const u8) };
    tag >= 64 || deny >> tag & 1 != 0
}

/// Forward dataflow over the native-reachable code finding the [`ExtJit::Move`]s (a language's
/// checked reads, such as a read of a `let` that may still be in its temporal dead zone) whose
/// source cannot hold a denied tag.
///
/// A register is tracked when some `Move` with `holes` and a nonzero `deny` reads it. The state is the set of
/// registers that may hold a denied tag (a hole): the tracked registers live at an entry (the
/// interpreter's frame is unknown at pc 0; a loop entry checks them, see [`Analysis::entry_holes`]),
/// a register after a `LoadK` of a constant with a denied tag, a tracked register after an
/// extension op that writes it or a read of a cell, and any register a plain move copies from one
/// of those. Any other write clears it, so a store that always runs before a read proves the read.
/// The contract with the language: only constants, cells and extension ops produce a denied tag,
/// and the last two write one only into the registers its checked moves read.
#[allow(clippy::too_many_arguments)]
fn checked_moves_proven<L: Lang>(
    p: &Frozen<L>,
    insns: &[(usize, Insn)],
    flows: &[(Succs, bool)],
    at: &[u32],
    reachable: &[bool],
    entry_ks: &[usize],
    defs: &[RegSet],
    live_in: &[RegSet],
    kin: &[[RegSet; 3]],
    hole_regs: &RegSet,
    n: usize,
) -> (Vec<bool>, Vec<Vec<(u8, u64)>>) {
    let count = insns.len();
    let mut deny = vec![0u64; n];
    let mut tracked = RegSet::default();
    for (src, d) in checked_regs(p) {
        if (src as usize) < n {
            deny[src as usize] |= d;
            tracked.insert(src as usize);
        }
    }
    let mut proven = vec![false; count];
    let mut entry_holes: Vec<Vec<(u8, u64)>> = vec![Vec::new(); entry_ks.len()];
    if tracked == RegSet::default() {
        return (proven, entry_holes);
    }
    let deny_all = deny.iter().fold(0u64, |m, d| m | d);
    let const_denied = |k: usize| -> bool {
        let Some(v) = p.consts.get(k) else { return true };
        denied::<L>(v, deny_all)
    };
    let step = |k: usize, m: &RegSet| -> RegSet {
        let i = &insns[k].1;
        let mut out = m.minus(&defs[k]);
        match i.op() {
            Some(Op::Move) => {
                out = out.minus(&RegSet::from_one(i.a()));
                if m.contains(i.b()) {
                    out.insert(i.a());
                }
            }
            Some(Op::MoveFrom) => {
                out = out.minus(&RegSet::from_one(i.a()));
                if m.contains(i.aux as usize) {
                    out.insert(i.a());
                }
            }
            Some(Op::MoveTo) => {
                let dst = i.aux as usize;
                out = out.minus(&RegSet::from_one(dst));
                if m.contains(i.a()) {
                    out.insert(dst);
                }
            }
            Some(op @ (Op::LoadK | Op::LoadKX)) => {
                let k = if op == Op::LoadK { i.du() } else { i.aux as usize };
                if const_denied(k) {
                    out.insert(i.a());
                }
            }
            Some(Op::GetCell | Op::GetUpvalCell) if tracked.contains(i.a()) => out.insert(i.a()),
            Some(_) => {}
            None => match L::jit_ext(i) {
                ExtJit::Move { .. }
                | ExtJit::Int32 { .. }
                | ExtJit::Int64 { .. }
                | ExtJit::Int64K { .. }
                | ExtJit::ToNum { .. }
                | ExtJit::Equal { .. }
                | ExtJit::Clear { .. } => {}
                _ => {
                    for r in defs[k].iter() {
                        if tracked.contains(r) {
                            out.insert(r);
                        }
                    }
                }
            },
        }
        out
    };
    let mut state: Vec<Option<RegSet>> = vec![None; count];
    let mut work: Vec<usize> = Vec::new();
    for (e, &ek) in entry_ks.iter().enumerate() {
        if ek >= count {
            continue;
        }
        let mut m = RegSet::default();
        for r in tracked.intersect(&live_in[ek]).iter() {
            if e == 0 || hole_regs.contains(r) {
                m.insert(r);
            } else if !kin[ek].iter().any(|s| s.contains(r)) {
                entry_holes[e].push((r as u8, deny[r]));
            }
        }
        state[ek] = Some(state[ek].map_or(m, |o| o.union(&m)));
        work.push(ek);
    }
    while let Some(k) = work.pop() {
        let Some(m) = state[k] else { continue };
        let (succ, exits) = &flows[k];
        if *exits {
            continue;
        }
        let out = step(k, &m);
        for &s in succ {
            let sk = at[s] as usize;
            let joined = state[sk].map_or(out, |old| old.union(&out));
            if state[sk] != Some(joined) {
                state[sk] = Some(joined);
                work.push(sk);
            }
        }
    }
    for k in 0..count {
        if !reachable[k] || insns[k].1.op().is_some() {
            continue;
        }
        if let (ExtJit::Move { src, deny: d, holes: true, .. }, Some(m)) = (L::jit_ext(&insns[k].1), state[k]) {
            proven[k] = d != 0 && !m.contains(src as usize);
        }
    }
    (proven, entry_holes)
}

/// The tag of unboxed kind `k`.
pub(crate) fn kind_tag<L: Lang>(spec: &JitSpec, k: Kind) -> Option<u8> {
    match k {
        Kind::Num => Some(spec.num_tag),
        Kind::Int if spec.num_ints => Some(spec.num_tag),
        Kind::Int => spec.int_tag,
        Kind::Bool => Some(<L::Value as VmValue>::BOOL_TAG),
        _ => None,
    }
}

/// The kind a constant loads as.
fn const_kind<L: Lang>(spec: &JitSpec, v: &L::Value) -> Kind {
    if spec.num_ints && int_const::<L>(spec, v).is_some() {
        Kind::Int
    } else if L::num(v).is_some() {
        Kind::Num
    } else if int_const::<L>(spec, v).is_some() {
        Kind::Int
    } else {
        Kind::Boxed
    }
}

/// A numeric `for` at `a` counts in integers: limit and step are integers, and so is the counter
/// (unless not yet known, during the fixpoint).
pub(crate) fn int_loop(kinds: &[Kind], a: usize, loose: bool, ints: bool) -> bool {
    // `loose` (the loop's guards have not failed): a boxed limit or step next to an integer one
    // is guarded to be an integer too. `ints` (integer feedback for the loop): both may be boxed.
    let ok = |k: Kind| k == Kind::Int || ((loose || ints) && k == Kind::Boxed);
    let (l, s) = (kinds[a], kinds[a + 1]);
    let i = kinds[a + 2];
    ok(l) && ok(s) && (l == Kind::Int || s == Kind::Int || ints) && (matches!(i, Kind::Int | Kind::Undef) || (ints && i == Kind::Boxed))
}
