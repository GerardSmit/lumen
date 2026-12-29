//! Runs the body of a generator inside the function that steps through it.
//!
//! A call that is known to run one generator, whose result only a loop, a list being built or an assignment
//! to several registers steps through, makes no generator at all. The registers of its body get a place in
//! the function, a register says where the body goes on, and a step continues there. A yield and the end of the
//! body are jumps to what follows the step. Everything after this sees one function with ordinary loops.
//!
//! The generator must not be able to tell: its body reads nothing about its call or its closure, no trace shows
//! its frame, and no handler is active where it yields, so closing it runs none of its code.
use super::live::{entered, pads, Ends};
use super::bodies::Splice;
use super::splice::replace_with;
use super::{infer, opt, successors, Args, Compare, Const, Flow, FuncId, Function, Inst, Intrinsic, Kinds, Module, Op, Over, Reg, Results, Rules, Spread, Type};
use crate::aot_abi::dynamic as abi;
use std::collections::BTreeSet;

/// Instructions of a body that is copied, and of a function that got copies.
const MOST_CODE: usize = 200;
const MOST_TOTAL: usize = 3000;
/// Registers of a function that got copies.
const MOST_REGS: usize = 4000;
const MOST_YIELDS: usize = 8;
/// Places that step through one generator.
const MOST_STEPS: usize = 8;
/// Instructions between a new list and what fills it.
const MOST_BEFORE: usize = 24;

pub(super) fn module(m: &mut Module) {
    let fits: Vec<bool> = m.functions.iter().map(|g| fits(m, g)).collect();
    if !fits.contains(&true) { return; }
    let types = infer::module(m);
    for id in 0..m.functions.len() {
        if m.functions[id].traits.elsewhere { continue; }
        let calls: Vec<(usize, FuncId)> = m.functions[id].code.iter().enumerate().filter_map(|(pc, i)| {
            let g = matches!(i.op, Op::Call { .. }).then(|| types[id].callee(pc))??;
            (fits[g] && g != id).then_some((pc, g))
        }).collect();
        let mut changed = false;
        // The code that a call gets lies behind it, so the calls before it stay where they are.
        for (pc, g) in calls.into_iter().rev() {
            let known = |r: Reg| types[id].get(pc, r) != Type::Any;
            if let Some(f) = inlined(m, id, pc, g, &known) {
                m.functions[id] = f;
                changed = true;
            }
        }
        // A failure leaves a function that does the same.
        if changed { let _ = opt::function(m, id, true); }
    }
}

/// Whether the body does the same in the registers of another function.
fn fits(m: &Module, g: &Function) -> bool {
    let t = &g.traits;
    if !t.generator || t.asynchronous || t.promise || t.primed || t.variadic || t.marks_missing || t.collects_named || t.defaults_captured
        || t.named_defaults_captured || t.traced || t.elsewhere || g.captures != 0 || g.only_named != 0 || g.frame_handler.is_some()
        || g.code.len() > MOST_CODE || g.code.last().is_none_or(|i| !i.op.ends()) { return false; }
    let mut yields = 0;
    for (pc, i) in g.code.iter().enumerate() {
        if m.rules_at(g, pc).has(Rules::TRACE_FRAMES) { return false; }
        match &i.op {
            Op::Yield { values, results } => {
                if values.open || values.regs.len() != 1 || *results == Results::Open { return false; }
                yields += 1;
            }
            Op::Varargs { .. } | Op::RestList { .. } | Op::ArgCount { .. } | Op::RestCount { .. } | Op::NewTarget { .. } | Op::Running { .. }
            | Op::TailCall { .. } | Op::Delegate { .. } | Op::Await { .. } | Op::IterateAsync { .. } | Op::NextAsync { .. } | Op::CloseAsync { .. }
            | Op::Line { .. } | Op::BranchGiven { .. } | Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::SetCapturedCell { .. } => return false,
            Op::Library { id, .. } if matches!(id, Intrinsic::CoroutineRunning | Intrinsic::CoroutineYield | Intrinsic::FunctionParts) => return false,
            _ => {}
        }
    }
    if !(1..=MOST_YIELDS).contains(&yields) { return false; }
    let Ok(flow) = Flow::of(g) else { return false };
    flow.nodes.iter().all(|&((state, pc), _)| !matches!(g.code[pc].op, Op::Yield { .. }) || flow.handlers(state).is_empty())
}

