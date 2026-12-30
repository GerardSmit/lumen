//! Keeps what a function makes for itself alone in registers.
//!
//! A table with fixed names, a list of a fixed length, a closure and the cell of a variable need not be there
//! when every use tells which part of it is meant. Each register that holds one gets a register for every part
//! instead: a copy copies the parts, a read reads one, and a store goes to all registers that hold the
//! same one, which has to be known exactly. Paths that bring different ones to one register join, as they do for
//! any other register. A part is let go when the last register with it is, as the whole was.
//!
//! What anything else can see stays as it is. Where only the last use of a table or a closure shows it, such as an
//! error path that hands it on, it is made there, a table with its names in the same order.
//!
//! The cell of a variable can be made on such a path while the function goes on using it. Its registers are nil
//! until then, and each use after that path asks which it is.
//!
//! The kind of what a register holds is also known for what does stay. Tests of it that are always the same are settled
//! first, which can take away the use that kept something.
use super::inline::{captured_as, read_cell, Holes};
use super::live::{inputs, pads, Ends, MAX_WORDS};
use super::splice::{replace_with, Straight};
use super::{encode::regs_mut, expand, opt, successors, Capture, Const, Flow, FuncId, Function, Hook, Intrinsic, Module, Op, Reg, Rules, Spread};
use crate::aot_abi::{dynamic as abi, ONE_BASED};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) mod instances;
pub(crate) mod regions;

/// Only use the shape when every kind a table can have agrees, including
/// the kinds chosen by a hook or by the module's names.
pub(crate) fn table_answer(kinds: super::Kinds) -> Option<bool> {
    const TABLES: super::Kinds = super::Kinds::of(&[
        abi::ON_OBJECT, abi::ON_CLASS, abi::ON_VALUE, abi::ON_OPAQUE, abi::ON_FUNCTION,
        abi::ON_LIST, abi::ON_TUPLE, abi::ON_MAP, abi::ON_SET, abi::ON_FROZEN_SET,
    ]);
    match kinds.0 & TABLES.0 {
        0 => Some(false),
        all if all == TABLES.0 => Some(true),
        _ => None,
    }
}

/// Functions of more instructions, and those that make more things, stay as they are.
const MOST_CODE: usize = 20_000;
const MOST_SITES: usize = 200;
/// Instructions times things made in a function.
const MOST_WORK: usize = 400_000;
/// Parts of one thing, and registers that a function gets for parts.
const MOST_PARTS: usize = 16;
const MOST_FIELDS: usize = 400;
/// What is inside another thing goes in the round after it.
const ROUNDS: usize = 8;
/// Rounds of finding what has to stay.
const MOST_KEPT: usize = 24;

/// Returns whether anything changed.
pub(crate) fn module(m: &mut Module) -> bool {
    let mut changed = false;
    for id in 0..m.functions.len() {
        for _ in 0..ROUNDS {
            if !function(m, id) { break; }
            changed = true;
        }
    }
    changed
}

/// Calls worth inlining because they consume a local closure. Follow its parts through
/// copies and joins just as for replacement. This only guides the inliner. Replacement
/// checks the actual uses again after the calls have been inlined.
pub(super) fn consumed(m: &Module, id: FuncId, candidates: BTreeMap<usize, FuncId>) -> BTreeSet<usize> {
    let f = &m.functions[id];
    if candidates.is_empty() || !f.code.iter().any(|i| matches!(i.op, Op::Closure { .. })) { return BTreeSet::new(); }
    let Some(all) = Analysis::of(m, id) else { return BTreeSet::new() };
    let Some(states) = all.states() else { return BTreeSet::new() };
    let (mut calls, mut kept) = (Vec::new(), BTreeSet::new());
    for (pc, state) in states.into_iter().enumerate() {
        let Some(mut st) = state else { continue };
        if let (Some(&g), Op::Call { callee, args, receiver, .. }) = (candidates.get(&pc), &f.code[pc].op) {
            // Omit just the callee use. Passing the same value as an argument,
            // even through a different register, still keeps the closure.
            if !args.open && !args.regs.contains(callee) && receiver.as_ref() != Some(callee) && all.ends.ends(pc, *callee)
                && st.get(callee).is_some_and(|h| all.closure_of(h, g) == Some(true)) {
                calls.push((pc, st.remove(callee).unwrap().sites));
            }
        }
        let step = all.step(&mut st, pc);
        kept.extend(step.kept);
        // The inlined call would take nothing away from these.
        kept.extend(step.build.into_iter().filter(|b| matches!(b.what, Built::Closure(_))).flat_map(|b| b.sites));
    }
    calls.into_iter().filter_map(|(pc, sites)| sites.is_disjoint(&kept).then_some(pc)).collect()
}

fn function(m: &mut Module, id: FuncId) -> bool {
    let f = &m.functions[id];
    let Some(mut all) = Analysis::of(m, id) else { return false };
    let Some(states) = all.states() else { return false };
    let settled: Vec<(usize, Op)> = (0..f.code.len()).filter_map(|pc| match all.step(&mut states[pc].clone()?, pc).act {
        Act::Settled(op) => Some((pc, op)),
        _ => None,
    }).collect();
    if !settled.is_empty() {
        let f = &mut m.functions[id];
        for (pc, op) in settled { f.code[pc].op = op; }
        return opt::function(m, id, true).is_ok();
    }
    let Some(steps) = all.settle(states) else { return false };
    let Some((written, regs)) = write(f, steps) else { return false };
    let f = &mut m.functions[id];
    let before = f.regs;
    rewrite(f, written, regs);
    // A failure leaves a function that does the same.
    let _ = opt::function(m, id, true);
    pack(&mut m.functions[id], before);
    true
}

fn rewrite(f: &mut Function, mut written: BTreeMap<usize, Code>, regs: usize) {
    f.regs = regs;
    replace_with(f, |pc, op, out| match written.remove(&pc) {
        Some((ops, branches)) => {
            out.extend(ops);
            branches
        }
        None => {
            out.push(op);
            vec![]
        }
    });
}

/// Drop the registers from `first` on that nothing uses. None of them is one of several in a row.
fn pack(f: &mut Function, first: Reg) {
    let mut used = BTreeSet::new();
    for i in &f.code { i.op.visit(&mut |r, _| if r >= first { used.insert(r); }); }
    let places: BTreeMap<Reg, Reg> = used.into_iter().zip(first..).collect();
    f.regs = first + places.len();
    for i in &mut f.code { regs_mut(&mut i.op, &mut |r| if let Some(&to) = places.get(&*r) { *r = to; }); }
}

fn makes(op: &Op) -> bool { matches!(op, Op::New { .. } | Op::NewSized { .. } | Op::NewObject { kind: abi::OBJECT, .. } | Op::Closure { .. } | Op::NewCell { .. }) }

/// A part of something that is made.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Part {
    Name(Vec<u8>),
    At(usize),
    Capture(usize),
    /// What a cell holds.
    Content,
}

/// What a register holds that the function made.
#[derive(Clone, Debug, PartialEq)]
struct Held {
    /// The instructions that can have made it.
    sites: BTreeSet<usize>,
    /// On some path it holds something else.
    other: bool,
    /// Whether another register holds the same one depends on the path.
    torn: bool,
    /// The parts it surely has. When `exact`, all it has, in their order.
    parts: Vec<Part>,
    exact: bool,
    /// The first of the registers that hold the same one.
    same: Reg,
    /// On some path it is there after all, and in all of these registers. For cells.
    there: bool,
}

/// The registers that hold something made here and are still read.
type State = BTreeMap<Reg, Held>;

/// `r` holds something else from here on.
fn forget(st: &mut State, r: Reg) {
    if st.remove(&r).is_none() { return; }
    let Some(first) = st.iter().find(|(_, h)| h.same == r).map(|(&q, _)| q) else { return };
    for h in st.values_mut() { if h.same == r { h.same = first; } }
}

/// The registers that hold what `r` holds, with `r`.
fn sharing(st: &State, r: Reg) -> Vec<Reg> {
    let same = st[&r].same;
    st.iter().filter(|(_, h)| h.same == same).map(|(&q, _)| q).collect()
}

/// What holds on both ways into an instruction.
fn join(a: &State, b: &State) -> State {
    let mut out = State::new();
    let regs: BTreeSet<Reg> = a.keys().chain(b.keys()).copied().collect();
    let same = |st: &State, r: Reg, q: Reg| matches!((st.get(&r), st.get(&q)), (Some(x), Some(y)) if x.same == y.same);
    for &r in &regs {
        let mut held = match (a.get(&r), b.get(&r)) {
            (Some(x), Some(y)) => {
                let alike = x.parts == y.parts && x.exact && y.exact;
                Held {
                    sites: x.sites.union(&y.sites).copied().collect(),
                    other: x.other || y.other,
                    torn: x.torn || y.torn,
                    parts: x.parts.iter().filter(|p| y.parts.contains(p)).cloned().collect(),
                    exact: alike,
                    same: r,
                    there: x.there || y.there,
                }
            }
            (Some(x), None) | (None, Some(x)) => Held { other: true, parts: vec![], exact: false, same: r, ..x.clone() },
            (None, None) => continue,
        };
        for &q in &regs {
            if q == r { continue; }
            let (x, y) = (same(a, r, q), same(b, r, q));
            held.torn |= x != y;
            if x && y { held.same = held.same.min(q); }
        }
        out.insert(r, held);
    }
    out
}

