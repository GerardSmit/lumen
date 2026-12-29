//! How far from zero the numbers of a function are, where they are integers.
use super::{reach, whole_const, Door, Size, COUNTER, FAR, NONE, SMALL, STEP};
use crate::cfg::{Cfg, Loop};
use crate::ir::*;
use crate::opt::turns::times;
use crate::opt::Incoming;
use lumen_common::fasthash::FastMap;

/// What a sum of other numbers than constants starts at behind a door, and what is added to it from there on. (It
/// may get through a few loops inside of each other before it is tested again.)
const SUM: Size = COUNTER / 4;
/// What a counter starts at behind a door, for what is computed with it to be exact.
const START: Size = 1 << 30;

/// One way to see the numbers of a function.
#[derive(Clone)]
pub(super) struct Sizes {
    /// By value: 0 where it is not known, [`NONE`] for what may be no integer.
    pub(super) of: Vec<Size>,
    /// The parameters of loops behind doors that rely on more than that they are integers there: how far from zero
    /// they may be.
    pub(super) starts: FastMap<Value, Size>,
}

/// The loop behind a door, and by block how often it runs at most each time the door is taken.
struct Region {
    header: Block,
    from: Block,
    inside: Vec<bool>,
    turns: Vec<Size>,
}

/// What is known without the sizes.
pub(super) struct Sizer<'a> {
    f: &'a Function,
    cfg: &'a Cfg,
    doors: &'a [Door],
    incoming: &'a Incoming,
    lost: Vec<bool>,
    limits: Limits,
}

