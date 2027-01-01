//! Runs the bodies of called functions inside their callers.
//!
//! The registers of a body get a place in the caller, and its returns become jumps to what follows the call. A call
//! whose callee is only expected tests which function is there ([`Op::IsClosure`]) and is still made when it is
//! another one. Where a few functions are expected, each small one gets its body and its test. Captured variables come from the caller, when it has the same ones, or out of the closure.
//!
//! The function must not be able to tell: it reads nothing about its call but its arguments, and no trace shows its
//! frame. An error in it names the place in its own source. What its registers held goes where its frame would have
//! gone; after an error that the caller handles, it goes when the call runs again or the caller ends.
use super::infer::{self, Types};
use super::live::Ends;
use super::settled::{self, Settled};
use super::bodies::Splice;
use super::{splice::{replace_with, Straight}, expect, opt, prune, specialize::looped};
use super::{Args, Capture, Compare, Const, Flow, FuncId, Function, Inst, Intrinsic, Module, Op, Operand, Reg, Results, Rules, Type};
use crate::aot_abi::dynamic as abi;
use super::assigned::{gives_hole, Unset};
use std::cell::OnceCell;
use std::collections::{BTreeMap, BTreeSet};

/// Instructions of a body that is copied to several places, or to its only one.
const MOST_CODE: usize = 60;
const MOST_ONCE: usize = 300;
/// Of a function that is only expected at a call outside loops, or behind a test in one.
const MOST_TESTED: usize = 24;
const MOST_COLD: usize = 16;
/// Functions that a call can be expected to reach when it gets the bodies of several.
const MOST_WAYS: usize = 4;
/// Of one that calls no function that is known, for a call outside loops in a function that loops call.
const MOST_LEAF: usize = 48;
/// A body that is hardly larger than its call.
const SMALL: usize = 8;
/// Instructions and registers of a function that gets bodies. Larger ones are compiled with less care.
const MOST_TOTAL: usize = 1400;
const MOST_REGS: usize = 2000;
/// The same for a body that always goes in place, see [`super::Traits::in_place`].
const MOST_PLACED_TOTAL: usize = 20_000;
const MOST_PLACED_REGS: usize = 8_000;
/// Captures of a function that gets more of them.
const MOST_CAPTURES: usize = 100;
/// How much the program may grow, in percent, and how much more for calls in loops. Small ones may more.
const GROWTH: usize = 20;
const LEAST_GROWTH: usize = 1500;
/// Bodies that came with a body are known after the next round.
const ROUNDS: usize = 3;

/// Inline in a whole program whose functions are checked.
pub(crate) fn program(m: &mut Module) -> Result<(), String> {
    let mut budget = Budget::of(m);
    for _ in 0..ROUNDS {
        super::resolve::module(m);
        let more = module(m, Some(&mut budget));
        if !super::scalars::module(m) && !more { break; }
        prune::module(m);
        super::verify::module(m).map_err(|why| format!("after running functions in place: {why}"))?;
    }
    Ok(())
}

/// Put only the functions in place that always are.
pub(super) fn in_place(m: &mut Module) { module(m, None); }

struct Budget { usual: usize, looped: usize }

impl Budget {
    fn of(m: &Module) -> Self {
        let size: usize = m.functions.iter().map(|f| f.code.len()).sum();
        let usual = (size * GROWTH / 100).max(LEAST_GROWTH);
        Self { usual, looped: usual }
    }

    fn take(&mut self, size: usize, in_loop: bool) -> bool {
        if size <= SMALL { return true; }
        if self.usual >= size { self.usual -= size; return true; }
        if in_loop && self.looped >= size { self.looped -= size; return true; }
        false
    }
}

/// What the copies of a function need to know of it.
struct Body {
    /// How many handlers are active at each instruction.
    depth: Vec<usize>,
    /// Registers that it writes, or takes with others next to them.
    changed: BTreeSet<Reg>,
    /// Registers besides the parameters that it reads before it writes them.
    empty: Vec<Reg>,
    /// It takes the arguments after the parameters, the function itself.
    extras: bool,
    running: bool,
}

impl Body {
    /// None when the function does something else in the registers of another one.
    fn of(m: &Module, g: &Function) -> Option<Self> {
        let t = &g.traits;
        if t.generator || t.asynchronous || t.promise || t.primed || t.collects_named || t.defaults_captured || t.named_defaults_captured
            || t.traced || t.elsewhere || g.only_named != 0 || g.frame_handler.is_some() || g.code.len() > MOST_ONCE && !t.in_place
            || g.code.last().is_none_or(|i| !i.op.ends()) { return None; }
        let mut out = Self { depth: vec![usize::MAX; g.code.len()], changed: BTreeSet::new(), empty: vec![], extras: false, running: false };
        let flow = Flow::of(g).ok()?;
        for &((state, pc), _) in &flow.nodes {
            let active = flow.handlers(state).len();
            // Paths with different handlers would need different ways out.
            if ![usize::MAX, active].contains(&out.depth[pc]) { return None; }
            out.depth[pc] = active;
        }
        for (pc, i) in g.code.iter().enumerate() {
            if m.rules_at(g, pc).has(Rules::TRACE_FRAMES) { return None; }
            match &i.op {
                Op::Varargs { results: Results::Open } | Op::ArgCount { .. } | Op::Line { .. } | Op::Yield { .. } | Op::Await { .. } | Op::Delegate { .. }
                | Op::IterateAsync { .. } | Op::NextAsync { .. } | Op::CloseAsync { .. } => return None,
                Op::Library { id, .. } if matches!(id, Intrinsic::CoroutineRunning | Intrinsic::CoroutineYield | Intrinsic::FunctionParts) => return None,
                Op::Return { values } | Op::TailCall { args: values, .. } if values.open => return None,
                Op::TailCall { .. } if out.depth[pc] != 0 && out.depth[pc] != usize::MAX => return None,
                Op::Varargs { .. } | Op::RestList { .. } | Op::RestCount { .. } => out.extras = true,
                Op::Running { .. } => out.running = true,
                // These name the first of several registers.
                Op::ForPrep { .. } | Op::ForLoop { .. } | Op::ForInPrep { .. } | Op::ForInNext { .. } | Op::ForInLoop { .. } =>
                    i.op.visit(&mut |r, _| { out.changed.insert(r); }),
                _ => {}
            }
            i.op.visit(&mut |r, written| if written { out.changed.insert(r); });
        }
        let ends = Ends::of(g);
        out.empty = (g.params..g.regs).filter(|&r| !ends.free_at(0, r)).collect();
        Some(out)
    }
}

/// Where a body finds a variable that its function captured.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    /// The caller captured it in this place.
    Own(usize),
    /// A register of the caller holds its cell, or its value.
    Cell(Reg),
    Value(Reg),
    /// It has to be read out of the closure: its place, and whether that holds a cell.
    Closure(usize, bool),
    /// Nothing reads it.
    Unused,
}

/// How the callee got into its register.
#[derive(Clone, Copy)]
enum Origin {
    /// This instruction made the closure. The code from there up to `until` can run before the call.
    Made { at: usize, until: usize },
    /// This one read it from a variable that holds nothing else, which it can also find unset.
    Read(usize, bool),
}

/// A call that gets a body.
struct Site {
    g: FuncId,
    callee: Reg,
    /// The arguments, with the receiver where the function takes it.
    given: Vec<Reg>,
    results: (Reg, usize),
    /// Nothing else can be called there.
    sure: bool,
    /// The read of the callee that then nobody needs.
    unread: Option<usize>,
    /// Just past the caller's reads of a returned record.
    projected: Option<usize>,
    sources: Vec<Source>,
}

/// What is known of the program before this round. Functions change while it is used, but only those that are done.
struct Known {
    types: Vec<Types>,
    settled: Settled,
    /// The variable that each capture is the cell of, by function.
    variables: Vec<Vec<Option<usize>>>,
    /// The variables with one cell in the whole run: the function that makes it, and its register there.
    single: BTreeMap<usize, (FuncId, Reg)>,
    /// By function: the registers that can hold a reference.
    holds: Vec<Vec<bool>>,
}

impl Known {
    fn of(m: &Module) -> Self {
        let (types, settled) = (infer::module(m), settled::module(m));
        let variables = m.functions.iter().enumerate()
            .map(|(id, f)| (0..f.captures).map(|i| settled.cell(id, i).map(|c| c.variable)).collect()).collect();
        let holds = m.functions.iter().zip(&types).map(|(f, t)| (0..f.regs).map(|r| !t.plain(r)).collect()).collect();
        let mut makes: BTreeMap<usize, Vec<(FuncId, Reg, usize)>> = BTreeMap::new();
        for (id, f) in m.functions.iter().enumerate() {
            for (pc, i) in f.code.iter().enumerate() {
                if let Op::NewCell { dst, .. } = i.op {
                    if let Some(cell) = settled.cell_register(id, dst) { makes.entry(cell.variable).or_default().push((id, dst, pc)); }
                }
            }
        }
        let made: BTreeSet<FuncId> = m.functions.iter().flat_map(|f| &f.code)
            .filter_map(|i| match i.op { Op::Closure { function, .. } => Some(function), _ => None }).collect();
        let once = |id: FuncId| m.init.iter().filter(|&&other| other == id).count() == 1 && !made.contains(&id) && !m.exports.iter().any(|e| e.1 == id);
        let single = makes.into_iter().filter_map(|(variable, makes)| match makes[..] {
            [(id, r, pc)] if once(id) && !repeats(&m.functions[id], pc) => Some((variable, (id, r))),
            _ => None,
        }).collect();
        Self { types, settled, variables, single, holds }
    }

    /// The place where `id` captured the only cell of the variable.
    fn own(&self, id: FuncId, variable: usize) -> Option<usize> {
        self.single.get(&variable)?;
        self.variables[id].iter().position(|v| *v == Some(variable))
    }

    /// The register of `home` that holds the only cell of the variable from `birth` on, whatever way control went.
    fn at_hand(&self, m: &Module, variable: usize) -> Option<(FuncId, Reg, usize)> {
        let &(home, r) = self.single.get(&variable)?;
        let f = &m.functions[home];
        let birth = f.code.iter().position(|i| matches!(i.op, Op::NewCell { dst, .. } if dst == r))?;
        let cleared = f.code.iter().any(|i| matches!(i.op, Op::Clear { first, count } if (first..first + count).contains(&r)));
        (always(f, birth) && !cleared).then_some((home, r, birth))
    }

    /// Let `id` capture the only cell of the variable too. The functions that make its closures must have it at hand.
    fn adopt(&mut self, m: &mut Module, id: FuncId, variable: usize) -> Option<usize> {
        let hand = self.at_hand(m, variable);
        let place = m.functions[id].captures;
        if place >= MOST_CAPTURES || !self.settled.sealed(id) { return None; }
        let mut all = vec![];
        for (by, f) in m.functions.iter().enumerate() {
            for (pc, i) in f.code.iter().enumerate() {
                let Op::Closure { function, captures, .. } = &i.op else { continue };
                if *function != id { continue; }
                if by == id || captures.len() != place { return None; }
                let from = match hand {
                    Some((home, r, birth)) if by == home => if pc > birth { Capture::Reg(r) } else { return None },
                    _ => Capture::Outer(self.own(by, variable)?),
                };
                all.push((by, pc, from));
            }
        }
        if all.is_empty() { return None; }
        for (by, pc, from) in all {
            if let Op::Closure { captures, .. } = &mut m.functions[by].code[pc].op { captures.push(from); }
        }
        let f = &mut m.functions[id];
        if f.captured.len() == place {
            f.captured.push(super::Captured { name: "".into(), cell: true });
        }
        f.captures += 1;
        self.variables[id].push(Some(variable));
        Some(place)
    }
}

/// Whether the instruction can run more than once in one activation.
fn repeats(f: &Function, pc: usize) -> bool { looped(f)[pc] || f.code.iter().any(|i| matches!(i.op, Op::Enter { handler, .. } if handler <= pc)) }

