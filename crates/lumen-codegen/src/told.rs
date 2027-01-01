//! What the branches that lead to a block of a loop tell of the values that do not change in it.
//!
//! A `stable` load (see `MemFlags`) runs ahead of a loop under the unchanging conditions that lead
//! to it; a branch on what does change is no reason to stay. A condition may be out of sight, though.
//! The dispatcher of a loop inside passes on whether its checks held in block parameters, which are
//! zero where the checks were not reached: those change when that does. A test of one tells by which
//! ways it can have got its value, and what led there. Conditions that may be so without being named
//! are *veiled*: a load off what one of them is about cannot do without the branches.

use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::opt::const_of;
use crate::opt::memory::base_offset;
use lumen_common::fasthash::FastMap;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// Conditions that decide branches, with the successor slot they choose: 0 when not zero, 1 when
/// zero.
pub(crate) type Way = Vec<(Value, usize)>;

/// Ways into a block that are looked at, at most.
pub(crate) const MAX_WAYS: usize = 8;

/// Values looked at for what one branch tells, or for what a condition is about, at most.
const MAX_PARTS: usize = 128;

/// Blocks looked at for veiled conditions in one loop, at most.
const MAX_LOOKS: usize = 20_000;

/// When a block is come to: all of the conditions choose its way, and what one of the ways of each
/// of the merges is taken under holds.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct When {
    pub all: Way,
    pub merges: Vec<Rc<Vec<When>>>,
}

impl When {
    pub fn is_empty(&self) -> bool {
        self.all.is_empty() && self.merges.is_empty()
    }

    pub fn each_value(&self, f: &mut impl FnMut(Value)) {
        self.all.iter().for_each(|&(v, _)| f(v));
        self.merges.iter().flat_map(|ways| ways.iter()).for_each(|way| way.each_value(f));
    }
}

/// A condition that does not change and may be needed as well.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Veil {
    It(Value),
    /// Those that decide by which way the block at a position is come to.
    Ways(usize),
    /// Those of branches on that which can also lead past it.
    Past(usize),
    Any,
}

/// What is known on a way.
#[derive(Clone, Default)]
pub(crate) struct Told {
    pub way: Way,
    /// Those that the block it comes from, or the one above where ways meet, does not have yet.
    veils: Vec<Veil>,
}

impl Told {
    fn add(&mut self, cond: Value, slot: usize) {
        if !self.way.contains(&(cond, slot)) {
            self.way.push((cond, slot));
        }
    }

    fn veil(&mut self, veil: Veil) {
        if !self.veils.contains(&veil) {
            self.veils.push(veil);
        }
    }
}

/// The conditions that all of `ways` have.
fn shared<'a>(ways: impl IntoIterator<Item = &'a Told>) -> Way {
    let mut ways = ways.into_iter();
    let mut way = ways.next().map(|t| t.way.clone()).unwrap_or_default();
    ways.for_each(|t| way.retain(|c| t.way.contains(c)));
    way
}

/// For each block in loop order, its incoming edges from earlier blocks.
/// Keep the successor slot, including parallel edges with different arguments.
pub(crate) type Incoming = crate::cfg::Adj<(usize, usize)>;

/// Append one row and visit each contributing predecessor once.
pub(crate) fn add_incoming(
    into: &mut Incoming, func: &Function, cfg: &Cfg, b: Block, pos: &[usize], fold: &[Option<usize>],
    mut reached: impl FnMut(usize),
) {
    let k = into.rows();
    into.push_row(|ways| {
        for &p in &cfg.preds[b.index()] {
            let at = pos[p.index()];
            if at >= k {
                continue;
            }
            let t = func.terminator(p).expect("a predecessor ends in a branch");
            let before = ways.len();
            for (s, c) in func.inst(t).successors().iter().enumerate() {
                if c.block == b && fold[p.index()].is_none_or(|f| f == s) {
                    ways.push((at, s));
                }
            }
            if ways.len() != before {
                reached(at);
            }
        }
    });
}