/// What becomes of an instruction.
#[derive(Clone, Debug, Default)]
enum Act {
    #[default]
    Leave,
    /// `dst` gets the parts from these registers, or captures of the function.
    Make { dst: Reg, parts: Vec<(Part, Capture)> },
    /// With `whole`, the register can also hold something else, that nothing uses, or a cell that is there.
    Copy { dst: Reg, src: Reg, parts: Vec<Part>, whole: bool },
    Read { dst: Reg, on: Reg, part: Part },
    /// Reading a hole fails when `checked`. With `there`, the cell can be there, which is then read as this says.
    ReadCell { dst: Reg, on: Reg, checked: bool, there: Option<bool> },
    /// `on` are all registers that hold it.
    Write { on: Vec<Reg>, part: Part, src: Reg, shown: bool, there: bool },
    Take { first: Reg, on: Reg, count: usize, held: usize },
    /// Its elements stand in the place of the list in the operation.
    Spread { on: Reg, held: usize },
    LetGo { on: Reg, parts: Vec<Part> },
    /// What a question about something has for an answer when it is not there: then nobody else can have changed it.
    Answer(Op),
    /// This does the same whether or not anything is replaced.
    Settled(Op),
}

/// Something that is made after all, where it is last used, or a cell where something else gets it.
#[derive(Clone, Debug)]
struct Build {
    reg: Reg,
    what: Built,
    parts: Vec<Part>,
    /// Where it was made before.
    sites: BTreeSet<usize>,
}

#[derive(Clone, Debug)]
enum Built {
    /// A table of this kind.
    Table(u32),
    /// One with the saved prototype and the register whose parts all aliases share.
    Instance { kind: u32, proto: Reg, from: Reg },
    Closure(FuncId),
    /// For all of these registers, unless it can be `there` and is.
    Cell { on: Vec<Reg>, there: bool },
}

#[derive(Default)]
struct Step {
    act: Act,
    build: Vec<Build>,
    /// What has to stay because of the instruction, and what need not be there for it.
    kept: BTreeSet<usize>,
    gains: BTreeSet<usize>,
}

impl Build {
    /// What the registers hold once it is made. Those of what is made for its last use do not count any more.
    fn is_there(&self, st: &mut State) {
        let Built::Cell { on, .. } = &self.what else { return };
        for r in on { if let Some(h) = st.get_mut(r) { h.there = true; } }
    }
}

struct Analysis<'m> {
    m: &'m Module,
    f: &'m Function,
    ends: Ends,
    pads: Vec<Vec<usize>>,
    /// The registers that receive an exception, by handler.
    caught: BTreeMap<usize, BTreeSet<Reg>>,
    straight: Straight,
    holes: Holes,
    /// Some cell can hold a hole.
    unset: bool,
    /// Registers that others read too.
    fixed: BTreeSet<Reg>,
    /// Captures of the function that are values, not cells.
    values: Vec<bool>,
    /// What stays.
    kept: BTreeSet<usize>,
}

impl<'m> Analysis<'m> {
    fn of(m: &'m Module, id: FuncId) -> Option<Self> {
        let f = &m.functions[id];
        let made = f.code.iter().filter(|i| makes(&i.op)).count();
        Self::for_sites(m, id, made)
    }

    fn for_sites(m: &'m Module, id: FuncId, made: usize) -> Option<Self> {
        let f = &m.functions[id];
        if made == 0 || made > MOST_SITES || f.traits.elsewhere || f.code.len() > MOST_CODE || f.code.len() * made > MOST_WORK
            || f.code.len().saturating_mul(f.regs.div_ceil(64).max(1)) > MAX_WORDS { return None; }
        let flow = Flow::of(f).ok()?;
        let mut caught: BTreeMap<usize, BTreeSet<Reg>> = BTreeMap::new();
        for i in &f.code { if let Op::Enter { handler, value, .. } = i.op { caught.entry(handler).or_default().insert(value); } }
        if let Some(h) = f.frame_handler { caught.entry(h.at).or_default().insert(h.value); }
        let holes = Holes::of(f);
        let unset = f.code.iter().enumerate().any(|(pc, i)| matches!(i.op, Op::NewCell { src, .. } | Op::SetCell { src, .. } if holes.at(f, pc, src)));
        let outer = f.code.iter().any(|i| matches!(&i.op, Op::Closure { captures, .. } if captures.iter().any(|c| matches!(c, Capture::Outer(_)))));
        let values = (0..f.captures).map(|i| outer && captured_as(m, id, i, &mut BTreeSet::new()) == (false, true)).collect();
        Some(Self {
            m, f, ends: Ends::of(f), pads: pads(f, &flow), caught, straight: Straight::of(f), holes, unset,
            fixed: f.locals.iter().map(|l| l.reg).chain(0..inputs(f)).collect(), values, kept: BTreeSet::new(),
        })
    }

    /// What registers hold before each instruction that control reaches.
    fn states(&self) -> Option<Vec<Option<State>>> {
        let n = self.f.code.len();
        let mut states: Vec<Option<State>> = vec![None; n];
        states[0] = Some(State::new());
        let (mut work, mut fuel) = (BTreeSet::from([0]), 40 * n + 1000);
        while let Some(pc) = work.pop_first() {
            fuel = fuel.checked_sub(1)?;
            let before = states[pc].clone()?;
            let mut st = before.clone();
            let step = self.step(&mut st, pc);
            let mut enter = |to: usize, mut st: State| {
                if to >= n { return; }
                let dead: Vec<Reg> = st.keys().copied().filter(|&r| self.ends.free_at(to, r)).collect();
                for r in dead { forget(&mut st, r); }
                let next = match &states[to] { Some(old) => join(old, &st), None => st };
                if states[to].as_ref() != Some(&next) {
                    states[to] = Some(next);
                    work.insert(to);
                }
            };
            for &h in &self.pads[pc] {
                let mut st = before.clone();
                for b in &step.build { b.is_there(&mut st); }
                for &r in self.caught.get(&h).into_iter().flatten() { forget(&mut st, r); }
                enter(h, st);
            }
            for to in successors(pc, &self.f.code[pc].op) { enter(to, st.clone()); }
        }
        Some(states)
    }

    /// Find what has to stay, and say what becomes of each instruction. None when all stays.
    fn settle(&mut self, mut states: Vec<Option<State>>) -> Option<Vec<Step>> {
        for _ in 0..MOST_KEPT {
            let steps: Vec<Step> = states.iter().enumerate()
                .map(|(pc, st)| st.clone().map_or_else(Step::default, |mut st| self.step(&mut st, pc))).collect();
            // Making something later has to be worth something. A cell that is there costs each use a test.
            let gains: BTreeSet<usize> = steps.iter().flat_map(|s| s.gains.iter().copied()).collect();
            let mut places: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
            for (pc, step) in steps.iter().enumerate() {
                for b in &step.build { for &site in &b.sites { places.entry(site).or_default().insert(pc); } }
            }
            let cell = |site: usize| matches!(self.f.code[site].op, Op::NewCell { .. });
            let won: BTreeSet<usize> = places.iter()
                .filter(|(&site, at)| !cell(site) && gains.contains(&site) || self.avoids(site, at)).map(|(&site, _)| site).collect();
            let mut kept: BTreeSet<usize> = steps.iter().flat_map(|s| &s.build)
                .filter(|b| b.sites.is_disjoint(&won)).flat_map(|b| b.sites.iter().copied()).collect();
            // What stays does not take the things in it apart, so these can be made where it is.
            let taken = steps.iter().enumerate().filter(|(pc, s)| !(matches!(s.act, Act::Make { .. }) && kept.contains(pc)));
            let more: Vec<usize> = taken.flat_map(|(_, s)| s.kept.iter().copied()).collect();
            kept.extend(more);
            if kept.is_empty() { return steps.iter().any(|s| matches!(s.act, Act::Make { .. })).then_some(steps); }
            self.kept.extend(kept);
            states = self.states()?;
        }
        None
    }

    /// Whether control can go from `site` to the end of the function or back there by none of the instructions `at`.
    fn avoids(&self, site: usize, at: &BTreeSet<usize>) -> bool {
        let code = &self.f.code;
        let (mut seen, mut work) = (BTreeSet::new(), vec![site]);
        while let Some(pc) = work.pop() {
            let mut ends = true;
            for to in successors(pc, &code[pc].op).filter(|&to| to < code.len()) {
                ends = false;
                if to == site { return true; }
                if !at.contains(&to) && seen.insert(to) { work.push(to); }
            }
            if ends { return true; }
        }
        false
    }

