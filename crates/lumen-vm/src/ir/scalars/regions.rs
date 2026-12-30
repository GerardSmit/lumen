//! Keeps instances in registers while nothing else sees them, in functions that also do other things.
//!
//! A construction whose initializer only sets fields ([`Initialization`]) gets a guard. What follows is written again
//! behind it for an instance that is not there: a read of a field reads a register, and a store says where the value is
//! from then on. This goes on over joins and loops, with a version of an instruction for each of a few combinations of
//! such instances. What needs an object itself has it made first. Where none is left that is not there, and where a guard
//! fails, control goes on in the original code, which stays as it is.
use super::{name, table_answer, Act, Analysis, BTreeMap, BTreeSet, Const, Held, Module, Op, Part, Reg, Rules, State, MOST_PARTS};
use crate::ir::{classes::initialization::{self, Initialization, Start, Value}, fit, live::{entered, Clean, Ends}, order, Compare, Inst};

/// Versions of one instruction.
const VERSIONS: usize = 4;
/// Instructions that a function gets, and how long it may be with them.
const MOST_ADDED: usize = 1024;
const LONG: usize = 1500;
const MOST_REGS: usize = 400;
/// Instructions that are written again without an instance, on the way to the next construction.
const MOST_BETWEEN: usize = 16;

/// Run after fitting. No later rewrite may move an instruction between a guard and the original stores whose caches
/// it reads.
pub(crate) fn module(m: &mut Module) {
    // An object gets the layout that its class declares, and has all fields of that from the start.
    let layouts = m.functions.iter().flat_map(|f| &f.code).any(|i| matches!(i.op, Op::UseLayout { .. }));
    for id in 0..m.functions.len() {
        let Some(regions) = regions(m, id, layouts) else { continue };
        let sources = regions.write(&mut m.functions[id]);
        let f = &m.functions[id];
        // The lowering looks for a construction in one piece.
        let whole: Vec<_> = initialization::plans(m, f, &Ends::of(f), &Clean::default(), false).iter().map(|(&pc, p)| pc..p.next).collect();
        order::arrange(&mut m.functions[id], &sources, &whole);
    }
}

/// An instance that is not there.
#[derive(Clone)]
struct Thing {
    /// A construction that makes one like it, by the rules there.
    site: usize,
    names: Vec<Const>,
    /// Its prototype is in this register. Behind it are each name, which is only there where the object is made, and
    /// the register for the value.
    place: Reg,
    /// The register of the original code that has the value of a field, where it is not in its own.
    at: Vec<Option<Reg>>,
}

impl Thing {
    fn own(&self, n: usize) -> Reg { self.place + 2 + 2 * n }
    fn value(&self, n: usize) -> Reg { self.at[n].unwrap_or(self.own(n)) }
    fn field(&self, part: &Part) -> Option<usize> {
        let Part::Name(text) = part else { return None };
        self.names.iter().position(|n| matches!(n, Const::Text(t) if t == text))
    }
}

/// The registers that hold such instances, which are nil, and which one each stands for.
#[derive(Clone, Default)]
struct Row { things: Vec<Thing>, held: BTreeMap<Reg, usize> }

impl Row {
    fn state(&self) -> State {
        let first: Vec<Reg> = (0..self.things.len()).map(|k| self.of(k).next().unwrap_or(0)).collect();
        self.held.iter().map(|(&r, &k)| {
            let t = &self.things[k];
            let parts = t.names.iter().filter_map(name).collect();
            (r, Held { sites: BTreeSet::from([t.site]), other: false, torn: false, parts, exact: true, same: first[k], there: false })
        }).collect()
    }

    fn of(&self, k: usize) -> impl Iterator<Item = Reg> + '_ { self.held.iter().filter(move |&(_, &x)| x == k).map(|(&r, _)| r) }

    fn remove(&mut self, k: usize) {
        self.things.remove(k);
        self.held.retain(|_, x| *x != k);
        for x in self.held.values_mut() { *x -= usize::from(*x > k); }
    }

    /// Drop what no register stands for, and number the others by their first registers. Gives how many went.
    fn tidy(&mut self) -> usize {
        let mut order: Vec<usize> = vec![];
        for &k in self.held.values() { if !order.contains(&k) { order.push(k); } }
        let gone = self.things.len() - order.len();
        self.things = order.iter().map(|&k| self.things[k].clone()).collect();
        for k in self.held.values_mut() { *k = order.iter().position(|x| x == k).unwrap(); }
        gone
    }
}