impl<'a> Sizer<'a> {
    pub(super) fn new(f: &'a Function, cfg: &'a Cfg, doors: &'a [Door], incoming: &'a Incoming) -> Sizer<'a> {
        Sizer { f, cfg, doors, incoming, lost: lost_zeros(f, cfg), limits: Limits::new(f, cfg) }
    }

    /// The sizes, first when counters only step by constants; then, where that says more, with what is known of how
    /// often loops turn, and with what doors test too.
    pub(super) fn all(&self) -> Vec<Sizes> {
        let (f, cfg) = (self.f, self.cfg);
        let nothing = vec![NONE; f.values.len()];
        let mut all = vec![Sizes { of: self.find(&vec![0; f.blocks.len()], &nothing), starts: FastMap::default() }];
        let sums = |b: &Block| f.blocks[b.index()].insts.iter().any(|&i| matches!(f.inst(i), InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul, .. }));
        if cfg.natural_loops().is_empty() || !cfg.rpo.iter().any(sums) {
            return all;
        }
        let turns = times(f, cfg, None);
        let mut room = self.rooms(&turns, &|_| true);
        let mut most = nothing;
        if turns.iter().any(|&n| n != 1 && n != Size::MAX) {
            let mut sizes = all[0].clone();
            for round in 0..2 {
                let nearer = self.nearer(&mut most, &mut sizes, &turns, None);
                if nearer || round == 0 {
                    sizes.of = self.find(&room, &most);
                }
            }
            all.push(sizes);
        }
        let regions: Vec<Region> = self.doors.iter().filter_map(|d| self.region(d, &turns)).collect();
        if !regions.is_empty() {
            let mut sizes = all[all.len() - 1].clone();
            for r in &regions {
                let own = self.rooms(&r.turns, &|b| r.inside[b.index()]);
                room.iter_mut().zip(own).for_each(|(all, own)| *all = own.max(*all));
            }
            for round in 0..2 {
                let mut nearer = false;
                for r in &regions {
                    nearer |= self.nearer(&mut most, &mut sizes, &r.turns, Some(r));
                }
                if nearer || round == 0 {
                    sizes.of = self.find(&room, &most);
                }
            }
            for r in &regions {
                for &p in &f.blocks[r.header.index()].params {
                    if sizes.of[p.index()] == COUNTER {
                        sizes.starts.entry(p).or_insert(SUM);
                    }
                }
            }
            all.push(sizes);
        }
        all
    }

    /// Whether [`Sizer::far`] says more than `most`, which gets it.
    fn nearer(&self, most: &mut [Size], sizes: &mut Sizes, turns: &[Size], region: Option<&Region>) -> bool {
        let mut nearer = false;
        for (most, far) in most.iter_mut().zip(self.far(&sizes.of, turns, region, &mut sizes.starts)) {
            nearer |= far < *most;
            *most = far.min(*most);
        }
        nearer
    }

    /// The loop behind `d`, when it is not known how often it is entered but how often it turns then.
    fn region(&self, d: &Door, turns: &[Size]) -> Option<Region> {
        let (f, cfg) = (self.f, self.cfg);
        if f.blocks[d.header.index()].cold || turns[d.header.index()] != Size::MAX {
            return None;
        }
        let lp: &Loop = cfg.natural_loops().iter().find(|l| l.header == d.header)?;
        let turns = times(f, cfg, Some(lp));
        if turns[d.header.index()] == Size::MAX {
            return None;
        }
        let mut inside = vec![false; f.blocks.len()];
        lp.blocks.iter().for_each(|b| inside[b.index()] = true);
        Some(Region { header: d.header, from: d.from, inside, turns })
    }

    /// By block of those that `inside` accepts, how much each addition in it may add to a counter, for all of them
    /// together to add no more than [`SUM`] when the blocks run as often as `turns` says. 0 where nothing is known.
    fn rooms(&self, turns: &[Size], inside: &dyn Fn(Block) -> bool) -> Vec<Size> {
        let f = self.f;
        let adds = |&&i: &&Inst| match *f.inst(i) {
            InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args } => args.iter().all(|&a| whole_const(f, f.resolve(a)).is_none()),
            _ => false,
        };
        let adds: usize = self.cfg.rpo.iter().filter(|&&b| inside(b)).map(|b| f.blocks[b.index()].insts.iter().filter(adds).count()).sum();
        let all = SUM / adds.max(1) as Size;
        turns.iter().enumerate().map(|(b, n)| if inside(Block(b as u32)) { all / n } else { 0 }).collect()
    }

    /// The sizes, assuming that parameters are counters until they are not. By block, `room` is what can be added to a
    /// counter there. `most` is what values are at most.
    fn find(&self, room: &[Size], most: &[Size]) -> Vec<Size> {
        let Sizer { f, cfg, doors, incoming, .. } = *self;
        let mut sizes: Vec<Size> = vec![0; f.values.len()];
        let mut changed = true;
        while changed {
            changed = false;
            for &b in &cfg.rpo {
                for (k, &p) in f.blocks[b.index()].params.iter().enumerate() {
                    if f.value_type(p) != Type::F64 || sizes[p.index()] == NONE {
                        continue;
                    }
                    let mut size = if b == f.entry() { NONE } else { 0 };
                    for &(t, slot) in incoming.of(b) {
                        let a = f.resolve(f.inst(t).successors()[slot as usize].args[k]);
                        let from = if whole_const(f, a).is_some() { 1 } else { sizes[a.index()] };
                        size = match from {
                            0 => size,
                            NONE | FAR if !doors.iter().any(|d| d.header == b && f.terminator(d.from) == Some(t)) => NONE,
                            _ => size.max(COUNTER.min(most[p.index()])),
                        };
                    }
                    changed |= std::mem::replace(&mut sizes[p.index()], size) != size;
                }
                for &i in &f.blocks[b.index()].insts {
                    let &[v] = f.results(i) else { continue };
                    if f.value_type(v) != Type::F64 || sizes[v.index()] == NONE {
                        continue;
                    }
                    let of = |a: Value| {
                        let a = f.resolve(a);
                        match whole_const(f, a) {
                            Some(n) => n.unsigned_abs().max(1),
                            None if matches!(sizes[a.index()], COUNTER | FAR) => self.limits.at(f, cfg, a, b, sizes[a.index()]),
                            None => sizes[a.index()],
                        }
                    };
                    let size = if self.lost[v.index()] { NONE } else { result_size(f, cfg, i, room[b.index()], &of).min(most[v.index()]) };
                    changed |= std::mem::replace(&mut sizes[v.index()], size) != size;
                }
            }
        }
        sizes
    }

    /// How far from zero the counters among `sizes` get when the blocks run as often as `turns` says: as far as the
    /// farthest one starts, and everything that is added on the way. [`NONE`] for those that may get past [`SMALL`]
    /// and for what is no counter. Those of a `region` start with what its door lets through, which goes to `starts`.
    fn far(&self, sizes: &[Size], turns: &[Size], region: Option<&Region>, starts: &mut FastMap<Value, Size>) -> Vec<Size> {
        let f = self.f;
        let blocks: Vec<Block> = self.cfg.rpo.iter().copied().filter(|b| region.is_none_or(|r| r.inside[b.index()])).collect();
        let mut mine = vec![false; sizes.len()];
        for b in &blocks {
            let block = &f.blocks[b.index()];
            block.params.iter().chain(block.insts.iter().flat_map(|&i| f.results(i))).for_each(|v| mine[v.index()] = true);
        }
        let mut webs = Webs((0..sizes.len() as u32).collect());
        let mut start = vec![1; sizes.len()];
        // What is added, and whether that is anything but constants.
        let mut added = vec![(0 as Size, false); sizes.len()];
        let counts = |v: Value| mine[v.index()] && sizes[v.index()] == COUNTER;
        let mut meets = |webs: &mut Webs, v: Value, a: Value| {
            let size = match whole_const(f, a) {
                Some(n) => n.unsigned_abs(),
                None if counts(a) && !matches!(f.values[a.index()].def, ValueDef::Result(i, _) if matches!(f.inst(i), InstData::Convert { .. })) => {
                    webs.join(v, a);
                    0
                }
                None => sizes[a.index()],
            };
            start[v.index()] = size.max(start[v.index()]);
        };
        for &b in &blocks {
            for &i in &f.blocks[b.index()].insts {
                let data = f.inst(i);
                for c in data.successors() {
                    for (&p, &a) in f.blocks[c.block.index()].params.iter().zip(&c.args) {
                        if counts(p) {
                            meets(&mut webs, p, f.resolve(a));
                        }
                    }
                }
                let &[v] = f.results(i) else { continue };
                if !counts(v) {
                    continue;
                }
                match *data {
                    InstData::Binary { args, .. } => {
                        let [a, by] = args.map(|a| f.resolve(a));
                        let (a, by) = if counts(a) && whole_const(f, a).is_none() { (a, by) } else { (by, a) };
                        let (by, sums) = whole_const(f, by).map_or((sizes[by.index()], true), |n| (n.unsigned_abs(), false));
                        meets(&mut webs, v, a);
                        added[v.index()] = (by.saturating_mul(turns[b.index()]), sums);
                    }
                    InstData::Select { if_true, if_false, .. } => [if_true, if_false].into_iter().for_each(|a| meets(&mut webs, v, f.resolve(a))),
                    _ => {}
                }
            }
        }
        let all: Vec<Value> = (0..sizes.len() as u32).map(Value).filter(|&v| counts(v)).collect();
        let mut most = vec![(1, 0 as Size, false); sizes.len()];
        for &v in &all {
            let (of, more) = (&mut most[webs.root(v)], added[v.index()]);
            *of = (of.0.max(start[v.index()]), of.1.saturating_add(more.0), of.2 | more.1);
        }
        if let Some((r, t)) = region.and_then(|r| Some((r, f.terminator(r.from)?))) {
            let given = f.inst(t).successors().iter().find(|c| c.block == r.header).map_or(&[][..], |c| &c.args);
            for (&p, &a) in f.blocks[r.header.index()].params.iter().zip(given).filter(|p| counts(*p.0)) {
                let of = &mut most[webs.root(p)];
                let a = f.resolve(a);
                let near = *starts.entry(p).or_insert(if of.2 { SUM } else { START });
                of.0 = of.0.max(whole_const(f, a).map_or(sizes[a.index()].min(near), |n| n.unsigned_abs()));
            }
        }
        let mut far = vec![NONE; sizes.len()];
        for v in all {
            let (start, added, _) = most[webs.root(v)];
            far[v.index()] = Some(start.saturating_add(added)).filter(|&n| n <= SMALL).unwrap_or(NONE);
        }
        far
    }
}