/// The instruction behind the call at `pc` that takes its result, and the register it takes it from, when
/// nothing else reads that.
pub(super) fn taker(f: &Function, ends: &Ends, entered: &BTreeSet<usize>, pc: usize) -> Option<(usize, Reg)> {
    let Op::Call { results: Results::To { first, count: 1 }, .. } = f.code.get(pc)?.op else { return None };
    let (mut at, mut name) = (pc + 1, first);
    loop {
        if entered.contains(&at) { return None; }
        match f.code.get(at)?.op {
            Op::Copy { dst, src } if src == name && dst != src && ends.ends(at, src) => name = dst,
            Op::Nop => {}
            Op::Const { dst, .. } if dst != name => {}
            _ => break,
        }
        at += 1;
    }
    let written = match f.code.get(at)?.op {
        Op::Iterate { dst, src, over: Over::Default | Over::Values } if src == name => dst == name,
        Op::Extend { to, from } if from == name && to != name => false,
        Op::Unpack { first, count, src, how: Spread::Pad } if src == name => (first..first + count).contains(&name),
        _ => return None,
    };
    (written || ends.ends(at, name)).then_some((at, name))
}

/// Whether the list in `to` is still empty or partly filled by the code just before `at`, which nothing but
/// that code has seen, and nothing sees it when the code at `at` fails.
pub(super) fn private(f: &Function, ends: &Ends, pads: &[Vec<usize>], entered: &BTreeSet<usize>, at: usize, to: Reg) -> bool {
    if pads[at].iter().any(|&h| !ends.free_at(h, to)) { return false; }
    for pc in (0..at).rev().take(MOST_BEFORE) {
        if entered.contains(&(pc + 1)) { return false; }
        let op = &f.code[pc].op;
        match op {
            Op::New { dst, kind: abi::LIST, items } if *dst == to => return !items.contains(&to),
            Op::Append { to: on, items } if *on == to && !items.regs.contains(&to) => continue,
            Op::Extend { to: on, from } if *on == to && *from != to => continue,
            _ => {}
        }
        let mut seen = op.ends();
        op.visit(&mut |r, _| seen |= r == to);
        if seen { return false; }
    }
    false
}