#[derive(Clone, Copy)]
enum Goal {
    Block(usize),
    /// An original instruction, or the guard before it.
    Code(usize),
    /// An original construction behind its guard.
    Behind(usize),
}

struct Block {
    /// The original instruction that it is for.
    at: usize,
    /// Each with the original instruction that it does something for.
    code: Vec<(usize, Op)>,
    /// Where the branches in it go.
    links: Vec<(usize, Goal)>,
    next: Option<Goal>,
}

struct Regions<'a> {
    a: &'a Analysis<'a>,
    plans: &'a BTreeMap<usize, Initialization>,
    /// Instructions that control gets to in more than one way.
    joins: BTreeSet<usize>,
    layouts: bool,
    blocks: Vec<Block>,
    versions: BTreeMap<usize, Vec<(Row, usize)>>,
    places: Vec<(Vec<Const>, Reg)>,
    regs: usize,
    /// For values that change places.
    spare: Option<Reg>,
    work: Vec<(usize, usize, Row)>,
    /// Instructions, and the most of them.
    size: usize,
    most: usize,
    /// How much is done without an object, and whether control gets to what an earlier guard leads to.
    gains: usize,
    met: bool,
    first: usize,
}

/// What a function gets before its instructions.
struct Written {
    /// With their numbers. The first is the guard of the construction.
    before: BTreeMap<usize, Vec<(usize, Block)>>,
    regs: usize,
}

fn regions(m: &Module, id: usize, layouts: bool) -> Option<Written> {
    let f = &m.functions[id];
    if f.traits.generator || f.traits.asynchronous || f.regs > 4096 || !f.locals.is_empty() { return None; }
    let count = f.code.iter().filter(|i| matches!(i.op, Op::Instance { .. })).count();
    let mut a = Analysis::for_sites(m, id, count)?;
    // Whatever else the function makes stays, also as the value of a field.
    a.kept.extend(f.code.iter().enumerate().filter_map(|(pc, i)| super::makes(&i.op).then_some(pc)));
    let plans = initialization::plans(m, f, &a.ends, &Clean::default(), false);
    let mut ways = BTreeMap::from([(0, 1)]);
    for (pc, i) in f.code.iter().enumerate() { for to in super::successors(pc, &i.op) { *ways.entry(to).or_default() += 1; } }
    let mut joins = entered(f);
    joins.retain(|pc| ways.get(pc).is_some_and(|&n| n > 1));
    let most = if f.code.len() < LONG { MOST_ADDED.min(LONG - f.code.len()) } else { MOST_ADDED / 2 };
    let mut all = Regions {
        a: &a, plans: &plans, joins, layouts, blocks: vec![], versions: BTreeMap::new(), places: vec![], regs: f.regs, spare: None,
        work: vec![], size: 0, most, gains: 0, met: false, first: 0,
    };
    let (mut starts, mut after) = (vec![], 0);
    for (&pc, p) in &plans {
        if pc < after || !all.usable(p) || all.size >= most { continue; }
        if all.from(pc, p) {
            starts.push((pc, all.first));
            after = p.next;
        }
    }
    if starts.is_empty() { None } else { Some(all.finish(&starts)) }
}

