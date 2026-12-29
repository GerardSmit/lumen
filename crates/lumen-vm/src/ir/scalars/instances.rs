//! An alternative entry for a computation on private instances. Keep the
//! original sites for the guards and the original body for every miss.
//! Only the guarded edges enter this copy, so a failed construction never
//! meets a virtual object in the same register. The usual scalar analysis
//! still decides which names, aliases and loop-carried values are known.
//!
//! The copy must finish as a pure numeric leaf. A path needing the object
//! leaves the leaf *before* that operation. When only the object needs to
//! be restored, the frame can resume there. Otherwise the real body runs
//! from its entry. No guest code ran on the trial.
use super::{abi, opt, rewrite, successors, write, Act, Analysis, BTreeMap, BTreeSet, Const, Ends, FuncId, Function, Module, Op, Reg, Rules};
use crate::ir::{classes::initialization::{self, Initialization, Parent, Start}, fit, live::{self, Clean}, prune, splice, Compare, Inst};

/// The word must still be a class at entry. Neither a capture nor a
/// parameter is a constant across invocations.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Source {
    Argument(Reg),
    Capture { index: usize, cell: bool },
}

#[derive(Clone, Debug)]
pub(crate) struct Birth {
    pub class: Source,
    pub asks: bool,
    pub function: FuncId,
    pub parents: Vec<Parent>,
    /// Original SetField instructions, in insertion order.
    pub fields: Vec<usize>,
}

impl Birth {
    /// Whether the other one adds the same after the same checks. It can be of another class.
    fn matches(&self, f: &Function, other: &Self) -> bool {
        let name = |pc: usize| match &f.code[pc].op { Op::SetField { name, .. } => name, _ => unreachable!() };
        self.asks == other.asks && self.function == other.function && self.parents == other.parents
            && self.fields.len() == other.fields.len() && self.fields.iter().zip(&other.fields).all(|(&x, &y)| name(x) == name(y))
    }
}

/// A method may construct the next receiver using its own environment.
/// The function marker alone says nothing about which class it captured.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapturedClass {
    pub index: usize,
    pub cell: bool,
    pub layout: usize,
}

#[derive(Clone, Debug)]
pub(crate) struct Member {
    pub layout: usize,
    /// Original HasAccessor or GetField instruction.
    pub pc: usize,
    pub function: FuncId,
    pub class: Option<CapturedClass>,
}

#[derive(Clone, Debug)]
pub(crate) struct Column {
    pub name: Const,
    pub site: usize,
    pub written: bool,
}

/// One existing receiver, in place of births. The caller proves that
/// every column is an ordinary own numeric slot before borrowing any.
#[derive(Clone, Debug)]
pub(crate) struct Receiver {
    pub on: Reg,
    pub columns: Vec<Column>,
}

/// One exit to the original frame. The first extra number tells whether
/// to take it, followed by the fields in the guarded insertion order.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Exit {
    pub pc: usize,
    pub object: Reg,
    pub layout: usize,
    first: Reg,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Guards {
    pub births: Vec<Birth>,
    pub receiver: Option<Receiver>,
    pub members: Vec<Member>,
    pub exit: Option<Exit>,
}

impl Guards {
    pub(crate) fn outputs(&self) -> Vec<u32> {
        if let Some(e) = self.exit {
            return (e.first..=e.first + self.births[e.layout].fields.len()).map(|r| r as u32).collect();
        }
        self.receiver.iter().flat_map(|r| r.columns.iter().enumerate())
            .filter_map(|(i, c)| c.written.then_some(i as u32)).collect()
    }

    /// With the same incoming class and the same sequence of names a
    /// second construction needs no second copy of the transition chain.
    fn birth(&mut self, f: &Function, b: Birth) -> usize {
        if let Some(i) = self.births.iter().position(|old| old.class == b.class && old.matches(f, &b)) {
            return i;
        }
        self.births.push(b);
        self.births.len() - 1
    }

    fn member(&mut self, f: &Function, m: Member) -> Option<()> {
        let key = |pc: usize| match &f.code[pc].op {
            Op::HasAccessor { name, setter, .. } => (name, Some(*setter)),
            Op::GetField { name, called: true, .. } => (name, None),
            _ => unreachable!(),
        };
        if !self.members.iter().any(|old| old.layout == m.layout && old.function == m.function && old.class == m.class
            && key(old.pc) == key(m.pc)) {
            if self.members.len() >= MOST { return None; }
            self.members.push(m);
        }
        Some(())
    }
}