/// Write what takes many values of the generator that the call at `pc` makes as single steps.
fn spell(f: &mut Function, pc: usize) -> Option<()> {
    let (ends, inside) = (Ends::of(f), entered(f));
    let pads = pads(f, &Flow::of(f).ok()?);
    let (at, name) = taker(f, &ends, &inside, pc)?;
    let (it, value, has) = (f.regs, f.regs + 1, f.regs + 2);
    // Append each value of the iterator in `from` until it ends, from the instruction `start` on.
    let fill = |out: &mut Vec<Op>, start: usize, from: Reg, to: Reg| {
        out.extend([
            Op::Next { dst: value, iterator: from, has },
            Op::Branch { test: has, when: false, to: 0 },
            Op::Append { to, items: Args::one(value) },
            Op::Jump { to: 0 },
        ]);
        vec![(start + 1, start + 4), (start + 3, start)]
    };
    let mut filled = BTreeSet::new();
    match f.code[at].op {
        Op::Iterate { dst, .. } => {
            for (pc, i) in f.code.iter().enumerate() {
                if let Op::Extend { to, from } = i.op {
                    if from == dst && to != dst && private(f, &ends, &pads, &inside, pc, to) { filled.insert(pc); }
                }
            }
            if filled.is_empty() { return Some(()); }
        }
        Op::Extend { to, .. } if !private(f, &ends, &pads, &inside, at, to) => return None,
        // A failing step leaves the values before it in their registers.
        Op::Unpack { first, count, .. }
            if !(1..=MOST_STEPS).contains(&count) || pads[at].iter().any(|&h| (first..first + count).any(|r| !ends.free_at(h, r))) => return None,
        _ => {}
    }
    f.regs += 3;
    replace_with(f, |pc, op, out| match op {
        Op::Extend { to, from } if filled.contains(&pc) => fill(out, 0, from, to),
        Op::Extend { to, .. } if pc == at => {
            out.push(Op::Iterate { dst: it, src: name, over: Over::Default });
            fill(out, 1, it, to)
        }
        Op::Unpack { first, count, .. } if pc == at => {
            out.push(Op::Iterate { dst: it, src: name, over: Over::Default });
            out.extend((first..first + count).map(|dst| Op::Next { dst, iterator: it, has }));
            out.push(Op::CloseIterator { iterator: it, result: None });
            vec![]
        }
        op => {
            out.push(op);
            vec![]
        }
    });
    Some(())
}

/// A place that takes the next value.
pub(super) struct Step {
    pub pc: usize,
    pub dst: Reg,
    pub has: Reg,
    /// Where a branch right behind the step goes without a value.
    pub out: Option<usize>,
    /// Something else reads the flag, and the nil of the end.
    pub flagged: bool,
    pub emptied: bool,
}

/// What steps through the generator that the call at `call` makes.
pub(super) struct Stepped {
    pub call: usize,
    pub iterate: usize,
    pub steps: Vec<Step>,
    pub closes: BTreeSet<usize>,
}

pub(super) fn stepped(f: &Function, call: usize) -> Option<Stepped> {
    let (iterate, _) = taker(f, &Ends::of(f), &entered(f), call)?;
    steps_of(f, call, iterate)
}

/// What steps through the iterator that the instruction at `iterate` makes, for the value that `call` gave.
pub(super) fn steps_of(f: &Function, call: usize, iterate: usize) -> Option<Stepped> {
    let (ends, inside) = (Ends::of(f), entered(f));
    let flow = Flow::of(f).ok()?;
    let pads = pads(f, &flow);
    let Op::Iterate { dst: it, .. } = f.code[iterate].op else { return None };
    if it < super::live::inputs(f) || f.locals.iter().any(|l| l.reg == it) { return None; }
    let mut out = Stepped { call, iterate, steps: vec![], closes: BTreeSet::new() };
    let (mut work, mut seen) = (vec![iterate + 1], BTreeSet::new());
    while let Some(at) = work.pop() {
        if !seen.insert(at) { continue; }
        let op = &f.code.get(at)?.op;
        let (mut read, mut written) = (false, false);
        op.visit(&mut |r, writes| if r == it { if writes { written = true; } else { read = true; } });
        match *op {
            Op::Next { dst, iterator, has } if iterator == it && dst != it && has != it && dst != has => {
                let next = f.code.get(at + 1).map(|i| &i.op);
                let to = match next {
                    Some(&Op::Branch { test, when: false, to }) if test == has && !inside.contains(&(at + 1)) => Some(to),
                    _ => None,
                };
                let free = |r: Reg| to.is_some_and(|to| ends.free_at(to, r));
                out.steps.push(Step {
                    pc: at, dst, has, out: to, flagged: !(free(has) && ends.free_at(at + 2, has)), emptied: !free(dst),
                });
            }
            Op::CloseIterator { iterator, result: None } if iterator == it => { out.closes.insert(at); }
            Op::Release { src } if src == it => { out.closes.insert(at); }
            _ if read => return None,
            _ => {}
        }
        work.extend(pads[at].iter().copied());
        if !written || matches!(op, Op::Enter { .. }) { work.extend(successors(at, op)); }
    }
    if !(1..=MOST_STEPS).contains(&out.steps.len()) { return None; }
    out.steps.sort_by_key(|s| s.pc);
    // The body runs with the handlers of the step, so all steps have the same.
    let mut states = BTreeSet::new();
    for s in &out.steps {
        let before = states.len();
        let mut nodes = flow.nodes.iter().filter(|((_, pc), _)| *pc == s.pc);
        states.insert(nodes.next()?.0.0);
        if nodes.next().is_some() || before == 1 && states.len() > 1 { return None; }
    }
    // Nothing but this iterator gets to them.
    let mut before = vec![Vec::new(); f.code.len()];
    for (at, i) in f.code.iter().enumerate() {
        for to in successors(at, &i.op).chain(pads[at].iter().copied()) { before.get_mut(to)?.push(at); }
    }
    let mut work: Vec<usize> = out.steps.iter().map(|s| s.pc).chain(out.closes.iter().copied()).collect();
    let mut seen: BTreeSet<usize> = work.iter().copied().collect();
    while let Some(at) = work.pop() {
        if at == 0 { return None; }
        for &from in &before[at] {
            let mut writes = false;
            f.code[from].op.visit(&mut |r, w| writes |= w && r == it);
            // An operation that failed wrote nothing.
            let failed = pads[from].contains(&at);
            if from == iterate && !failed { continue; }
            if writes && !failed { return None; }
            if seen.insert(from) { work.push(from); }
        }
    }
    Some(out)
}