impl Regions<'_> {
    fn usable(&self, p: &Initialization) -> bool {
        let mut names: Vec<&Const> = p.fields.iter().map(|field| &field.name).collect();
        names.sort_by_key(|n| format!("{n:?}"));
        matches!(p.start, Start::New { .. }) && !self.a.fixed.contains(&p.object) && names.len() <= MOST_PARTS
            && names.iter().all(|n| name(n).is_some()) && names.windows(2).all(|n| n[0] != n[1])
            && !p.fields.iter().any(|field| self.a.rules(field.pc).has(Rules::NIL_REMOVES))
    }

    /// Write what follows the construction at `pc` for an instance that is not there. Whether that is worth it.
    fn from(&mut self, pc: usize, p: &Initialization) -> bool {
        let (first, places, regs, size, gains) = (self.blocks.len(), self.places.len(), self.regs, self.size, self.gains);
        (self.first, self.met) = (first, false);
        if self.follow(pc, p).is_some() && (self.gains > gains || self.met) && self.regs - self.a.f.regs <= MOST_REGS { return true; }
        self.blocks.truncate(first);
        self.places.truncate(places);
        self.versions.values_mut().for_each(|all| all.retain(|&(_, block)| block < first));
        self.work.clear();
        (self.regs, self.size, self.gains) = (regs, size, gains);
        if self.spare.is_some_and(|r| r >= regs) { self.spare = None; }
        false
    }

    fn follow(&mut self, pc: usize, p: &Initialization) -> Option<()> {
        let block = self.block(pc);
        let mut row = Row::default();
        self.construct(block, &mut row, pc, p)?;
        if let Some((to, row)) = self.go(block, pc, row, p.next)? { self.work.push((block, to, row)); }
        while let Some((block, pc, row)) = self.work.pop() { self.run(block, pc, row)?; }
        Some(())
    }

    fn block(&mut self, at: usize) -> usize {
        self.blocks.push(Block { at, code: vec![], links: vec![], next: None });
        self.blocks.len() - 1
    }

    fn emit(&mut self, block: usize, source: usize, op: Op) {
        self.blocks[block].code.push((source, op));
        self.size += 1;
    }

    fn branch(&mut self, block: usize, source: usize, op: Op, goal: Goal) {
        let at = self.blocks[block].code.len();
        self.blocks[block].links.push((at, goal));
        self.emit(block, source, op);
    }

    /// Registers for an instance with these fields that none in `row` has.
    fn place(&mut self, names: &[Const], row: &Row) -> Reg {
        let taken = |place: Reg| row.things.iter().any(|t| t.place == place);
        if let Some((_, place)) = self.places.iter().find(|(n, place)| n == names && !taken(*place)) { return *place; }
        let place = self.regs;
        self.regs += 1 + 2 * names.len();
        self.places.push((names.to_vec(), place));
        place
    }

    /// The register `r` gets another value: a field whose value it has needs its own.
    fn free(&mut self, block: usize, source: usize, row: &mut Row, r: Reg) {
        for t in &mut row.things {
            for n in 0..t.at.len() {
                if t.at[n] != Some(r) { continue; }
                self.emit(block, source, Op::Copy { dst: t.own(n), src: r });
                t.at[n] = None;
            }
        }
    }

    /// Make the object that `k` stands for.
    fn make(&mut self, block: usize, row: &mut Row, k: usize) -> Option<()> {
        if self.layouts { return None; }
        let t = row.things[k].clone();
        for (n, name) in t.names.iter().enumerate() {
            self.emit(block, t.site, Op::Const { dst: t.own(n) - 1, value: name.clone() });
            if let Some(src) = t.at[n] { self.emit(block, t.site, Op::Copy { dst: t.own(n), src }); }
        }
        let regs: Vec<Reg> = row.of(k).collect();
        let (&dst, others) = regs.split_first()?;
        self.emit(block, t.site, Op::NewInstance { dst, proto: t.place, items: (t.place + 1..=t.place + 2 * t.names.len()).collect() });
        for &alias in others { self.emit(block, t.site, Op::Copy { dst: alias, src: dst }); }
        row.remove(k);
        Some(())
    }

    /// Go on in the original code, with all objects.
    fn leave(&mut self, block: usize, mut row: Row, to: Goal) -> Option<()> {
        while !row.things.is_empty() { self.make(block, &mut row, 0)?; }
        self.blocks[block].next = Some(to);
        Some(())
    }

    /// Where a guard at `pc` that fails goes, on the way to `to`.
    fn aside(&mut self, pc: usize, row: &Row, to: Goal) -> Option<Goal> {
        if row.things.is_empty() { return Some(to); }
        let block = self.block(pc);
        self.leave(block, row.clone(), to)?;
        Some(Goal::Block(block))
    }

    fn construct(&mut self, block: usize, row: &mut Row, pc: usize, p: &Initialization) -> Option<()> {
        let values: Vec<Reg> = p.fields.iter().filter_map(initialization::Field::input).collect();
        for r in values.iter().chain([&p.class]) { if let Some(&k) = row.held.get(r) { self.make(block, row, k)?; } }
        for r in p.overwritten() { self.free(block, pc, row, r); }
        let names: Vec<Const> = p.fields.iter().map(|field| field.name.clone()).collect();
        let place = self.place(&names, row);
        let miss = self.aside(pc, row, Goal::Behind(pc))?;
        self.branch(block, pc, Op::GuardInstance { dst: place, class: p.class, values, span: p.next - pc, other: 0 }, miss);
        let mut new = Thing { site: pc, at: vec![None; names.len()], names, place };
        for (n, field) in p.fields.iter().enumerate() {
            match &field.value {
                Value::Input(r) => new.at[n] = Some(*r),
                Value::Constant(value) => self.emit(block, pc, Op::Const { dst: new.own(n), value: value.clone() }),
            }
        }
        // What the registers held goes, as before.
        for r in std::iter::once(p.object).chain(p.overwritten().filter(|&r| r != p.object)) {
            row.held.remove(&r);
            self.emit(block, pc, Op::Const { dst: r, value: Const::Nil });
        }
        row.held.insert(p.object, row.things.len());
        row.things.push(new);
        Some(())
    }

    /// Let control go from the end of `block` to `to`. Gives how it goes on where that is only there.
    fn go(&mut self, block: usize, source: usize, mut row: Row, to: usize) -> Option<Option<(usize, Row)>> {
        row.held.retain(|&r, _| !self.a.ends.free_at(to, r));
        self.gains += row.tidy();
        if row.things.is_empty() && !self.soon(to) {
            self.blocks[block].next = Some(Goal::Code(to));
            return Some(None);
        }
        if !self.joins.contains(&to) { return Some(Some((to, row))); }
        let all = self.versions.entry(to).or_default();
        let alike = |x: &Thing, y: &Thing| x.names == y.names && self.a.rules(x.site) == self.a.rules(y.site);
        let fits = |old: &Row| old.held == row.held && old.things.iter().zip(&row.things).all(|(x, y)| alike(x, y));
        if let Some((old, at)) = all.iter().find(|(old, _)| fits(old)) {
            let (moves, at) = (moves(&row, old), *at);
            self.exchange(block, source, moves);
            self.met |= at < self.first;
            self.blocks[block].next = Some(Goal::Block(at));
            return Some(None);
        }
        if all.len() >= VERSIONS || self.size >= self.most {
            self.leave(block, row, Goal::Code(to))?;
            return Some(None);
        }
        // Whichever way control comes, each value is in its own register.
        for t in &mut row.things {
            for n in 0..t.at.len() { if let Some(src) = t.at[n].take() { self.emit(block, source, Op::Copy { dst: t.own(n), src }); } }
        }
        let next = self.block(to);
        self.versions.entry(to).or_default().push((row.clone(), next));
        self.work.push((next, to, row));
        self.blocks[block].next = Some(Goal::Block(next));
        Some(None)
    }

    /// Whether only little straight code lies between `pc` and another construction. A turn of a loop that keeps its
    /// instances to itself then never goes through the original code, which knows less.
    fn soon(&self, mut pc: usize) -> bool {
        for _ in 0..MOST_BETWEEN {
            if self.plans.get(&pc).is_some_and(|p| self.usable(p)) { return true; }
            pc = match self.a.f.code.get(pc).map(|i| &i.op) {
                Some(&Op::Jump { to }) => to,
                Some(op) if !op.ends() && op.target().is_none() && op.open() == (false, false) => pc + 1,
                _ => return false,
            };
        }
        false
    }

    /// Where a branch at `source` to `to` goes.
    fn toward(&mut self, source: usize, row: Row, to: usize) -> Option<Goal> {
        let block = self.block(to);
        if let Some((to, row)) = self.go(block, source, row, to)? { self.work.push((block, to, row)); }
        Some(Goal::Block(block))
    }

    /// Copy the second of each pair to the first, all at once.
    fn exchange(&mut self, block: usize, source: usize, mut moves: Vec<(Reg, Reg)>) {
        while !moves.is_empty() {
            if let Some(at) = moves.iter().position(|&(dst, _)| !moves.iter().any(|&(_, src)| src == dst)) {
                let (dst, src) = moves.swap_remove(at);
                self.emit(block, source, Op::Copy { dst, src });
                continue;
            }
            let regs = &mut self.regs;
            let spare = *self.spare.get_or_insert_with(|| { *regs += 1; *regs - 1 });
            let kept = moves[0].0;
            self.emit(block, source, Op::Copy { dst: spare, src: kept });
            for (_, src) in &mut moves { if *src == kept { *src = spare; } }
        }
    }

    fn run(&mut self, block: usize, mut pc: usize, mut row: Row) -> Option<()> {
        let a = self.a;
        loop {
            let op = &a.f.code.get(pc)?.op;
            // What an operation leaves open lies behind all registers.
            if self.size >= self.most || op.open() != (false, false) || row.things.iter().any(|t| !a.rules(pc).stores_alike(a.rules(t.site))) {
                return self.leave(block, row, Goal::Code(pc));
            }
            let needed = self.needed(&row, pc);
            if !needed.is_empty() {
                for k in needed.into_iter().rev() { self.make(block, &mut row, k)?; }
                if row.things.is_empty() {
                    self.blocks[block].next = Some(Goal::Code(pc));
                    return Some(());
                }
                continue;
            }
            let next = match self.plans.get(&pc).filter(|p| self.usable(p)) {
                Some(p) => {
                    self.construct(block, &mut row, pc, p)?;
                    p.next
                }
                None => match self.write(block, &mut row, pc)? {
                    Some(next) => next,
                    None => return Some(()),
                },
            };
            let Some((to, then)) = self.go(block, pc, row, next)? else { return Some(()) };
            (pc, row) = (to, then);
        }
    }

    /// The instances that the instruction at `pc` needs as objects.
    fn needed(&self, row: &Row, pc: usize) -> BTreeSet<usize> {
        let (a, op) = (self.a, &self.a.f.code[pc].op);
        // A handler finds the registers as they are. An operation that did nothing leaves them, too.
        let mut out: BTreeSet<usize> = row.held.iter().filter(|&(&r, _)| a.pads[pc].iter().any(|&h| !a.ends.free_at(h, r))
            || op.target().is_some_and(|to| op.writes(r) && !a.ends.free_at(to, r))).map(|(_, &k)| k).collect();
        if self.plans.get(&pc).is_some_and(|p| self.usable(p)) || self.settled(row, pc).is_some() || self.inherited(row, pc).is_some() { return out; }
        let step = a.step(&mut row.state(), pc);
        let known = matches!(step.act, Act::Leave | Act::Settled(_) | Act::Read { .. } | Act::Copy { .. } | Act::LetGo { .. })
            || matches!(step.act, Act::Write { shown: true, .. }) && matches!(op, Op::SetField { .. } | Op::SetIndex { .. });
        op.visit(&mut |r, written| if let (Some(&k), false) = (row.held.get(&r), written) {
            if !known || step.kept.contains(&row.things[k].site) || step.build.iter().any(|b| row.held.get(&b.reg) == Some(&k)) { out.insert(k); }
        });
        out
    }

    /// What the instruction at `pc` is with these instances, when that is always the same.
    fn settled(&self, row: &Row, pc: usize) -> Option<Op> {
        let same = |lhs: Reg, rhs: Reg| match (row.held.get(&lhs), row.held.get(&rhs)) {
            (None, None) => None,
            (x, y) => Some(x == y),
        };
        Some(match self.a.f.code[pc].op {
            Op::Jump { to } => Op::Jump { to },
            Op::Compare { dst, op: Compare::Same | Compare::Strict, lhs, rhs } => Op::Const { dst, value: Const::Bool(same(lhs, rhs)?) },
            Op::BranchCompare { op: Compare::Same | Compare::Strict, lhs, rhs, when, to } => if same(lhs, rhs)? == when { Op::Jump { to } } else { Op::Nop },
            Op::IsKind { dst, src, kinds, negate } if row.held.contains_key(&src) => Op::Const { dst, value: Const::Bool(table_answer(kinds)? != negate) },
            _ => return None,
        })
    }

    /// The instance that the instruction at `pc` reads a method of which it has no field.
    fn inherited(&self, row: &Row, pc: usize) -> Option<usize> {
        let Op::GetField { on, name: ref asked, called: true, .. } = self.a.f.code[pc].op else { return None };
        let k = *row.held.get(&on)?;
        (row.things[k].field(&name(asked)?).is_none() && !self.a.rules(pc).has(Rules::FIELD_ROLES)).then_some(k)
    }

    /// Write the instruction at `pc`, for which nothing has to be made. Gives the next one, if any.
    fn write(&mut self, block: usize, row: &mut Row, pc: usize) -> Option<Option<usize>> {
        let (a, op) = (self.a, &self.a.f.code[pc].op);
        let act = match self.settled(row, pc) {
            Some(op) => Act::Settled(op),
            None => match self.inherited(row, pc) {
                Some(k) => {
                    let Op::GetField { dst, name, .. } = op else { return None };
                    self.free(block, pc, row, *dst);
                    let miss = self.aside(pc, row, Goal::Code(pc))?;
                    self.branch(block, pc, Op::GetInherited { dst: *dst, proto: row.things[k].place, name: name.clone(), other: 0 }, miss);
                    row.held.remove(dst);
                    self.gains += 1;
                    return Some(Some(pc + 1));
                }
                None => a.step(&mut row.state(), pc).act,
            },
        };
        let actual = match act {
            Act::Read { dst, on, part } => {
                let t = &row.things[row.held[&on]];
                let src = t.value(t.field(&part)?);
                self.gains += 1;
                if src == dst { return Some(Some(pc + 1)); }
                Op::Copy { dst, src }
            }
            Act::Write { on, part, src, .. } => {
                let k = row.held[on.first()?];
                let n = row.things[k].field(&part)?;
                row.things[k].at[n] = Some(src);
                self.gains += 1;
                return Some(Some(pc + 1));
            }
            Act::Copy { dst, src, .. } => {
                let k = row.held[&src];
                self.free(block, pc, row, dst);
                self.emit(block, pc, Op::Const { dst, value: Const::Nil });
                row.held.insert(dst, k);
                return Some(Some(pc + 1));
            }
            Act::LetGo { on, .. } => {
                row.held.remove(&on);
                return Some(Some(pc + 1));
            }
            Act::Settled(op) => op,
            Act::Leave => op.clone(),
            _ => return None,
        };
        match actual {
            Op::Nop => return Some(Some(pc + 1)),
            Op::Jump { to } => return Some(Some(to)),
            // The register of the exception is written where the handler starts.
            Op::Enter { .. } => self.emit(block, pc, actual),
            _ => {
                let mut changed = BTreeSet::new();
                actual.visit(&mut |r, written| if written || matches!(actual, Op::Release { .. }) { changed.insert(r); });
                for &r in &changed { self.free(block, pc, row, r); }
                for r in &changed { row.held.remove(r); }
                let (ends, to) = (actual.ends(), actual.target());
                match to {
                    Some(to) => {
                        let goal = self.toward(pc, row.clone(), to)?;
                        self.branch(block, pc, actual, goal);
                    }
                    None => self.emit(block, pc, actual),
                }
                if ends {
                    self.gains += row.things.len();
                    return Some(None);
                }
            }
        }
        Some(Some(pc + 1))
    }

    /// Where control really goes. Blocks without code only pass it on.
    fn through(&self, mut goal: Goal) -> Goal {
        for _ in 0..self.blocks.len() {
            let Goal::Block(b) = goal else { break };
            let block = &self.blocks[b];
            match block.next { Some(next) if block.code.is_empty() => goal = next, _ => break }
        }
        goal
    }

    fn finish(mut self, starts: &[(usize, usize)]) -> Written {
        for b in 0..self.blocks.len() {
            for n in 0..self.blocks[b].links.len() { self.blocks[b].links[n].1 = self.through(self.blocks[b].links[n].1); }
            self.blocks[b].next = self.blocks[b].next.map(|goal| self.through(goal));
        }
        self.retire();
        let mut reached = BTreeSet::new();
        let mut work: Vec<usize> = starts.iter().map(|s| s.1).collect();
        while let Some(b) = work.pop() {
            if !reached.insert(b) { continue; }
            let block = &self.blocks[b];
            work.extend(block.links.iter().map(|l| l.1).chain(block.next).filter_map(|goal| if let Goal::Block(b) = goal { Some(b) } else { None }));
        }
        for s in starts { reached.remove(&s.1); }
        let mut rest: Vec<usize> = reached.into_iter().collect();
        rest.sort_by_key(|&b| (self.blocks[b].at, b));
        let mut blocks: Vec<Option<Block>> = self.blocks.into_iter().map(Some).collect();
        let mut before = BTreeMap::new();
        for &(pc, start) in starts {
            // What follows the guards is all behind the first one.
            let these = std::iter::once(start).chain(std::mem::take(&mut rest));
            before.insert(pc, these.filter_map(|b| Some((b, blocks[b].take()?))).collect());
        }
        Written { before, regs: self.regs }
    }

    /// Let go of the values that fields had, where control leaves what is written here. Prototypes stay for the next
    /// time.
    fn retire(&mut self) {
        let values: BTreeSet<Reg> = self.places.iter().flat_map(|(names, place)| (0..names.len()).map(move |n| place + 2 + 2 * n)).chain(self.spare).collect();
        let plain = |value: &Const| matches!(value, Const::Nil | Const::Bool(_) | Const::Int(_) | Const::Int32(_) | Const::Num(_) | Const::Float32(_));
        let step = |full: &mut BTreeSet<Reg>, op: &Op| match op {
            Op::Const { dst, value } if plain(value) => { full.remove(dst); }
            Op::Const { dst, .. } | Op::Copy { dst, .. } if values.contains(dst) => { full.insert(*dst); }
            _ => {}
        };
        let mut before: Vec<BTreeSet<Reg>> = vec![BTreeSet::new(); self.blocks.len()];
        let mut work: BTreeSet<usize> = (0..self.blocks.len()).collect();
        while let Some(b) = work.pop_first() {
            let (block, mut full, mut out) = (&self.blocks[b], before[b].clone(), vec![]);
            for (n, (_, op)) in block.code.iter().enumerate() {
                out.extend(block.links.iter().filter(|l| l.0 == n).map(|l| (l.1, full.clone())));
                step(&mut full, op);
            }
            out.extend(block.next.map(|goal| (goal, full)));
            for (goal, full) in out {
                let Goal::Block(to) = goal else { continue };
                if !full.is_subset(&before[to]) {
                    before[to].extend(full);
                    work.insert(to);
                }
            }
        }
        let clear = |at: usize, full: &BTreeSet<Reg>| full.iter().map(|&dst| (at, Op::Const { dst, value: Const::Nil })).collect::<Vec<_>>();
        for b in 0..before.len() {
            let mut full = before[b].clone();
            for n in 0..self.blocks[b].code.len() {
                let at = self.blocks[b].at;
                if let Some(l) = self.blocks[b].links.iter().position(|l| l.0 == n && !matches!(l.1, Goal::Block(_))) {
                    if !full.is_empty() {
                        let new = Goal::Block(self.blocks.len());
                        let next = Some(std::mem::replace(&mut self.blocks[b].links[l].1, new));
                        self.blocks.push(Block { at, code: clear(at, &full), links: vec![], next });
                    }
                }
                step(&mut full, &self.blocks[b].code[n].1);
            }
            let block = &mut self.blocks[b];
            if matches!(block.next, Some(Goal::Code(_) | Goal::Behind(_))) { block.code.extend(clear(block.at, &full)); }
        }
    }
}