/// The I64 or I32 that `i` converts, and whether as an unsigned number, when all it can be is exact.
pub(in crate::opt) fn leaf(f: &Function, cfg: &Cfg, i: Inst) -> Option<(Value, bool, Size)> {
    any_leaf(f, cfg, i).filter(|l| l.2 <= SMALL)
}

/// [`leaf`], which may be a counter too.
pub(super) fn any_leaf(f: &Function, cfg: &Cfg, i: Inst) -> Option<(Value, bool, Size)> {
    match *f.inst(i) {
        InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg } => Some((arg, false, reach(f, cfg, arg, 12))).filter(|l| l.2 <= COUNTER),
        InstData::Convert { op: ConvOp::FromUint, to: Type::F64, arg } if f.value_type(arg) == Type::I32 => Some((arg, true, 1 << 32)),
        _ => None,
    }
}

/// What may be a negative zero, which an integer is not, where that makes a difference: it is not only added
/// to something, compared or converted to integers.
fn lost_zeros(f: &Function, cfg: &Cfg) -> Vec<bool> {
    let mut minus = vec![false; f.values.len()];
    let mut seen = vec![false; f.values.len()];
    for &i in cfg.rpo.iter().flat_map(|b| &f.blocks[b.index()].insts) {
        let data = f.inst(i);
        if let InstData::Binary { op, args } = data {
            let [a, b] = args.map(|a| f.resolve(a));
            let of = |v: Value| minus[v.index()];
            let result = match op {
                BinaryOp::Fmul => of(a) || of(b) || ![a, b].iter().any(|&v| whole_const(f, v).is_some_and(|n| n > 0)),
                BinaryOp::Fadd => of(a) && of(b),
                BinaryOp::Fsub => of(a),
                _ => false,
            };
            minus[f.results(i)[0].index()] = result;
        }
        let blind = match data {
            InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub | BinaryOp::Fmul, .. } | InstData::FloatCmp { .. } => true,
            InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint | ConvOp::ToSintSat | ConvOp::ToSintWhole | ConvOp::ToInt32Modulo, .. } => true,
            _ => false,
        };
        if !blind {
            data.for_each_arg(|a| seen[f.resolve(a).index()] = true);
        }
    }
    minus.iter_mut().zip(seen).for_each(|(m, seen)| *m &= seen);
    minus
}