struct Writer<'a> {
    m: &'a Module,
    f: &'a Function,
    g: &'a Function,
    out: Splice,
    /// The label of the first instruction of the body.
    body: usize,
    /// The instruction whose position and rules the next operations have.
    site: usize,
    /// The first register of the body, and those that say where it goes on, which step runs it and the value
    /// that it yielded.
    base: Reg,
    state: Reg,
    step: Reg,
    value: Reg,
    scratch: Reg,
}

/// The body has not started, and it has ended. The yields have the numbers from one.
const FRESH: usize = 0;
const DONE: usize = MOST_YIELDS + 1;

impl Writer<'_> {
    fn inst(&self, op: Op) -> Inst {
        let i = &self.f.code[self.site];
        Inst { op, at: i.at, rules: i.rules }
    }
    fn op(&mut self, op: Op) {
        let i = self.inst(op);
        self.out.code.push(i);
    }
    fn label(&mut self) -> usize { self.out.label() }
    fn bind(&mut self, label: usize) { self.out.bind(label); }
    fn branch(&mut self, op: Op, label: usize) {
        let i = self.inst(op);
        self.out.branch(i, label);
    }
    fn number(&mut self, dst: Reg, n: usize) {
        let value = if self.m.rules_at(self.f, self.site).has(Rules::DOUBLE_NUMBERS) { Const::Num(n as f64) } else { Const::Int(n as i64) };
        self.op(Op::Const { dst, value });
    }
    /// Go to `label` when `r` is `n`.
    fn when(&mut self, r: Reg, n: usize, label: usize) {
        self.number(self.scratch, n);
        self.branch(Op::BranchCompare { op: Compare::Strict, lhs: r, rhs: self.scratch, when: true, to: 0 }, label);
    }
    fn clear(&mut self) { if self.g.regs > 0 { self.op(Op::Clear { first: self.base, count: self.g.regs }); } }

    /// What the step leaves, and on to what follows it. The targets are instructions of the old code.
    fn deliver(&mut self, s: &Step, value: Option<Reg>) {
        match value {
            Some(src) => self.op(Op::Copy { dst: s.dst, src }),
            None if s.emptied => self.op(Op::Const { dst: s.dst, value: Const::Nil }),
            None => {}
        }
        if s.flagged { self.op(Op::Const { dst: s.has, value: Const::Bool(value.is_some()) }); }
        let to = match (s.out, value) {
            (Some(_), Some(_)) => s.pc + 2,
            (Some(to), None) => to,
            (None, _) => s.pc + 1,
        };
        self.op(Op::Jump { to });
    }

    /// Go on with the body where it is, until it yields or ends. Control enters at the first instruction.
    fn run(&mut self, steps: &[Step]) {
        let g = self.g;
        let yields: Vec<usize> = g.code.iter().enumerate().filter(|(_, i)| matches!(i.op, Op::Yield { .. })).map(|(pc, _)| pc).collect();
        let resumed: Vec<usize> = yields.iter().map(|_| self.label()).collect();
        let (begin, finish, given, over) = (self.label(), self.label(), self.label(), self.label());
        for (k, &label) in resumed.iter().enumerate() { self.when(self.state, k + 1, label); }
        self.when(self.state, FRESH, begin);
        self.branch(Op::Jump { to: 0 }, finish);
        self.bind(begin);
        // A body that fails has ended.
        self.number(self.state, DONE);
        let own = self.m.function_rules(self.f);
        let mut count = 0;
        for (pc, i) in g.code.iter().enumerate() {
            self.bind(self.body + pc);
            match &i.op {
                Op::Yield { values, results } => {
                    let value = self.base + values.regs[0];
                    self.number(self.state, count + 1);
                    if let [only] = steps { self.deliver(only, Some(value)); }
                    else {
                        self.op(Op::Copy { dst: self.value, src: value });
                        self.branch(Op::Jump { to: 0 }, given);
                    }
                    self.bind(resumed[count]);
                    count += 1;
                    self.number(self.state, DONE);
                    if let Results::To { first, count: count @ 1.. } = *results { self.op(Op::Clear { first: self.base + first, count }); }
                }
                Op::Return { .. } => self.branch(Op::Jump { to: 0 }, finish),
                op => {
                    let (rules, base) = (self.m.rules_at(g, pc), self.base);
                    self.out.copy(op, i, (rules != own).then_some(rules), self.body, &|r| r + base);
                }
            }
        }
        self.bind(finish);
        self.clear();
        if let [only] = steps { return self.deliver(only, None); }
        self.branch(Op::Jump { to: 0 }, over);
        for (label, value) in [(given, Some(self.value)), (over, None)] {
            self.bind(label);
            let pads: Vec<usize> = steps.iter().map(|_| self.label()).collect();
            for (j, &pad) in pads.iter().enumerate().skip(1) { self.when(self.step, j, pad); }
            for (s, &pad) in steps.iter().zip(&pads) {
                self.bind(pad);
                self.deliver(s, value);
            }
        }
    }
}