    fn rules(&self, pc: usize) -> Rules { self.m.rules_at(self.f, pc) }
    fn named(&self, hook: Hook) -> bool { self.m.library.hooks.iter().any(|(h, _)| *h == hook) }

    /// Whether the program can change how lists are gone over.
    fn steps_differ(&self, rules: Rules) -> bool { rules.has(Rules::PROTOTYPE_FIELD) && self.named(Hook::Iterate) }

    /// The constant in `r` before `pc`.
    fn constant(&self, pc: usize, r: Reg) -> Option<&Const> {
        let (at, _) = self.straight.origin(self.f, pc, r)?;
        if let Op::Const { value, .. } = &self.f.code[at].op { Some(value) } else { None }
    }

    /// What the instruction makes, when each part of it is known.
    fn made(&self, pc: usize) -> Option<(Reg, Vec<(Part, Capture)>)> {
        if self.kept.contains(&pc) { return None; }
        let rules = self.rules(pc);
        let tables = |kind: u32| match kind {
            abi::OBJECT => !rules.has(Rules::FIELD_ROLES) && !rules.has(Rules::NIL_REMOVES),
            abi::MAP => !rules.has(Rules::PROTOTYPE_FIELD) && !(rules.has(Rules::NIL_REMOVES) && rules.has(Rules::MISSING_THROWS)),
            abi::LIST | abi::TUPLE => !rules.has(Rules::NIL_REMOVES),
            _ => false,
        };
        let (dst, parts): (Reg, Vec<(Part, Capture)>) = match &self.f.code[pc].op {
            Op::New { dst, kind, items } if tables(*kind) => {
                let parts = if matches!(*kind, abi::OBJECT | abi::MAP) {
                    if items.len() % 2 != 0 { return None; }
                    items.chunks(2).map(|kv| Some((name(self.constant(pc, kv[0])?)?, kv[1]))).collect::<Option<Vec<_>>>()?
                } else {
                    items.iter().enumerate().map(|(i, &r)| (Part::At(i), r)).collect()
                };
                if parts.iter().any(|&(_, r)| self.holes.at(self.f, pc, r)) { return None; }
                (*dst, parts.into_iter().map(|(p, r)| (p, Capture::Reg(r))).collect())
            }
            Op::NewSized { dst, kind: kind @ (abi::OBJECT | abi::MAP), .. } if tables(*kind) => (*dst, vec![]),
            Op::NewObject { dst, kind: abi::OBJECT, .. } if tables(abi::OBJECT) => (*dst, vec![]),
            Op::Closure { dst, captures, .. } => {
                if captures.iter().any(|c| matches!(c, Capture::Outer(i) if !self.values[*i])) { return None; }
                (*dst, captures.iter().enumerate().map(|(i, &c)| (Part::Capture(i), c)).collect())
            }
            Op::NewCell { dst, src } => (*dst, vec![(Part::Content, Capture::Reg(*src))]),
            _ => return None,
        };
        (parts.len() <= MOST_PARTS && !self.fixed.contains(&dst)).then_some((dst, parts))
    }

    /// The kind of table that `h` is for certain.
    fn table(&self, h: &Held) -> Option<u32> {
        if h.other { return None; }
        let mut kinds = h.sites.iter().map(|&at| match self.f.code[at].op {
            Op::New { kind, .. } | Op::NewSized { kind, .. } | Op::NewObject { kind, .. } => Some(kind),
            Op::Instance { .. } => Some(abi::OBJECT),
            _ => None,
        });
        let first = kinds.next()??;
        kinds.all(|k| k == Some(first)).then_some(first)
    }

    fn inherits(&self, h: &Held) -> bool {
        h.sites.iter().any(|&at| matches!(self.f.code[at].op, Op::NewObject { .. } | Op::Instance { .. }))
    }

    /// Whether `h` is a closure of `g`, when that is the same on every path.
    fn closure_of(&self, h: &Held, g: FuncId) -> Option<bool> {
        if h.other { return None; }
        let mut each = h.sites.iter().map(|&at| matches!(self.f.code[at].op, Op::Closure { function, .. } if function == g));
        let first = each.next()?;
        each.all(|x| x == first).then_some(first)
    }

    fn cell(&self, h: &Held) -> bool { !h.other && h.sites.iter().all(|&at| matches!(self.f.code[at].op, Op::NewCell { .. })) }

    /// The part of the table `h` that `key` means for the operation at `pc`, which looks up an index or a field.
    /// Such an operation on an index can have a hook.
    fn part(&self, pc: usize, h: &Held, key: &Const, hook: Option<Hook>) -> Option<Part> {
        let (kind, rules) = (self.table(h)?, self.rules(pc));
        if hook.is_some_and(|hook| (kind == abi::OBJECT || rules.has(Rules::PROTOTYPE_FIELD)) && self.named(hook)) { return None; }
        match kind {
            abi::OBJECT | abi::MAP => {
                if !rules.has(Rules::FIELDS_ARE_KEYS) && hook.is_some() == (kind == abi::OBJECT) { return None; }
                name(key)
            }
            _ => {
                hook?;
                let at = match *key {
                    Const::Int(n) => n,
                    Const::Int32(n) => i64::from(n),
                    Const::Num(n) if rules.has(Rules::DOUBLE_NUMBERS) && n.fract() == 0.0 && (0.0..1e6).contains(&n) => n as i64,
                    _ => return None,
                };
                usize::try_from(at.checked_sub(i64::from(rules.index() == ONE_BASED))?).ok().map(Part::At)
            }
        }
    }

    /// Whether the field `name` of what is in `on` is the length of a list.
    fn counts(&self, st: &State, on: Reg, name: &[u8]) -> bool {
        st.get(&on).and_then(|h| self.table(h)) == Some(abi::LIST)
            && self.m.library.properties.iter().any(|(kind, n, id)| *kind == abi::ON_LIST && *id == Intrinsic::Length && n.as_bytes() == name)
    }