/// What `i` gives, for operands of the sizes `of`, where what is at most `room` can be added to a counter.
fn result_size(f: &Function, cfg: &Cfg, i: Inst, room: Size, of: &dyn Fn(Value) -> Size) -> Size {
    match *f.inst(i) {
        InstData::Binary { op: BinaryOp::Fadd | BinaryOp::Fsub, args: [a, b] } => {
            let (x, y) = (of(a), of(b));
            let step = |v: Value, n: Size| n <= room || n <= STEP && whole_const(f, f.resolve(v)).is_some();
            match (x, y) {
                (NONE, _) | (_, NONE) => NONE,
                (0, _) | (_, 0) => 0,
                _ if x <= SMALL && y <= SMALL => Some(x + y).filter(|&n| n <= SMALL).unwrap_or(FAR),
                (COUNTER, _) if step(b, y) => COUNTER,
                (_, COUNTER) if step(a, x) => COUNTER,
                (COUNTER, _) if y <= SMALL => FAR,
                (_, COUNTER) if x <= SMALL => FAR,
                _ => NONE,
            }
        }
        InstData::Binary { op: BinaryOp::Fmul, args: [a, b] } => match (of(a), of(b)) {
            (NONE, _) | (_, NONE) => NONE,
            (0, _) | (_, 0) => 0,
            (x, y) => x.checked_mul(y).filter(|&n| n <= SMALL).unwrap_or(NONE),
        },
        InstData::Select { if_true, if_false, .. } if f.value_type(if_true) == Type::F64 => match (of(if_true), of(if_false)) {
            (0, x) if x != NONE => 0,
            (x, 0) if x != NONE => 0,
            (x, y) => x.max(y),
        },
        _ => any_leaf(f, cfg, i).map_or(NONE, |l| l.2),
    }
}