/// The function `id` with the generator `g` that its call at `call` makes run in place. `known` tells the
/// registers that hold a value of a known type at the call.
fn inlined(m: &Module, id: FuncId, call: usize, g: FuncId, known: &dyn Fn(Reg) -> bool) -> Option<Function> {
    let g = &m.functions[g];
    let mut f = m.functions[id].clone();
    if f.code.len() + g.code.len() > MOST_TOTAL || f.regs + g.regs > MOST_REGS || f.code.last().is_none_or(|i| !i.op.ends()) { return None; }
    let Op::Call { callee, receiver, args, .. } = f.code[call].op.clone() else { return None };
    let mut given: Vec<Reg> = vec![];
    if g.traits.method { given.push(receiver?); }
    given.extend(&args.regs);
    if args.open || given.len() != g.params && m.rules_at(&f, call).has(Rules::CHECKED_ARITY)
        || g.defaults.iter().skip(given.len()).any(Option::is_some) { return None; }
    given.truncate(g.params);
    spell(&mut f, call)?;
    let found = stepped(&f, call)?;
    let base = f.regs;
    let state = base + g.regs;
    let mut out = Splice::default();
    let body = out.labels(g.code.len());
    let mut w = Writer {
        m, f: &f, g, out, body, site: 0,
        base, state, step: state + 1, value: state + 2, scratch: state + 3,
    };
    let start = w.label();
    let mut places = Vec::with_capacity(f.code.len() + 1);
    for (pc, i) in f.code.iter().enumerate() {
        places.push(w.out.code.len());
        w.site = pc;
        if pc == found.call {
            // What is no function yet fails as before.
            let set = w.label();
            w.op(Op::IsKind { dst: w.scratch, src: callee, kinds: Kinds::of(&[abi::ON_FUNCTION]), negate: false });
            w.branch(Op::Branch { test: w.scratch, when: true, to: 0 }, set);
            w.op(i.op.clone());
            w.bind(set);
            w.clear();
            for (n, &src) in given.iter().enumerate() {
                w.op(Op::Copy { dst: base + n, src });
                if known(src) { continue; }
                // A hole counts as an argument that is missing.
                let passed = w.label();
                w.op(Op::Const { dst: w.scratch, value: Const::Hole });
                w.branch(Op::BranchCompare { op: Compare::Strict, lhs: base + n, rhs: w.scratch, when: false, to: 0 }, passed);
                w.op(Op::Const { dst: base + n, value: Const::Nil });
                w.bind(passed);
            }
            w.number(w.state, FRESH);
        } else if pc == found.iterate {
            continue;
        } else if found.closes.contains(&pc) {
            w.number(w.state, DONE);
            w.clear();
        } else if let Some(j) = found.steps.iter().position(|s| s.pc == pc) {
            if let [_] = found.steps[..] {
                // Inside the loop of the step, where the way back goes.
                w.run(&found.steps);
            } else {
                w.number(w.step, j);
                w.branch(Op::Jump { to: 0 }, start);
            }
        } else {
            w.out.code.push(i.clone());
        }
    }
    places.push(w.out.code.len());
    if found.steps.len() > 1 {
        w.site = found.steps[0].pc;
        w.bind(start);
        w.run(&found.steps);
    }
    let Writer { out, scratch, .. } = w;
    f.regs = scratch + 1;
    out.finish(&mut f, &places)?;
    Some(f)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Builder;

    /// Yields the numbers below its argument.
    fn below(change: impl FnOnce(&mut Builder)) -> Function {
        let mut g = Builder::new("below", 1);
        g.function().traits.generator = true;
        let (i, got, end) = (g.reg(), g.reg(), g.label());
        change(&mut g);
        g.constant(i, Const::Num(0.0));
        let head = g.here();
        g.emit(Op::BranchCompare { op: Compare::Lt, lhs: i, rhs: 0, when: false, to: end });
        g.emit(Op::Yield { values: Args::one(i), results: Results::one(got) });
        g.binary(i, crate::ir::Arith::Add, i, Const::Num(1.0));
        g.jump(head);
        g.bind(end);
        g.ret(Args::none());
        g.finish().unwrap()
    }

    fn program(g: Function, uses: impl FnOnce(&mut Builder, Reg)) -> Module {
        let mut b = Builder::new("main", 0);
        let (made, callee, n) = (b.reg(), b.reg(), b.reg());
        b.emit(Op::Closure { dst: callee, function: 1, captures: vec![] });
        b.constant(n, Const::Num(5.0));
        b.call(made, callee, [n]);
        uses(&mut b, made);
        let mut m = Module { functions: vec![b.finish().unwrap(), g], init: vec![0], rules: Rules::DOUBLE_NUMBERS, ..Module::default() };
        m.prepare().unwrap();
        module(&mut m);
        m.check().unwrap();
        m
    }

    fn steps(m: &Module) -> usize {
        m.functions[0].code.iter().filter(|i| matches!(i.op, Op::Next { .. } | Op::Iterate { .. } | Op::Extend { .. } | Op::Unpack { .. })).count()
    }

    fn sum(b: &mut Builder, from: Reg) {
        let (it, v, has, s, end) = (b.reg(), b.reg(), b.reg(), b.reg(), b.label());
        b.constant(s, Const::Num(0.0));
        b.emit(Op::Iterate { dst: it, src: from, over: Over::Default });
        let head = b.here();
        b.emit(Op::Next { dst: v, iterator: it, has });
        b.branch(has, false, end);
        b.binary(s, crate::ir::Arith::Add, s, v);
        b.jump(head);
        b.bind(end);
        b.ret([s]);
    }

    /// What the first function returns when only numbers, flags and jumps happen in it.
    fn run(m: &Module) -> Vec<Const> {
        let f = &m.functions[0];
        let mut regs = vec![Const::Nil; f.regs];
        let mut lists: Vec<(Reg, Vec<Const>)> = vec![];
        let (mut pc, mut fuel) = (0, 10_000);
        loop {
            fuel -= 1;
            assert!(fuel > 0, "the loop does not end:\n{m}");
            let op = &f.code[pc].op;
            pc += 1;
            match op {
                Op::Nop => {}
                Op::Closure { dst, .. } => regs[*dst] = Const::Bool(true),
                Op::Const { dst, value } => regs[*dst] = value.clone(),
                Op::Copy { dst, src } => regs[*dst] = regs[*src].clone(),
                Op::Clear { first, count } => regs[*first..first + count].fill(Const::Nil),
                Op::New { dst, .. } => lists.push((*dst, vec![])),
                Op::Append { to, items } => {
                    let v = regs[items.regs[0]].clone();
                    lists.iter_mut().rev().find(|l| l.0 == *to).unwrap().1.push(v);
                }
                Op::Binary { dst, lhs, rhs, .. } => {
                    let y = match rhs { super::super::Operand::Reg(r) => regs[*r].clone(), super::super::Operand::Const(c) => c.clone() };
                    let (Const::Num(x), Const::Num(y)) = (&regs[*lhs], y) else { panic!("no numbers") };
                    regs[*dst] = Const::Num(x + y);
                }
                Op::Increment { dst, src, by } => {
                    let Const::Num(x) = regs[*src] else { panic!("no number") };
                    regs[*dst] = Const::Num(x + f64::from(*by));
                }
                Op::Jump { to } => pc = *to,
                Op::Branch { test, when, to } => if (regs[*test] == Const::Bool(true)) == *when { pc = *to; },
                Op::IsKind { dst, src, .. } => regs[*dst] = Const::Bool(regs[*src] != Const::Nil),
                Op::BranchCompare { op, lhs, rhs, when, to } => {
                    let yes = match (op, &regs[*lhs], &regs[*rhs]) {
                        (Compare::Lt, Const::Num(x), Const::Num(y)) => x < y,
                        (Compare::Strict, x, y) => x == y,
                        other => panic!("{other:?}"),
                    };
                    if yes == *when { pc = *to; }
                }
                Op::Return { values } => return values.regs.iter().flat_map(|r| match lists.iter().rev().find(|l| l.0 == *r) {
                    Some(l) => l.1.clone(),
                    None => vec![regs[*r].clone()],
                }).collect(),
                op => panic!("{op:?} in\n{m}"),
            }
        }
    }

    fn numbers(values: &[f64]) -> Vec<Const> { values.iter().map(|&n| Const::Num(n)).collect() }

    #[test]
    fn a_loop_runs_the_body_of_the_generator() {
        let m = program(below(|_| {}), sum);
        assert_eq!(steps(&m), 0, "{m}");
        assert_eq!(run(&m), numbers(&[10.0]));
    }

    #[test]
    fn a_copied_generator_is_not_the_cell_that_used_its_register() {
        use crate::ir::Capture;
        let make = |alternative: bool| {
            let mut main = Builder::new("main", 1);
            let (temp, value, consumer) = (main.reg(), main.reg(), main.reg());
            main.emit(Op::NewCell { dst: temp, src: 0 });
            let copy = main.label();
            if alternative { main.branch(0, false, copy); }
            main.emit(Op::Closure { dst: temp, function: 1, captures: vec![] });
            main.bind(copy);
            main.copy(value, temp);
            main.emit(Op::Closure { dst: consumer, function: 2, captures: vec![Capture::Reg(value)] });
            main.ret([consumer]);

            let mut body = Builder::new("consume", 0);
            body.function().captures = 1;
            let (callee, n, made) = (body.reg(), body.reg(), body.reg());
            body.emit(Op::GetCapture { dst: callee, index: 0 });
            body.constant(n, Const::Num(7.0));
            body.call(made, callee, [n]);
            sum(&mut body, made);
            let functions = vec![main.finish().unwrap(), below(|_| {}), body.finish().unwrap()];
            let mut m = Module { functions, init: vec![0], rules: Rules::DOUBLE_NUMBERS, ..Module::default() };
            m.check().unwrap();
            module(&mut m);
            m.check().unwrap();
            m.functions[2].code.iter().any(|i| matches!(i.op, Op::Next { .. }))
        };
        assert!(!make(false));
        assert!(make(true));
    }

    #[test]
    fn several_steps_and_a_list_take_values_in_turn() {
        let m = program(below(|_| {}), |b, from| {
            let (it, has, first, list) = (b.reg(), b.reg(), b.regs(2), b.reg());
            b.emit(Op::Iterate { dst: it, src: from, over: Over::Default });
            b.emit(Op::Next { dst: first, iterator: it, has });
            b.emit(Op::Next { dst: first + 1, iterator: it, has });
            b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![] });
            b.emit(Op::Extend { to: list, from: it });
            b.emit(Op::CloseIterator { iterator: it, result: None });
            b.ret([first, first + 1, list]);
        });
        assert_eq!(steps(&m), 0, "{m}");
        assert_eq!(run(&m), numbers(&[0.0, 1.0, 2.0, 3.0, 4.0]));
        let m = program(below(|_| {}), |b, from| {
            let first = b.regs(6);
            b.emit(Op::Unpack { first, count: 6, src: from, how: Spread::Pad });
            b.ret((first..first + 6).collect::<Vec<_>>());
        });
        assert_eq!(steps(&m), 0, "{m}");
        let mut all = numbers(&[0.0, 1.0, 2.0, 3.0, 4.0]);
        all.push(Const::Nil);
        assert_eq!(run(&m), all);
    }

    #[test]
    fn what_could_tell_the_difference_keeps_its_generator() {
        let kept = |g: Function, uses: fn(&mut Builder, Reg)| assert!(steps(&program(g, uses)) > 0);
        // The generator looks at its call, or closing it runs code.
        kept(below(|g| { let n = g.reg(); g.emit(Op::ArgCount { dst: n }); g.set_global("count", n); }), sum);
        kept(below(|g| g.function().traits.primed = true), sum);
        kept(below(|g| g.function().traits.asynchronous = true), sum);
        let mut guarded = Builder::new("guarded", 1);
        guarded.function().traits.generator = true;
        let (got, error, handler) = (guarded.reg(), guarded.reg(), guarded.label());
        guarded.enter(handler, error);
        guarded.emit(Op::Yield { values: Args::one(0), results: Results::one(got) });
        guarded.leave();
        guarded.ret(Args::none());
        guarded.bind(handler);
        guarded.ret([error]);
        kept(guarded.finish().unwrap(), sum);
        // Something else can step through it or see the list.
        kept(below(|_| {}), |b, from| { b.set_global("kept", from); sum(b, from); });
        kept(below(|_| {}), |b, from| {
            let list = b.reg();
            b.get_global(list, "list");
            b.emit(Op::Extend { to: list, from });
            b.ret([list]);
        });
    }
}
