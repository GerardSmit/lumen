//! Register operands of operations, and the working copy of a function that the encoder changes.
use crate::ir::fit::moved;
use crate::ir::{Capture, Function, Inst, Op, Operand, Reg, Results};
use std::collections::{BTreeMap, BTreeSet};

/// Call `f` with every register field of `op`. Of a run of consecutive registers that is written as
/// its first register and a count, only the first.
pub(in crate::ir) fn regs_mut(op: &mut Op, f: &mut dyn FnMut(&mut Reg)) {
    fn results(f: &mut dyn FnMut(&mut Reg), r: &mut Results) { if let Results::To { first, count: 1.. } = r { f(first); } }
    match op {
        Op::Nop | Op::Reached | Op::Leave | Op::Fail { .. } | Op::Line { .. } | Op::Jump { .. } => {}
        Op::Const { dst, .. } | Op::Literal { dst, .. } | Op::GetCapture { dst, .. } | Op::GetCapturedCell { dst, .. } | Op::GetStatic { dst, .. } | Op::GetGlobal { dst, .. }
        | Op::NewSized { dst, .. } | Op::GetPath { dst, .. } | Op::RestList { dst, .. } | Op::ArgCount { dst } | Op::RestCount { dst } | Op::NewTarget { dst } | Op::Intact { dst, .. } | Op::Running { dst } => f(dst),
        Op::Copy { dst, src } | Op::NewCell { dst, src } | Op::Negate { dst, src } | Op::Invert { dst, src }
        | Op::Truth { dst, src, .. } | Op::IsKind { dst, src, .. } | Op::Convert { dst, src, .. } | Op::Length { dst, src } | Op::CopyValue { dst, src }
        | Op::GetPrototype { dst, src } | Op::Iterate { dst, src, .. } | Op::Await { dst, src } | Op::Delegate { dst, src }
        | Op::Increment { dst, src, .. } | Op::IterateAsync { dst, src } | Op::Expand { dst, src } | Op::IsClosure { dst, src, .. } | Op::StepsPlainly { dst, src } | Op::RunsBound { dst, src, .. } | Op::CaptureOf { dst, closure: src, .. } => { f(dst); f(src); }
        Op::GetCell { dst, cell, .. } => { f(dst); f(cell); }
        Op::Clear { first, count } => if *count > 0 { f(first); },
        Op::SetCell { cell, src } => { f(cell); f(src); }
        Op::SetCapturedCell { src, .. } | Op::SetStatic { src, .. } | Op::SetGlobal { src, .. } => f(src),
        Op::Closure { dst, captures, .. } => {
            for c in captures { if let Capture::Reg(r) = c { f(r); } }
            f(dst);
        }
        Op::Binary { dst, lhs, rhs, .. } => {
            f(dst);
            f(lhs);
            if let Operand::Reg(r) = rhs { f(r); }
        }
        Op::Compare { dst, lhs, rhs, .. } => { f(dst); f(lhs); f(rhs); }
        Op::RunsNative { dst, callee, on, .. } => { f(dst); f(callee); if let Some(on) = on { f(on); } }
        Op::Attempt { dst, on, callee, args, .. } => {
            f(dst);
            f(on);
            if let Some(callee) = callee { f(callee); }
            args.iter_mut().for_each(f);
        }
        Op::Concat { dst, parts } => { f(dst); parts.iter_mut().for_each(f); }
        Op::Format { dst, src, spec, .. } => { f(dst); f(src); if let Some(s) = spec { f(s); } }
        Op::GetIndex { dst, on, key } => { f(dst); f(on); f(key); }
        Op::SetIndex { on, key, src } | Op::Define { on, key, src, .. } | Op::Accessor { on, key, function: src, .. } => { f(on); f(key); f(src); }
        Op::GetField { dst, on, .. } | Op::GetHostField { dst, on, .. } | Op::GetInherited { dst, proto: on, .. } => { f(dst); f(on); }
        Op::SetField { on, src, .. } | Op::DefineField { on, src, .. } | Op::SetPrototype { on, proto: src } | Op::Extend { to: on, from: src } => { f(on); f(src); }
        Op::Method { dst, on, .. } => { f(dst); f(on); }
        Op::Delete { on, key, existed } => { f(on); f(key); f(existed); }
        Op::Contains { dst, item, on } => { f(dst); f(item); f(on); }
        Op::GetSlice { dst, on, range } => { f(dst); f(on); range.iter_mut().for_each(f); }
        Op::SetSlice { on, range, src } => { f(on); range.iter_mut().for_each(&mut *f); f(src); }
        Op::GetParent { dst, receiver, after, .. } => { f(dst); f(receiver); f(after); }
        Op::New { dst, items, .. } | Op::NewClass { dst, bases: items, .. } | Op::Library { dst, args: items, .. } => {
            f(dst);
            items.iter_mut().for_each(f);
        }
        Op::NewObject { dst, proto: r, .. } | Op::NewCopy { dst, from: r, .. } | Op::NewFilled { dst, count: r, .. } => { f(dst); f(r); }
        Op::CheckSet { src: r, .. } | Op::Release { src: r } | Op::UseLayout { class: r, .. } | Op::Typed { reg: r, .. } | Op::CloseAsync { iterator: r } | Op::BranchGiven { param: r, .. }
        | Op::Throw { value: r, .. } | Op::Enter { value: r, .. } | Op::Branch { test: r, .. } | Op::BranchNil { test: r, .. } => f(r),
        Op::NewRepeated { dst, count, fill, .. } => { f(dst); f(count); f(fill); }
        Op::Append { to, items } | Op::SetRun { on: to, items, .. } => { f(to); items.regs.iter_mut().for_each(f); }
        Op::InstanceOf { dst, src, class } | Op::GetPrivate { dst, on: src, class, .. } => { f(dst); f(src); f(class); }
        Op::SetPrivate { on, class, src, .. } => { f(on); f(class); f(src); }
        Op::Call { callee, receiver, args, results: r } => {
            if let Some(x) = receiver { f(x); }
            f(callee);
            args.regs.iter_mut().for_each(&mut *f);
            results(f, r);
        }
        Op::TailCall { callee, receiver, args } => {
            if let Some(x) = receiver { f(x); }
            f(callee);
            args.regs.iter_mut().for_each(f);
        }
        Op::CallList { dst, callee, receiver, parts, names } => {
            f(dst);
            f(callee);
            if let Some(r) = receiver { f(r); }
            parts.iter_mut().for_each(|p| f(p.reg_mut()));
            if let Some(n) = names { f(n); }
        }
        Op::ConstructList { dst, class, parts } => { f(dst); f(class); parts.iter_mut().for_each(|p| f(p.reg_mut())); }
        Op::NewList { dst, parts } => { f(dst); parts.iter_mut().for_each(|p| f(p.reg_mut())); }
        Op::Construct { dst, class, args } => { f(dst); f(class); args.iter_mut().for_each(f); }
        Op::FindInitializer { dst, class, .. } => { f(dst); f(class); }
        Op::Instance { dst, init, class, .. } => { f(dst); f(init); f(class); }
        Op::GuardInstance { dst, class: r, values, .. } | Op::NewInstance { dst, proto: r, items: values } => { f(dst); f(r); values.iter_mut().for_each(f); }
        Op::FindAccessor { dst, on, .. } | Op::HasAccessor { dst, on, .. } => { f(dst); f(on); }
        Op::Initialize { ran, class, object, target, args, .. } => {
            for r in [ran, class, object, target] { f(r); }
            args.iter_mut().for_each(f);
        }
        Op::InitializeList { ran, class, object, target, parts, .. } => {
            for r in [ran, class, object, target] { f(r); }
            parts.iter_mut().for_each(|p| f(p.reg_mut()));
        }
        Op::Return { values } => values.regs.iter_mut().for_each(f),
        Op::Varargs { results: r } => results(f, r),
        Op::ForPrep { at, .. } | Op::ForLoop { at, .. } | Op::ForInPrep { at, .. } | Op::ForInNext { at, .. } | Op::ForInLoop { at, .. } => f(at),
        Op::Next { dst, iterator, has } | Op::NextAsync { dst, iterator, has } => { f(dst); f(iterator); f(has); }
        Op::Unpack { first, count, src, .. } => { if *count > 0 { f(first); } f(src); }
        Op::CloseIterator { iterator, result } => {
            f(iterator);
            if let Some((a, b)) = result { f(a); f(b); }
        }
        Op::Yield { values, results: r } => { values.regs.iter_mut().for_each(&mut *f); results(f, r); }
        Op::BranchCompare { lhs, rhs, .. } => { f(lhs); f(rhs); }
    }
}

