//! Tests in a loop of numbers that grow by the same in every iteration.
//!
//! Such a test (of an index, of how long the loop may still run) comes out differently at some point,
//! but as the number only goes one way it holds in all iterations when it does at both ends. How many
//! iterations there are is found from another such number: the one that the loop ends by. When a test does not
//! hold in all of them, how many it does hold in is found the same way (see [`Sweep::part`]).

use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::opt::const_of;
use crate::opt::induction::step;
use lumen_common::fasthash::FastMap;

/// The most that a number grows by at a time. [`MOST_TURNS`] of these are far from the ends of an I64.
const MOST_STEP: i64 = 1 << 15;
/// The most iterations.
const MOST_TURNS: i64 = 1 << 32;
/// Fewer iterations without a failing test than this are not worth it to run them apart.
const LEAST_TURNS: i64 = 16;
/// Operations looked through for how a number grows.
const DEPTH: u32 = 6;

/// The test that ends the loop: as long as `cc` holds between `x` and `limit`, it goes on, from the end of `b`
/// to `slot`.
pub(crate) struct Clock {
    pub(crate) b: Block,
    pub(crate) slot: usize,
    pub(crate) x: Value,
    pub(crate) limit: Value,
    pub(crate) cc: IntCC,
    slope: i64,
}

/// A branch of an iteration that goes on when `cc` holds between `x` and `limit`.
struct Test {
    b: Block,
    slot: usize,
    x: Value,
    limit: Value,
    cc: IntCC,
    slope: i64,
    /// It is only reached once the loop is known to go on.
    within: bool,
}

pub(crate) struct Sweep {
    pub(crate) clock: Clock,
    /// The parameters of the header that grow by the same each time, by their place, and by how much.
    pub(crate) steady: Vec<(usize, i64)>,
    /// An iteration may be begun again where the loop ends: nothing was done yet.
    pub(crate) restarts: bool,
    tests: Vec<Test>,
    /// What else those branches are on, that is the same in every iteration and has to be zero.
    zeros: Vec<Value>,
}

/// The first iterations of a loop, without the first one that a test fails in.
pub(crate) struct Part {
    /// These all hold when there are enough.
    pub(crate) conditions: Vec<Value>,
    /// What the loop is to end by instead of its limit.
    pub(crate) stop: Value,
    /// How many there are.
    pub(crate) turns: Value,
}

/// The first and the last a number is, by the number, whether the last iteration has no test of it, and whether
/// it has a sign.
type Ends = ((Value, bool, bool), (Value, Value));

struct Lines<'a> {
    func: &'a Function,
    changes: &'a [bool],
    steps: FastMap<Value, i64>,
}

impl Lines<'_> {
    /// What `v` grows by each time, if that is always the same.
    fn slope(&self, v: Value, depth: u32) -> Option<i64> {
        let v = self.func.resolve(v);
        if self.func.value_type(v) != Type::I64 {
            return None;
        }
        if !self.changes[v.index()] {
            return Some(0);
        }
        if let Some(&step) = self.steps.get(&v) {
            return Some(step);
        }
        let ValueDef::Result(i, 0) = self.func.values[v.index()].def else { return None };
        let InstData::Binary { op, args: [a, b] } = *self.func.inst(i) else { return None };
        let depth = depth.checked_sub(1)?;
        let slope = match op {
            BinaryOp::Iadd => self.slope(a, depth)? + self.slope(b, depth)?,
            BinaryOp::Isub => self.slope(a, depth)? - self.slope(b, depth)?,
            BinaryOp::Ishl => self.slope(a, depth)? << const_of(self.func, b).filter(|&n| n < 16)?,
            BinaryOp::Imul => {
                let (x, n) = match (const_of(self.func, a), const_of(self.func, b)) {
                    (_, Some(n)) => (a, n),
                    (Some(n), _) => (b, n),
                    _ => return None,
                };
                self.slope(x, depth)?.checked_mul(n as i64)?
            }
            _ => return None,
        };
        (slope.abs() <= MOST_STEP).then_some(slope)
    }

    /// The number that changes in the condition of the branch `b` ends in, what it is compared with,
    /// what holds when the branch goes to `slot`, and how it grows.
    fn test(&self, b: Block, slot: usize) -> Option<(Value, Value, IntCC, i64)> {
        self.compare(self.cond(b)?, slot == 0)
    }

    fn cond(&self, b: Block) -> Option<Value> {
        let InstData::Brif { cond, .. } = self.func.inst(self.func.terminator(b)?) else { return None };
        Some(self.func.resolve(*cond))
    }

    /// [`Lines::test`] for the comparison `v`, which comes out as `holds`.
    fn compare(&self, v: Value, holds: bool) -> Option<(Value, Value, IntCC, i64)> {
        let ValueDef::Result(i, 0) = self.func.values[v.index()].def else { return None };
        let InstData::IntCmp { cc, args: [x, y] } = *self.func.inst(i) else { return None };
        let cc = if holds { cc } else { cc.inverse() };
        if matches!(cc, IntCC::Eq | IntCC::Ne) {
            return None;
        }
        match (self.slope(x, DEPTH)?, self.slope(y, DEPTH)?) {
            (0, 0) => None,
            (slope, 0) => Some((x, y, cc, slope)),
            (0, slope) => Some((y, x, cc.swap(), slope)),
            _ => None,
        }
    }

    /// Whether the branch `b` ends in goes to `slot` in every iteration when what is found does: the numbers
    /// that change, into `tests`, and what does not, into `zeros`. Its condition may be any of several.
    fn all_of(&self, b: Block, slot: usize, within: bool, tests: &mut Vec<Test>, zeros: &mut Vec<Value>) -> Option<()> {
        let (mut todo, mut found, mut same) = (vec![self.cond(b)?], Vec::new(), Vec::new());
        while let Some(v) = todo.pop() {
            if let Some((x, limit, cc, slope)) = self.compare(v, slot == 0) {
                found.push(Test { b, slot, x, limit, cc, slope, within });
                continue;
            }
            if slot == 0 {
                return None;
            }
            if !self.changes[v.index()] {
                same.push(v);
                continue;
            }
            let ValueDef::Result(i, 0) = self.func.values[v.index()].def else { return None };
            let InstData::Binary { op: BinaryOp::Bor, args } = *self.func.inst(i) else { return None };
            todo.extend(args.map(|a| self.func.resolve(a)));
        }
        if !found.is_empty() {
            tests.append(&mut found);
            zeros.append(&mut same);
        }
        Some(())
    }
}