/// The copies that bring the values of the instances in `row` to where `to` has them.
fn moves(row: &Row, to: &Row) -> Vec<(Reg, Reg)> {
    let mut out = vec![];
    for (from, to) in row.things.iter().zip(&to.things) {
        out.push((to.place, from.place));
        out.extend((0..from.names.len()).map(|n| (to.own(n), from.value(n))));
    }
    out.retain(|(dst, src)| dst != src);
    out
}

impl Written {
    /// Gives the original instruction that each one is for.
    fn write(mut self, f: &mut crate::ir::Function) -> Vec<usize> {
        let code = std::mem::take(&mut f.code);
        let (mut places, mut behind) = (Vec::with_capacity(code.len() + 1), BTreeMap::new());
        let (mut starts, mut goals, mut origins) = (BTreeMap::new(), vec![], vec![]);
        f.regs = self.regs;
        let sources: Vec<_> = code.iter().map(|i| (i.at, i.rules)).collect();
        for (pc, i) in code.into_iter().enumerate() {
            places.push(f.code.len());
            let mut blocks = self.before.remove(&pc).unwrap_or_default().into_iter().peekable();
            while let Some((b, block)) = blocks.next() {
                let base = f.code.len();
                starts.insert(b, base);
                goals.extend(block.links.iter().map(|&(at, goal)| (base + at, goal)));
                origins.extend(block.code.iter().map(|c| c.0));
                f.code.extend(block.code.into_iter().map(|(source, op)| Inst { op, at: sources[source].0, rules: sources[source].1 }));
                let mut falls = |goal: &Goal| match (*goal, blocks.peek()) {
                    (Goal::Block(to), Some((next, _))) => to == *next,
                    (Goal::Behind(to), None) => to == pc,
                    _ => false,
                };
                if let Some(goal) = block.next.filter(|goal| !falls(goal)) {
                    goals.push((f.code.len(), goal));
                    f.code.push(Inst { op: Op::Jump { to: 0 }, at: sources[block.at].0, rules: sources[block.at].1 });
                    origins.push(block.at);
                }
            }
            behind.insert(pc, f.code.len());
            f.code.push(i);
            origins.push(pc);
        }
        places.push(f.code.len());
        fit::moved(f, &places);
        for (at, goal) in goals {
            let to = match goal { Goal::Block(b) => starts[&b], Goal::Code(pc) => places[pc], Goal::Behind(pc) => behind[&pc] };
            if let Some(target) = f.code[at].op.target_mut() { *target = to; }
        }
        origins
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Flow};