/// Registers that the operation takes and writes beyond those it names.
pub(super) fn clobbers(op: &Op) -> std::ops::Range<Reg> {
    match op {
        Op::ForInNext { at, count } => at + 3 + count..at + 6,
        _ => 0..0,
    }
}

/// The few runs of registers of one operation: `(first, length)`.
#[derive(Default)]
pub(super) struct Runs {
    all: [(Reg, usize); 4],
    count: usize,
}

impl Runs {
    /// A run of one register is none.
    pub fn push(&mut self, run: (Reg, usize)) {
        if run.1 < 2 { return; }
        self.all[self.count] = run;
        self.count += 1;
    }
    fn extend(&mut self, run: Option<(Reg, usize)>) { if let Some(run) = run { self.push(run); } }
}

impl std::ops::Deref for Runs {
    type Target = [(Reg, usize)];
    fn deref(&self) -> &Self::Target { &self.all[..self.count] }
}

impl IntoIterator for Runs {
    type Item = (Reg, usize);
    type IntoIter = std::iter::Take<std::array::IntoIter<(Reg, usize), 4>>;
    fn into_iter(self) -> Self::IntoIter { self.all.into_iter().take(self.count) }
}

/// Runs of registers that must stay consecutive.
pub(super) fn runs(op: &Op) -> Runs {
    fn list(regs: &[Reg]) -> Option<(Reg, usize)> {
        let first = *regs.first()?;
        regs.windows(2).all(|w| w[0] + 1 == w[1]).then_some((first, regs.len()))
    }
    fn after(first: Reg, regs: &[Reg]) -> Option<(Reg, usize)> {
        regs.iter().enumerate().all(|(n, &r)| r == first + 1 + n).then_some((first, regs.len() + 1))
    }
    let results = |r: &Results| match r { Results::To { first, count } => Some((*first, *count)), _ => None };
    let mut out = Runs::default();
    match op {
        Op::Method { dst, .. } => out.push((*dst, 2)),
        Op::Concat { parts: r, .. } | Op::New { items: r, .. } | Op::NewClass { bases: r, .. } | Op::Library { args: r, .. } => out.extend(list(r)),
        Op::Append { items, .. } | Op::SetRun { items, .. } | Op::Return { values: items } => out.extend(list(&items.regs)),
        Op::Yield { values, results: r } => { out.extend(list(&values.regs)); out.extend(results(r)); }
        Op::GetSlice { range, .. } | Op::SetSlice { range, .. } => out.extend(list(range)),
        Op::Call { callee, receiver, args, results: r } => {
            out.extend(after(*callee, &args.regs));
            out.extend(receiver.map(|x| (x, 2)));
            out.extend(results(r));
        }
        Op::TailCall { callee, receiver, args } => {
            out.extend(after(*callee, &args.regs));
            out.extend(receiver.map(|x| (x, 2)));
        }
        Op::Construct { class: r, args, .. } | Op::NewInstance { proto: r, items: args, .. } => out.extend(after(*r, args)),
        Op::Varargs { results: r } => out.extend(results(r)),
        Op::ForPrep { at, .. } | Op::ForLoop { at, .. } | Op::ForInPrep { at, .. } => out.push((*at, 3)),
        Op::ForInNext { at, count } => out.push((*at, (3 + count).max(6))),
        Op::ForInLoop { at, .. } => out.push((at + 2, 2)),
        Op::Unpack { first, count, .. } => out.push((*first, *count)),
        _ => {}
    }
    out
}