/// The blocks of a loop that were looked at so far, by position in loop order.
pub(crate) struct Ways<'a> {
    pub func: &'a Function,
    pub cfg: &'a Cfg,
    pub order: &'a [Block],
    /// Positions by block, `usize::MAX` for those not in `order`.
    pub pos: &'a [usize],
    pub idom: &'a [usize],
    /// The ways into each: the position they come from, and the successor slot there.
    pub into: &'a Incoming,
    /// The successor slot a branch always takes, by block.
    pub fold: &'a [Option<usize>],
    /// Values that a parameter always equals.
    pub rep: &'a FastMap<Value, Value>,
    pub steady: &'a dyn Fn(Value) -> bool,
    /// Whether the memory that a load of the loop reads does not change in it.
    pub kept: &'a dyn Fn(Inst) -> bool,
    /// Whether a block starts a loop inside.
    pub heads: &'a dyn Fn(Block) -> bool,
    pub at: &'a [Told],
    /// What is told on each of several ways into a block with parameters, unless there are too many.
    pub along: &'a [Vec<Told>],
    pub found: &'a Found,
}

/// The conditions behind a veil, and what they are about; `None` when that may be anything.
type Known = Rc<Option<Vec<Value>>>;

/// What was found out about veils.
#[derive(Default)]
pub(crate) struct Found {
    looks: Cell<usize>,
    behind: RefCell<FastMap<Veil, Known>>,
    subjects: RefCell<FastMap<Value, Known>>,
    /// What each way into a block is taken under, where the conditions behind [`Veil::Past`] are all
    /// named by that.
    merges: RefCell<FastMap<usize, Option<Rc<Vec<When>>>>>,
}

/// Let `f` look at the blocks of `lp`, whose branches may all go either way.
pub(crate) fn in_loop<R>(
    func: &Function, cfg: &Cfg, lp: &Loop, steady: &dyn Fn(Value) -> bool, kept: &dyn Fn(Inst) -> bool, f: impl FnOnce(&Ways) -> R,
) -> R {
    let mut pos = vec![usize::MAX; func.blocks.len()];
    let mut inside = vec![false; func.blocks.len()];
    lp.blocks.iter().for_each(|b| inside[b.index()] = true);
    let heads = |b: Block| cfg.preds[b.index()].iter().any(|&p| inside[p.index()] && cfg.rpo_index[p.index()] >= cfg.rpo_index[b.index()]);
    let (fold, rep, found) = (vec![None; func.blocks.len()], FastMap::default(), Found::default());
    let (mut idom, mut into) = (Vec::with_capacity(lp.blocks.len()), Incoming::ordered(lp.blocks.len()));
    let (mut at, mut along): (Vec<Told>, Vec<Vec<Told>>) = (Vec::new(), Vec::new());
    macro_rules! ways {
        () => {
            Ways {
                func, cfg, order: &lp.blocks, pos: &pos, idom: &idom, into: &into, fold: &fold, rep: &rep, steady, kept, heads: &heads,
                at: &at, along: &along, found: &found,
            }
        };
    }
    for (k, &b) in lp.blocks.iter().enumerate() {
        idom.push(cfg.idom[b.index()].map_or(0, |d| pos[d.index()]).min(k));
        add_incoming(&mut into, func, cfg, b, &pos, &fold, |_| {});
        pos[b.index()] = k;
        let (here, ways) = ways!().enter(k);
        at.push(here);
        along.push(ways);
    }
    f(&ways!())
}