    /// The length of the list in `src`.
    fn count(&self, st: &State, pc: usize, dst: Reg, src: Reg) -> Option<(Act, Option<Reg>, bool)> {
        let (h, rules) = (st.get(&src)?, self.rules(pc));
        if !h.exact || !matches!(self.table(h)?, abi::LIST | abi::TUPLE) || rules.has(Rules::PROTOTYPE_FIELD) && self.named(Hook::Len) { return None; }
        let count = h.parts.len();
        let value = if rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(count as f64) } else { Const::Int(count as i64) };
        Some((Act::Answer(Op::Const { dst, value }), Some(src), true))
    }

    /// What an instruction does with something that is made here, the register it is in, and whether that need not
    /// be there for it.
    fn act(&self, st: &State, pc: usize) -> Option<(Act, Option<Reg>, bool)> {
        let has = |h: &Held, part: Part| h.parts.contains(&part).then_some(part);
        let read = |dst: Reg, on: Reg, key: &Const, hook: Option<Hook>| {
            let h = st.get(&on)?;
            Some((Act::Read { dst, on, part: has(h, self.part(pc, h, key, hook)?)? }, Some(on), true))
        };
        let write = |on: Reg, key: &Const, hook: Option<Hook>, src: Reg| {
            let h = st.get(&on)?;
            let part = self.part(pc, h, key, hook)?;
            let kind = self.table(h)?;
            // Something the table inherits from can take a store of a name it lacks.
            let room = h.parts.contains(&part) || kind == abi::MAP && !key.is_own_name() && h.parts.len() < MOST_PARTS;
            if h.torn || !room || kind == abi::TUPLE || self.holes.at(self.f, pc, src) { return None; }
            Some((Act::Write { on: sharing(st, on), part, src, shown: true, there: false }, Some(on), true))
        };
        let define = |on: Reg, key: &Const, src: Reg, shown: bool| {
            let h = st.get(&on)?;
            let part = name(key)?;
            // A table gets a field with such a name once.
            let room = if h.parts.contains(&part) { !key.is_own_name() } else { h.parts.len() < MOST_PARTS };
            if h.torn || !room || self.table(h)? != abi::OBJECT || self.holes.at(self.f, pc, src) { return None; }
            Some((Act::Write { on: sharing(st, on), part, src, shown, there: false }, Some(on), false))
        };
        let settled = |op: Op, on: Reg| Some((Act::Settled(op), Some(on), true));
        match &self.f.code[pc].op {
            Op::Copy { dst, src } if !self.fixed.contains(dst) => {
                let h = st.get(src)?;
                Some((Act::Copy { dst: *dst, src: *src, parts: h.parts.clone(), whole: h.other || self.cell(h) }, Some(*src), false))
            }
            Op::GetField { dst, on, name: Const::Text(name), called: false } if self.counts(st, *on, name) =>
                self.count(st, pc, *dst, *on),
            Op::GetField { dst, on, name, .. } => read(*dst, *on, name, None),
            Op::GetIndex { dst, on, key } if st.contains_key(on) => read(*dst, *on, self.constant(pc, *key)?, Some(Hook::GetIndex)),
            Op::SetField { on, name, src } => write(*on, name, None, *src),
            Op::SetIndex { on, key, src } if st.contains_key(on) => write(*on, self.constant(pc, *key)?, Some(Hook::SetIndex), *src),
            Op::Define { on, key, src, enumerable } if st.contains_key(on) => define(*on, self.constant(pc, *key)?, *src, *enumerable),
            Op::DefineField { on, name, src } => define(*on, name, *src, true),
            Op::Unpack { first, count, src, how } => {
                let (h, rules) = (st.get(src)?, self.rules(pc));
                let fits = match how { Spread::Pad | Spread::Items => true, Spread::Exact => h.parts.len() == *count, Spread::Rest(_) => false };
                if !fits || !h.exact || !matches!(self.table(h)?, abi::LIST | abi::TUPLE) || rules.has(Rules::ITERATES_PAIRS)
                    || *how != Spread::Items && self.steps_differ(rules) { return None; }
                Some((Act::Take { first: *first, on: *src, count: *count, held: h.parts.len() }, Some(*src), true))
            }
            op @ (Op::CallList { .. } | Op::ConstructList { .. } | Op::NewList { .. } | Op::InitializeList { .. }) => {
                let known = |on: Reg| {
                    let h = st.get(&on)?;
                    (h.exact && matches!(self.table(h)?, abi::LIST | abi::TUPLE)).then_some((on, h.parts.len()))
                };
                let (on, held) = expand::parts(op)?.iter().find_map(|p| if let super::Part::All(r) = *p { known(r) } else { None })?;
                expand::spread(op, on, &vec![on; held])?;
                Some((Act::Spread { on, held }, Some(on), true))
            }
            Op::Release { src } => {
                let h = st.get(src)?;
                if !h.exact || self.table(h).is_none() { return None; }
                Some((Act::LetGo { on: *src, parts: h.parts.clone() }, Some(*src), false))
            }
            Op::BranchNil { test, when, to, .. } => {
                if st.get(test)?.other { return None; }
                settled(if *when { Op::Nop } else { Op::Jump { to: *to } }, *test)
            }
            Op::CheckSet { src, .. } => {
                if st.get(src)?.other { return None; }
                settled(Op::Nop, *src)
            }
            Op::Branch { test, when, to } => {
                if self.table(st.get(test)?)? != abi::OBJECT || self.named(Hook::Truth) || self.named(Hook::Len) { return None; }
                settled(if *when { Op::Jump { to: *to } } else { Op::Nop }, *test)
            }
            Op::IsKind { dst, src, kinds, negate } => {
                let h = st.get(src)?;
                let kind = match self.table(h) {
                    // The prototype can supply a call hook.
                    Some(abi::OBJECT) if !self.inherits(h) => abi::ON_OBJECT,
                    Some(abi::LIST) => abi::ON_LIST,
                    Some(_) => return None,
                    None if !h.other && h.sites.iter().all(|&at| matches!(self.f.code[at].op, Op::Closure { .. })) => abi::ON_FUNCTION,
                    None => return None,
                };
                settled(Op::Const { dst: *dst, value: Const::Bool(kinds.has(kind) != *negate) }, *src)
            }
            Op::Length { dst, src } => self.count(st, pc, *dst, *src),
            Op::StepsPlainly { dst, src } => {
                if !matches!(self.table(st.get(src)?)?, abi::LIST | abi::TUPLE) { return None; }
                let rules = self.rules(pc);
                Some((Act::Answer(match self.steps_differ(rules) {
                    true => Op::Intact { dst: *dst, steps: true },
                    false => Op::Const { dst: *dst, value: Const::Bool(!rules.has(Rules::ITERATES_PAIRS)) },
                }), Some(*src), true))
            }
            Op::IsClosure { dst, src, function } => {
                let is = self.closure_of(st.get(src)?, *function)?;
                settled(Op::Const { dst: *dst, value: Const::Bool(is) }, *src)
            }
            Op::CaptureOf { dst, closure, function, index, .. } => {
                let h = st.get(closure)?;
                if self.closure_of(h, *function) != Some(true) { return None; }
                Some((Act::Read { dst: *dst, on: *closure, part: has(h, Part::Capture(*index))? }, Some(*closure), true))
            }
            Op::GetCell { dst, cell, unset } => {
                let h = st.get(cell)?;
                if !self.cell(h) { return None; }
                Some((Act::ReadCell { dst: *dst, on: *cell, checked: !*unset && self.unset, there: h.there.then_some(*unset) }, Some(*cell), true))
            }
            Op::SetCell { cell, src } => {
                let h = st.get(cell)?;
                if h.torn || !self.cell(h) { return None; }
                Some((Act::Write { on: sharing(st, *cell), part: Part::Content, src: *src, shown: true, there: h.there }, Some(*cell), true))
            }
            op if makes(op) => {
                let (dst, parts) = self.made(pc)?;
                Some((Act::Make { dst, parts }, None, false))
            }
            _ => None,
        }
    }

    /// The last use still has all the parts, in order, and nobody else holds the thing.
    fn last_held<'s>(&self, st: &'s State, pc: usize, r: Reg) -> Option<&'s Held> {
        let (h, op) = (st.get(&r)?, &self.f.code[pc].op);
        let alone = !h.torn && h.exact && !op.open().0 && sharing(st, r).len() == 1 && self.ends.ends(pc, r);
        alone.then_some(h)
    }

    /// [`Analysis::last_held`] for a table. The caller must also restore its prototype.
    fn last_parts<'s>(&self, st: &'s State, pc: usize, r: Reg) -> Option<(&'s Held, u32)> {
        let h = self.last_held(st, pc, r).filter(|_| !self.rules(pc).has(Rules::NIL_REMOVES))?;
        Some((h, self.table(h)?))
    }

    /// The table or closure in `r`, when the instruction at `pc` is the last to use it, so that it can be made there: from
    /// then on nobody can tell when it was.
    fn last(&self, st: &State, pc: usize, r: Reg) -> Option<Build> {
        let h = self.last_held(st, pc, r)?;
        let what = match self.f.code[*h.sites.first()?].op {
            Op::Closure { function, .. } if self.closure_of(h, function) == Some(true) => Built::Closure(function),
            // Rebuilding just the own fields would lose the prototype.
            _ => Built::Table(self.last_parts(st, pc, r).filter(|_| !self.inherits(h))?.1),
        };
        Some(Build { reg: r, what, parts: h.parts.clone(), sites: h.sites.clone() })
    }

    /// The cell in `r`, when the instruction at `pc` gives it to something else and the function can tell from its
    /// registers that it is there from then on.
    fn handed(&self, st: &State, pc: usize, r: Reg, on: Option<Reg>, act: &Act) -> Option<Build> {
        let h = st.get(&r)?;
        // What gets the parts of another thing has the cell in the round after this one.
        if h.torn || !self.cell(h) || matches!(act, Act::Make { .. }) || self.f.code[pc].op.open().0
            || on.and_then(|on| st.get(&on)).is_some_and(|other| other.same == h.same) { return None; }
        Some(Build { reg: r, what: Built::Cell { on: sharing(st, r), there: h.there }, parts: h.parts.clone(), sites: h.sites.clone() })
    }

    /// Run the instruction at `pc` on what registers hold before it.
    fn step(&self, st: &mut State, pc: usize) -> Step {
        let op = &self.f.code[pc].op;
        let mut out = Step::default();
        // The register of the exception is written where the handler starts.
        if st.is_empty() && !makes(op) || matches!(op, Op::Enter { .. }) || matches!(op, Op::Copy { dst, src } if dst == src) { return out; }
        let mut on = None;
        if let Some((act, r, gains)) = self.act(st, pc) {
            if let (Some(r), true) = (r, gains) { out.gains.extend(&st[&r].sites); }
            (out.act, on) = (act, r);
        }
        let (mut uses, mut writes) = (vec![], vec![]);
        op.visit(&mut |r, written| if written { writes.push(r) } else { uses.push(r) });
        if let Some(at) = on.and_then(|on| uses.iter().position(|&r| r == on)) { uses.remove(at); }
        uses.sort_unstable();
        uses.dedup();
        for r in uses {
            let Some(h) = st.get(&r) else { continue };
            if out.build.iter().any(|b| matches!(&b.what, Built::Cell { on, .. } if on.contains(&r))) { continue; }
            match self.last(st, pc, r).filter(|_| on != Some(r)).or_else(|| self.handed(st, pc, r, on, &out.act)) {
                Some(build) => out.build.push(build),
                None => out.kept.extend(&h.sites),
            }
        }
        for b in &out.build { b.is_there(st); }
        let new = match &out.act {
            Act::Copy { dst, src, .. } => Some((*dst, st[src].clone())),
            Act::Make { dst, parts } => {
                let mut names: Vec<Part> = vec![];
                for (part, _) in parts { if !names.contains(part) { names.push(part.clone()); } }
                Some((*dst, Held { sites: BTreeSet::from([pc]), other: false, torn: false, parts: names, exact: true, same: *dst, there: false }))
            }
            Act::Write { on, part, shown, .. } => {
                for r in on {
                    let Some(h) = st.get_mut(r) else { continue };
                    h.exact &= *shown;
                    if !h.parts.contains(part) { h.parts.push(part.clone()); }
                }
                None
            }
            _ => None,
        };
        for w in writes { forget(st, w); }
        if let Some((dst, mut held)) = new {
            // The first register of those that share it can have been `dst`.
            if let Act::Copy { src, .. } = &out.act { held.same = st.get(src).map_or(dst, |h| h.same); }
            st.insert(dst, held);
            let same = st[&dst].same;
            if same > dst { for h in st.values_mut() { if h.same == same { h.same = dst; } } }
        }
        out
    }
}