/// The first target of a branch in code for [`Work::add`] that is one of the instructions of that code.
pub(super) const ADDED: usize = usize::MAX / 2;

/// A replacement for one instruction.
pub(super) struct Edit {
    pub before: Vec<Op>,
    pub op: Op,
    pub after: Vec<Op>,
}

/// The function being encoded, which grows copies as the encoder finds that it needs them.
pub(super) struct Work {
    pub f: Function,
    /// The instruction of the module's function that each instruction comes from.
    pub origin: Vec<usize>,
    /// The register of the module's function that each register comes from. Added ones have none.
    pub sources: Vec<Reg>,
    /// Registers that hold a value of another register of the module's function until an instruction of it.
    pub earlier: BTreeMap<Reg, (usize, Reg)>,
    /// Instructions the encoder added.
    pub helper: Vec<bool>,
    /// By instruction that takes open values: the register where they start.
    pub anchors: BTreeMap<usize, Reg>,
    /// By instruction that leaves open values: the register where they start.
    pub outs: BTreeMap<usize, Reg>,
    /// The starts of open values that have registers of their own around them.
    pub own: BTreeSet<Reg>,
    /// The callees of the calls that have a window of their own.
    pub windows: BTreeSet<Reg>,
    /// The starts of open values that need such registers.
    pub apart: BTreeSet<Reg>,
    /// The registers of iterators that have one for their position behind them.
    pub pairs: BTreeSet<Reg>,
    /// Whether values that only a window needs are computed in it ([`super::fold::in_place`]).
    pub in_place: bool,
}

impl Work {
    pub fn new(f: &Function) -> Self {
        let n = f.code.len();
        Self { f: f.clone(), origin: (0..n).collect(), sources: (0..f.regs).collect(), earlier: BTreeMap::new(), helper: vec![false; n], anchors: BTreeMap::new(), outs: BTreeMap::new(), own: BTreeSet::new(), windows: BTreeSet::new(), apart: BTreeSet::new(), pairs: BTreeSet::new(), in_place: true }
    }