impl Exit {
    /// The original activation still holds the incoming arguments and
    /// NIL everywhere else. At the cut there must be just one other live
    /// word. Keep it as a use for the ordinary scalar last-use proof.
    fn candidates(original: &Function, ends: &Ends, f: &mut Function, origin: &[usize]) -> BTreeMap<usize, Reg> {
        let mut cuts = BTreeMap::new();
        if original.code.iter().any(|i| {
            let mut changed = false;
            i.op.visit(&mut |r, out| changed |= out && r < original.params);
            changed || i.op.open() != (false, false)
        }) { return cuts; }
        for (pc, i) in f.code.iter_mut().enumerate() {
            let at = origin[pc];
            match (&i.op, &original.code[at].op) {
                (Op::Return { .. }, Op::Return { .. }) |
                (Op::Fail { .. }, Op::Throw { .. } | Op::Call { .. } | Op::TailCall { .. } | Op::GetGlobal { .. } | Op::SetGlobal { .. }) => {}
                _ => continue,
            }
            let mut live = (original.params..original.regs).filter(|&r| !ends.free_at(at, r));
            let Some(r) = live.next() else { continue };
            if live.next().is_some() { continue; }
            cuts.insert(pc, r);
            i.op = Op::Return { values: crate::ir::Args::one(r) };
        }
        cuts
    }

    fn stage(self, f: &mut Function, pc: usize, original: &Function, birth: &Birth) {
        let first = self.first;
        f.regs += 1 + birth.fields.len();
        splice::replace(f, |at, op, out| {
            if at == pc {
                out.push(Op::Const { dst: first, value: Const::Num(1.0) });
                for (n, &site) in birth.fields.iter().enumerate() {
                    let Op::SetField { name, .. } = &original.code[site].op else { unreachable!() };
                    out.push(Op::GetField { dst: first + 1 + n, on: self.object, name: name.clone(), called: false });
                }
                // This return has no ordinary result. The caller branches
                // on the extra word before delivering a result.
                out.push(Op::Return { values: crate::ir::Args::one(first) });
            } else {
                if matches!(op, Op::Return { .. }) {
                    for dst in first..=first + birth.fields.len() { out.push(Op::Const { dst, value: Const::Num(0.0) }); }
                }
                out.push(op);
            }
        });
    }
}

impl Receiver {
    /// Only a stable parameter can be borrowed. Any access through another
    /// register is left to the original body. This rules out aliasing stores
    /// without assumptions about what the caller passed.
    fn of(f: &Function, origin: &[usize]) -> Option<Self> {
        let on = f.code.iter().find_map(|i| match i.op {
            Op::HasAccessor { on, .. } | Op::GetField { on, called: true, .. } if on < f.params => Some(on),
            _ => None,
        })?;
        let mut columns: Vec<Column> = vec![];
        for (pc, i) in f.code.iter().enumerate() {
            let (mut changed, mut reads) = (false, 0);
            i.op.visit(&mut |r, out| if r == on { if out { changed = true; } else { reads += 1; } });
            if changed || reads > 1 { return None; }
            let (name, written) = match &i.op {
                Op::GetField { on: r, name, called: false, .. } if *r == on => (name, false),
                Op::SetField { on: r, name, .. } if *r == on => (name, true),
                Op::HasAccessor { on: r, .. } | Op::GetField { on: r, called: true, .. } if *r == on => continue,
                Op::SetField { .. } | Op::GetField { .. } | Op::HasAccessor { .. } => return None,
                _ if reads != 0 => return None,
                _ => continue,
            };
            super::name(name)?;
            if let Some(c) = columns.iter_mut().find(|c| &c.name == name) {
                c.written |= written;
            } else {
                columns.push(Column { name: name.clone(), site: origin[pc], written });
            }
        }
        if columns.is_empty() || columns.len() > MOST || columns.len() + f.params > 12 { return None; }
        Some(Self { on, columns })
    }