/// A name that a table simply has. The runtime answers some that start in a special way itself, and numbers can
/// stand for positions.
fn name(key: &Const) -> Option<Part> {
    let Const::Text(text) = key else { return None };
    let special = !key.is_own_name() && (text.starts_with(b"__") || text.first().is_none_or(|c| matches!(c, 0 | b'-' | b'0'..=b'9')));
    (!special).then(|| Part::Name(text.clone()))
}

/// Code for an instruction, with its branches and where each goes in it.
type Code = (Vec<Op>, Vec<(usize, usize)>);

/// The code for the instructions that change, and how many registers the function has with it.
fn write(f: &Function, steps: Vec<Step>) -> Option<(BTreeMap<usize, Code>, usize)> {
    write_from(f, f.regs, &BTreeMap::new(), steps.into_iter().enumerate())
}

fn write_from(f: &Function, first: Reg, shared: &BTreeMap<(Reg, Part), Reg>, steps: impl IntoIterator<Item = (usize, Step)>)
    -> Option<(BTreeMap<usize, Code>, usize)>
{
    // Stands for the registers that only one instruction uses: for a hole, and for the names of a table that is made.
    const SCRATCH: Reg = Reg::MAX;
    let mut fields: BTreeMap<(Reg, Part), Reg> = BTreeMap::new();
    let mut field = |r: Reg, part: Part| {
        let next = first + fields.len();
        let key = (r, part);
        shared.get(&key).copied().unwrap_or_else(|| *fields.entry(key).or_insert(next))
    };
    let (mut out, mut size) = (BTreeMap::new(), 0);
    for (pc, step) in steps {
        if step.build.is_empty() && matches!(step.act, Act::Leave) { continue; }
        let (mut ops, mut branches) = (vec![], vec![]);
        for Build { reg, what, parts, .. } in step.build {
            let kind = match what {
                Built::Cell { on, there } => {
                    let at = ops.len();
                    if there { ops.push(Op::BranchNil { test: reg, when: false, empty: false, to: 0 }); }
                    ops.push(Op::NewCell { dst: reg, src: field(reg, Part::Content) });
                    ops.extend(on.into_iter().filter(|&r| r != reg).map(|dst| Op::Copy { dst, src: reg }));
                    if there { branches.push((at, ops.len())); }
                    continue;
                }
                Built::Table(kind) => kind,
                Built::Instance { kind, proto, from } => {
                    ops.push(Op::NewObject { dst: reg, kind, proto });
                    for part in parts {
                        let Part::Name(text) = &part else { return None };
                        let key = field(SCRATCH, Part::At(0));
                        ops.push(Op::Const { dst: key, value: Const::Text(text.clone()) });
                        ops.push(Op::Define { on: reg, key, src: field(from, part), enumerable: true });
                    }
                    continue;
                }
                Built::Closure(function) => {
                    let captures = parts.into_iter().map(|part| Capture::Reg(field(reg, part))).collect();
                    ops.push(Op::Closure { dst: reg, function, captures });
                    continue;
                }
            };
            let mut items = vec![];
            for (n, part) in parts.into_iter().enumerate() {
                if let Part::Name(text) = &part {
                    let key = field(SCRATCH, Part::At(n));
                    ops.push(Op::Const { dst: key, value: Const::Text(text.clone()) });
                    items.push(key);
                }
                items.push(field(reg, part));
            }
            ops.push(Op::New { dst: reg, kind, items });
        }
        match step.act {
            Act::Leave => ops.push(f.code[pc].op.clone()),
            Act::Make { dst, parts } => {
                for (part, from) in parts {
                    let to = field(dst, part);
                    if matches!(from, Capture::Reg(src) if src == to) { continue; }
                    ops.push(match from { Capture::Reg(src) => Op::Copy { dst: to, src }, Capture::Outer(index) => Op::GetCapture { dst: to, index } });
                }
                // What it held goes, as before.
                ops.push(Op::Const { dst, value: Const::Nil });
            }
            Act::Copy { dst, src, parts, whole } => {
                if whole { ops.push(Op::Copy { dst, src }); }
                for part in parts {
                    let from = field(src, part.clone());
                    ops.push(Op::Copy { dst: field(dst, part), src: from });
                }
            }
            Act::Read { dst, on, part } => ops.push(Op::Copy { dst, src: field(on, part) }),
            Act::ReadCell { dst, on, checked, there } => {
                let test = there.map(|unset| {
                    ops.extend([
                        Op::BranchNil { test: on, when: true, empty: false, to: 0 },
                        Op::GetCell { dst, cell: on, unset },
                        Op::Jump { to: 0 },
                    ]);
                    ops.len() - 3
                });
                if let Some(at) = test { branches.push((at, ops.len())); }
                let cell = field(on, Part::Content);
                if checked {
                    branches.extend(read_cell(dst, cell, field(SCRATCH, Part::Content), &mut ops));
                } else {
                    ops.push(Op::Copy { dst, src: cell });
                }
                if let Some(at) = test { branches.push((at + 2, ops.len())); }
            }
            Act::Write { on, part, src, there, .. } => {
                for &r in &on { ops.push(Op::Copy { dst: field(r, part.clone()), src }); }
                if there {
                    let cell = on[0];
                    branches.push((ops.len(), ops.len() + 2));
                    ops.extend([Op::BranchNil { test: cell, when: true, empty: false, to: 0 }, Op::SetCell { cell, src }]);
                }
            }
            Act::Take { first, on, count, held } => for i in 0..count {
                ops.push(if i < held { Op::Copy { dst: first + i, src: field(on, Part::At(i)) } } else { Op::Const { dst: first + i, value: Const::Nil } });
            },
            Act::Spread { on, held } => {
                let taken: Vec<Reg> = (0..held).map(|i| field(on, Part::At(i))).collect();
                ops.push(expand::spread(&f.code[pc].op, on, &taken)?);
            }
            Act::LetGo { on, parts } => for part in parts { ops.push(Op::Release { src: field(on, part) }); },
            Act::Settled(op) | Act::Answer(op) => ops.push(op),
        }
        if ops.is_empty() { ops.push(Op::Nop); }
        size += ops.len();
        out.insert(pc, (ops, branches));
    }
    (fields.len() <= MOST_FIELDS && size <= 2 * f.code.len() + MOST_FIELDS).then(|| (out, first + fields.len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::inline::tests::{checked, looped_main, outcome};
    use crate::ir::{Args, Arith, Builder, Compare};

    /// The program after the pass, which has to do the same, and how much its first function still makes.
    fn replaced(functions: Vec<Function>) -> (Module, usize) {
        let mut m = checked(functions);
        let before = outcome(&m);
        module(&mut m);
        super::super::verify::module(&m).unwrap();
        assert_eq!(outcome(&m), before, "{m}");
        let left = m.functions[0].code.iter().filter(|i| makes(&i.op)).count();
        (m, left)
    }

    fn main(body: impl FnOnce(&mut Builder)) -> Function {
        let mut b = Builder::new("main", 0);
        body(&mut b);
        b.finish().unwrap()
    }

    fn left(body: impl FnOnce(&mut Builder)) -> usize { replaced(vec![main(body)]).1 }

    fn number(b: &mut Builder, n: f64) -> Reg {
        let r = b.reg();
        b.constant(r, Const::Num(n));
        r
    }

    /// A table of these names and registers in `dst`.
    fn table(b: &mut Builder, dst: Reg, fields: &[(&str, Reg)]) {
        let items = fields.iter().flat_map(|&(name, value)| {
            let key = b.reg();
            b.constant(key, Const::text(name));
            [key, value]
        }).collect();
        b.emit(Op::New { dst, kind: abi::OBJECT, items });
    }

    fn log(b: &mut Builder, on: Reg, name: &str) {
        let out = b.reg();
        b.get_field(out, on, name);
        b.set_global("log", out);
    }

    /// Does `then` when the global counter is not zero, which it is before anything is logged.
    fn sometimes(b: &mut Builder, taken: bool, then: impl FnOnce(&mut Builder), other: impl FnOnce(&mut Builder)) {
        let (test, zero, no, end) = (b.reg(), b.reg(), b.label(), b.label());
        b.get_global(test, "count");
        b.constant(zero, Const::Num(if taken { 1000.0 } else { 0.0 }));
        b.emit(Op::BranchCompare { op: Compare::Lt, lhs: test, rhs: zero, when: false, to: no });
        then(b);
        b.jump(end);
        b.bind(no);
        other(b);
        b.bind(end);
    }

    #[test]
    fn an_instance_can_disappear_only_when_its_own_fields_suffice() {
        for (define, escape, remove) in [(true, false, true), (true, true, false), (false, false, false)] {
            let f = main(|b| {
                let (p, obj, val, result) = (b.reg(), b.reg(), b.reg(), b.reg());
                b.get_global(p, "prototype");
                b.emit(Op::NewObject { dst: obj, kind: abi::OBJECT, proto: p });
                b.constant(val, Const::Int(17));
                let name = Const::text("value");
                b.emit(if define { Op::DefineField { on: obj, name, src: val } } else { Op::SetField { on: obj, name, src: val } });
                b.get_field(result, obj, "value");
                b.set_global("log", result);
                if escape { b.set_global("published", obj); }
                b.ret(Args::none());
            });
            let mut m = checked(vec![f]);
            module(&mut m);
            super::super::verify::module(&m).unwrap();
            let remains = m.functions[0].code.iter().any(|i| matches!(i.op, Op::NewObject { .. } | Op::GetField { .. }));
            assert_eq!(remains, !remove, "{m}");
        }
    }

    #[test]
    fn a_table_that_each_turn_makes_again_becomes_registers() {
        let f = looped_main(|b| {
            let (p, x, y) = (b.reg(), number(b, 0.0), number(b, 0.0));
            table(b, p, &[("x", x), ("y", y)]);
        }, |b, n| {
            let (x, y, next) = (b.reg(), b.reg(), b.reg());
            b.get_field(x, 0, "x");
            b.binary(x, Arith::Add, x, Const::Num(1.0));
            b.get_field(y, 0, "y");
            b.binary(y, Arith::Sub, y, n);
            table(b, next, &[("x", x), ("y", y)]);
            b.copy(0, next);
        }, |b| {
            log(b, 0, "x");
            log(b, 0, "y");
            b.ret(Args::none());
        });
        assert_eq!(replaced(vec![f]).1, 0);
    }

    #[test]
    fn two_that_meet_share_the_names_that_both_have() {
        for taken in [false, true] {
            for name in ["x", "z"] {
                let stays = left(|b| {
                    let (p, one, two, there) = (b.reg(), number(b, 1.0), number(b, 2.0), b.label());
                    sometimes(b, taken, |b| table(b, p, &[("x", one), ("y", two)]), |b| table(b, p, &[("z", one), ("x", two)]));
                    b.emit(Op::BranchNil { test: p, when: false, empty: true, to: there });
                    b.fail(abi::TYPE);
                    b.bind(there);
                    log(b, p, name);
                    b.ret(Args::none());
                });
                assert_eq!(stays == 0, name == "x");
            }
        }
    }

    #[test]
    fn a_store_shows_in_every_register_with_the_same_table() {
        let store = |torn: bool, taken: bool| left(|b| {
            let (p, q, one, five) = (b.reg(), b.reg(), number(b, 1.0), number(b, 5.0));
            table(b, p, &[("x", one)]);
            if torn {
                sometimes(b, taken, |b| b.copy(q, p), |b| table(b, q, &[("x", one)]));
            } else {
                b.copy(q, p);
            }
            b.set_field(q, "x", five);
            log(b, p, "x");
            log(b, q, "x");
            b.ret(Args::none());
        });
        assert_eq!(store(false, true), 0);
        // Whether they are the same one depends on the path.
        for taken in [false, true] { assert_eq!(store(true, taken), 2); }
    }

    #[test]
    fn a_register_can_be_nil_only_where_it_is_not_used() {
        for taken in [false, true] {
            let stays = left(|b| {
                let (p, one, none) = (b.reg(), number(b, 1.0), b.label());
                sometimes(b, taken, |b| table(b, p, &[("x", one)]), |b| b.constant(p, Const::Nil));
                b.branch_nil(p, true, none);
                log(b, p, "x");
                b.bind(none);
                b.ret(Args::none());
            });
            assert_eq!(stays, 1);
        }
    }

    #[test]
    fn a_handler_sees_the_stores_before_the_error() {
        let stays = left(|b| {
            let (p, one, two, error, handler) = (b.reg(), number(b, 1.0), number(b, 2.0), b.reg(), b.label());
            table(b, p, &[("x", one)]);
            b.enter(handler, error);
            b.set_field(p, "x", two);
            b.emit(Op::Throw { value: one, keeps_frames: false });
            b.bind(handler);
            log(b, p, "x");
            b.set_global("log", error);
            b.ret(Args::none());
        });
        assert_eq!(stays, 0);
    }

    #[test]
    fn lists_are_read_at_fixed_places_and_unpacked() {
        let list = |at: f64, tuple: bool| left(|b| {
            let (l, one, two, key, out) = (b.reg(), number(b, 1.0), number(b, 2.0), b.reg(), b.reg());
            b.emit(Op::New { dst: l, kind: if tuple { abi::TUPLE } else { abi::LIST }, items: vec![one, two] });
            let first = b.regs(3);
            b.emit(Op::Unpack { first, count: 3, src: l, how: Spread::Pad });
            for r in first..first + 3 { b.set_global("log", r); }
            b.constant(key, Const::Num(at));
            b.emit(Op::GetIndex { dst: out, on: l, key });
            b.set_global("log", out);
            b.ret(Args::none());
        });
        assert_eq!([list(1.0, false), list(0.0, true), list(2.0, false), list(0.5, false), list(-1.0, false)], [0, 0, 1, 1, 1]);
    }

    #[test]
    fn a_field_that_is_the_length_of_a_list_is_known() {
        let stays = |kind: u32, name: &str| {
            let mut m = Module { functions: vec![main(|b| {
                let (l, one, two) = (b.reg(), number(b, 1.0), number(b, 2.0));
                b.emit(Op::New { dst: l, kind, items: vec![one, two] });
                log(b, l, name);
                b.ret(Args::none());
            })], init: vec![0], ..Module::default() };
            m.library.properties = vec![(abi::ON_LIST, "size".into(), Intrinsic::Length), (abi::ON_LIST, "first".into(), Intrinsic::ListPop)];
            module(&mut m);
            m.functions[0].code.iter().any(|i| matches!(i.op, Op::New { .. }))
        };
        assert_eq!([stays(abi::LIST, "size"), stays(abi::LIST, "first"), stays(abi::LIST, "other"), stays(abi::MAP, "size")], [false, true, true, true]);
    }

    #[test]
    fn the_elements_of_a_list_take_its_place_among_the_parts() {
        let program = |before: bool, after: bool| {
            let main = main(|b| {
                let (f, l, one, two, out) = (b.reg(), b.reg(), number(b, 1.0), number(b, 2.0), b.reg());
                b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
                b.emit(Op::New { dst: l, kind: abi::LIST, items: vec![one, two] });
                if before { b.set_global("seen", l); }
                b.emit(Op::CallList { dst: out, callee: f, receiver: None, parts: vec![super::super::Part::One(two), super::super::Part::All(l)], names: None });
                if after { b.set_global("seen", l); }
                b.set_global("log", out);
                b.ret(Args::none());
            });
            let mut g = Builder::new("sum", 3);
            g.binary(0, Arith::Sub, 0usize, 1usize);
            g.binary(0, Arith::Mul, 0usize, 2usize);
            g.ret([0]);
            let mut m = Module { init: vec![0], functions: vec![main, g.finish().unwrap()], ..Module::default() };
            m.check().unwrap();
            module(&mut m);
            super::super::verify::module(&m).unwrap();
            m
        };
        let m = program(false, false);
        let code = &m.functions[0].code;
        assert!(!code.iter().any(|i| matches!(i.op, Op::New { .. } | Op::CallList { .. })), "{m}");
        let args = code.iter().find_map(|i| match &i.op { Op::Call { args, .. } => Some(args.regs.clone()), _ => None }).unwrap();
        assert_eq!((args.len(), args[0]), (3, 3), "{m}");
        for (&r, from) in args[1..].iter().zip([2, 3]) {
            assert!(r == from || code.iter().any(|i| matches!(i.op, Op::Copy { dst, src } if (dst, src) == (r, from))), "{m}");
        }
        let place = |m: &Module, which: fn(&Op) -> bool| m.functions[0].code.iter().position(|i| which(&i.op));
        // Who sees the list only after the call gets one that is made then.
        let m = program(false, true);
        let (call, made) = (place(&m, |op| matches!(op, Op::Call { .. })), place(&m, |op| matches!(op, Op::New { .. })));
        assert!(call.is_some() && call < made, "{m}");
        let m = program(true, false);
        assert!(place(&m, |op| matches!(op, Op::CallList { .. })).is_some(), "{m}");
    }

    #[test]
    fn what_others_can_see_or_what_is_not_known_stays() {
        let after = |use_it: &dyn Fn(&mut Builder, Reg, Reg)| left(|b| {
            let (p, one) = (b.reg(), number(b, 1.0));
            table(b, p, &[("x", one)]);
            use_it(b, p, one);
            log(b, p, "x");
            b.ret(Args::none());
        });
        assert_eq!(after(&|_, _, _| {}), 0);
        assert_eq!(after(&|b, p, _| b.set_global("log", p)), 1);
        // It might inherit the name, or a setter of it.
        assert_eq!(after(&|b, p, _| log(b, p, "toString")), 1);
        assert_eq!(after(&|b, p, one| b.set_field(p, "y", one)), 1);
        assert_eq!(after(&|b, p, one| {
            b.set_field(p, "x", p);
            b.set_field(p, "x", one);
        }), 1);
        // A name it gets for itself.
        assert_eq!(after(&|b, p, one| {
            let key = b.reg();
            b.constant(key, Const::text("y"));
            b.emit(Op::Define { on: p, key, src: one, enumerable: true });
            log(b, p, "y");
        }), 0);
        // One that another table has goes with that table.
        assert_eq!(after(&|b, p, _| {
            let (outer, inner) = (b.reg(), b.reg());
            table(b, outer, &[("p", p)]);
            b.get_field(inner, outer, "p");
            log(b, inner, "x");
        }), 0);
    }

    const OWN: &str = "\0\u{10f800}\u{10fc00}x";

    #[test]
    fn names_that_the_runtime_answers_are_not_parts() {
        for key in ["x", OWN] { assert_eq!(name(&Const::text(key)), Some(Part::Name(key.into()))); }
        for key in ["", "0", "-1", "12", "__index", "\0init"] { assert_eq!(name(&Const::text(key)), None); }
        assert_eq!(name(&Const::Num(1.0)), None);
    }

    #[test]
    fn a_field_that_only_the_table_has_is_added_once() {
        for twice in [false, true] {
            let stays = left(|b| {
                let (p, one, key, x) = (b.reg(), number(b, 1.0), b.reg(), b.reg());
                table(b, p, &[("x", one)]);
                b.constant(key, Const::text(OWN));
                for _ in 0..1 + usize::from(twice) { b.emit(Op::Define { on: p, key, src: one, enumerable: true }); }
                b.get_field(x, p, OWN);
                b.set_global("log", x);
                b.ret(Args::none());
            });
            assert_eq!(stays, usize::from(twice));
        }
    }

    #[test]
    fn a_supplied_argument_can_be_made_only_on_the_paths_that_hand_it_on() {
        for first in [false, true] {
            for second in [false, true] {
                let mut m = checked(vec![main(|b| {
                    let (p, one, hole, given) = (b.reg(), number(b, 1.0), b.reg(), b.label());
                    table(b, p, &[("x", one)]);
                    b.constant(hole, Const::Hole);
                    b.emit(Op::BranchCompare { op: Compare::Strict, lhs: p, rhs: hole, when: false, to: given });
                    b.fail(abi::TYPE);
                    b.bind(given);
                    for taken in [first, second] {
                        sometimes(b, taken, |b| {
                            b.set_global("log", p);
                            b.ret(Args::none());
                        }, |b| log(b, p, "x"));
                    }
                    b.ret(Args::none());
                })]);
                let before = outcome(&m);
                module(&mut m);
                super::super::branches::module(&mut m);
                super::super::copies::module(&mut m);
                module(&mut m);
                m.fit();
                super::super::verify::module(&m).unwrap();
                assert_eq!(outcome(&m), before, "{m}");
                let mut tests = 0;
                let mut made = 0;
                for i in &m.functions[0].code {
                    match i.op {
                        Op::BranchCompare { .. } => tests += 1,
                        Op::New { .. } => {
                            made += 1;
                            assert_eq!(tests, made, "{m}");
                        }
                        Op::GetField { .. } => panic!("{m}"),
                        _ => {}
                    }
                }
                assert_eq!(made, 2, "{m}");
            }
        }
    }

    #[test]
    fn a_table_that_a_rare_path_hands_on_is_made_there() {
        let handed = |taken: bool, again: bool, read: bool| replaced(vec![main(|b| {
            let (p, one, two) = (b.reg(), number(b, 1.0), number(b, 2.0));
            table(b, p, &[("x", one), ("a", two)]);
            if read { log(b, p, "a"); }
            sometimes(b, taken, |b| b.set_global("log", p), |_| {});
            if again { log(b, p, "x"); }
            b.ret(Args::none());
        })]);
        let place = |m: &Module| m.functions[0].code.iter().position(|i| matches!(i.op, Op::New { .. })).unwrap();
        let test = |m: &Module| m.functions[0].code.iter().position(|i| matches!(i.op, Op::BranchCompare { .. })).unwrap();
        for taken in [false, true] {
            let (m, count) = handed(taken, false, true);
            assert!(count == 1 && place(&m) > test(&m), "{m}");
            let (m, count) = handed(taken, false, false);
            assert!(count == 1 && place(&m) > test(&m), "{m}");
            // It is used after that.
            let (m, count) = handed(taken, true, true);
            assert!(count == 1 && place(&m) < test(&m), "{m}");
        }
    }

    #[test]
    fn a_closure_that_only_some_paths_need_is_made_on_them() {
        // `g` gives what it captured, with one more.
        let made = |taken: bool, always: bool, joined: bool| {
            let mut g = Builder::new("g", 0);
            g.function().captures = 1;
            let r = g.reg();
            g.emit(Op::GetCapture { dst: r, index: 0 });
            g.binary(r, Arith::Add, r, Const::Num(1.0));
            g.ret([r]);
            replaced(vec![main(|b| {
                let (f, held, out) = (b.reg(), number(b, 6.0), number(b, 3.0));
                b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(held)] });
                // It has what the variable was when it was made.
                b.constant(held, Const::Num(8.0));
                if joined { sometimes(b, taken, |b| b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(held)] }), |_| {}); }
                sometimes(b, taken, |b| b.call(out, f, []), |b| if always { b.call(out, f, []) });
                b.set_global("log", out);
                b.ret(Args::none());
            }), g.finish().unwrap()])
        };
        let place = |m: &Module| m.functions[0].code.iter().position(|i| matches!(i.op, Op::Closure { .. })).unwrap();
        let test = |m: &Module| m.functions[0].code.iter().position(|i| matches!(i.op, Op::BranchCompare { .. })).unwrap();
        for taken in [false, true] {
            let (m, count) = made(taken, false, false);
            assert!(count == 1 && place(&m) > test(&m), "{m}");
            let (m, count) = made(taken, true, false);
            assert!(count == 1 && place(&m) < test(&m), "{m}");
            let (m, count) = made(taken, false, true);
            assert!(count == 1 && place(&m) > test(&m), "{m}");
        }
    }

    #[test]
    fn a_variable_that_a_rare_path_shares_is_in_a_register_until_then() {
        // `g` adds one to the variable that it captured and gives it.
        let shared = |taken: bool, again: bool, copied: bool, unset: bool, always: bool| {
            let mut g = Builder::new("g", 0);
            g.function().captures = 1;
            let r = g.reg();
            g.emit(Op::GetCapturedCell { dst: r, index: 0 });
            g.binary(r, Arith::Add, r, Const::Num(1.0));
            g.emit(Op::SetCapturedCell { index: 0, src: r });
            g.ret([r]);
            replaced(vec![looped_main(|b| {
                let (first, cell, other) = (b.reg(), b.reg(), b.reg());
                b.constant(first, if unset { Const::Hole } else { Const::Num(6.0) });
                b.emit(Op::NewCell { dst: cell, src: first });
                b.copy(other, if copied { cell } else { first });
            }, |b, _| {
                let (f, out) = (b.reg(), number(b, 5.0));
                let (cell, other) = (1, if copied { 2 } else { 1 });
                b.emit(Op::SetCell { cell, src: out });
                let hand = |b: &mut Builder| {
                    b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(other)] });
                    b.call(out, f, []);
                    b.set_global("log", out);
                    b.set_global("kept", f);
                };
                sometimes(b, taken, hand, |b| if always { hand(b) });
                b.emit(Op::GetCell { dst: out, cell, unset: false });
                b.binary(out, Arith::Add, out, Const::Num(1.0));
                b.emit(Op::SetCell { cell: other, src: out });
                if again { sometimes(b, !taken, hand, |_| {}); }
                b.emit(Op::GetCell { dst: out, cell, unset: false });
                b.set_global("log", out);
            }, |b| {
                let out = b.reg();
                b.emit(Op::GetCell { dst: out, cell: 1, unset: false });
                b.ret([out]);
            }), g.finish().unwrap()])
        };
        for bits in 0..32u32 {
            let [taken, again, copied, unset, always] = [0, 1, 2, 3, 4].map(|n| bits >> n & 1 != 0);
            let (m, _) = shared(taken, again, copied, unset, always);
            let place = |is: fn(&Op) -> bool| m.functions[0].code.iter().position(|i| is(&i.op)).unwrap();
            assert!(place(|op| matches!(op, Op::NewCell { .. })) > place(|op| matches!(op, Op::BranchCompare { .. })), "{m}");
            assert!(place(|op| matches!(op, Op::BranchNil { .. })) > 0, "{m}");
        }
        // A register that held something else before it holds the variable, also that of the round before.
        for (rare, stale) in [0.0, 1.0, 7.0].into_iter().flat_map(|n| [false, true].map(|stale| (n, stale))) {
            for hands in 0..2 {
                let mut g = Builder::new("g", 0);
                g.function().captures = 1;
                let r = g.reg();
                g.emit(Op::GetCapturedCell { dst: r, index: 0 });
                g.binary(r, Arith::Add, r, Const::Num(1.0));
                g.emit(Op::SetCapturedCell { index: 0, src: r });
                g.ret([r]);
                replaced(vec![looped_main(|b| {
                    let copy = number(b, 5.0);
                    b.set_global("log", copy);
                }, |b, n| {
                    let (v, cell, f, out) = (number(b, 10.0), b.reg(), b.reg(), b.reg());
                    if !stale { b.constant(0, Const::Nil); }
                    b.binary(v, Arith::Add, v, n);
                    b.emit(Op::NewCell { dst: cell, src: v });
                    b.copy(0, cell);
                    let (rare, end) = (number(b, rare), b.label());
                    b.emit(Op::BranchCompare { op: Compare::Strict, lhs: n, rhs: rare, when: false, to: end });
                    b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg([cell, 0][hands])] });
                    for _ in 0..2 { b.call(out, f, []); }
                    b.set_global("kept", f);
                    b.bind(end);
                    for cell in [0, cell] {
                        b.emit(Op::GetCell { dst: out, cell, unset: false });
                        b.set_global("log", out);
                        b.binary(out, Arith::Add, out, Const::Num(100.0));
                        b.emit(Op::SetCell { cell, src: out });
                    }
                    b.emit(Op::GetCell { dst: out, cell: 0, unset: false });
                    b.set_global("log", out);
                }, |b| b.ret(Args::none())), g.finish().unwrap()]);
            }
        }
        // Every path hands it on, so that nothing is won.
        let (m, count) = replaced(vec![main(|b| {
            let (one, cell, f) = (number(b, 1.0), b.reg(), b.reg());
            b.emit(Op::NewCell { dst: cell, src: one });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(cell)] });
            b.set_global("kept", f);
            b.emit(Op::GetCell { dst: one, cell, unset: false });
            b.set_global("log", one);
            b.ret(Args::none());
        }), {
            let mut g = Builder::new("g", 0);
            g.function().captures = 1;
            let r = g.reg();
            g.emit(Op::GetCapturedCell { dst: r, index: 0 });
            g.ret([r]);
            g.finish().unwrap()
        }]);
        assert_eq!((count, m.functions[0].code.iter().any(|i| matches!(i.op, Op::BranchNil { .. }))), (2, false), "{m}");
    }

    /// `g` reads the variable that it captures as a cell. The calls are in place already, behind tests.
    fn closures(kept: bool) -> Vec<Function> {
        let f = looped_main(|b| {
            let (cell, f, n) = (b.reg(), b.reg(), number(b, 1.0));
            b.emit(Op::NewCell { dst: cell, src: n });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(cell)] });
            if kept { b.set_global("log", f); }
        }, |b, _| {
            let (test, held, out, other, end) = (b.reg(), b.reg(), b.reg(), b.label(), b.label());
            b.emit(Op::IsClosure { dst: test, src: 1, function: 1 });
            b.branch(test, false, other);
            b.emit(Op::CaptureOf { dst: held, closure: 1, function: 1, index: 0, cell: true });
            b.emit(Op::GetCell { dst: out, cell: held, unset: false });
            b.binary(out, Arith::Add, out, Const::Num(1.0));
            b.emit(Op::SetCell { cell: held, src: out });
            b.jump(end);
            b.bind(other);
            b.call(out, 1, []);
            b.bind(end);
            b.set_global("log", out);
        }, |b| {
            let out = b.reg();
            b.emit(Op::GetCell { dst: out, cell: 0, unset: false });
            b.ret([out]);
        });
        let mut g = Builder::new("g", 0);
        g.function().captures = 1;
        let t = g.reg();
        g.emit(Op::GetCapturedCell { dst: t, index: 0 });
        g.binary(t, Arith::Add, t, Const::Num(1.0));
        g.emit(Op::SetCapturedCell { index: 0, src: t });
        g.ret([t]);
        vec![f, g.finish().unwrap()]
    }

    #[test]
    fn only_a_call_that_consumes_all_the_possible_closures_counts() {
        let consumes = |publish: bool, argument: Reg, reuse: bool| {
            let mut b = Builder::new("caller", 0);
            let (x, f, alias, out) = (b.reg(), b.reg(), b.reg(), b.reg());
            let (other, join) = (b.label(), b.label());
            b.get_global(x, "input");
            b.branch(x, true, other);
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(x)] });
            if publish { b.set_global("log", f); }
            b.jump(join);
            b.bind(other);
            b.constant(x, Const::Num(2.0));
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(x)] });
            b.bind(join);
            b.copy(alias, f);
            b.call(out, alias, [argument]);
            if reuse { b.set_global("log", alias); }
            b.ret([out]);

            let mut g = Builder::new("read", 1);
            g.function().captures = 1;
            let v = g.reg();
            g.emit(Op::GetCapture { dst: v, index: 0 });
            g.ret([v]);
            let m = checked(vec![b.finish().unwrap(), g.finish().unwrap()]);
            let pc = m.functions[0].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
            consumed(&m, 0, BTreeMap::from([(pc, 1)])).contains(&pc)
        };
        assert!(consumes(false, 0, false));
        assert!(!consumes(true, 0, false), "one path publishes the closure");
        assert!(!consumes(false, 1, false), "the argument aliases the callee");
        assert!(!consumes(false, 2, false), "the argument is the callee");
        assert!(!consumes(false, 0, true), "the callee is read afterwards");
    }

    #[test]
    fn a_closure_that_is_only_called_goes_with_its_variables() {
        assert_eq!(replaced(closures(false)).1, 0);
        let (m, count) = replaced(closures(true));
        assert_eq!(count, 2);
        // What it is stays known.
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::IsClosure { .. } | Op::Call { .. })), "{m}");
    }

    #[test]
    fn a_variable_that_is_not_set_yet_fails_as_before() {
        for set in [false, true] {
            let stays = left(|b| {
                let (hole, cell, alias, out) = (b.reg(), b.reg(), b.reg(), b.reg());
                b.constant(hole, Const::Hole);
                b.emit(Op::NewCell { dst: cell, src: hole });
                b.copy(alias, cell);
                let one = number(b, 1.0);
                if set { b.emit(Op::SetCell { cell: alias, src: one }); }
                b.emit(Op::GetCell { dst: out, cell, unset: false });
                b.ret([out]);
            });
            assert_eq!(stays, 0);
        }
    }

    #[test]
    fn rules_that_give_tables_more_to_do_keep_them() {
        let with = |rules: Rules, kind: u32| {
            let mut m = checked(vec![main(|b| {
                let (p, key, one, out) = (b.reg(), b.reg(), number(b, 1.0), b.reg());
                b.constant(key, Const::text("x"));
                b.emit(Op::New { dst: p, kind, items: vec![key, one] });
                b.get_field(out, p, "x");
                b.ret([out]);
            })]);
            m.rules = Rules::DOUBLE_NUMBERS.with(rules);
            module(&mut m);
            m.functions[0].code.iter().filter(|i| makes(&i.op)).count()
        };
        assert_eq!(with(Rules::FIELDS_ARE_KEYS, abi::OBJECT), 0);
        assert_eq!(with(Rules::FIELDS_ARE_KEYS, abi::MAP), 0);
        assert_eq!(with(Rules::FIELD_ROLES, abi::OBJECT), 1);
        // A field of a map is not its key, and a map may inherit.
        assert_eq!(with(Rules::DOUBLE_NUMBERS, abi::MAP), 1);
        assert_eq!(with(Rules::FIELDS_ARE_KEYS.with(Rules::PROTOTYPE_FIELD), abi::MAP), 1);
    }

    #[test]
    fn a_function_gets_no_registers_that_nothing_uses() {
        let mut m = checked(vec![main(|b| {
            let (p, one) = (b.reg(), number(b, 1.0));
            table(b, p, &[("x", one), ("y", one), ("z", one)]);
            log(b, p, "x");
            b.ret(Args::none());
        })]);
        let before = m.functions[0].regs;
        module(&mut m);
        assert!(m.functions[0].regs <= before + 1, "{m}");
    }
}
