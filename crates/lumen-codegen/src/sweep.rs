//! Tests in a loop of numbers that grow by the same in every iteration.
//!
//! Such a test (of an index, of how long the loop may still run) comes out differently at some point,
//! but as the number only goes one way it holds in all iterations when it does at both ends. How many
//! iterations there are is found from another such number: the one that the loop ends by.

use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::opt::const_of;
use crate::opt::induction::step;
use lumen_common::fasthash::FastMap;

/// The most that a number grows by at a time. [`MOST_TURNS`] of these are far from the ends of an I64.
const MOST_STEP: i64 = 1 << 15;
/// The most iterations.
const MOST_TURNS: i64 = 1 << 32;
/// Operations looked through for how a number grows.
const DEPTH: u32 = 6;

/// The test that ends the loop: as long as `cc` holds between `x` and `limit`, it goes on.
struct Clock {
    x: Value,
    limit: Value,
    cc: IntCC,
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
    clock: Clock,
    tests: Vec<Test>,
    /// What else those branches are on, that is the same in every iteration and has to be zero.
    zeros: Vec<Value>,
}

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

fn is_less(cc: IntCC) -> bool {
    matches!(cc, IntCC::Slt | IntCC::Sle | IntCC::Ult | IntCC::Ule)
}

/// The tests of `lp`, a loop without others inside, that both ends of a number decide. `usual` are the
/// blocks most iterations run, `changes` has the values that are not the same in all iterations.
pub(crate) fn find(func: &Function, cfg: &Cfg, lp: &Loop, usual: &[Block], rare: &[bool], changes: &[bool]) -> Option<Sweep> {
    let h = lp.header;
    let latches: Vec<Block> = lp.latches.iter().copied().filter(|b| usual.contains(b)).collect();
    let mut steps = FastMap::default();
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
            (is_less(cc) == (slope > 0) && slope.unsigned_abs().is_power_of_two()).then_some((body, Clock { x, limit, cc, slope }))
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
    (!tests.is_empty()).then_some(Sweep { clock, tests, zeros })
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

    /// Conditions that are all true when every test holds in every iteration.
    pub(crate) fn conditions(&self, front: &mut Front) -> Vec<Value> {
        let mut all = Vec::new();
        let c = &self.clock;
        let (from, limit) = (front.first(c.x), front.first(c.limit));
        let mut turns = if c.slope > 0 { front.sum(BinaryOp::Isub, limit, from) } else { front.sum(BinaryOp::Isub, from, limit) };
        if matches!(c.cc, IntCC::Slt | IntCC::Ult | IntCC::Sgt | IntCC::Ugt) {
            let one = front.int(1);
            turns = front.sum(BinaryOp::Isub, turns, one);
        }
        let most = front.int(MOST_TURNS);
        all.push(front.put(InstData::IntCmp { cc: IntCC::Ult, args: [turns, most] }));
        let by = c.slope.unsigned_abs();
        if by > 1 {
            // It may pass the limit, which must not be where the numbers start again.
            let whole = front.int(1 << 62);
            let above = if is_signed(c.cc) {
                let half = front.int(1 << 61);
                front.sum(BinaryOp::Iadd, limit, half)
            } else {
                limit
            };
            all.push(front.put(InstData::IntCmp { cc: IntCC::Ult, args: [above, whole] }));
            let n = front.int(by.trailing_zeros().into());
            turns = front.sum(BinaryOp::Ushr, turns, n);
        }
        let mut more = None;
        let mut ends: Vec<(Value, bool, bool, Value, Value)> = Vec::new();
        for t in &self.tests {
            let (within, signed) = (t.within, is_signed(t.cc));
            let known = ends.iter().find(|e| (e.0, e.1, e.2) == (t.x, within, signed)).map(|e| (e.3, e.4));
            let (from, to) = known.unwrap_or_else(|| {
                let n = if within {
                    turns
                } else {
                    // Such a test also runs in the iteration that ends the loop.
                    *more.get_or_insert_with(|| {
                        let one = front.int(1);
                        front.sum(BinaryOp::Iadd, turns, one)
                    })
                };
                let from = front.first(t.x);
                let by = front.int(t.slope);
                let far = front.sum(BinaryOp::Imul, n, by);
                let to = front.sum(BinaryOp::Iadd, from, far);
                let cc = match (signed, t.slope > 0) {
                    (true, true) => IntCC::Sge,
                    (true, false) => IntCC::Sle,
                    (false, true) => IntCC::Uge,
                    (false, false) => IntCC::Ule,
                };
                all.push(front.put(InstData::IntCmp { cc, args: [to, from] }));
                ends.push((t.x, within, signed, from, to));
                (from, to)
            });
            let end = if is_less(t.cc) == (t.slope > 0) { to } else { from };
            let limit = front.first(t.limit);
            all.push(front.put(InstData::IntCmp { cc: t.cc, args: [end, limit] }));
        }
        for &v in &self.zeros {
            let v = front.first(v);
            let zero = front.put(InstData::Iconst { ty: front.func.value_type(v), imm: 0 });
            all.push(front.put(InstData::IntCmp { cc: IntCC::Eq, args: [v, zero] }));
        }
        all
    }
}