    /// Feed the same scalar pass a record initialized from the extra
    /// numeric arguments. The prelude is outside even a loop at pc zero.
    /// On successful returns the extra results are the changed columns.
    fn stage(&self, f: &mut Function, origin: &mut Vec<usize>) {
        let width = self.columns.len();
        let shadow = f.regs + width;
        for i in &mut f.code {
            super::regs_mut(&mut i.op, &mut |r| *r = if *r == self.on { shadow } else { *r + width });
        }
        f.params += width;
        f.required += width;
        f.regs = shadow + 2;
        let mut next = vec![];
        splice::replace(f, |pc, op, out| {
            if matches!(op, Op::Return { .. }) {
                for (dst, c) in self.columns.iter().enumerate().filter(|(_, c)| c.written) {
                    out.push(Op::GetField { dst, on: shadow, name: c.name.clone(), called: false });
                }
            }
            out.push(op);
            next.resize(next.len() + out.len(), origin[pc]);
        });
        let mut prefix = vec![Op::NewObject { dst: shadow, kind: abi::OBJECT, proto: shadow + 1 }];
        for (src, c) in self.columns.iter().enumerate() {
            prefix.push(Op::DefineField { on: shadow, name: c.name.clone(), src });
        }
        let start = prefix.len();
        let places: Vec<_> = (0..=f.code.len()).map(|pc| pc + start).collect();
        fit::moved(f, &places);
        let at = f.code[0].at;
        f.code.splice(..0, prefix.into_iter().map(|op| Inst { op, at, rules: None }));
        *origin = vec![usize::MAX; start];
        origin.extend(next);
    }
}

pub(crate) struct Projection {
    pub code: Module,
    pub guards: Guards,
    pub inputs: Vec<bool>,
}

const MOST: usize = 16;

/// A single reaching definition, looking through copies including across
/// joins. A backedge without a definition contributes nothing new. Always
/// include the entry edge, even if instruction zero is a loop header.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum From { Argument(Reg), Instruction(usize) }

enum Class {
    Entry(Source),
    Method { at: usize, function: FuncId, index: usize, cell: bool },
}

struct Paths(Vec<Vec<usize>>);

impl Paths {
    fn new(f: &Function, reached: &[bool]) -> Self {
        let mut paths = vec![vec![]; f.code.len()];
        for (pc, i) in f.code.iter().enumerate().filter(|(pc, _)| reached[*pc]) {
            for to in successors(pc, &i.op) { paths[to].push(pc); }
        }
        Self(paths)
    }

    fn from(&self, f: &Function, pc: usize, r: Reg) -> Option<From> {
        let mut work = vec![(pc, r)];
        let mut seen = BTreeSet::new();
        let mut found = None;
        let mut add = |from| {
            if found.replace(from).is_some_and(|old| old != from) { return None; }
            Some(())
        };
        while let Some((at, r)) = work.pop() {
            if !seen.insert((at, r)) { continue; }
            if seen.len() > 1024 { return None; }
            if at == 0 {
                if r >= f.params { return None; }
                add(From::Argument(r))?;
            }
            for &before in &self.0[at] {
                let op = &f.code[before].op;
                if let Op::Copy { dst, src } = *op {
                    work.push((before, if dst == r { src } else { r }));
                    continue;
                }
                let mut writes = false;
                op.visit(&mut |q, out| writes |= out && q == r);
                if writes { add(From::Instruction(before))?; } else { work.push((before, r)); }
            }
        }
        found
    }

    fn class(&self, f: &Function, from: From, producers: &mut BTreeMap<usize, Reg>) -> Option<Class> {
        let mut at = match from {
            From::Argument(r) => return Some(Class::Entry(Source::Argument(r))),
            From::Instruction(at) => at,
        };
        let cell = if let Op::GetCell { dst, cell, .. } = f.code[at].op {
            producers.insert(at, dst);
            let From::Instruction(capture) = self.from(f, at, cell)? else { return None };
            at = capture;
            true
        } else { false };
        let (r, source) = match f.code[at].op {
            Op::GetCapture { dst, index } => (dst, Class::Entry(Source::Capture { index, cell })),
            Op::GetCapturedCell { dst, index } if !cell => (dst, Class::Entry(Source::Capture { index, cell: true })),
            Op::GetStatic { dst, index, .. } if !cell =>
                (dst, Class::Entry(Source::Capture { index: index | crate::ir::STATIC, cell: true })),
            // A capture read by value can itself be the operand of
            // GetCell. Only that explicit read dereferences the word.
            Op::CaptureOf { dst, closure, function, index, cell: held } if !held || cell => {
                let From::Instruction(at) = self.from(f, at, closure)? else { return None };
                (dst, Class::Method { at, function, index, cell })
            }
            _ => return None,
        };
        producers.insert(at, r);
        Some(source)
    }
}

/// A terminal exit of a trial is lowered as a restart by the numeric
/// compiler. Never feed this private copy to an ordinary backend.
fn restart() -> Op { Op::Fail { code: 0 } }