/// What a function does with a variable that it captured, also in the functions it makes: `(as a cell, as a value)`.
pub(super) fn captured_as(m: &Module, g: FuncId, index: usize, seen: &mut BTreeSet<(FuncId, usize)>) -> (bool, bool) {
    if !seen.insert((g, index)) { return (false, false); }
    let mut out = (false, false);
    for i in &m.functions[g].code {
        match &i.op {
            Op::GetCapturedCell { index: at, .. } | Op::SetCapturedCell { index: at, .. } => out.0 |= *at == index,
            Op::GetCapture { index: at, .. } => out.1 |= *at == index,
            Op::Closure { function, captures, .. } => for (k, c) in captures.iter().enumerate() {
                if *c == Capture::Outer(index) {
                    let inner = captured_as(m, *function, k, seen);
                    out = (out.0 | inner.0, out.1 | inner.1);
                }
            },
            _ => {}
        }
    }
    out
}

/// Which registers may hold a hole.
pub(super) struct Holes {
    /// For each register, whether it does anywhere.
    any: Vec<bool>,
    straight: Straight,
    /// Where they do, worked out when somebody asks.
    paths: OnceCell<Option<Unset>>,
}

impl Holes {
    pub fn of(f: &Function) -> Self { Self { any: holes(f), straight: Straight::of(f), paths: OnceCell::new() } }

    /// Whether `r` may hold one before `pc`.
    pub fn at(&self, f: &Function, pc: usize, r: Reg) -> bool {
        if !self.any[r] { return false; }
        let asked = r;
        let (at, r) = self.straight.back(f, pc, r);
        if !self.any[r] { return false; }
        if let Some(at) = at { return gives_hole(&f.code[at].op) == Some(r); }
        self.paths.get_or_init(|| Unset::of(f)).as_ref().is_none_or(|paths| paths.at(pc, asked))
    }
}

fn holes(f: &Function) -> Vec<bool> {
    let mut out = vec![false; f.regs];
    if f.traits.marks_missing { out[f.required..f.params].fill(true); }
    for i in &f.code { if let Some(r) = gives_hole(&i.op) { out[r] = true; } }
    let mut again = true;
    while std::mem::take(&mut again) {
        for i in &f.code {
            if let Op::Copy { dst, src } = i.op { if out[src] && !out[dst] { out[dst] = true; again = true; } }
        }
    }
    out
}

/// The functions with those they call before them, and for each the number of its cycle of calls.
fn order(calls: &[BTreeSet<FuncId>]) -> (Vec<FuncId>, Vec<usize>) {
    let n = calls.len();
    let (mut out, mut seen) = (Vec::with_capacity(n), vec![false; n]);
    for root in 0..n {
        let mut stack = vec![(root, false)];
        while let Some((id, done)) = stack.pop() {
            if done { out.push(id); continue; }
            if std::mem::replace(&mut seen[id], true) { continue; }
            stack.push((id, true));
            stack.extend(calls[id].iter().filter(|&&g| !seen[g]).map(|&g| (g, false)));
        }
    }
    let mut callers = vec![vec![]; n];
    for (id, calls) in calls.iter().enumerate() { for &g in calls { callers[g].push(id); } }
    let (mut cycle, mut next) = (vec![usize::MAX; n], 0);
    for &root in out.iter().rev() {
        let mut work = vec![root];
        while let Some(id) = work.pop() {
            if cycle[id] != usize::MAX { continue; }
            cycle[id] = next;
            work.extend(callers[id].iter().copied());
        }
        next += 1;
    }
    (out, cycle)
}

/// A name on a returned table says nothing about the values. A text
/// operand, on the other hand, needs the ordinary value operations.
fn uses_text(f: &Function) -> bool {
    let straight = super::splice::Straight::of(f);
    f.code.iter().enumerate().any(|(pc, i)| {
        let text = |r| straight.origin(f, pc, r).is_some_and(|(at, _)|
            matches!(f.code[at].op, Op::Const { value: Const::Text(_), .. }));
        match &i.op {
            Op::Compare { lhs, rhs, .. } | Op::BranchCompare { lhs, rhs, .. } => text(*lhs) || text(*rhs),
            Op::New { kind: abi::OBJECT, items, .. } => items.iter().skip(1).step_by(2).any(|&r| text(r)),
            _ => false,
        }
    })
}

/// The functions that only compute with numbers and call each other, also those that give several in a new table.
/// Native code has them in machine registers
/// already, with their arguments and results, and a backend puts them in place where that helps.
fn only_numbers(m: &Module, calls: &[Vec<(usize, FuncId, bool)>]) -> BTreeSet<FuncId> {
    let plain = |f: &Function| {
        // A table with names for the numbers that is only returned.
        let made: BTreeSet<Reg> = f.code.iter().filter_map(|i| match &i.op { Op::New { dst, items, .. } if !items.is_empty() => Some(*dst), _ => None }).collect();
        let mut given = made.clone();
        let first = f.code.iter().position(|i| matches!(i.op, Op::New { .. })).unwrap_or(0);
        for i in &f.code[first..] { if let Op::Copy { dst, src } = i.op { if given.contains(&src) { given.insert(dst); } } }
        let returned = f.code[first..].iter().all(|i| {
            let mut other = false;
            if !matches!(i.op, Op::Return { .. } | Op::Copy { .. }) { i.op.visit(&mut |r, written| other |= !written && given.contains(&r)); }
            !other
        });
        let number = |c: &Const| matches!(c, Const::Num(_) | Const::Int(_) | Const::Int32(_) | Const::Bool(_) | Const::Nil);
        let fits = |op: &Op| match op {
            Op::Const { value, .. } => number(value) || !made.is_empty() && matches!(value, Const::Text(_)),
            Op::New { .. } => returned,
            Op::GetField { called: false, .. } => !made.is_empty(),
            Op::Binary { rhs: Operand::Const(value), .. } => number(value),
            Op::Nop | Op::Reached | Op::Line { .. } | Op::Copy { .. } | Op::Clear { .. } | Op::Binary { .. } | Op::Negate { .. } | Op::Invert { .. }
            | Op::Truth { .. } | Op::Compare { .. } | Op::Convert { .. } | Op::Increment { .. } | Op::Library { .. } | Op::GetCapture { .. }
            | Op::GetCapturedCell { .. } | Op::Call { .. } | Op::TailCall { .. } | Op::Return { .. } | Op::Jump { .. } | Op::Branch { .. }
            | Op::BranchCompare { .. } | Op::ForPrep { .. } | Op::ForLoop { .. } | Op::Typed { .. } => true,
            _ => false,
        };
        let computes = |op: &Op| matches!(op, Op::Binary { .. } | Op::Negate { .. } | Op::Increment { .. } | Op::Compare { .. } | Op::BranchCompare { .. });
        f.code.iter().all(|i| fits(&i.op)) && f.code.iter().any(|i| computes(&i.op)) && !f.traits.generator && !f.traits.asynchronous
    };
    let mut found: BTreeSet<FuncId> = (0..m.functions.len()).filter(|&id| plain(&m.functions[id])).collect();
    loop {
        let before = found.len();
        let all = found.clone();
        found.retain(|&id| {
            let made = m.functions[id].code.iter().filter(|i| matches!(i.op, Op::Call { .. } | Op::TailCall { .. })).count();
            calls[id].iter().filter(|c| c.2 && all.contains(&c.1)).count() == made
        });
        if found.len() == before { return found; }
    }
}

/// One round. Returns whether anything changed. Without a budget only what always goes in place does.
fn module(m: &mut Module, mut budget: Option<&mut Budget>) -> bool {
    if !m.functions.iter().any(|g| (budget.is_some() || g.traits.in_place) && Body::of(m, g).is_some()) { return false; }
    let mut known = Known::of(m);
    let expected = expect::reached(m, &known.types);
    // The calls of every function: where, what, and whether that is proven.
    let calls: Vec<Vec<(usize, FuncId, bool)>> = m.functions.iter().enumerate().map(|(id, f)| {
        let calls = f.code.iter().enumerate().filter(|(_, i)| matches!(i.op, Op::Call { .. } | Op::TailCall { .. }));
        calls.filter_map(|(pc, _)| match known.types[id].callee(pc) {
            Some(g) => Some((pc, g, true)),
            None => match expected.get(&(id, pc))?[..] { [g] => Some((pc, g, false)), _ => None },
        }).collect()
    }).collect();
    let mut several: Vec<Vec<(usize, &[FuncId])>> = vec![vec![]; m.functions.len()];
    for (&(id, pc), functions) in &expected {
        if (2..=MOST_WAYS).contains(&functions.len()) && known.types[id].callee(pc).is_none() { several[id].push((pc, functions)); }
    }
    let numbers = only_numbers(m, &calls);
    let records: Vec<_> = m.functions.iter().enumerate().map(|(id, g)| {
        g.code.len() <= MOST_CODE && g.code.iter().any(|i| matches!(i.op,
            Op::New { kind: abi::OBJECT, .. } | Op::NewSized { kind: abi::OBJECT, .. } | Op::Instance { .. }
        )) && (!numbers.contains(&id) || uses_text(g))
    }).collect();
    let mut edges: Vec<BTreeSet<FuncId>> = calls.iter().map(|calls| calls.iter().map(|c| c.1).collect()).collect();
    let alone_in_cycle = |edges: &[BTreeSet<FuncId>]| {
        let (order, cycle) = order(edges);
        let mut sizes = vec![0; edges.len()];
        for &k in &cycle { sizes[k] += 1; }
        (order, cycle.iter().zip(edges).enumerate().map(|(id, (&k, to))| sizes[k] == 1 && !to.contains(&id)).collect::<Vec<bool>>())
    };
    let (_, ending) = alone_in_cycle(&edges);
    let mut calls_of_all = calls.clone();
    for (id, several) in several.iter().enumerate() {
        for &(pc, functions) in several {
            edges[id].extend(functions);
            calls_of_all[id].extend(functions.iter().map(|&g| (pc, g, false)));
        }
    }
    let (order, ending_all) = alone_in_cycle(&edges);
    let mut count = vec![0; m.functions.len()];
    for (_, g, _) in calls_of_all.iter().flatten() { count[*g] += 1; }
    let often = often(m, &calls_of_all);
    let mut changed = 0;
    for id in order {
        let f = &m.functions[id];
        if calls_of_all[id].is_empty() || f.traits.elsewhere || f.code.last().is_none_or(|i| !i.op.ends()) { continue; }
        let inside = looped(f);
        let once = m.init.contains(&id);
        // A numeric body can already run in registers, but leaving its call
        // in the IR can keep a closure and its captured cells alive.
        let consumed = super::scalars::consumed(m, id, calls[id].iter().filter_map(|&(pc, g, proven)|
            (proven && numbers.contains(&g)).then_some((pc, g))).collect());
        let mut all = calls[id].clone();
        all.sort_by_key(|&(pc, ..)| (!inside[pc], pc));
        let mut sites: BTreeMap<usize, Vec<(Site, Body)>> = BTreeMap::new();
        let (mut code, mut regs) = (f.code.len(), f.regs);
        let mut ends = None;
        let straight = OnceCell::new();
        for (pc, g, proven) in all {
            // Code that runs once gains nothing, and what calls itself has no end.
            let target = &m.functions[g];
            let placed = target.traits.in_place;
            if !ending[g] || g == id || !placed && (budget.is_none() || once && !inside[pc]) || other_way(&m.functions[id], pc, g) { continue; }
            let size = target.code.len();
            let (most_total, most_regs) = if placed { (MOST_PLACED_TOTAL, MOST_PLACED_REGS) } else { (MOST_TOTAL, MOST_REGS) };
            if size > MOST_ONCE && !placed || code + size > most_total || regs + target.regs > most_regs { continue; }
            let projected = if records[g] && size <= MOST_CODE {
                let f = &m.functions[id];
                projection(f, pc, ends.get_or_insert_with(|| Ends::of(f)))
            } else { None };
            // In a loop of a function that does more than compute, the number that goes from one call to the next
            // would change its type twice each time. A test of which function is there keeps all of the caller out of
            // machine registers.
            let apart = numbers.contains(&g) && !consumed.contains(&pc) && (numbers.contains(&id) || !proven || !inside[pc]);
            if projected.is_none() && apart && !placed { continue; }
            let most = match (proven, inside[pc]) {
                _ if placed => usize::MAX,
                (true, _) if count[g] == 1 => MOST_ONCE,
                _ if projected.is_some() => MOST_CODE,
                (true, true) => MOST_CODE,
                // Inlining an initializer expands a small method with a guarded
                // construction and its fallback. Charge that method as a loop body.
                (false, true) if target.traits.method && target.code.iter().any(|i| matches!(i.op, Op::Instance { .. })) => MOST_CODE,
                (false, true) => MOST_TESTED,
                (true, false) if often[id] && calls[g].is_empty() => MOST_LEAF,
                (_, false) => MOST_COLD,
            };
            if size > most || !placed && alone(target) && !gives_closure(&m.functions[id], pc) { continue; }
            let Some(body) = Body::of(m, target) else { continue };
            let Some(mut site) = site(m, &mut known, id, pc, g, &body, &straight) else { continue };
            if !site.sure { site.projected = projected; }
            let size = size + site.projected.map_or(0, |end| end - pc);
            if code + size > most_total || !placed && !budget.as_mut().is_some_and(|b| b.take(size, inside[pc])) { continue; }
            code += size;
            regs += target_regs(m, g);
            sites.insert(pc, vec![(site, body)]);
        }
        for &(pc, functions) in &several[id] {
            let Some(budget) = &mut budget else { break };
            if !inside[pc] && (once || !often[id]) { continue; }
            for &g in functions {
                let target = &m.functions[g];
                let size = target.code.len();
                if !ending_all[g] || g == id || numbers.contains(&g) || size > MOST_TESTED || code + size > MOST_TOTAL || regs + target.regs > MOST_REGS
                    || alone(target) || other_way(&m.functions[id], pc, g) { continue; }
                let Some(body) = Body::of(m, target) else { continue };
                let Some(site) = site(m, &mut known, id, pc, g, &body, &straight).filter(|s| !s.sure) else { continue };
                if !budget.take(size, inside[pc]) { continue; }
                code += size;
                regs += target_regs(m, g);
                sites.entry(pc).or_default().push((site, body));
            }
        }
        if sites.is_empty() { continue; }
        if let Some((f, mut holds)) = built(m, &known, id, &sites) {
            m.functions[id] = f;
            // A failure leaves a function that does the same.
            let _ = opt::function(m, id, true);
            open_cells(&mut m.functions[id]);
            holds.resize(m.functions[id].regs, true);
            known.holds[id] = holds;
            changed += 1;
        }
    }
    if super::logging() && changed != 0 { eprintln!("[ir] ran functions in place in {changed} functions"); }
    changed != 0
}