fn is_signed(cc: IntCC) -> bool {
    matches!(cc, IntCC::Slt | IntCC::Sle | IntCC::Sgt | IntCC::Sge)
}

fn is_strict(cc: IntCC) -> bool {
    matches!(cc, IntCC::Slt | IntCC::Ult | IntCC::Sgt | IntCC::Ugt)
}

fn is_less(cc: IntCC) -> bool {
    matches!(cc, IntCC::Slt | IntCC::Sle | IntCC::Ult | IntCC::Ule)
}

/// The tests of `lp`, a loop without others inside, that both ends of a number decide. `usual` are the
/// blocks most iterations run, `changes` has the values that are not the same in all iterations.
pub(crate) fn find(func: &Function, cfg: &Cfg, lp: &Loop, usual: &[Block], rare: &[bool], changes: &[bool]) -> Option<Sweep> {
    let h = lp.header;
    let latches: Vec<Block> = lp.latches.iter().copied().filter(|b| usual.contains(b)).collect();
    let mut steps = FastMap::default();
    let mut steady = Vec::new();
    for (k, &p) in func.blocks[h.index()].params.iter().enumerate() {
        if func.value_type(p) != Type::I64 {
            continue;
        }
        let mut by: Option<i64> = None;
        let same = latches.iter().all(|&b| {
            let Some(t) = func.terminator(b) else { return false };
            func.inst(t).successors().iter().filter(|c| c.block == h).all(|c| {
                let next = func.resolve(c.args[k]);
                let n = if next == p { Some(0) } else { step(func, p, next).map(|n| n as i64) };
                n.is_some_and(|n| n.abs() <= MOST_STEP && *by.get_or_insert(n) == n)
            })
        });
        if let Some(by) = by.filter(|_| same) {
            steps.insert(p, by);
            steady.push((k, by));
        }
    }
    let lines = Lines { func, changes, steps };
    let seldom = |b: Block| func.blocks[b.index()].cold || rare[b.index()];
    let ways = |b: Block| match func.terminator(b).map(|t| func.inst(t)) {
        Some(InstData::Brif { then, else_, .. }) if then.block != else_.block => Some([then.block, else_.block]),
        _ => None,
    };
    let (body, clock) = usual.iter().find_map(|&b| {
        let to = ways(b)?;
        (0..2).find_map(|slot| {
            let body = to[slot];
            let ends = !seldom(to[1 - slot])
                && usual.contains(&body)
                && cfg.preds[body.index()] == [b]
                && latches.iter().all(|&l| cfg.dominates(body, l));
            let (x, limit, cc, slope) = lines.test(b, slot).filter(|_| ends)?;
            (is_less(cc) == (slope > 0) && slope.unsigned_abs().is_power_of_two()).then_some((body, Clock { b, slot, x, limit, cc, slope }))
        })
    })?;
    let (mut tests, mut zeros) = (Vec::new(), Vec::new());
    for &b in usual {
        let Some(to) = ways(b) else { continue };
        if let Some(slot) = (0..2).find(|&s| seldom(to[1 - s]) && usual.contains(&to[s])) {
            // One that depends on anything else stays.
            let _ = lines.all_of(b, slot, cfg.dominates(body, b), &mut tests, &mut zeros);
        }
    }
    if tests.is_empty() {
        return None;
    }
    let again = |i: Inst| {
        let data = func.inst(i);
        data.is_pure() || data.is_terminator() || matches!(data, InstData::Load { .. })
    };
    let restarts = usual.iter().filter(|&&b| !cfg.dominates(body, b)).all(|b| func.blocks[b.index()].insts.iter().all(|&i| again(i)));
    Some(Sweep { clock, steady, restarts, tests, zeros })
}