/// All objects in this projection are ordinary instances. Both identity
/// and strict equality compare their references. Two creations at one
/// site on successive loop trips need not be the same object, and the
/// same layout at two sites does not make their results identical.
fn identity(st: &super::State, lhs: Reg, rhs: Reg) -> Option<bool> {
    let (a, b) = (st.get(&lhs)?, st.get(&rhs)?);
    if a.other || b.other { return None; }
    if a.same == b.same { return Some(true); }
    a.sites.is_disjoint(&b.sites).then_some(false)
}

fn ordinary(op: &Op) -> bool {
    matches!(op, Op::Nop | Op::Const { value: Const::Num(_) | Const::Int(_) | Const::Int32(_) | Const::Bool(_) | Const::Nil, .. }
        | Op::Copy { .. } | Op::Clear { .. } | Op::Release { .. } | Op::Binary { .. } | Op::Increment { .. }
        | Op::Negate { .. } | Op::Compare { .. } | Op::Truth { .. } | Op::BranchCompare { .. }
        | Op::Branch { .. } | Op::BranchNil { .. } | Op::Jump { .. } | Op::Fail { .. })
        || matches!(op, Op::Return { values } if !values.open && values.regs.len() == 1)
}

/// Lay out just the alternatives that a guard can select. A jump here
/// skips the branch only on the edge from its test, never on a side entry.
fn project(f: &mut Function, plans: &BTreeMap<usize, Initialization>) -> Vec<usize> {
    let code = f.code.clone();
    let mut origin = vec![];
    splice::replace(f, |pc, op, out| {
        if let Some(p) = plans.get(&pc).filter(|p| matches!(p.start, Start::New { .. })) {
            out.push(Op::NewObject { dst: p.object, kind: abi::OBJECT, proto: p.class });
            for field in &p.fields {
                out.push(Op::DefineField { on: p.object, name: field.name.clone(), src: field.input().unwrap() });
            }
            out.push(Op::Jump { to: p.next });
        } else if let Op::GuardInstance { other, .. } = op {
            // This projection supplies its own guards for the original code.
            out.push(Op::Jump { to: other });
        } else if let Op::HasAccessor { dst, .. } | Op::IsClosure { dst, .. } = op {
            out.push(op);
            if let Some(Op::Branch { test, when, to }) = code.get(pc + 1).map(|i| &i.op) {
                if *test == dst { out.push(Op::Jump { to: if *when { *to } else { pc + 2 } }); }
            }
        } else if ordinary(&op) || matches!(op, Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::GetStatic { .. }
            | Op::GetCell { .. } | Op::CaptureOf { .. } | Op::CheckSet { .. }
            | Op::GetField { .. } | Op::SetField { .. } | Op::IsKind { .. }) {
            out.push(op);
        } else {
            out.push(restart());
        }
        origin.resize(origin.len() + out.len(), pc);
    });
    origin
}

/// A class or method word has no numeric representation. Remove its
/// producer only after the guarded uses have gone and no other use remains.
fn erase(f: &mut Function, mut producers: BTreeMap<usize, Reg>) -> Option<()> {
    for _ in 0..MOST {
        if producers.is_empty() { return Some(()); }
        let ends = Ends::of(f);
        let mut changed = false;
        for (pc, i) in f.code.iter_mut().enumerate() {
            let dst = match i.op { Op::Copy { dst, .. } => dst, _ => match producers.get(&pc) { Some(&r) => r, None => continue } };
            if ends.ends(pc, dst) {
                i.op = Op::Nop;
                producers.remove(&pc);
                changed = true;
            }
        }
        if !changed { break; }
    }
    producers.is_empty().then_some(())
}