/// A short run of projections, including a destructuring check. Copy
/// the actual check and failure with the reads. Only the scalar pass
/// can decide that a returned value makes the check redundant.
fn projection(f: &Function, pc: usize, ends: &Ends) -> Option<usize> {
    let Op::Call { results: Results::To { first: mut r, count: 1 }, .. } = f.code[pc].op else { return None };
    let mut at = pc + 1;
    while at < pc + 12 {
        match f.code.get(at)?.op {
            Op::Nop => {}
            Op::Copy { dst, src } if src == r && ends.ends(at, r) => r = dst,
            Op::BranchNil { test, when: false, to, .. } if test == r && to == at + 2
                && matches!(f.code.get(at + 1)?.op, Op::Fail { .. }) => at += 1,
            Op::GetField { on, dst, called: false, .. } if on == r => {
                if dst == r || ends.ends(at, r) { return (at + 1 < f.code.len()).then_some(at + 1); }
            }
            _ => break,
        }
        at += 1;
    }
    None
}

/// Whether the function has a loop of its own, which hides what a call of it costs, and changes no variable of
/// others. It is compiled better by itself than as a part of something larger.
fn alone(g: &Function) -> bool {
    looped(g).contains(&true) && !g.code.iter().any(|i| match &i.op {
        Op::SetCapturedCell { .. } => true,
        Op::Closure { captures, .. } => captures.iter().any(|c| matches!(c, Capture::Outer(_))),
        _ => false,
    })
}

/// Whether the call passes a function that its caller makes, which a loop in the callee may then run in place.
fn gives_closure(f: &Function, pc: usize) -> bool {
    let Op::Call { args, .. } = &f.code[pc].op else { return false };
    let mut made: BTreeSet<Reg> = f.code.iter().filter_map(|i| match i.op { Op::Closure { dst, .. } => Some(dst), _ => None }).collect();
    for _ in 0..2 {
        for i in &f.code { if let Op::Copy { dst, src } = i.op { if made.contains(&src) { made.insert(dst); } } }
    }
    args.regs.iter().any(|r| made.contains(r))
}

/// The functions that a loop calls, also through others.
fn often(m: &Module, calls: &[Vec<(usize, FuncId, bool)>]) -> Vec<bool> {
    let mut out = vec![false; m.functions.len()];
    let mut work: Vec<FuncId> = vec![];
    for (f, calls) in m.functions.iter().zip(calls).filter(|(_, calls)| !calls.is_empty()) {
        let inside = looped(f);
        work.extend(calls.iter().filter(|c| inside[c.0]).map(|c| c.1));
    }
    while let Some(id) = work.pop() {
        if !std::mem::replace(&mut out[id], true) { work.extend(calls[id].iter().map(|c| c.1)); }
    }
    out
}

/// Whether the call is the one that is left for other functions than `g`, whose body is there already.
fn other_way(f: &Function, pc: usize, g: FuncId) -> bool {
    let Op::Call { callee, .. } = f.code[pc].op else { return true };
    f.code[pc.saturating_sub(2 * MOST_WAYS)..=pc].windows(2).any(|w| match w[0].op {
        // Behind a branch past the call for any other function, this is the call of `g`.
        Op::IsClosure { dst, src, function } if src == callee && function == g =>
            !matches!(w[1].op, Op::Branch { test, when: false, to } if test == dst && to > pc),
        _ => false,
    })
}

fn target_regs(m: &Module, g: FuncId) -> usize { m.functions[g].regs + 2 * m.functions[g].captures + 1 }

/// Look at a call. None when the body does not fit there.
fn site(m: &mut Module, known: &mut Known, id: FuncId, pc: usize, g: FuncId, body: &Body, straight: &OnceCell<Straight>) -> Option<Site> {
    let (f, target) = (&m.functions[id], &m.functions[g]);
    let Op::Call { callee, receiver, args, results: Results::To { first, count } } = &f.code[pc].op else { return None };
    if args.open { return None; }
    let mut given = vec![];
    // Where the lookup decides whether there is a receiver, the parameters are not known.
    if target.traits.method && m.rules_at(f, pc).has(Rules::FIELD_ROLES) { return None; }
    if target.traits.method { given.push((*receiver)?); }
    given.extend(&args.regs);
    if m.rules_at(f, pc).has(Rules::CHECKED_ARITY) && (given.len() != target.params || target.traits.variadic) { return None; }
    let mut out = Site { g, callee: *callee, given, results: (*first, *count), sure: false, unread: None, projected: None, sources: vec![] };
    let origin = origin(f, id, &known.settled, pc, *callee, g, straight.get_or_init(|| Straight::of(f)));
    out.sure = origin.is_some();
    let captures = target.captures;
    // What the closure captured is still there when nothing wrote it since.
    let made = |index: usize| {
        let Origin::Made { at, until } = origin? else { return None };
        let Op::Closure { captures, .. } = &f.code[at].op else { return None };
        match *captures.get(index)? {
            Capture::Reg(r) if written(f, at..until, r) => None,
            c => Some(c),
        }
    };
    let (mut unused, mut wanted) = (true, vec![]);
    for index in 0..captures {
        let (cell, value) = captured_as(m, g, index, &mut BTreeSet::new());
        out.sources.push(match (cell, value, made(index)) {
            (false, false, _) => Source::Unused,
            (true, true, _) => return None,
            (_, _, Some(Capture::Outer(at))) => Source::Own(at),
            (_, _, Some(Capture::Reg(r))) => if cell { Source::Cell(r) } else { Source::Value(r) },
            (true, ..) => {
                let variable = known.variables[g][index];
                let hand = variable.and_then(|v| known.at_hand(m, v)).filter(|&(home, _, birth)| home == id && birth < pc);
                match (variable.and_then(|v| known.own(id, v)), hand) {
                    (Some(at), _) => Source::Own(at),
                    (None, Some((_, r, _))) => Source::Cell(r),
                    (None, None) => {
                        wanted.push((index, variable));
                        Source::Closure(index, true)
                    }
                }
            }
            _ => {
                unused = false;
                Source::Closure(index, false)
            }
        });
    }
    let writes: BTreeSet<usize> = m.functions[g].code.iter().filter_map(|i| match i.op { Op::SetCapturedCell { index, .. } => Some(index), _ => None }).collect();
    let sealed = known.settled.sealed(id);
    // All of this can still fail, so capture more only for what then succeeds.
    if wanted.iter().any(|(index, variable)| writes.contains(index) && !(sealed && variable.is_some_and(|v| known.single.contains_key(&v)))) { return None; }
    for (index, variable) in wanted {
        match variable.and_then(|v| known.adopt(m, id, v)) {
            Some(at) => out.sources[index] = Source::Own(at),
            // Stores through a cell that only a register knows are hard to follow for what comes later.
            None if writes.contains(&index) => return None,
            None => unused = false,
        }
    }
    if let Some(Origin::Read(at, false)) = origin {
        let f = &m.functions[id];
        let between = f.code[at + 1..pc].iter().any(|i| { let mut read = false; i.op.visit(&mut |r, _| read |= r == out.callee); read });
        if unused && !body.running && !between && Ends::of(f).ends(pc, out.callee) { out.unread = Some(at); }
    }
    Some(out)
}

fn written(f: &Function, range: std::ops::Range<usize>, r: Reg) -> bool {
    f.code[range].iter().any(|i| i.op.writes(r))
}

/// Whether every path from the start runs the instruction at `at` before all behind it.
fn always(f: &Function, at: usize) -> bool { settled::passed(f, false).is_some_and(|passed| passed[at]) }

/// The instruction that surely puts a closure of `g` in the callee, whatever way control gets to the call.
fn origin(f: &Function, id: FuncId, settled: &Settled, pc: usize, callee: Reg, g: FuncId, straight: &Straight) -> Option<Origin> {
    let (at, source, read) = straight.traced(f, pc, callee);
    if let Some(at) = at {
        return match f.code[at].op {
            Op::Closure { function, .. } if function == g => Some(Origin::Made { at, until: pc }),
            // Only a direct read can be removed along with the call. A copy still needs its source.
            _ if read != pc => None,
            Op::GetCapture { index, .. } =>
                (settled.certain(id, index) && settled.capture(id, index) == Some(g)).then_some(Origin::Read(at, false)),
            Op::GetCapturedCell { index, .. } => {
                if settled.capture(id, index) != Some(g) { return None; }
                if settled.ready(id, index) { return Some(Origin::Read(at, false)); }
                settled.cell(id, index).map(|c| Origin::Read(at, c.hole))
            }
            Op::GetCell { cell, unset: false, .. } =>
                settled.cell_register(id, cell).filter(|_| settled.register(id, cell) == Some(g)).map(|_| Origin::Read(at, true)),
            _ => None,
        };
    }
    // A closure made before a loop often reaches each call through a temporary.
    // Its only definition must precede the copy, which may be earlier than the call.
    let mut writes = (0..f.code.len()).filter(|&at| f.code[at].op.writes(source));
    let (at, None) = (writes.next()?, writes.next()) else { return None };
    let made = matches!(f.code[at].op, Op::Closure { function, .. } if function == g);
    (made && at < read && always(f, at)).then_some(Origin::Made { at, until: f.code.len() })
}