    fn example(use_it: impl FnOnce(&mut Builder, Reg, Reg)) -> Module {
        let mut b = Builder::new("caller", 4);
        let (obj, init, test, result) = (b.reg(), b.reg(), b.reg(), b.reg());
        let slow = b.label();
        b.emit(Op::SetGlobal { name: Const::text("before"), src: 2 });
        b.emit(Op::Instance { dst: obj, init, class: 0, asks: false });
        b.emit(Op::IsClosure { dst: test, src: init, function: 1 });
        b.branch(test, false, slow);
        b.set_field(obj, "second", 2);
        b.set_field(obj, "first", 1);
        use_it(&mut b, obj, result);
        b.bind(slow);
        b.ret([init]);
        let mut g = Builder::new("initializer", 3);
        g.function().traits.method = true;
        g.ret(Args::none());
        let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], ..Module::default() };
        module(&mut m);
        Flow::of(&m.functions[0]).unwrap();
        m
    }

    fn fast(m: &Module) -> &[Inst] {
        let f = &m.functions[0];
        let Op::GuardInstance { other, ref values, .. } = f.code[1].op else { panic!("{m}") };
        assert_eq!(values, &[2, 1]);
        assert!(matches!(f.code[other].op, Op::Instance { .. }));
        assert_eq!(f.code.iter().filter(|i| matches!(i.op, Op::SetGlobal { .. })).count(), 1);
        &f.code[2..other]
    }

    #[test]
    fn a_projection_in_an_ordinary_body_uses_the_incoming_owner() {
        let m = example(|b, obj, result| {
            let alias = b.reg();
            b.copy(alias, obj);
            b.get_field(result, alias, "first");
            b.call(result, 3, [result]);
            b.ret([result]);
        });
        let body = fast(&m);
        assert!(body.iter().any(|i| matches!(i.op, Op::Copy { dst: 7, src: 1 })));
        assert!(!body.iter().any(|i| matches!(i.op, Op::NewInstance { .. } | Op::GetField { .. } | Op::Call { .. })));
        let Op::Jump { to } = body.last().unwrap().op else { panic!("{m}") };
        assert!(matches!(m.functions[0].code[to].op, Op::Call { .. }));
    }

    #[test]
    fn a_value_moves_to_its_field_before_its_register_gets_another_one() {
        let m = example(|b, obj, result| {
            b.copy(1, 3);
            b.copy(2, 3);
            b.get_field(result, obj, "first");
            b.ret([result]);
        });
        let body = fast(&m);
        let where_is = |op: fn(&Op) -> bool| body.iter().position(|i| op(&i.op)).unwrap();
        for r in [1, 2] {
            let kept = body.iter().position(|i| matches!(i.op, Op::Copy { dst, src } if src == r && dst > 7)).unwrap();
            assert!(kept < body.iter().position(|i| matches!(i.op, Op::Copy { dst, src: 3 } if dst == r)).unwrap(), "{m}");
        }
        let result = where_is(|op| matches!(op, Op::Const { dst: 4, value: Const::Nil }));
        let init = where_is(|op| matches!(op, Op::Const { dst: 5, value: Const::Nil }));
        assert!(result < init);
    }

    #[test]
    fn a_backedge_keeps_fields_and_a_call_gets_one_object_in_order() {
        let m = example(|b, obj, result| {
            let (alias, done) = (b.reg(), b.label());
            b.copy(alias, obj);
            let again = b.here();
            b.get_field(result, alias, "second");
            b.set_field(obj, "first", result);
            b.branch(3, true, again);
            b.branch(2, false, done);
            b.call(result, 3, [obj, alias]);
            b.bind(done);
            b.ret([result]);
        });
        let body = fast(&m);
        assert!(body.iter().any(|i| matches!(i.op, Op::Branch { to, .. } if to >= 2 && to < body.len() + 2)));
        assert_eq!(body.iter().filter(|i| matches!(i.op, Op::NewInstance { .. })).count(), 1);
        assert!(body.iter().any(|i| matches!(i.op, Op::Copy { dst: 8, src: 4 })));
        let names: Vec<_> = body.iter().filter_map(|i| match &i.op {
            Op::Const { value: Const::Text(s), .. } => Some(s.as_slice()), _ => None,
        }).collect();
        assert_eq!(names, [b"second".as_slice(), b"first".as_slice()]);
    }

    #[test]
    fn an_unknown_read_before_the_first_gain_keeps_the_original() {
        let m = example(|b, obj, result| {
            b.get_field(result, obj, "inherited");
            b.ret([result]);
        });
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::GuardInstance { .. })));
    }
}