/// Code in front of a loop, at the end of the block `door`.
pub(crate) struct Front<'a> {
    func: &'a mut Function,
    door: Block,
    made: &'a [bool],
    /// What values of the loop are in its first iteration.
    first: &'a mut FastMap<Value, Value>,
}

impl<'a> Front<'a> {
    /// The parameters of the header `h` are `args` there; `made` has the values that are made in the loop.
    /// `first` has what code before `door` found of the first iteration already, and keeps what this finds.
    pub(crate) fn new(func: &'a mut Function, door: Block, h: Block, args: &[Value], made: &'a [bool], first: &'a mut FastMap<Value, Value>) -> Self {
        first.extend(func.blocks[h.index()].params.iter().copied().zip(args.iter().copied()));
        Front { func, door, made, first }
    }

    fn put(&mut self, data: InstData) -> Value {
        let i = self.func.make_inst(data);
        self.func.blocks[self.door.index()].insts.push(i);
        self.func.results(i)[0]
    }

    fn int(&mut self, imm: i64) -> Value {
        self.put(InstData::Iconst { ty: Type::I64, imm })
    }

    fn sum(&mut self, op: BinaryOp, a: Value, b: Value) -> Value {
        self.put(InstData::Binary { op, args: [a, b] })
    }

    /// What `v` is in the first iteration, which is computed from the parameters of the header and from
    /// what is made before the loop.
    pub(crate) fn first(&mut self, v: Value) -> Value {
        let v = self.func.resolve(v);
        if !self.made.get(v.index()).is_some_and(|&made| made) {
            return v;
        }
        if let Some(&known) = self.first.get(&v) {
            return known;
        }
        let ValueDef::Result(i, 0) = self.func.values[v.index()].def else { unreachable!("computed from what is known") };
        let mut data = self.func.inst(i).clone();
        data.map_args(|a| self.first(a));
        let made = self.put(data);
        self.first.insert(v, made);
        made
    }
}

impl Sweep {
    pub(crate) fn len(&self) -> usize {
        self.tests.iter().enumerate().filter(|(k, t)| self.tests[..*k].iter().all(|o| o.b != t.b)).count()
    }

    /// Where the branch that `b` ends in always goes, if it is one of the tests.
    pub(crate) fn way(&self, b: Block) -> Option<usize> {
        self.tests.iter().find(|t| t.b == b).map(|t| t.slot)
    }

    /// How many iterations go on after the first, if all of the conditions that this adds to `all` hold.
    fn turns(&self, front: &mut Front, all: &mut Vec<Value>) -> Value {
        let c = &self.clock;
        let (from, limit) = (front.first(c.x), front.first(c.limit));
        let mut turns = if c.slope > 0 { front.sum(BinaryOp::Isub, limit, from) } else { front.sum(BinaryOp::Isub, from, limit) };
        if is_strict(c.cc) {
            let one = front.int(1);
            turns = front.sum(BinaryOp::Isub, turns, one);
        }
        let most = front.int(MOST_TURNS);
        all.push(front.put(InstData::IntCmp { cc: IntCC::Ult, args: [turns, most] }));
        let by = c.slope.unsigned_abs();
        let past = by as i64 - i64::from(is_strict(c.cc));
        if past != 0 {
            // It passes the limit by so much, which must not be where the numbers start again.
            let (cc, end) = match (is_signed(c.cc), c.slope > 0) {
                (true, true) => (IntCC::Sle, i64::MAX - past),
                (true, false) => (IntCC::Sge, i64::MIN + past),
                (false, true) => (IntCC::Ule, -1 - past),
                (false, false) => (IntCC::Uge, past),
            };
            let end = front.int(end);
            all.push(front.put(InstData::IntCmp { cc, args: [limit, end] }));
        }
        if by > 1 {
            let n = front.int(by.trailing_zeros().into());
            turns = front.sum(BinaryOp::Ushr, turns, n);
        }
        turns
    }