/// The function with the bodies, and which of its registers can hold a reference.
fn built(m: &Module, known: &Known, id: FuncId, sites: &BTreeMap<usize, Vec<(Site, Body)>>) -> Option<(Function, Vec<bool>)> {
    let f = &m.functions[id];
    let mut w = Writer {
        m, known, f, id, out: Splice::default(), ends: Ends::of(f), holes: Holes::of(f), pc: 0, regs: f.regs, holds: known.holds[id].clone(), expects: vec![],
    };
    w.holds.resize(f.regs, true);
    let unread: BTreeSet<usize> = sites.values().flatten().filter_map(|s| s.0.unread).collect();
    let mut places = Vec::with_capacity(f.code.len() + 1);
    for (pc, i) in f.code.iter().enumerate() {
        places.push(w.out.code.len());
        w.pc = pc;
        match sites.get(&pc) {
            Some(ways) => w.site(ways),
            None if unread.contains(&pc) => w.op(Op::Nop),
            None => w.out.code.push(i.clone()),
        }
    }
    places.push(w.out.code.len());
    let Writer { out, regs, holds, expects, .. } = w;
    let mut f = f.clone();
    f.regs = regs;
    out.finish(&mut f, &places)?;
    f.expects.extend(expects);
    Some((f, holds))
}

struct Writer<'a> {
    m: &'a Module,
    known: &'a Known,
    f: &'a Function,
    id: FuncId,
    out: Splice,
    ends: Ends,
    holes: Holes,
    /// The call whose position and rules the next operations have.
    pc: usize,
    regs: usize,
    holds: Vec<bool>,
    expects: Vec<super::Expected>,
}

impl Writer<'_> {
    fn inst(&self, op: Op) -> Inst {
        let i = &self.f.code[self.pc];
        Inst { op, at: i.at, rules: i.rules }
    }
    fn op(&mut self, op: Op) {
        let i = self.inst(op);
        self.out.code.push(i);
    }
    fn branch(&mut self, op: Op, label: usize) {
        let i = self.inst(op);
        self.out.branch(i, label);
    }
    fn reg(&mut self, holds: bool) -> Reg {
        self.regs += 1;
        self.holds.push(holds);
        self.regs - 1
    }
    /// Go to `label` when `r` holds no hole.
    fn unless_hole(&mut self, r: Reg, label: usize) {
        let hole = self.reg(false);
        self.op(Op::Const { dst: hole, value: Const::Hole });
        self.branch(Op::BranchCompare { op: Compare::Strict, lhs: r, rhs: hole, when: false, to: 0 }, label);
    }
    /// Whether an argument can be a hole, which counts as one that is missing.
    fn may_miss(&self, r: Reg) -> bool { self.holes.at(self.f, self.pc, r) && self.known.types[self.id].get(self.pc, r) == Type::Any }

    /// The call for each function that is known there, and as it was for any other.
    fn site(&mut self, ways: &[(Site, Body)]) {
        let after = self.out.label();
        let tested: Vec<usize> = ways.iter().filter(|(s, _)| !s.sure).map(|(s, _)| {
            let (same, test) = (self.out.label(), self.reg(false));
            self.op(Op::IsClosure { dst: test, src: s.callee, function: s.g });
            self.branch(Op::Branch { test, when: true, to: 0 }, same);
            same
        }).collect();
        if !tested.is_empty() {
            self.out.code.push(self.f.code[self.pc].clone());
            self.branch(Op::Jump { to: 0 }, after);
        }
        for (n, (s, body)) in ways.iter().enumerate() {
            if n > 0 { self.branch(Op::Jump { to: 0 }, after); }
            if let Some(&same) = tested.get(n) { self.out.bind(same); }
            self.way(s, body);
        }
        self.out.bind(after);
    }

    fn way(&mut self, s: &Site, body: &Body) {
        self.body(s, body);
        if let Some(end) = s.projected {
            // The original call and any other predecessors still go to
            // the original reads. Do not join an unknown result with the
            // inlined one until the latter has been taken apart.
            let start = self.pc + 1;
            let labels = self.out.labels(end - start);
            for at in start..end {
                self.out.bind(labels + at - start);
                let i = self.f.code[at].clone();
                match i.op.target() {
                    Some(to) => self.out.branch(i, labels + to - start),
                    None => self.out.code.push(i),
                }
            }
            self.op(Op::Jump { to: end });
        }
    }

    fn body(&mut self, s: &Site, body: &Body) {
        let m = self.m;
        let g = &m.functions[s.g];
        let base = self.regs;
        self.regs += g.regs;
        self.holds.extend_from_slice(&self.known.holds[s.g]);
        self.holds.resize(self.regs, true);
        let mut used: BTreeSet<Reg> = body.changed.iter().chain(&body.empty).map(|r| base + r).collect();

        // Captured variables.
        let mut sources = s.sources.clone();
        for source in &mut sources {
            let Source::Closure(index, cell) = *source else { continue };
            let dst = self.reg(true);
            self.op(Op::CaptureOf { dst, closure: s.callee, function: s.g, index, cell });
            used.insert(dst);
            *source = if cell { Source::Cell(dst) } else { Source::Value(dst) };
        }

        // Parameters. One that the body never writes needs no copy.
        let mut direct: BTreeMap<Reg, Reg> = BTreeMap::new();
        for p in 0..g.params {
            let to = base + p;
            let missing = match g.defaults.get(p) { Some(Some(value)) => value.clone(), _ if g.traits.marks_missing => Const::Hole, _ => Const::Nil };
            let declared = g.param_types.get(p).copied().unwrap_or_default();
            match s.given.get(p) {
                None => self.op(Op::Const { dst: to, value: missing }),
                Some(&src) => {
                    let test = self.may_miss(src) && missing != Const::Hole;
                    let typed = declared != Type::Any && self.known.types[self.id].get(self.pc, src) != declared;
                    if !test && !typed && !body.changed.contains(&p) && s.results.1 <= 1 {
                        direct.insert(p, src);
                        continue;
                    }
                    self.op(Op::Copy { dst: to, src });
                    if test {
                        let passed = self.out.label();
                        self.unless_hole(to, passed);
                        self.op(Op::Const { dst: to, value: missing });
                        self.out.bind(passed);
                    }
                    if typed { self.op(Op::Typed { reg: to, ty: declared, proven: true }); }
                }
            }
            used.insert(to);
        }
        for &r in &body.empty { self.op(Op::Const { dst: base + r, value: Const::Nil }); }
        let extras: Vec<Reg> = s.given.get(g.params..).unwrap_or_default().to_vec();
        let extras: Vec<Reg> = extras.into_iter().map(|src| {
            if !body.extras || !self.may_miss(src) { return src; }
            let (dst, passed) = (self.reg(true), self.out.label());
            used.insert(dst);
            self.op(Op::Copy { dst, src });
            self.unless_hole(dst, passed);
            self.op(Op::Const { dst, value: Const::Nil });
            self.out.bind(passed);
            dst
        }).collect();

        let place = |r: Reg| direct.get(&r).copied().unwrap_or(base + r);
        let (own, around, exit) = (m.function_rules(self.f), m.rules_at(self.f, self.pc), self.out.label());
        let labels = self.out.labels(g.code.len());
        for (pc, i) in g.code.iter().enumerate() {
            self.out.bind(labels + pc);
            // Nothing gets to it.
            if body.depth[pc] == usize::MAX { continue; }
            // A part of the function around it follows the rules there, and what happens in it happens at the call.
            let placed = g.traits.in_place.then(|| Inst { op: i.op.clone(), at: self.f.code[self.pc].at, rules: i.rules });
            let i = placed.as_ref().unwrap_or(i);
            let rules = if g.traits.in_place { i.rules.unwrap_or(around) } else { m.rules_at(g, pc) };
            let rules = (rules != own).then_some(rules);
            let push = |out: &mut Splice, op: Op| out.code.push(Inst { op, at: i.at, rules });
            let out = &mut self.out;
            let source = |index: usize| sources.get(index).copied().unwrap_or(Source::Unused);
            match &i.op {
                Op::GetCapturedCell { dst, index } => push(out, match source(*index) {
                    Source::Own(index) => Op::GetCapturedCell { dst: place(*dst), index },
                    Source::Cell(cell) => Op::GetCell { dst: place(*dst), cell, unset: false },
                    _ => unreachable!("a cell without a place"),
                }),
                Op::SetCapturedCell { index, src } => push(out, match source(*index) {
                    Source::Own(index) => Op::SetCapturedCell { index, src: place(*src) },
                    Source::Cell(cell) => Op::SetCell { cell, src: place(*src) },
                    _ => unreachable!("a cell without a place"),
                }),
                Op::GetCapture { dst, index } => push(out, match source(*index) {
                    Source::Own(index) => Op::GetCapture { dst: place(*dst), index },
                    Source::Value(src) => Op::Copy { dst: place(*dst), src },
                    _ => unreachable!("a value without a place"),
                }),
                Op::Closure { dst, function, captures } => {
                    let captures = captures.iter().map(|c| match *c {
                        Capture::Reg(r) => Capture::Reg(place(r)),
                        Capture::Outer(index) => match source(index) {
                            Source::Own(index) => Capture::Outer(index),
                            Source::Cell(r) | Source::Value(r) => Capture::Reg(r),
                            // Nobody looks at it there either.
                            _ => Capture::Reg(s.callee),
                        },
                    }).collect();
                    push(out, Op::Closure { dst: place(*dst), function: *function, captures });
                }
                Op::Running { dst } => push(out, Op::Copy { dst: place(*dst), src: s.callee }),
                Op::NewTarget { dst } => push(out, Op::Const { dst: place(*dst), value: Const::Nil }),
                Op::RestCount { dst } => {
                    let doubles = m.rules_at(g, pc).has(Rules::DOUBLE_NUMBERS);
                    let value = if doubles { Const::Num(extras.len() as f64) } else { Const::Int(extras.len() as i64) };
                    push(out, Op::Const { dst: place(*dst), value });
                }
                Op::RestList { dst, tuple } =>
                    push(out, Op::New { dst: place(*dst), kind: if *tuple { abi::TUPLE } else { abi::LIST }, items: extras.clone() }),
                Op::Varargs { results: Results::To { first, count } } => for k in 0..*count {
                    let dst = place(first + k);
                    push(out, match extras.get(k) { Some(&src) => Op::Copy { dst, src }, None => Op::Const { dst, value: Const::Nil } });
                },
                Op::BranchGiven { param, to } => match s.given.get(*param) {
                    None => push(out, Op::Nop),
                    Some(_) => {
                        let r = place(*param);
                        let goto = |out: &mut Splice, op: Op| out.branch(Inst { op, at: i.at, rules }, labels + *to);
                        if self.holes.at(self.f, self.pc, s.given[*param]) {
                            let hole = self.regs;
                            self.regs += 1;
                            self.holds.push(false);
                            push(out, Op::Const { dst: hole, value: Const::Hole });
                            goto(out, Op::BranchCompare { op: Compare::Strict, lhs: r, rhs: hole, when: false, to: 0 });
                        } else {
                            goto(out, Op::Jump { to: 0 });
                        }
                    }
                },
                Op::Return { values } => {
                    for _ in 0..body.depth[pc] { push(out, Op::Leave); }
                    let (first, count) = s.results;
                    for k in 0..count {
                        match values.regs.get(k) {
                            Some(&r) if place(r) == first + k => {}
                            Some(&r) => push(out, Op::Copy { dst: first + k, src: place(r) }),
                            None => push(out, Op::Const { dst: first + k, value: Const::Nil }),
                        }
                    }
                    out.branch(Inst { op: Op::Jump { to: 0 }, at: i.at, rules }, exit);
                }
                Op::TailCall { callee, receiver, args } => {
                    let (first, count) = s.results;
                    let args: Vec<Reg> = args.regs.iter().map(|&r| place(r)).collect();
                    push(out, Op::Call {
                        callee: place(*callee), receiver: receiver.map(place), args: Args::from(args), results: Results::To { first, count },
                    });
                    out.branch(Inst { op: Op::Jump { to: 0 }, at: i.at, rules }, exit);
                }
                op => out.copy(op, i, rules, labels, &place),
            }
        }
        self.out.bind(exit);
        let (first, count) = s.results;
        if g.result != Type::Any && count > 0 { self.op(Op::Typed { reg: first, ty: g.result, proven: true }); }

        // What the frame would have let go of: its registers, and arguments that it was the last to have.
        let types = &self.known.types[self.id];
        let number = |r: Reg| matches!(types.get(self.pc, r), Type::Bool | Type::Int | Type::Int32 | Type::Float32 | Type::Num);
        let handed = s.given.iter().copied().filter(|&r| self.ends.ends(self.pc, r) && !number(r));
        let gone: BTreeSet<Reg> = used.into_iter().chain(handed).filter(|&r| self.holds[r] && !(first..first + count).contains(&r)).collect();
        let mut runs: Vec<(Reg, usize)> = vec![];
        for r in gone {
            match runs.last_mut() { Some((first, count)) if *first + *count == r => *count += 1, _ => runs.push((r, 1)) }
        }
        for (first, count) in runs { self.op(Op::Clear { first, count }); }

        for e in &g.expects {
            if e.reg < g.regs && !direct.contains_key(&e.reg) {
                self.expects.push(super::Expected { reg: base + e.reg, ty: e.ty, at: self.out.place(labels + e.at.min(g.code.len() - 1)) });
            }
        }
    }
}