/// What tests on the way to a block say of how far from zero numbers are there.
struct Limits(FastMap<Value, Vec<(Block, Size)>>);

impl Limits {
    /// For the numbers that are converted between I64 and F64.
    fn new(f: &Function, cfg: &Cfg) -> Limits {
        // By I64: the F64 it was made of, or the number itself where one is made of it.
        let mut of: FastMap<Value, Value> = FastMap::default();
        for &i in cfg.rpo.iter().flat_map(|b| &f.blocks[b.index()].insts) {
            match *f.inst(i) {
                InstData::Convert { op: ConvOp::FromSint, to: Type::F64, arg } if f.value_type(arg) == Type::I64 => {
                    let n = f.resolve(arg);
                    of.entry(n).or_insert(n);
                }
                InstData::Convert { op: ConvOp::ToSintAny | ConvOp::ToSint, to: Type::I64, arg } if f.value_type(arg) == Type::F64 => {
                    of.insert(f.results(i)[0], f.resolve(arg));
                }
                _ => {}
            }
        }
        let mut limits = Limits(FastMap::default());
        let mut all = Vec::new();
        for &b in cfg.rpo.iter().filter(|_| !of.is_empty()) {
            let Some(&InstData::Brif { cond, ref then, ref else_, .. }) = f.terminator(b).map(|t| f.inst(t)) else { continue };
            for (to, holds) in [(then.block, true), (else_.block, false)] {
                if then.block == else_.block || cfg.preds[to.index()].len() != 1 {
                    continue;
                }
                all.push(f.resolve(cond));
                while let Some(cond) = all.pop() {
                    let ValueDef::Result(i, 0) = f.values[cond.index()].def else { continue };
                    let (x, y) = match *f.inst(i) {
                        InstData::Binary { op, args } if op == if holds { BinaryOp::Band } else { BinaryOp::Bor } && all.len() < 8 => {
                            all.extend(args.map(|a| f.resolve(a)));
                            continue;
                        }
                        InstData::IntCmp { cc, args: [x, y] } => match if holds { cc } else { cc.inverse() } {
                            IntCC::Ult | IntCC::Ule => (x, y),
                            IntCC::Ugt | IntCC::Uge => (y, x),
                            _ => continue,
                        },
                        _ => continue,
                    };
                    let Some(&number) = of.get(&f.resolve(x)) else { continue };
                    let most = reach(f, cfg, y, 2);
                    if most <= SMALL {
                        limits.0.entry(number).or_default().push((to, most));
                    }
                }
            }
        }
        limits
    }

    /// How far from zero the integer `v`, which is `size` at most, is in `b`.
    fn at(&self, f: &Function, cfg: &Cfg, v: Value, b: Block, size: Size) -> Size {
        let made_of = |v: Value| match f.values[v.index()].def {
            ValueDef::Result(i, 0) => match *f.inst(i) {
                InstData::Convert { op: ConvOp::FromSint, arg, .. } => Some(f.resolve(arg)),
                _ => None,
            },
            _ => None,
        };
        let known = [Some(v), made_of(v)].into_iter().flatten().filter_map(|v| self.0.get(&v)).flatten();
        known.filter(|&&(from, _)| cfg.dominates(from, b)).fold(size, |size, &(_, most)| size.min(most))
    }
}

/// Numbers that meet, by union.
pub(super) struct Webs(pub(super) Vec<u32>);

impl Webs {
    pub(super) fn root(&mut self, v: Value) -> usize {
        let mut x = v.index();
        while self.0[x] as usize != x {
            self.0[x] = self.0[self.0[x] as usize];
            x = self.0[x] as usize;
        }
        x
    }

    pub(super) fn join(&mut self, a: Value, b: Value) {
        let (a, b) = (self.root(a), self.root(b));
        self.0[a] = b as u32;
    }
}