pub(crate) fn project_entry(m: &Module, id: FuncId, ends: &Ends, clean: &Clean) -> Option<Projection> {
    let original = &m.functions[id];
    let t = &original.traits;
    let rules = m.function_rules(original);
    if original.code.len() > 768 || original.regs > 512 || original.params > 12 || !original.locals.is_empty()
        || t.generator || t.asynchronous || t.variadic || t.elsewhere || t.collects_named || t.marks_missing
        || original.only_named != 0 || original.frame_handler.is_some()
        || m.init.contains(&id) || rules.has(Rules::FIELD_ROLES) || rules.has(Rules::NIL_REMOVES)
        || original.code.iter().any(|i| i.rules.is_some_and(|r| r != rules) || matches!(i.op, Op::Enter { .. } | Op::NewTarget { .. })) { return None; }
    let creates = original.code.iter().any(|i| matches!(i.op, Op::Instance { .. }));
    if !creates {
        let mut last = None;
        if !original.code.iter().enumerate().any(|(pc, i)| {
            if matches!(i.op, Op::HasAccessor { on, .. } | Op::GetField { on, called: true, .. } if on < original.params) {
                last = Some(pc);
            }
            i.op.target().is_some_and(|to| last.is_some_and(|at| to <= at))
        }) { return None; }
    }
    let plans = initialization::plans(m, original, ends, clean, false);
    // This entry has no proof of how lists are gone over.
    if plans.values().any(|p| p.steps || p.fields.iter().any(|field|
        field.input().is_none() || !matches!(original.code[field.pc].op, Op::SetField { .. }))) { return None; }
    if creates && (plans.is_empty() || plans.len() > MOST) { return None; }
    let mut f = original.clone();
    let mut origin = project(&mut f, &plans);
    let cuts = if creates { Exit::candidates(original, ends, &mut f, &origin) } else { BTreeMap::new() };
    let mut reached = prune::reachable(&f).ok()?;
    if !f.code.iter().enumerate().any(|(pc, i)| reached[pc] && matches!(i.op, Op::Return { .. })) { return None; }
    for (pc, i) in f.code.iter_mut().enumerate() { if !reached[pc] { i.op = Op::Nop; } }
    let mut guards = Guards::default();
    let mut births = BTreeMap::new();
    if !creates {
        let receiver = Receiver::of(&f, &origin)?;
        receiver.stage(&mut f, &mut origin);
        guards.receiver = Some(receiver);
        births.insert(0, 0);
        reached = prune::reachable(&f).ok()?;
    }
    let paths = Paths::new(&f, &reached);
    let mut producers = BTreeMap::new();
    let mut classes = BTreeSet::new();
    let mut captures = BTreeMap::new();
    // The projected proto operand is only a placeholder. It is never
    // inspected, and the final check rejects any remaining NewObject.
    let dummy = f.regs;
    f.regs += 1;
    for pc in 0..f.code.len() {
        let Op::NewObject { proto, .. } = f.code[pc].op else { continue };
        if !creates { continue; }
        let p = &plans[&origin[pc]];
        let Start::New { asks } = p.start else { return None };
        let from = paths.from(&f, pc, proto)?;
        classes.insert(from);
        let birth = |class| Birth { class, asks, function: p.function, parents: p.parents.clone(), fields: p.fields.iter().map(|field| field.pc).collect() };
        let layout = match paths.class(&f, from, &mut producers)? {
            Class::Entry(class) => guards.birth(original, birth(class)),
            Class::Method { at, function, index, cell } => {
                if index >= m.functions.get(function)?.captures { return None; }
                // A loop may need the layout to find the method and the
                // method to find the layout. Use an earlier construction
                // as a candidate, then require identity at every lookup.
                let layout = guards.births.iter().position(|b| b.matches(original, &birth(b.class)))?;
                let proof = (function, CapturedClass { index, cell, layout });
                if captures.insert(at, proof).is_some_and(|old| old != proof) { return None; }
                layout
            }
        };
        births.insert(pc, layout);
        if let Op::NewObject { proto, .. } = &mut f.code[pc].op { *proto = dummy; }
    }
    if births.is_empty() { return None; }
    // Both class guards require a reference, never an uninitialized cell.
    for pc in 0..f.code.len() {
        if let Op::CheckSet { src, .. } = f.code[pc].op {
            if classes.contains(&paths.from(&f, pc, src)?) { f.code[pc].op = Op::Nop; }
        }
    }

    let mut code = Module { rules, usual: m.usual, functions: vec![f], ..Module::default() };
    code.library.hooks.clone_from(&m.library.hooks);
    let analysis = Analysis::of(&code, 0)?;
    let states = analysis.states()?;
    let exit = cuts.iter().find_map(|(&pc, &object)| {
        let st = states[pc].as_ref()?;
        let (h, _) = analysis.last_parts(st, pc, object)?;
        let layout = *births.get(h.sites.first()?)?;
        if h.sites.iter().any(|at| births.get(at) != Some(&layout)) { return None; }
        let fields = &guards.births[layout].fields;
        if fields.len() != h.parts.len() || !fields.iter().zip(&h.parts).all(|(&at, part)| {
            matches!(&original.code[at].op, Op::SetField { name, .. } if super::name(name).as_ref() == Some(part))
        }) { return None; }
        Some((pc, Exit { pc: origin[pc], object, layout, first: analysis.f.regs }))
    });
    let f = &mut code.functions[0];
    for pc in 0..f.code.len() {
        let Some(st) = &states[pc] else { continue };
        let (dst, at, on, function) = match &f.code[pc].op {
            Op::HasAccessor { dst, on, function, .. } => (*dst, pc, *on, *function),
            Op::IsClosure { dst, src, function } => {
                let From::Instruction(at) = paths.from(f, pc, *src)? else { return None };
                let Op::GetField { dst: method, on, called: true, .. } = f.code[at].op else { return None };
                producers.insert(at, method);
                (*dst, at, on, *function)
            }
            Op::IsKind { dst, src, kinds, negate } if st.get(src).is_some_and(|h| !h.other) => {
                f.code[pc].op = Op::Const { dst: *dst, value: Const::Bool(super::table_answer(*kinds)? != *negate) };
                continue;
            }
            Op::Compare { dst, op: Compare::Same | Compare::Strict, lhs, rhs } => {
                if let Some(same) = identity(st, *lhs, *rhs) {
                    f.code[pc].op = Op::Const { dst: *dst, value: Const::Bool(same) };
                }
                continue;
            }
            Op::BranchCompare { op: Compare::Same | Compare::Strict, lhs, rhs, when, to } => {
                if let Some(same) = identity(st, *lhs, *rhs) {
                    f.code[pc].op = if same == *when { Op::Jump { to: *to } } else { Op::Nop };
                }
                continue;
            }
            Op::Return { values } if st.contains_key(&values.regs[0]) ||
                cuts.contains_key(&pc) && !matches!(original.code[origin[pc]].op, Op::Return { .. }) => {
                if !exit.is_some_and(|(at, _)| at == pc) { f.code[pc].op = restart(); }
                continue;
            }
            _ => continue,
        };
        let h = states[at].as_ref()?.get(&on)?;
        if h.other || !m.functions.get(function)?.traits.method { return None; }
        let class = match captures.remove(&at) {
            None => None,
            Some((g, c)) if g == function && matches!(f.code[at].op, Op::GetField { called: true, .. }) => Some(c),
            _ => return None,
        };
        for site in &h.sites {
            let layout = *births.get(site)?;
            guards.member(original, Member { layout, pc: origin[at], function, class })?;
        }
        f.code[pc].op = Op::Const { dst, value: Const::Bool(true) };
    }
    if !captures.is_empty() || !creates && guards.members.is_empty() { return None; }
    erase(f, producers)?;
    if let Some((pc, exit)) = exit {
        // The extra field reads at the cut alone are no saving.
        if !f.code.iter().any(|i| matches!(i.op, Op::GetField { called: false, .. })) { return None; }
        exit.stage(f, pc, original, &guards.births[exit.layout]);
        guards.exit = Some(exit);
    }
    f.param_types.clear();
    f.expects.clear();
    f.result = crate::ir::Type::Any;
    f.captures = 0;
    f.captured.clear();
    // Settling a branch can leave unreachable field operations. All
    // guards now refer to the original sites, so the copy can be packed.
    let reached = prune::reachable(f).ok()?;
    prune::function(f, &reached);
    // Nothing remaining can supply a hole, even for an unread field.
    // Count inputs before eliminating stores so that an argument of an
    // unused field must pass the same numeric tag test as a used one.
    let words = f.regs.div_ceil(64).max(1);
    let live = live::liveness(f, &vec![vec![]; f.code.len()], words);
    let inputs = (0..f.params).map(|r| live::bit(&live[..words], r)).collect();
    let mut analysis = Analysis::of(&code, 0)?;
    let states = analysis.states()?;
    let steps = analysis.settle(states)?;
    if !steps.iter().any(|s| matches!(s.act, Act::Read { .. })) { return None; }
    let (written, regs) = write(&code.functions[0], steps)?;
    rewrite(&mut code.functions[0], written, regs);
    let f = &code.functions[0];
    if f.code.iter().any(|i| !ordinary(&i.op)) { return None; }
    if guards.receiver.is_none() && guards.exit.is_none() {
        opt::function(&mut code, 0, true).ok()?;
    } else {
        // The extra results are not operands of the original Return.
        // Do not let dead-store removal discard their final definitions.
        let f = &mut code.functions[0];
        let reached = prune::reachable(f).ok()?;
        prune::function(f, &reached);
    }
    Some(Projection { code, guards, inputs })
}