/// Read a variable that is in the register `cell` and not in a cell: a hole fails as it does there. Returns the
/// branches and where each goes, by their place in `out`.
pub(super) fn read_cell(dst: Reg, cell: Reg, hole: Reg, out: &mut Vec<Op>) -> Vec<(usize, usize)> {
    let at = out.len();
    out.extend([
        Op::Const { dst: hole, value: Const::Hole },
        Op::BranchCompare { op: Compare::Strict, lhs: cell, rhs: hole, when: false, to: 0 },
        Op::Fail { code: abi::MISSING_NAME },
        Op::Copy { dst, src: cell },
    ]);
    vec![(at + 1, at + 3)]
}

/// Keep the variables in registers whose cells no closure has any more.
fn open_cells(f: &mut Function) {
    let mut cells: BTreeSet<Reg> = f.code.iter().filter_map(|i| match i.op { Op::NewCell { dst, .. } if dst >= super::live::inputs(f) => Some(dst), _ => None }).collect();
    if cells.is_empty() { return; }
    if let Some(h) = f.frame_handler { cells.remove(&h.value); }
    for i in &f.code {
        match i.op {
            Op::NewCell { src, .. } => { cells.remove(&src); }
            Op::SetCell { src, .. } => { cells.remove(&src); }
            Op::GetCell { dst, .. } => { cells.remove(&dst); }
            Op::Clear { .. } => {}
            ref op => op.visit(&mut |r, _| { cells.remove(&r); }),
        }
    }
    if cells.is_empty() { return; }
    let (holes, hole) = (Holes::of(f), f.regs);
    let mut unset: BTreeSet<Reg> = BTreeSet::new();
    for (pc, i) in f.code.iter().enumerate() {
        if let Op::NewCell { dst: cell, src } | Op::SetCell { cell, src } = i.op { if holes.at(f, pc, src) { unset.insert(cell); } }
    }
    f.regs += 1;
    replace_with(f, |_, op, out| {
        match op {
            Op::NewCell { dst, src } if cells.contains(&dst) => out.push(Op::Copy { dst, src }),
            Op::SetCell { cell, src } if cells.contains(&cell) => out.push(Op::Copy { dst: cell, src }),
            Op::GetCell { dst, cell, unset: false } if cells.contains(&cell) && unset.contains(&cell) => {
                return read_cell(dst, cell, hole, out);
            }
            Op::GetCell { dst, cell, .. } if cells.contains(&cell) => out.push(Op::Copy { dst, src: cell }),
            op => out.push(op),
        }
        vec![]
    });
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::ir::{Arith, Builder, Operand};
    use std::cell::RefCell;
    use std::rc::Rc;

    #[derive(Clone, Debug)]
    enum Value {
        Is(Const),
        Closure(FuncId, Rc<Vec<Value>>),
        Cell(Rc<RefCell<Value>>),
        List(Rc<RefCell<Vec<Value>>>),
        Table(Rc<RefCell<Vec<(Const, Value)>>>),
    }

    const NIL: Value = Value::Is(Const::Nil);

    impl Value {
        fn number(&self) -> f64 { match self { Self::Is(Const::Num(n)) => *n, other => panic!("no number: {other:?}") } }
        fn show(&self) -> String {
            match self {
                Self::Is(c) => format!("{c:?}"),
                Self::Closure(..) => "function".into(),
                Self::Cell(_) => "cell".into(),
                Self::List(items) => items.borrow().iter().map(|v| v.show() + ",").collect(),
                Self::Table(fields) => fields.borrow().iter().map(|(k, v)| format!("{k:?}: {}, ", v.show())).collect(),
            }
        }
        fn list(items: Vec<Value>) -> Self { Self::List(Rc::new(RefCell::new(items))) }
        /// What a list or table has under a key, nil for nothing.
        fn get(&self, key: &Const) -> Result<Value, Value> {
            Ok(match (self, key) {
                (Self::Table(fields), _) => fields.borrow().iter().find(|(k, _)| k == key).map_or(NIL, |(_, v)| v.clone()),
                (Self::List(items), Const::Num(n)) if n.fract() == 0.0 && *n >= 0.0 => items.borrow().get(*n as usize).cloned().unwrap_or(NIL),
                (Self::List(_), _) => NIL,
                _ => return Err(Value::Is(Const::text("no table"))),
            })
        }
        fn set(&self, key: &Const, value: Value) -> Result<(), Value> {
            match (self, key) {
                (Self::Table(fields), _) => {
                    let mut fields = fields.borrow_mut();
                    match fields.iter_mut().find(|(k, _)| k == key) {
                        Some(field) => field.1 = value,
                        None => fields.push((key.clone(), value)),
                    }
                }
                (Self::List(items), Const::Num(n)) => items.borrow_mut()[*n as usize] = value,
                _ => return Err(Value::Is(Const::text("no table"))),
            }
            Ok(())
        }
        fn key(&self) -> &Const { match self { Self::Is(c) => c, other => panic!("no key: {other:?}") } }
    }

    /// Runs programs of numbers, closures and calls. The global "log" writes down what is stored in it, and an
    /// error is the value that was thrown.
    fn compared(op: Compare, a: &Value, b: &Value) -> bool {
        match (op, a, b) {
            (Compare::Lt, x, y) => x.number() < y.number(),
            (Compare::Strict | Compare::Same, Value::Is(x), Value::Is(y)) => x == y,
            (Compare::Strict | Compare::Same, ..) => false,
            other => panic!("{other:?}"),
        }
    }

    #[derive(Default)]
    struct Machine { log: Vec<String>, fuel: usize }

    impl Machine {
        fn call(&mut self, m: &Module, callee: &Value, receiver: Option<Value>, args: Vec<Value>) -> Result<Vec<Value>, Value> {
            let Value::Closure(id, captures) = callee else { return Err(Value::Is(Const::text("no function"))) };
            let f = &m.functions[*id];
            let mut given: Vec<Value> = if f.traits.method { receiver.into_iter().collect() } else { vec![] };
            given.extend(args);
            let extras = given.split_off(f.params.min(given.len()));
            let mut regs = vec![NIL; f.regs];
            for p in 0..f.params {
                regs[p] = match given.get(p) {
                    Some(v) if !matches!(v, Value::Is(Const::Hole)) => v.clone(),
                    _ => match f.defaults.get(p) {
                        Some(Some(value)) => Value::Is(value.clone()),
                        _ => Value::Is(if f.traits.marks_missing { Const::Hole } else { Const::Nil }),
                    },
                };
            }
            let mut handlers: Vec<(usize, Reg)> = vec![];
            let mut pc = 0;
            loop {
                self.fuel += 1;
                assert!(self.fuel < 100_000, "it does not end:\n{m}");
                let at = pc;
                pc += 1;
                match self.step(m, f, callee, captures, &extras, &mut regs, &mut handlers, at, &mut pc) {
                    Ok(None) => {}
                    Ok(Some(values)) => return Ok(values),
                    Err(error) => {
                        let Some((to, value)) = handlers.pop() else { return Err(error) };
                        regs[value] = error;
                        pc = to;
                    }
                }
            }
        }

        #[allow(clippy::too_many_arguments)]
        fn step(
            &mut self, m: &Module, f: &Function, callee: &Value, captures: &[Value], extras: &[Value], regs: &mut [Value],
            handlers: &mut Vec<(usize, Reg)>, at: usize, pc: &mut usize,
        ) -> Result<Option<Vec<Value>>, Value> {
            let truth = |v: &Value| !matches!(v, Value::Is(Const::Nil | Const::Hole | Const::Bool(false)));
            let read = |cell: &Value| match cell {
                Value::Cell(c) => match &*c.borrow() { Value::Is(Const::Hole) => Err(Value::Is(Const::text("unset"))), v => Ok(v.clone()) },
                other => panic!("no cell: {other:?}\n{m}"),
            };
            let write = |cell: &Value, v: Value| match cell { Value::Cell(c) => *c.borrow_mut() = v, other => panic!("no cell: {other:?}") };
            match &f.code[at].op {
                Op::Nop => {}
                Op::Const { dst, value } => regs[*dst] = Value::Is(value.clone()),
                Op::Copy { dst, src } => regs[*dst] = regs[*src].clone(),
                Op::Clear { first, count } => regs[*first..first + count].fill(NIL),
                Op::Typed { .. } => {}
                Op::NewCell { dst, src } => regs[*dst] = Value::Cell(Rc::new(RefCell::new(regs[*src].clone()))),
                Op::GetCell { dst, cell, .. } => regs[*dst] = read(&regs[*cell])?,
                Op::SetCell { cell, src } => write(&regs[*cell], regs[*src].clone()),
                Op::GetCapture { dst, index } => regs[*dst] = captures[*index].clone(),
                Op::GetCapturedCell { dst, index } => regs[*dst] = read(&captures[*index])?,
                Op::SetCapturedCell { index, src } => write(&captures[*index], regs[*src].clone()),
                Op::Closure { dst, function, captures: from } => {
                    let held = from.iter().map(|c| match c { Capture::Reg(r) => regs[*r].clone(), Capture::Outer(i) => captures[*i].clone() }).collect();
                    regs[*dst] = Value::Closure(*function, Rc::new(held));
                }
                Op::IsClosure { dst, src, function } => {
                    let same = matches!(&regs[*src], Value::Closure(id, _) if id == function);
                    regs[*dst] = Value::Is(Const::Bool(same));
                }
                Op::CaptureOf { dst, closure, index, cell, .. } => {
                    let Value::Closure(_, held) = &regs[*closure] else { panic!("no closure in\n{m}") };
                    assert_eq!(matches!(held[*index], Value::Cell(_)), *cell);
                    regs[*dst] = held[*index].clone();
                }
                Op::Running { dst } => regs[*dst] = callee.clone(),
                Op::NewTarget { dst } => regs[*dst] = NIL,
                Op::SetGlobal { src, .. } => self.log.push(regs[*src].show()),
                Op::GetGlobal { dst, .. } => regs[*dst] = Value::Is(Const::Num(self.log.len() as f64)),
                Op::Binary { dst, op, lhs, rhs, .. } => {
                    let x = regs[*lhs].number();
                    let y = match rhs { Operand::Reg(r) => regs[*r].number(), Operand::Const(Const::Num(n)) => *n, other => panic!("{other:?}") };
                    regs[*dst] = Value::Is(Const::Num(match op { Arith::Add => x + y, Arith::Sub => x - y, Arith::Mul => x * y, _ => panic!("{op:?}") }));
                }
                Op::Increment { dst, src, by } => regs[*dst] = Value::Is(Const::Num(regs[*src].number() + f64::from(*by))),
                Op::Compare { dst, op, lhs, rhs } => {
                    let yes = compared(*op, &regs[*lhs], &regs[*rhs]);
                    regs[*dst] = Value::Is(Const::Bool(yes));
                }
                Op::RestCount { dst } => regs[*dst] = Value::Is(Const::Num(extras.len() as f64)),
                Op::RestList { dst, .. } => regs[*dst] = Value::list(extras.to_vec()),
                Op::New { dst, kind: abi::OBJECT | abi::MAP, items } => {
                    let made = Value::Table(Rc::default());
                    for kv in items.chunks(2) { made.set(regs[kv[0]].key(), regs[kv[1]].clone())?; }
                    regs[*dst] = made;
                }
                Op::New { dst, items, .. } => regs[*dst] = Value::list(items.iter().map(|&r| regs[r].clone()).collect()),
                Op::NewSized { dst, .. } => regs[*dst] = Value::Table(Rc::default()),
                Op::GetField { dst, on, name, .. } => regs[*dst] = regs[*on].get(name)?,
                Op::SetField { on, name, src } => regs[*on].set(name, regs[*src].clone())?,
                Op::GetIndex { dst, on, key } => regs[*dst] = regs[*on].get(regs[*key].key())?,
                Op::SetIndex { on, key, src } | Op::Define { on, key, src, .. } => regs[*on].set(regs[*key].key(), regs[*src].clone())?,
                Op::Unpack { first, count, src, .. } => {
                    let from = regs[*src].clone();
                    for k in 0..*count { regs[first + k] = from.get(&Const::Num(k as f64))?; }
                }
                Op::Release { src } => regs[*src] = NIL,
                Op::Jump { to } => *pc = *to,
                Op::Branch { test, when, to } => if truth(&regs[*test]) == *when { *pc = *to; },
                Op::BranchNil { test, when, to, .. } => if matches!(regs[*test], Value::Is(Const::Nil)) == *when { *pc = *to; },
                Op::BranchGiven { param, to } => if !matches!(regs[*param], Value::Is(Const::Hole)) { *pc = *to; },
                Op::BranchCompare { op, lhs, rhs, when, to } => {
                    if compared(*op, &regs[*lhs], &regs[*rhs]) == *when { *pc = *to; }
                }
                Op::Enter { handler, value, .. } => handlers.push((*handler, *value)),
                Op::Leave => { handlers.pop().unwrap(); }
                Op::Throw { value, .. } => return Err(regs[*value].clone()),
                Op::Fail { .. } => return Err(Value::Is(Const::text("unset"))),
                Op::Call { callee, receiver, args, results: Results::To { first, count } } => {
                    let given = args.regs.iter().map(|&r| regs[r].clone()).collect();
                    let mut got = self.call(m, &regs[*callee].clone(), receiver.map(|r| regs[r].clone()), given)?;
                    got.resize(*count, NIL);
                    for (k, v) in got.into_iter().enumerate() { regs[first + k] = v; }
                }
                Op::TailCall { callee, receiver, args } => {
                    let given = args.regs.iter().map(|&r| regs[r].clone()).collect();
                    return self.call(m, &regs[*callee].clone(), receiver.map(|r| regs[r].clone()), given).map(Some);
                }
                Op::Return { values } => return Ok(Some(values.regs.iter().map(|&r| regs[r].clone()).collect())),
                op => panic!("{op:?} in\n{m}"),
            }
            Ok(None)
        }
    }

    /// What the program returns or throws, and its log.
    pub(in crate::ir) fn outcome(m: &Module) -> (String, Vec<String>) {
        let mut machine = Machine::default();
        let end = match machine.call(m, &Value::Closure(0, Rc::new(vec![])), None, vec![]) {
            Ok(values) => values.iter().map(|v| v.show() + ";").collect(),
            Err(error) => format!("throws {}", error.show()),
        };
        (end, machine.log)
    }

    pub(in crate::ir) fn checked(functions: Vec<Function>) -> Module {
        let mut m = Module { rules: Rules::DOUBLE_NUMBERS, functions, init: vec![0], ..Module::default() };
        m.check().unwrap();
        m
    }

    /// The program after inlining, which has to do the same.
    fn inlined(functions: Vec<Function>) -> Module {
        let mut m = checked(functions);
        let before = outcome(&m);
        program(&mut m).unwrap();
        assert_eq!(outcome(&m), before, "{m}");
        m
    }

    fn calls(m: &Module) -> usize { m.functions.iter().flat_map(|f| &f.code).filter(|i| matches!(i.op, Op::Call { .. } | Op::TailCall { .. })).count() }

    /// Repeats `inside` three times.
    pub(in crate::ir) fn looped_main(before: impl FnOnce(&mut Builder), inside: impl FnOnce(&mut Builder, Reg), after: impl FnOnce(&mut Builder)) -> Function {
        let mut b = Builder::new("main", 0);
        before(&mut b);
        let (n, most, end) = (b.reg(), b.reg(), b.label());
        b.constant(n, Const::Num(0.0));
        b.constant(most, Const::Num(3.0));
        let head = b.here();
        b.emit(Op::BranchCompare { op: Compare::Lt, lhs: n, rhs: most, when: false, to: end });
        inside(&mut b, n);
        b.binary(n, Arith::Add, n, Const::Num(1.0));
        b.jump(head);
        b.bind(end);
        after(&mut b);
        b.finish().unwrap()
    }

    /// Calls function 1, made at the start, with the counter and logs what it gives.
    fn calling(args: usize) -> Function {
        looped_main(|b| {
            let f = b.reg();
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        }, |b, n| {
            let out = b.reg();
            b.emit(Op::Call { callee: 0, receiver: None, args: Args::from(vec![n; args]), results: Results::one(out) });
            b.set_global("log", out);
        }, |b| b.ret(Args::none()))
    }

    #[test]
    fn a_copied_callee_must_be_made_before_the_copy_on_all_paths() {
        let proved = |early: bool, other: bool| {
            let mut b = Builder::new("main", 0);
            let (source, temp, callee, out) = (b.reg(), b.reg(), b.reg(), b.reg());
            let make = Op::Closure { dst: source, function: 1, captures: vec![] };
            if early { b.emit(make.clone()); }
            let head = b.here();
            b.copy(temp, source);
            if !early { b.emit(make); }
            if other { b.constant(source, Const::Nil); }
            b.copy(callee, temp);
            b.call(out, callee, Args::none());
            b.branch(out, true, head);
            b.ret([out]);
            let mut g = Builder::new("g", 0);
            let result = g.reg();
            g.constant(result, Const::Bool(false));
            g.ret([result]);
            let m = checked(vec![b.finish().unwrap(), g.finish().unwrap()]);
            let f = &m.functions[0];
            let pc = f.code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
            matches!(origin(f, 0, &settled::module(&m), pc, callee, 1, &Straight::of(f)), Some(Origin::Made { .. }))
        };
        assert!(proved(true, false));
        assert!(!proved(false, false));
        assert!(!proved(true, true));
    }

    #[test]
    fn a_small_leaf_runs_in_a_function_that_a_loop_calls() {
        let of = |looped: bool| {
            let mut f = Builder::new("f", 1);
            // It stays a function of its own.
            f.function().traits.traced = true;
            let (g, out) = (f.reg(), f.reg());
            f.emit(Op::Closure { dst: g, function: 2, captures: vec![] });
            for _ in 0..2 {
                f.call(out, g, [0]);
                f.set_global("log", out);
            }
            f.ret(Args::none());
            let mut g = Builder::new("g", 1);
            let out = g.reg();
            g.constant(out, Const::Num(1.0));
            for _ in 0..MOST_COLD { g.binary(out, Arith::Add, out, 0usize); }
            g.set_global("log", out);
            g.ret([out]);
            let main = if looped { calling(1) } else {
                let mut b = Builder::new("main", 0);
                let (f, n, out) = (b.reg(), b.reg(), b.reg());
                b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
                b.constant(n, Const::Num(2.0));
                b.call(out, f, [n]);
                b.ret(Args::none());
                b.finish().unwrap()
            };
            calls(&inlined(vec![main, f.finish().unwrap(), g.finish().unwrap()]))
        };
        assert_eq!((of(true), of(false)), (1, 3));
    }

    #[test]
    fn a_body_with_several_returns_runs_in_the_loop() {
        let mut g = Builder::new("g", 1);
        let (one, out, other) = (g.reg(), g.reg(), g.label());
        g.constant(one, Const::Num(1.0));
        g.emit(Op::BranchCompare { op: Compare::Lt, lhs: 0, rhs: one, when: true, to: other });
        g.binary(out, Arith::Mul, 0usize, 0usize);
        g.set_global("log", out);
        g.ret([out]);
        g.bind(other);
        g.ret(Args::none());
        assert_eq!(calls(&inlined(vec![calling(1), g.finish().unwrap()])), 0);
    }

    #[test]
    fn arguments_that_are_missing_or_left_over_arrive_as_in_a_call() {
        // A constant default, a parameter that is nil, and one that code gives a value.
        let mut g = Builder::new("g", 3);
        g.function().defaults = vec![None, Some(Const::Num(7.0)), None]; g.function().required = 1;
        g.set_global("log", 1);
        g.set_global("log", 2);
        g.ret([0]);
        let g = g.finish().unwrap();
        for args in [1, 2, 4] { assert_eq!(calls(&inlined(vec![calling(args), g.clone()])), 0); }
        let mut h = Builder::new("h", 2);
        h.function().traits.marks_missing = true;
        let given = h.label();
        h.emit(Op::BranchGiven { param: 1, to: given });
        h.constant(1, Const::Num(9.0));
        h.bind(given);
        h.ret([1]);
        let h = h.finish().unwrap();
        for args in [1, 2] { assert_eq!(calls(&inlined(vec![calling(args), h.clone()])), 0); }
        let mut rest = Builder::new("rest", 1);
        rest.function().traits.variadic = true;
        let (list, count) = (rest.reg(), rest.reg());
        rest.emit(Op::RestList { dst: list, tuple: false });
        rest.emit(Op::RestCount { dst: count });
        rest.set_global("log", count);
        rest.ret([list]);
        let rest = rest.finish().unwrap();
        for args in [0, 1, 3] { assert_eq!(calls(&inlined(vec![calling(args), rest.clone()])), 0); }
    }

    #[test]
    fn a_parameter_that_changes_leaves_the_argument_alone_and_registers_start_empty() {
        let mut g = Builder::new("g", 1);
        let (seen, set) = (g.reg(), g.label());
        // Nil at first in every call.
        g.emit(Op::BranchNil { test: seen, when: true, empty: false, to: set });
        g.set_global("log", seen);
        g.bind(set);
        g.binary(0, Arith::Add, 0usize, Const::Num(10.0));
        g.copy(seen, 0);
        g.ret([seen]);
        assert_eq!(calls(&inlined(vec![calling(1), g.finish().unwrap()])), 0);
    }

    #[test]
    fn errors_go_to_the_handlers_that_would_get_them() {
        // The body throws in its own handler for zero, and to its caller for one.
        let mut g = Builder::new("g", 1);
        let (error, zero, one, handler, fine) = (g.reg(), g.reg(), g.reg(), g.label(), g.label());
        g.constant(zero, Const::Num(0.0));
        g.constant(one, Const::Num(1.0));
        let (after, own) = (g.label(), g.label());
        g.enter(handler, error);
        g.emit(Op::BranchCompare { op: Compare::Strict, lhs: 0, rhs: zero, when: true, to: own });
        g.leave();
        g.emit(Op::BranchCompare { op: Compare::Strict, lhs: 0, rhs: one, when: false, to: fine });
        g.emit(Op::Throw { value: one, keeps_frames: false });
        g.bind(own);
        g.emit(Op::Throw { value: zero, keeps_frames: false });
        g.bind(handler);
        g.set_global("log", error);
        g.jump(after);
        g.bind(fine);
        g.bind(after);
        g.ret([0]);
        let g = g.finish().unwrap();
        let main = |guarded: bool| looped_main(|b| {
            let f = b.reg();
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        }, |b, n| {
            let (out, error, handler, next) = (b.reg(), b.reg(), b.label(), b.label());
            if guarded { b.enter(handler, error); }
            b.call(out, 0, [n]);
            if guarded { b.leave(); }
            b.set_global("log", out);
            b.jump(next);
            b.bind(handler);
            b.set_global("caught", error);
            b.bind(next);
        }, |b| b.ret(Args::none()));
        for guarded in [true, false] { assert_eq!(calls(&inlined(vec![main(guarded), g.clone()])), 0); }
        assert!(outcome(&checked(vec![main(false), g])).0.starts_with("throws"));
    }

    #[test]
    fn a_return_inside_a_handler_leaves_it() {
        let mut g = Builder::new("g", 1);
        let (error, handler) = (g.reg(), g.label());
        g.enter(handler, error);
        g.ret([0]);
        g.bind(handler);
        g.ret([error]);
        let main = looped_main(|b| {
            let f = b.reg();
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        }, |b, n| {
            let out = b.reg();
            b.call(out, 0, [n]);
        }, |b| {
            // No handler of the body gets this.
            let v = b.reg();
            b.constant(v, Const::Num(5.0));
            b.emit(Op::Throw { value: v, keeps_frames: false });
        });
        let m = inlined(vec![main, g.finish().unwrap()]);
        assert_eq!(calls(&m), 0);
        assert!(outcome(&m).0.starts_with("throws"));
    }

    /// Functions at the top of a program: `add` changes a variable that all share, and `twice` calls it.
    fn shared(kept: bool) -> Vec<Function> {
        let main = looped_main(|b| {
            let (n, total, add, twice, f) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(n, Const::Num(0.0));
            b.emit(Op::NewCell { dst: total, src: n });
            b.constant(n, Const::Nil);
            b.emit(Op::NewCell { dst: add, src: n });
            b.emit(Op::NewCell { dst: twice, src: n });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(total)] });
            b.emit(Op::SetCell { cell: add, src: f });
            b.emit(Op::Closure { dst: f, function: 2, captures: vec![Capture::Reg(add)] });
            b.emit(Op::SetCell { cell: twice, src: f });
            if kept { b.set_global("kept", f); }
        }, |b, n| {
            let (f, out) = (b.reg(), b.reg());
            b.emit(Op::GetCell { dst: f, cell: 3, unset: false });
            b.call(out, f, [n]);
            b.set_global("log", out);
        }, |b| {
            let out = b.reg();
            b.emit(Op::GetCell { dst: out, cell: 1, unset: false });
            b.ret([out]);
        });
        let mut add = Builder::new("add", 1);
        add.function().captures = 1;
        let t = add.reg();
        add.emit(Op::GetCapturedCell { dst: t, index: 0 });
        add.binary(t, Arith::Add, t, 0usize);
        add.emit(Op::SetCapturedCell { index: 0, src: t });
        add.ret([t]);
        let mut twice = Builder::new("twice", 1);
        twice.function().captures = 1;
        let (f, out) = (twice.reg(), twice.reg());
        twice.emit(Op::GetCapturedCell { dst: f, index: 0 });
        twice.call(out, f, [0]);
        twice.emit(Op::GetCapturedCell { dst: f, index: 0 });
        twice.call(out, f, [0]);
        twice.ret([out]);
        vec![main, add.finish().unwrap(), twice.finish().unwrap()]
    }

    #[test]
    fn a_variable_of_the_whole_program_is_captured_by_the_caller_too() {
        let m = inlined(shared(true));
        let twice = m.functions.iter().find(|f| f.name == "twice").unwrap();
        assert!(twice.captures == 2 && !twice.code.iter().any(|i| matches!(i.op, Op::Call { .. })), "{m}");
        assert_eq!(calls(&inlined(shared(false))), 0);
    }

    #[test]
    fn a_closure_that_is_called_at_once_needs_no_closure_and_its_variables_no_cells() {
        let main = looped_main(|_| {}, |b, n| {
            let (cell, f, out) = (b.reg(), b.reg(), b.reg());
            b.emit(Op::NewCell { dst: cell, src: n });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(cell)] });
            b.call(out, f, []);
            b.emit(Op::GetCell { dst: out, cell, unset: false });
            b.set_global("log", out);
        }, |b| b.ret(Args::none()));
        let mut g = Builder::new("g", 0);
        g.function().captures = 1;
        let t = g.reg();
        g.emit(Op::GetCapturedCell { dst: t, index: 0 });
        g.binary(t, Arith::Add, t, Const::Num(1.0));
        g.emit(Op::SetCapturedCell { index: 0, src: t });
        g.ret(Args::none());
        let m = inlined(vec![main, g.finish().unwrap()]);
        assert_eq!(calls(&m), 0);
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::Closure { .. } | Op::NewCell { .. })), "{m}");
        assert_eq!(m.functions.len(), 1);
    }

    #[test]
    fn inlining_a_numeric_call_can_remove_the_closure_its_factory_returns() {
        let main = looped_main(|b| {
            let make = b.reg();
            b.emit(Op::Closure { dst: make, function: 1, captures: vec![] });
        }, |b, n| {
            let (f, alias, out) = (b.reg(), b.reg(), b.reg());
            b.call(f, 0, [n]);
            b.copy(alias, f);
            b.call(out, alias, []);
            b.set_global("log", out);
        }, |b| b.ret(Args::none()));
        let mut make = Builder::new("make", 1);
        let (cell, f) = (make.reg(), make.reg());
        make.emit(Op::NewCell { dst: cell, src: 0 });
        make.emit(Op::Closure { dst: f, function: 2, captures: vec![Capture::Reg(0), Capture::Reg(cell)] });
        make.ret([f]);
        let mut sum = Builder::new("sum", 0);
        sum.function().captures = 2;
        let (x, y) = (sum.reg(), sum.reg());
        sum.emit(Op::GetCapture { dst: x, index: 0 });
        sum.emit(Op::GetCapturedCell { dst: y, index: 1 });
        sum.binary(x, Arith::Add, x, y);
        sum.ret([x]);

        let m = inlined(vec![main, make.finish().unwrap(), sum.finish().unwrap()]);
        assert_eq!(calls(&m), 0, "{m}");
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::Closure { .. } | Op::NewCell { .. })), "{m}");
    }

    /// A loop that calls the second function and stores what it gives, which more than computing takes.
    fn caller_of(proven: bool) -> Function {
        looped_main(|b| {
            let f = b.reg();
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            if !proven { b.set_global("f", f); }
        }, |b, n| {
            let (f, out) = (b.reg(), b.reg());
            if proven { b.copy(f, 0); } else { b.emit(Op::GetGlobal { dst: f, name: Const::text("f"), optional: false }); }
            b.call(out, f, [n]);
            b.set_global("log", out);
        }, |b| b.ret(Args::none()))
    }

    #[test]
    fn a_numeric_function_runs_in_place_where_a_loop_does_more_than_compute() {
        let double = || {
            let mut g = Builder::new("double", 1);
            let x = g.reg();
            g.binary(x, Arith::Mul, 0, Const::Num(2.0));
            g.ret([x]);
            g.finish().unwrap()
        };
        let m = inlined(vec![caller_of(true), double()]);
        assert_eq!(calls(&m), 0, "{m}");
        // A caller that only computes as well runs in machine registers together with it.
        let mut main = Builder::new("main", 0);
        let (f, g) = (main.reg(), main.reg());
        main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        main.emit(Op::Closure { dst: g, function: 2, captures: vec![Capture::Reg(f)] });
        main.set_global("sum", g);
        main.call(g, g, []);
        main.set_global("log", g);
        main.ret(Args::none());
        let mut sum = Builder::new("sum", 0);
        sum.function().captures = 1;
        let (f, i, n, x, top, end) = (sum.reg(), sum.reg(), sum.reg(), sum.reg(), sum.label(), sum.label());
        sum.emit(Op::GetCapture { dst: f, index: 0 });
        sum.constant(i, Const::Num(0.0));
        sum.constant(n, Const::Num(9.0));
        sum.bind(top);
        sum.emit(Op::BranchCompare { op: Compare::Lt, lhs: i, rhs: n, when: false, to: end });
        sum.call(x, f, [i]);
        sum.binary(i, Arith::Add, x, Const::Num(1.0));
        sum.jump(top);
        sum.bind(end);
        sum.ret([i]);
        let m = inlined(vec![main.finish().unwrap(), double(), sum.finish().unwrap()]);
        assert_eq!(calls(&m), 2, "{m}");
    }

    #[test]
    fn a_part_of_its_caller_goes_in_place_whatever_its_size_and_follows_the_rules_there() {
        const THERE: Rules = Rules::DOUBLE_NUMBERS.with(Rules::IGNORED_WRITES);
        let part = |in_place: bool| {
            let mut g = Builder::new("part", 1);
            g.function().traits.in_place = in_place;
            for _ in 0..MOST_ONCE { g.set_global("log", 0); }
            g.ret([0]);
            g.finish().unwrap()
        };
        let main = || {
            let mut b = Builder::new("main", 0);
            let (f, x) = (b.reg(), b.reg());
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.constant(x, Const::Num(1.0));
            b.rules(Some(THERE));
            b.call(x, f, [x]);
            b.rules(None);
            b.ret([x]);
            b.finish().unwrap()
        };
        for placed in [false, true] {
            let mut m = checked(vec![main(), part(placed)]);
            in_place(&mut m);
            assert_eq!(calls(&m), usize::from(!placed));
            let stores = m.functions[0].code.iter().filter(|i| matches!(i.op, Op::SetGlobal { .. }) && i.rules == Some(THERE));
            assert_eq!(stores.count(), if placed { MOST_ONCE } else { 0 });
        }
    }

    #[test]
    fn a_function_with_a_loop_is_left_alone_unless_it_gets_a_function_to_call() {
        // Calls what it is given, or itself does something with a number, as often as the number says.
        let repeat = |calls_it: bool| {
            let mut g = Builder::new("repeat", 2);
            let (i, x, top, end) = (g.reg(), g.reg(), g.label(), g.label());
            g.constant(i, Const::Num(0.0));
            g.bind(top);
            g.emit(Op::BranchCompare { op: Compare::Lt, lhs: i, rhs: 0, when: false, to: end });
            if calls_it { g.call(x, 1, [i]); } else { g.binary(x, Arith::Add, 1, Const::Num(1.0)); }
            g.set_global("log", x);
            g.binary(i, Arith::Add, i, Const::Num(1.0));
            g.jump(top);
            g.bind(end);
            g.ret(Args::none());
            g.finish().unwrap()
        };
        let main = |gives: bool| looped_main(|b| {
            let (repeat, each) = (b.reg(), b.reg());
            b.emit(Op::Closure { dst: repeat, function: 1, captures: vec![] });
            if gives { b.emit(Op::Closure { dst: each, function: 2, captures: vec![] }); }
        }, |b, n| {
            let (f, out) = (b.reg(), b.reg());
            b.copy(f, 0);
            b.call(out, f, if gives { [n, 1] } else { [n, n] });
        }, |b| b.ret(Args::none()));
        let mut each = Builder::new("each", 1);
        each.set_global("log", 0);
        each.ret([0]);
        let m = inlined(vec![main(true), repeat(true), each.finish().unwrap()]);
        assert_eq!(calls(&m), 0, "{m}");
        let m = inlined(vec![main(false), repeat(false)]);
        assert_eq!(calls(&m), 1, "{m}");
    }

    #[test]
    fn taking_a_returned_record_apart_does_not_join_it_with_the_fallback() {
        let mut b = Builder::new("caller", 1);
        let (pair, x, y, ready) = (b.reg(), b.reg(), b.reg(), b.label());
        b.call(pair, 0, []);
        b.branch_nil(pair, false, ready);
        b.emit(Op::Fail { code: abi::MISSING_NAME });
        b.bind(ready);
        b.get_field(x, pair, "left");
        b.get_field(y, pair, "right");
        b.ret([x, y]);
        let mut g = Builder::new("produce", 0);
        let (a, l, c, r, value) = (g.reg(), g.reg(), g.reg(), g.reg(), g.reg());
        g.constant(a, "left");
        g.constant(l, "first");
        g.constant(c, "right");
        g.constant(r, "second");
        g.emit(Op::New { dst: value, kind: abi::OBJECT, items: vec![a, l, c, r] });
        g.ret([value]);
        // Model a speculative target. No closure in the caller proves it.
        let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], ..Module::default() };
        let mut known = Known::of(&m);
        let body = Body::of(&m, &m.functions[1]).unwrap();
        let mut site = site(&mut m, &mut known, 0, 0, 1, &body, &OnceCell::new()).unwrap();
        assert!(!site.sure);
        let caller = &m.functions[0];
        site.projected = projection(caller, 0, &Ends::of(caller));
        assert_eq!(site.projected, Some(5));
        let (f, _) = built(&m, &known, 0, &BTreeMap::from([(0, vec![(site, body)])])).unwrap();
        m.functions[0] = f;
        super::super::scalars::module(&mut m);
        let caller = &m.functions[0];
        Flow::of(caller).unwrap();
        assert!(!caller.code.iter().any(|i| matches!(i.op, Op::New { .. })), "{m}");
        assert_eq!(caller.code.iter().filter(|i| matches!(i.op, Op::GetField { .. })).count(), 2, "{m}");
        assert_eq!(caller.code.iter().filter(|i| matches!(i.op, Op::Fail { .. })).count(), 1, "{m}");
        assert_eq!(calls(&m), 1, "{m}");
    }

    #[test]
    fn a_text_comparison_needs_words_even_when_a_record_holds_numbers() {
        let mut b = Builder::new("choice", 1);
        let (test, key, value, dst, ready) = (b.reg(), b.reg(), b.reg(), b.reg(), b.label());
        b.constant(test, "large");
        b.constant(value, Const::Num(2.0));
        b.emit(Op::BranchCompare { op: Compare::Strict, lhs: 0, rhs: test, when: true, to: ready });
        b.constant(value, Const::Num(1.0));
        b.bind(ready);
        b.constant(key, "width");
        b.emit(Op::New { dst, kind: abi::OBJECT, items: vec![key, value] });
        b.ret([dst]);
        let g = b.finish().unwrap();
        assert!(uses_text(&g));
        let main = looped_main(|b| {
            let f = b.reg();
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
        }, |b, n| {
            let (pair, out) = (b.reg(), b.reg());
            b.call(pair, 0, [n]);
            b.get_field(out, pair, "width");
            b.set_global("log", out);
        }, |b| b.ret(Args::none()));
        let m = inlined(vec![main, g]);
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::New { .. } | Op::Call { .. })), "{m}");
    }

    /// `make` gives closures of one function with a variable of their own each.
    fn made(writes: bool) -> Vec<Function> {
        let main = looped_main(|b| {
            let (make, n, x, y) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.emit(Op::Closure { dst: make, function: 1, captures: vec![] });
            b.constant(n, Const::Num(10.0));
            b.call(x, make, [n]);
            b.constant(n, Const::Num(20.0));
            b.call(y, make, [n]);
        }, |b, n| {
            for f in [2, 3] {
                let out = b.reg();
                b.call(out, f, [n]);
                b.set_global("log", out);
            }
        }, |b| b.ret(Args::none()));
        let mut make = Builder::new("make", 1);
        let (cell, f) = (make.reg(), make.reg());
        make.emit(Op::NewCell { dst: cell, src: 0 });
        make.emit(Op::Closure { dst: f, function: 2, captures: vec![Capture::Reg(cell)] });
        make.ret([f]);
        let mut inner = Builder::new("inner", 1);
        inner.function().captures = 1;
        let t = inner.reg();
        inner.emit(Op::GetCapturedCell { dst: t, index: 0 });
        inner.binary(t, Arith::Add, t, 0usize);
        if writes { inner.emit(Op::SetCapturedCell { index: 0, src: t }); }
        // This numeric closure is reused, so give it a visible effect to exercise inlining.
        inner.set_global("log", t);
        inner.ret([t]);
        vec![main, make.finish().unwrap(), inner.finish().unwrap()]
    }

    #[test]
    fn variables_that_differ_by_closure_are_read_out_of_it() {
        let mut m = checked(made(false));
        let (before, mut budget) = (outcome(&m), Budget::of(&m));
        for _ in 0..ROUNDS {
            crate::ir::resolve::module(&mut m);
            module(&mut m, Some(&mut budget));
        }
        assert_eq!(outcome(&m), before, "{m}");
        let main = &m.functions[0];
        assert!(main.code.iter().any(|i| matches!(i.op, Op::CaptureOf { cell: true, .. })), "{m}");
        assert!(main.code.iter().any(|i| matches!(i.op, Op::IsClosure { .. })), "{m}");
        // Where they are made in the function itself, neither is needed. Code that runs once keeps its calls, so
        // something else calls it here.
        let mut start = Builder::new("start", 0);
        let main = start.reg();
        start.emit(Op::Closure { dst: main, function: 0, captures: vec![] });
        start.emit(Op::Call { callee: main, receiver: None, args: Args::none(), results: Results::To { first: main, count: 0 } });
        start.ret(Args::none());
        let mut functions = made(false);
        functions.push(start.finish().unwrap());
        let mut m = Module { rules: Rules::DOUBLE_NUMBERS, functions, init: vec![3], ..Module::default() };
        m.check().unwrap();
        let before = outcome(&m);
        program(&mut m).unwrap();
        assert_eq!(outcome(&m), before, "{m}");
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::CaptureOf { .. } | Op::IsClosure { .. })), "{m}");
        // Stores in them stay with the function.
        let m = inlined(made(true));
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::CaptureOf { .. })), "{m}");
    }

    #[test]
    fn a_call_that_reaches_a_few_functions_gets_the_body_of_each() {
        let program = |count: usize, again: bool| {
            let main = looped_main(|b| {
                let list = b.reg();
                let made: Vec<Reg> = (1..=count).map(|function| {
                    let f = b.reg();
                    b.emit(Op::Closure { dst: f, function, captures: vec![] });
                    f
                }).collect();
                b.emit(Op::New { dst: list, kind: abi::LIST, items: made });
            }, |b, n| {
                let (f, out) = (b.reg(), b.reg());
                b.emit(Op::GetIndex { dst: f, on: 0, key: n });
                b.call(out, f, [n]);
                b.set_global("log", out);
            }, |b| b.ret(Args::none()));
            let mut all = vec![main];
            for k in 0..count {
                let mut g = Builder::new("way", 1);
                let out = g.reg();
                g.binary(out, Arith::Add, 0usize, Const::Num(10.0 * (k + 1) as f64));
                g.set_global("log", out);
                if again && k == 0 {
                    let f = g.reg();
                    g.emit(Op::Running { dst: f });
                    let small = g.label();
                    g.emit(Op::BranchCompare { op: Compare::Lt, lhs: 0, rhs: out, when: true, to: small });
                    g.call(out, f, [out]);
                    g.bind(small);
                }
                g.ret([out]);
                all.push(g.finish().unwrap());
            }
            let m = inlined(all);
            let count = |is: &dyn Fn(&Op) -> bool| m.functions[0].code.iter().filter(|i| is(&i.op)).count();
            (count(&|op| matches!(op, Op::IsClosure { .. })), count(&|op| matches!(op, Op::Call { .. })))
        };
        assert_eq!(program(3, false), (3, 1));
        assert_eq!(program(MOST_WAYS + 1, false), (0, 1));
        assert_eq!(program(3, true).1, 1);
    }

    #[test]
    fn what_can_tell_the_difference_stays_a_call() {
        let kept = |change: &dyn Fn(&mut Builder)| {
            let mut g = Builder::new("g", 1);
            change(&mut g);
            g.ret([0]);
            let mut m = checked(vec![calling(1), g.finish().unwrap()]);
            program(&mut m).unwrap();
            assert_eq!(calls(&m), 1, "{m}");
        };
        kept(&|g| { let n = g.reg(); g.emit(Op::ArgCount { dst: n }); g.set_global("log", n); });
        kept(&|g| g.function().traits.generator = true);
        kept(&|g| g.function().traits.asynchronous = true);
        kept(&|g| g.function().traits.traced = true);
        // Too large for one more copy, with another call that is not in a loop.
        let mut large = Builder::new("large", 1);
        for _ in 0..MOST_ONCE { large.binary(0, Arith::Add, 0usize, Const::Num(1.0)); }
        large.ret([0]);
        assert_eq!(calls(&inlined(vec![calling(1), large.finish().unwrap()])), 1);
    }

    #[test]
    fn functions_that_call_each_other_are_not_unrolled() {
        // g(n) = n < 1 ? n : h(n - 1), and h calls g.
        let part = |name: &str| {
            let mut g = Builder::new(name, 1);
            g.function().captures = 1;
            let (one, f, out, small) = (g.reg(), g.reg(), g.reg(), g.label());
            g.constant(one, Const::Num(1.0));
            g.emit(Op::BranchCompare { op: Compare::Lt, lhs: 0, rhs: one, when: true, to: small });
            g.emit(Op::GetCapturedCell { dst: f, index: 0 });
            g.binary(out, Arith::Sub, 0usize, Const::Num(1.0));
            g.emit(Op::TailCall { callee: f, receiver: None, args: Args::one(out) });
            g.bind(small);
            g.ret([0]);
            g.finish().unwrap()
        };
        let main = looped_main(|b| {
            let (nil, g, h, f) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(nil, Const::Nil);
            b.emit(Op::NewCell { dst: g, src: nil });
            b.emit(Op::NewCell { dst: h, src: nil });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(h)] });
            b.emit(Op::SetCell { cell: g, src: f });
            b.emit(Op::Closure { dst: f, function: 2, captures: vec![Capture::Reg(g)] });
            b.emit(Op::SetCell { cell: h, src: f });
        }, |b, n| {
            let (f, out) = (b.reg(), b.reg());
            b.emit(Op::GetCell { dst: f, cell: 1, unset: false });
            b.call(out, f, [n]);
            b.set_global("log", out);
        }, |b| b.ret(Args::none()));
        let m = inlined(vec![main, part("g"), part("h")]);
        assert!(m.functions[1..].iter().all(|f| f.code.iter().filter(|i| matches!(i.op, Op::Call { .. } | Op::TailCall { .. })).count() == 1), "{m}");
    }

    #[test]
    fn calls_come_after_what_they_call_and_cycles_are_told_apart() {
        let edges = |all: &[&[usize]]| all.iter().map(|g| g.iter().copied().collect()).collect::<Vec<BTreeSet<_>>>();
        let (out, cycle) = order(&edges(&[&[1], &[2, 3], &[1], &[]]));
        let place = |id: usize| out.iter().position(|&other| other == id).unwrap();
        assert!(place(3) < place(1) && place(1) < place(0));
        assert!(cycle[1] == cycle[2] && cycle[0] != cycle[1] && cycle[3] != cycle[1]);
    }

    #[test]
    fn registers_are_let_go_at_the_end_but_for_numbers() {
        let mut g = Builder::new("g", 1);
        let (list, n) = (g.reg(), g.reg());
        g.emit(Op::New { dst: list, kind: abi::LIST, items: vec![0] });
        g.constant(n, Const::Num(1.0));
        g.set_global("log", list);
        g.set_global("log", n);
        g.ret([0]);
        let mut m = checked(vec![calling(1), g.finish().unwrap()]);
        let mut known = Known::of(&m);
        let pc = m.functions[0].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
        let body = Body::of(&m, &m.functions[1]).unwrap();
        let site = site(&mut m, &mut known, 0, pc, 1, &body, &OnceCell::new()).unwrap();
        let base = m.functions[0].regs;
        let sites = BTreeMap::from([(pc, vec![(site, body)])]);
        let (f, _) = built(&m, &known, 0, &sites).unwrap();
        let cleared: Vec<(Reg, usize)> = f.code.iter().filter_map(|i| match i.op { Op::Clear { first, count } => Some((first, count)), _ => None }).collect();
        assert!(cleared.iter().any(|&(first, count)| (first..first + count).contains(&(base + list))));
        assert!(!cleared.iter().any(|&(first, count)| (first..first + count).contains(&(base + n))));
    }
}