/// The values a parameter that changes can have.
enum Passed<'a> {
    /// Those of another iteration.
    Own,
    /// By the ways into the block at a position; without ways when there are too many.
    By(usize, Vec<(Value, &'a Told)>),
}

impl<'a> Ways<'a> {
    fn value(&self, v: Value) -> Value {
        let v = self.func.resolve(v);
        self.rep.get(&v).copied().unwrap_or(v)
    }

    fn constant(&self, v: Value) -> Option<u64> {
        const_of(self.func, self.value(v))
    }

    fn branch(&self, k: usize) -> &'a InstData {
        self.func.inst(self.func.terminator(self.order[k]).expect("a loop block ends in a branch"))
    }

    /// What is told at the block at `k`, the next one to look at, and on each of the ways into it when
    /// what they pass is worth telling apart.
    pub fn enter(&self, k: usize) -> (Told, Vec<Told>) {
        let ways = &self.into[k];
        if k == 0 {
            return Default::default();
        }
        // Most blocks have just one predecessor. Its facts already are
        // the facts of the block, so do not allocate a row or copy them.
        if let &[(p, slot)] = ways {
            return (self.along(p, slot), Vec::new());
        }
        let along: Vec<Told> = if ways.len() <= MAX_WAYS { ways.iter().map(|&(p, s)| self.along(p, s)).collect() } else { Vec::new() };
        let way = if along.is_empty() { self.at[self.idom[k]].way.clone() } else { shared(&along) };
        let passes = !self.func.blocks[self.order[k].index()].params.is_empty();
        (Told { way, veils: vec![Veil::Past(k)] }, if passes { along } else { Vec::new() })
    }

    /// What the way from the block at `k` through its successor `slot` tells.
    fn along(&self, k: usize, slot: usize) -> Told {
        let mut told = Told { way: self.at[k].way.clone(), veils: Vec::new() };
        if self.fold[self.order[k].index()].is_none() {
            let left = Cell::new(MAX_PARTS);
            match *self.branch(k) {
                InstData::Brif { cond, .. } => self.learn(cond, slot, &mut told, &left),
                InstData::BrTable { index, .. } => self.may_tell(index, &mut told, &left),
                _ => {}
            }
        }
        told
    }

    /// Add what a branch on `cond` going to successor `slot` tells: the condition itself when it does
    /// not change, or those of its parts that hold then.
    fn learn(&self, cond: Value, slot: usize, told: &mut Told, left: &Cell<usize>) {
        let mut first = Some((cond, slot));
        let mut work = Vec::new();
        while let Some((v, slot)) = first.take().or_else(|| work.pop()) {
            let v = self.value(v);
            if const_of(self.func, v).is_some() {
                continue;
            }
            if (self.steady)(v) {
                told.add(v, slot);
                continue;
            }
            if left.replace(left.get().saturating_sub(1)) == 0 {
                told.veil(Veil::Any);
                return;
            }
            let can = |v: Value| self.constant(v).is_none_or(|c| (c != 0) == (slot == 0));
            let ValueDef::Result(i, _) = self.func.values[v.index()].def else {
                let Passed::By(k, mut ways) = self.passed(v) else { continue };
                let all = ways.len();
                ways.retain(|w| can(w.0));
                match ways[..] {
                    [(a, way)] => {
                        way.way.iter().for_each(|&(c, s)| told.add(c, s));
                        self.veils_on(k, way, told);
                        work.push((a, slot));
                    }
                    _ => {
                        if ways.len() != all || all == 0 {
                            shared(ways.iter().map(|w| w.1)).into_iter().for_each(|(c, s)| told.add(c, s));
                            told.veil(Veil::Ways(k));
                        }
                        ways.iter().for_each(|&(a, _)| self.may(a, slot, told, left));
                    }
                }
                continue;
            };
            match *self.func.inst(i) {
                InstData::Binary { op: BinaryOp::Band, args: [a, b] } if slot == 0 => work.extend([(b, 0), (a, 0)]),
                InstData::Binary { op: BinaryOp::Bor, args: [a, b] } if slot == 1 => work.extend([(b, 1), (a, 1)]),
                InstData::Binary { op: BinaryOp::Band | BinaryOp::Bor, args } => {
                    args.iter().for_each(|&a| self.may(a, slot, told, left));
                }
                InstData::IntCmp { cc: cc @ (IntCC::Ne | IntCC::Eq), args: [a, z] } if self.constant(z) == Some(0) => {
                    work.push((a, if cc == IntCC::Ne { slot } else { 1 - slot }));
                }
                InstData::Select { cond, if_true, if_false } => match (can(if_true), can(if_false)) {
                    (true, false) => work.extend([(if_true, slot), (cond, 0)]),
                    (false, true) => work.extend([(if_false, slot), (cond, 1)]),
                    _ => [if_true, if_false].iter().for_each(|&a| self.may(a, slot, told, left)),
                },
                _ => self.may_tell(v, told, left),
            }
        }
    }

    /// Add what may lead along `way`, one of those into the block at `k`.
    fn veils_on(&self, k: usize, way: &Told, told: &mut Told) {
        way.veils.iter().for_each(|&v| told.veil(v));
        let Some(n) = self.along[k].iter().position(|t| std::ptr::eq(t, way)) else { return };
        let mut x = self.into[k][n].0;
        while x > self.idom[k] {
            self.at[x].veils.iter().for_each(|&v| told.veil(v));
            x = self.idom[x];
        }
    }

    /// What [`Self::learn`] says may be so.
    fn may(&self, v: Value, slot: usize, told: &mut Told, left: &Cell<usize>) {
        let mut one = Told::default();
        self.learn(v, slot, &mut one, left);
        one.way.into_iter().for_each(|(c, _)| told.veil(Veil::It(c)));
        one.veils.into_iter().for_each(|v| told.veil(v));
    }

    /// What a test of `v` may tell that is computed from other than conditions: what it is, when nothing
    /// it is made of changes, and by which way a parameter got its value that is a constant by some.
    fn may_tell(&self, v: Value, told: &mut Told, left: &Cell<usize>) {
        let mut work = vec![v];
        let mut seen: Vec<Value> = Vec::new();
        while let Some(v) = work.pop() {
            let v = self.value(v);
            if const_of(self.func, v).is_some() || (self.steady)(v) || seen.contains(&v) {
                continue;
            }
            seen.push(v);
            if left.replace(left.get().saturating_sub(1)) == 0 {
                told.veil(Veil::Any);
                return;
            }
            if self.still(v, 4) {
                told.veil(Veil::It(v));
                continue;
            }
            match self.func.values[v.index()].def {
                ValueDef::Result(i, _) if self.func.inst(i).is_pure() => self.func.inst(i).for_each_arg(|a| work.push(a)),
                ValueDef::Param(..) => {
                    let Passed::By(k, ways) = self.passed(v) else { continue };
                    if ways.is_empty() || ways.iter().any(|w| self.constant(w.0).is_some()) {
                        told.veil(Veil::Ways(k));
                    }
                    work.extend(ways.iter().map(|w| w.0));
                }
                _ => {}
            }
        }
    }

    /// Whether `v` is the same in every iteration though it is not known to be: it is not computed ahead.
    fn still(&self, v: Value, deep: usize) -> bool {
        let v = self.value(v);
        if const_of(self.func, v).is_some() || (self.steady)(v) {
            return true;
        }
        let ValueDef::Result(i, _) = self.func.values[v.index()].def else { return false };
        let data = self.func.inst(i);
        if deep == 0 || !(data.is_pure() || matches!(data, InstData::Load { .. }) && (self.kept)(i)) {
            return false;
        }
        let mut all = true;
        data.for_each_arg(|a| all &= self.still(a, deep - 1));
        all
    }

    fn passed(&self, v: Value) -> Passed<'a> {
        let ValueDef::Param(b, n) = self.func.values[v.index()].def else { return Passed::Own };
        let k = self.pos[b.index()];
        if k == 0 || k >= self.into.rows() || (self.heads)(b) {
            return Passed::Own;
        }
        let along = if self.into[k].len() == 1 { std::slice::from_ref(&self.at[k]) } else { &self.along[k] };
        let given = |&(p, s): &(usize, usize)| self.value(self.branch(p).successors()[s].args[n as usize]);
        Passed::By(k, self.into[k].iter().map(given).zip(along).collect())
    }

    /// Whether a load at `addr` in `b` needs no condition that does not change.
    pub fn always(&self, b: Block, addr: Value) -> bool {
        let k = self.pos[b.index()];
        let mut merges = Vec::new();
        self.at[k].way.is_empty() && !self.needs_more(k, addr, &mut merges) && merges.is_empty()
    }

    /// When the block at `k` is come to, by which way into those at `merges` as well.
    pub fn when(&self, k: usize, merges: &[usize]) -> When {
        let mut when = When { all: self.at[k].way.clone(), merges: Vec::new() };
        let mut x = k;
        while x != 0 {
            if merges.contains(&x) {
                when.merges.extend(self.merge(x));
            }
            x = self.idom[x];
        }
        when
    }

    /// What each way into the block at `k` is taken under, from the block above on where they meet. `None`
    /// when that is not all named.
    fn merge(&self, k: usize) -> Option<Rc<Vec<When>>> {
        if let Some(known) = self.found.merges.borrow().get(&k) {
            return known.clone();
        }
        let above = self.idom[k];
        let ways = &self.into[k];
        let way = |&(p, s): &(usize, usize)| {
            let told = self.along(p, s);
            let given = &self.at[above].way;
            let mut when = When { all: told.way.into_iter().filter(|c| !given.contains(c)).collect(), merges: Vec::new() };
            let mut x = p;
            let mut veils = told.veils;
            loop {
                for veil in veils {
                    match veil {
                        _ if self.behind(veil).as_ref().as_ref().is_some_and(|all| all.is_empty()) => {}
                        Veil::Past(m) => when.merges.push(self.merge(m)?),
                        _ => return None,
                    }
                }
                if x == above {
                    return Some(when);
                }
                veils = self.at[x].veils.clone();
                x = self.idom[x];
            }
        };
        let merge = if ways.len() <= MAX_WAYS { ways.iter().map(way).collect::<Option<Vec<When>>>().map(Rc::new) } else { None };
        self.found.merges.borrow_mut().insert(k, merge.clone());
        merge
    }

    /// Whether a load at `addr` in the block at `k` may need a condition that is not among those told
    /// there, with those by which way into the blocks at `merges` was taken. Merges it needs are added.
    pub fn needs_more(&self, k: usize, addr: Value, merges: &mut Vec<usize>) -> bool {
        let named = |c: Value| self.at[k].way.iter().any(|w| w.0 == c);
        let mut from: Option<Option<Vec<Value>>> = None;
        let mut hides = |c: Value| {
            let from = from.get_or_insert_with(|| self.sources(addr));
            match (&*self.subjects(c), from) {
                (Some(about), Some(from)) => about.iter().any(|v| from.contains(v)),
                _ => true,
            }
        };
        let mut x = k;
        while x != 0 {
            for &veil in &self.at[x].veils {
                if self.behind(veil).as_ref().as_ref().is_some_and(|all| !all.iter().any(|&c| !named(c) && hides(c))) {
                    continue;
                }
                match veil {
                    Veil::Past(m) if self.merge(m).is_some() => {
                        if !merges.contains(&m) {
                            merges.push(m);
                        }
                    }
                    _ => return true,
                }
            }
            x = self.idom[x];
        }
        false
    }

    /// The conditions that `veil` may stand for.
    fn behind(&self, veil: Veil) -> Known {
        if let Some(known) = self.found.behind.borrow().get(&veil) {
            return known.clone();
        }
        let known = Rc::new(self.look_behind(veil));
        self.found.behind.borrow_mut().insert(veil, known.clone());
        known
    }

    fn look_behind(&self, veil: Veil) -> Option<Vec<Value>> {
        let (k, all) = match veil {
            Veil::It(c) => return Some(vec![c]),
            Veil::Any => return None,
            Veil::Ways(k) => (k, true),
            Veil::Past(k) => (k, false),
        };
        let mut between = vec![false; k];
        between[self.idom[k]] = true;
        let mut work: Vec<usize> = self.into[k].iter().map(|w| w.0).collect();
        while let Some(x) = work.pop() {
            if !std::mem::replace(&mut between[x], true) {
                work.extend(self.into[x].iter().map(|w| w.0));
            }
        }
        let looks = self.found.looks.get() + k - self.idom[k];
        self.found.looks.set(looks);
        if looks > MAX_LOOKS {
            return None;
        }
        let mut told = Told::default();
        for x in (self.idom[k]..k).filter(|&x| between[x]) {
            let fold = self.fold[self.order[x].index()];
            let past = |(s, c): (usize, &BlockCall)| {
                let to = self.pos[c.block.index()];
                fold.is_none_or(|f| f == s) && to != k && !between.get(to).is_some_and(|&b| b)
            };
            let t = self.branch(x);
            if fold.is_some() || !all && !t.successors().iter().enumerate().any(past) {
                continue;
            }
            let left = Cell::new(MAX_PARTS);
            match *t {
                InstData::Brif { cond, .. } => [0, 1].iter().for_each(|&s| self.may(cond, s, &mut told, &left)),
                InstData::BrTable { index, .. } if (self.steady)(self.value(index)) => told.veil(Veil::It(self.value(index))),
                InstData::BrTable { index, .. } => self.may_tell(index, &mut told, &left),
                _ => {}
            }
        }
        let mut conds: Vec<Value> = Vec::new();
        for &veil in &told.veils {
            for &c in self.behind(veil).as_ref().as_ref()? {
                if !conds.contains(&c) {
                    conds.push(c);
                }
            }
        }
        Some(conds)
    }

    /// The values `addr` is computed from, and the addresses those were read at; `None` when they are
    /// too many.
    fn sources(&self, addr: Value) -> Option<Vec<Value>> {
        let mut seen: Vec<Value> = Vec::new();
        let mut work = vec![addr];
        while let Some(v) = work.pop() {
            let v = self.value(v);
            for v in [v, self.value(base_offset(self.func, v).0)] {
                if const_of(self.func, v).is_some() || seen.contains(&v) {
                    continue;
                }
                if seen.len() == MAX_PARTS {
                    return None;
                }
                seen.push(v);
                match self.func.values[v.index()].def {
                    ValueDef::Result(i, _) => self.func.inst(i).for_each_arg(|a| work.push(a)),
                    ValueDef::Param(b, n) => self.given(b, n, |a| work.push(a)),
                    ValueDef::Alias(_) => {}
                }
            }
        }
        Some(seen)
    }

    /// What is passed for parameter `n` of `b`.
    fn given(&self, b: Block, n: u32, mut f: impl FnMut(Value)) {
        if b == self.func.entry() {
            return;
        }
        for &p in &self.cfg.preds[b.index()] {
            let Some(t) = self.func.terminator(p) else { continue };
            self.func.inst(t).successors().iter().filter(|c| c.block == b).for_each(|c| f(c.args[n as usize]));
        }
    }

    /// The values the condition `c` is about, with the addresses of what it was read from.
    fn subjects(&self, c: Value) -> Known {
        if let Some(known) = self.found.subjects.borrow().get(&c) {
            return known.clone();
        }
        let known = Rc::new(self.look_at(c));
        self.found.subjects.borrow_mut().insert(c, known.clone());
        known
    }

    fn look_at(&self, c: Value) -> Option<Vec<Value>> {
        let mut seen: Vec<Value> = Vec::new();
        let mut work = vec![c];
        while let Some(v) = work.pop() {
            let v = self.value(v);
            if const_of(self.func, v).is_some() || seen.contains(&v) {
                continue;
            }
            if seen.len() == MAX_PARTS {
                return None;
            }
            seen.push(v);
            match self.func.values[v.index()].def {
                ValueDef::Result(i, _) => match *self.func.inst(i) {
                    InstData::Load { addr, .. } => seen.push(self.value(base_offset(self.func, self.value(addr)).0)),
                    ref data if data.is_pure() => data.for_each_arg(|a| work.push(a)),
                    _ => {}
                },
                // A flag is about what it was made of, or about what decided that it is one or the other.
                ValueDef::Param(b, n) if self.func.value_type(v) == Type::I32 => {
                    let mut constants = 0;
                    self.given(b, n, |a| {
                        constants += usize::from(self.constant(a).is_some());
                        work.push(a);
                    });
                    if constants > 1 {
                        return None;
                    }
                }
                _ => {}
            }
        }
        Some(seen)
    }
}