    /// What the number `t` is of is at first and in the last iteration that has the test, after `turns` more that go
    /// on; `all` gets the condition that it gets there without wrapping around. `known`: what was found before.
    fn ends(front: &mut Front, t: &Test, turns: Value, known: &mut Vec<Ends>, all: &mut Vec<Value>) -> (Value, Value) {
        let of = (t.x, t.within, is_signed(t.cc));
        if let Some(e) = known.iter().find(|e| e.0 == of) {
            return e.1;
        }
        let mut n = turns;
        if !t.within {
            // Such a test also runs in the iteration that ends the loop.
            let one = front.int(1);
            n = front.sum(BinaryOp::Iadd, turns, one);
        }
        let from = front.first(t.x);
        let by = front.int(t.slope);
        let far = front.sum(BinaryOp::Imul, n, by);
        let to = front.sum(BinaryOp::Iadd, from, far);
        let cc = match (is_signed(t.cc), t.slope > 0) {
            (true, true) => IntCC::Sge,
            (true, false) => IntCC::Sle,
            (false, true) => IntCC::Uge,
            (false, false) => IntCC::Ule,
        };
        all.push(front.put(InstData::IntCmp { cc, args: [to, from] }));
        known.push((of, (from, to)));
        (from, to)
    }

    /// Whether nothing else the branches are on is set.
    fn no_others(&self, front: &mut Front, all: &mut Vec<Value>) {
        for &v in &self.zeros {
            let v = front.first(v);
            let zero = front.put(InstData::Iconst { ty: front.func.value_type(v), imm: 0 });
            all.push(front.put(InstData::IntCmp { cc: IntCC::Eq, args: [v, zero] }));
        }
    }

    /// The iterations up to the first one that a test fails in, for when [`Sweep::conditions`] do not all hold.
    pub(crate) fn part(&self, front: &mut Front) -> Part {
        let mut all = Vec::new();
        let whole = self.turns(front, &mut all);
        let (mut turns, mut known) = (whole, Vec::new());
        for t in &self.tests {
            let (from, limit) = (front.first(t.x), front.first(t.limit));
            all.push(front.put(InstData::IntCmp { cc: t.cc, args: [from, limit] }));
            if is_less(t.cc) != (t.slope > 0) {
                // It holds from then on.
                Self::ends(front, t, whole, &mut known, &mut all);
                continue;
            }
            let mut n = if is_less(t.cc) { front.sum(BinaryOp::Isub, limit, from) } else { front.sum(BinaryOp::Isub, from, limit) };
            let one = front.int(1);
            if is_strict(t.cc) {
                n = front.sum(BinaryOp::Isub, n, one);
            }
            let by = t.slope.unsigned_abs();
            if by.is_power_of_two() {
                let by = front.int(by.trailing_zeros().into());
                n = front.sum(BinaryOp::Ushr, n, by);
            } else {
                let by = front.int(by as i64);
                n = front.sum(BinaryOp::Udiv, n, by);
            }
            // The iteration where the loop is to end runs the tests in front of the one that ends it.
            if t.within {
                n = front.sum(BinaryOp::Iadd, n, one);
            }
            let less = front.put(InstData::IntCmp { cc: IntCC::Ult, args: [n, turns] });
            turns = front.put(InstData::Select { cond: less, if_true: n, if_false: turns });
        }
        self.no_others(front, &mut all);
        let least = front.int(LEAST_TURNS);
        all.push(front.put(InstData::IntCmp { cc: IntCC::Uge, args: [turns, least] }));
        let c = &self.clock;
        let (from, limit, by) = (front.first(c.x), front.first(c.limit), front.int(c.slope));
        let far = front.sum(BinaryOp::Imul, turns, by);
        let mut stop = front.sum(BinaryOp::Iadd, from, far);
        if !is_strict(c.cc) {
            let one = front.int(c.slope.signum());
            stop = front.sum(BinaryOp::Isub, stop, one);
        }
        // Never beyond the limit, which this tells others.
        let sooner = match c.cc {
            IntCC::Sle => IntCC::Slt,
            IntCC::Ule => IntCC::Ult,
            IntCC::Sge => IntCC::Sgt,
            IntCC::Uge => IntCC::Ugt,
            cc => cc,
        };
        let sooner = front.put(InstData::IntCmp { cc: sooner, args: [stop, limit] });
        let stop = front.put(InstData::Select { cond: sooner, if_true: stop, if_false: limit });
        Part { conditions: all, stop, turns }
    }

    /// Conditions that are all true when every test holds in every iteration.
    pub(crate) fn conditions(&self, front: &mut Front) -> Vec<Value> {
        let mut all = Vec::new();
        let turns = self.turns(front, &mut all);
        let mut known = Vec::new();
        for t in &self.tests {
            let (from, to) = Self::ends(front, t, turns, &mut known, &mut all);
            let end = if is_less(t.cc) == (t.slope > 0) { to } else { from };
            let limit = front.first(t.limit);
            all.push(front.put(InstData::IntCmp { cc: t.cc, args: [end, limit] }));
        }
        self.no_others(front, &mut all);
        all
    }
}