    /// The iterator that `op` makes or uses, when it has a register for its position behind it.
    pub fn paired(&self, op: &Op) -> Option<Reg> {
        match *op {
            Op::Iterate { dst: r, .. } | Op::Next { iterator: r, .. } | Op::CloseIterator { iterator: r, .. } | Op::Extend { from: r, .. } => {
                Some(r).filter(|r| self.pairs.contains(r))
            }
            _ => None,
        }
    }

    /// The register of the module's function that `r` stands for at an instruction of it.
    pub fn source(&self, r: Reg, at: usize) -> Option<Reg> {
        match self.earlier.get(&r) {
            Some(&(until, source)) if at < until => Some(source),
            _ => self.sources.get(r).copied(),
        }
    }

    pub fn fresh(&mut self, count: usize) -> Reg {
        let first = self.f.regs;
        self.f.regs += count;
        first
    }

    /// Drop the instructions that are not `keep`. Nothing may branch to them.
    pub fn retain(&mut self, keep: &[bool]) {
        if keep.iter().all(|&k| k) { return; }
        let mut places = Vec::with_capacity(keep.len() + 1);
        let mut kept = 0;
        for &k in keep {
            places.push(kept);
            kept += usize::from(k);
        }
        places.push(kept);
        let mut at = 0;
        self.f.code.retain(|_| { at += 1; keep[at - 1] });
        let mut at = 0;
        self.origin.retain(|_| { at += 1; keep[at - 1] });
        let mut at = 0;
        self.helper.retain(|_| { at += 1; keep[at - 1] });
        for map in [&mut self.anchors, &mut self.outs] {
            *map = std::mem::take(map).into_iter().filter(|(i, _)| keep[*i]).map(|(i, a)| (places[i], a)).collect();
        }
        moved(&mut self.f, &places);
    }

    /// Put code behind instructions. A target from [`ADDED`] on is one of the instructions added there.
    pub fn add(&mut self, mut added: BTreeMap<usize, Vec<Op>>) {
        if added.is_empty() { return; }
        let (mut places, mut now) = (Vec::with_capacity(self.f.code.len() + 1), 0);
        for at in 0..self.f.code.len() {
            places.push(now);
            now += 1 + added.get(&at).map_or(0, Vec::len);
        }
        places.push(now);
        moved(&mut self.f, &places);
        let old = std::mem::take(&mut self.f.code);
        let (mut origin, mut helper) = (Vec::with_capacity(now), Vec::with_capacity(now));
        for (at, inst) in old.into_iter().enumerate() {
            let (line, rules, from) = (inst.at, inst.rules, self.origin[at]);
            self.f.code.push(inst);
            origin.push(from);
            helper.push(self.helper[at]);
            let first = self.f.code.len();
            for mut op in added.remove(&at).unwrap_or_default() {
                if let Some(to) = op.target_mut() {
                    *to = if *to >= ADDED { first + *to - ADDED } else { places[*to] };
                }
                self.f.code.push(Inst { op, at: line, rules });
                origin.push(from);
                helper.push(true);
            }
        }
        (self.origin, self.helper) = (origin, helper);
        for map in [&mut self.anchors, &mut self.outs] {
            *map = std::mem::take(map).into_iter().map(|(at, a)| (places[at], a)).collect();
        }
    }

    /// Replace instructions. Branches to a replaced instruction arrive at its first added one.
    pub fn splice(&mut self, mut edits: BTreeMap<usize, Edit>) {
        if edits.is_empty() { return; }
        let old = std::mem::take(&mut self.f.code);
        let n = old.len();
        let mut code = Vec::with_capacity(n + edits.len() * 2);
        let (mut origin, mut helper) = (Vec::with_capacity(code.capacity()), Vec::with_capacity(code.capacity()));
        let mut places = Vec::with_capacity(n + 1);
        let (mut anchors, mut outs) = (BTreeMap::new(), BTreeMap::new());
        for (i, inst) in old.into_iter().enumerate() {
            places.push(code.len());
            let (o, line) = (self.origin[i], inst.at);
            let rules = inst.rules;
            let edit = edits.remove(&i);
            let (before, op, after) = match edit {
                Some(e) => (e.before, e.op, e.after),
                None => (vec![], inst.op, vec![]),
            };
            let mut push = |op: Op, h: bool, code: &mut Vec<Inst>| {
                code.push(Inst { op, at: line, rules });
                origin.push(o);
                helper.push(h);
            };
            for op in before { push(op, true, &mut code); }
            if let Some(a) = self.anchors.get(&i) { anchors.insert(code.len(), *a); }
            if let Some(a) = self.outs.get(&i) { outs.insert(code.len(), *a); }
            push(op, self.helper[i], &mut code);
            for op in after { push(op, true, &mut code); }
        }
        places.push(code.len());
        self.f.code = code;
        moved(&mut self.f, &places);
        self.origin = origin;
        self.helper = helper;
        self.anchors = anchors;
        self.outs = outs;
    }
}
