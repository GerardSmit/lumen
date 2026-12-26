//! Reads values where they are and computes them where they go.
//!
//! - A read of a copy reads what it was copied from, over blocks, while neither changes. So does a read of a constant or
//!   a captured variable that another register holds already. Copies that nothing reads go.
//! - A value that is made in one register only to be copied to another is made there, and read there until then. It can
//!   be made at several places, on different ways to the copy. Nothing may use the other register meanwhile.
//!
//! It runs twice for native output. Before [`Module::fit`] operands can be any registers. That puts the operands of calls
//! in registers of their own, all calls of a function in the same ones, and the second time computes them there.
//! A list of operands that is in its place already stays there, as every other register would cost a copy.
//!
//! An operation that can fail or run code is neither moved nor removed. A register that a debugger shows by name
//! gets its values when it did, and so does any register in a function that says when values go.
use super::infer::Types;
use super::live::{bit, entered, inputs, liveness, pads};
use super::{fit, opt, prune, successors, Args, Const, Flow, FuncId, Function, Module, Op, Operand, Reg, Results, Rules};
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, stay as they are.
const MOST_CODE: usize = 10_000;
const MOST_REGS: usize = 2_000;
const ROUNDS: usize = 3;
/// Instructions that a value is alive at up to its copy.
const MOST_BETWEEN: usize = 400;

pub(crate) fn module(m: &mut Module) {
    let base = m.rules;
    let fits = |f: &&mut Function| !f.traits.elsewhere && !f.code.is_empty() && f.code.len() <= MOST_CODE && f.regs <= MOST_REGS;
    lumen_os::parallel::each(m.functions.iter_mut().filter(fits), super::MUCH, |f| f.code.len(), |f| function(f, base));
}

fn function(f: &mut Function, base: Rules) {
    for _ in 0..ROUNDS {
        // First: a value that is read where it was made has to stay there.
        let placed = place(f);
        let read = forward(f).unwrap_or(false);
        // What goes here needs no types.
        opt::remove_dead(f, &Types::default(), base, &BTreeSet::new());
        if let Ok(reached) = prune::reachable(f) { prune::function(f, &reached); }
        if !read && !placed { break; }
    }
}

/// What a register holds, when that is the same wherever it is asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Value {
    /// By its number among the constants of the function.
    Const(usize),
    Capture(usize),
    /// One that every later read finds the same in.
    Static(usize),
    CaptureOf { closure: Reg, function: FuncId, index: usize, cell: bool },
}

#[derive(Clone, Debug, Default, PartialEq)]
struct Known {
    /// Registers that hold the same as another one, which is no such register itself.
    copies: BTreeMap<Reg, Reg>,
    values: BTreeMap<Reg, Value>,
}

/// The constants of a function by how they are written, which tells apart all that are not the same.
struct Consts(BTreeMap<String, usize>);

impl Consts {
    fn of(f: &Function) -> Self {
        let mut all = BTreeMap::new();
        for i in &f.code {
            if let Op::Const { value, .. } = &i.op {
                if simple(value) { let next = all.len(); all.entry(format!("{value:?}")).or_insert(next); }
            }
        }
        Self(all)
    }
    fn get(&self, c: &Const) -> Option<usize> { if simple(c) { self.0.get(&format!("{c:?}")).copied() } else { None } }
}

/// The name of a field has to be written where a table is made.
fn simple(c: &Const) -> bool { !matches!(c, Const::Text(_)) && opt::known_const(c) }

impl Known {
    fn at(&self, r: Reg) -> Reg { self.copies.get(&r).copied().unwrap_or(r) }

    fn forget(&mut self, r: Reg) {
        self.copies.remove(&r);
        self.copies.retain(|_, from| *from != r);
        self.values.remove(&r);
        self.values.retain(|_, v| !matches!(v, Value::CaptureOf { closure, .. } if *closure == r));
    }

    /// Keep what `other` says too. Returns whether anything went.
    fn meet(&mut self, other: &Self) -> bool {
        let before = self.copies.len() + self.values.len();
        self.copies.retain(|r, from| other.copies.get(r) == Some(&*from));
        self.values.retain(|r, v| other.values.get(r) == Some(&*v));
        before != self.copies.len() + self.values.len()
    }

    fn apply(&mut self, op: &Op, consts: &Consts) {
        match op {
            // The register of the exception is written where the handler starts.
            Op::Enter { .. } => return,
            Op::Copy { dst, src } if dst == src => return,
            // The copy is known better from here on.
            Op::Typed { reg, .. } => {
                self.copies.remove(reg);
                return;
            }
            _ => {}
        }
        // Read before the operation writes.
        let value = match op {
            Op::Copy { src, .. } => self.values.get(src).copied(),
            Op::Const { value, .. } => consts.get(value).map(Value::Const),
            Op::GetCapture { index, .. } => Some(Value::Capture(*index)),
            Op::GetStatic { index, once: true, .. } => Some(Value::Static(*index)),
            Op::CaptureOf { closure, function, index, cell, .. } =>
                Some(Value::CaptureOf { closure: self.at(*closure), function: *function, index: *index, cell: *cell }),
            _ => None,
        };
        op.visit(&mut |r, written| if written { self.forget(r) });
        let dst = match op {
            Op::Copy { dst, .. } | Op::Const { dst, .. } | Op::GetCapture { dst, .. } | Op::GetStatic { dst, .. } | Op::CaptureOf { dst, .. } => *dst,
            _ => return,
        };
        let value = value.filter(|v| !matches!(v, Value::CaptureOf { closure, .. } if *closure == dst));
        let from = match op {
            Op::Copy { src, .. } => Some(self.at(*src)),
            _ => value.and_then(|v| self.values.iter().find(|(_, held)| **held == v).map(|(&r, _)| self.at(r))),
        };
        self.copies.extend(from.map(|from| (dst, from)));
        self.values.extend(value.map(|v| (dst, v)));
    }
}

/// What is known where control can arrive from elsewhere. None when that takes too long to find out.
fn arrivals(f: &Function, consts: &Consts) -> Option<BTreeMap<usize, Known>> {
    let n = f.code.len();
    let flow = Flow::of(f).ok()?;
    let (pads, entered) = (pads(f, &flow), entered(f));
    let mut caught: BTreeMap<usize, BTreeSet<Reg>> = BTreeMap::new();
    for i in &f.code { if let Op::Enter { handler, value, .. } = i.op { caught.entry(handler).or_default().insert(value); } }
    if let Some(h) = f.frame_handler { caught.entry(h.at).or_default().insert(h.value); }
    let mut all = BTreeMap::from([(0, Known::default())]);
    let (mut work, mut fuel) = (BTreeSet::from([0]), 20 * entered.len() + 100);
    while let Some(start) = work.pop_first() {
        fuel = fuel.checked_sub(1)?;
        let mut known = all[&start].clone();
        let mut arrive = |at: usize, known: &Known| {
            let changed = match all.get_mut(&at) {
                Some(there) => there.meet(known),
                None => { all.insert(at, known.clone()); true }
            };
            if changed { work.insert(at); }
        };
        let mut pc = start;
        loop {
            let op = &f.code[pc].op;
            for &h in &pads[pc] {
                let mut known = known.clone();
                for &r in caught.get(&h).into_iter().flatten() { known.forget(r); }
                arrive(h, &known);
            }
            known.apply(op, consts);
            if let Some(to) = op.target() { arrive(to, &known); }
            pc += 1;
            if op.ends() || pc >= n { break; }
            if entered.contains(&pc) {
                arrive(pc, &known);
                break;
            }
        }
    }
    Some(all)
}

/// Read what registers were copied from.
fn forward(f: &mut Function) -> Option<bool> {
    let consts = Consts::of(f);
    let arrivals = arrivals(f, &consts)?;
    let entered = entered(f);
    // An argument that a later call reads again could not be handed on to the first one.
    let args = arguments(f);
    let mut simple = BTreeMap::new();
    for i in &f.code {
        if let Op::Const { value, .. } = &i.op { if let Some(id) = consts.get(value) { simple.entry(id).or_insert_with(|| value.clone()); } }
    }
    let mut changed = false;
    for (&start, known) in &arrivals {
        let (mut known, mut pc) = (known.clone(), start);
        loop {
            let op = &mut f.code[pc].op;
            if let Some(better) = reading(op, &known) {
                *op = better;
                changed = true;
            }
            let better = match &*op {
                Op::Copy { dst, src } if dst == src => Some(Op::Nop),
                Op::Copy { dst, src } if !args.contains(dst) && known.copies.get(dst) == Some(src) => Some(Op::Nop),
                Op::Const { dst, value } if !args.contains(dst)
                    && consts.get(value).is_some_and(|id| known.values.get(dst) == Some(&Value::Const(id))) => Some(Op::Nop),
                // An argument stays a copy: an output looks for those in front of a call.
                Op::Copy { dst, src } if !args.contains(dst) => match known.values.get(src) {
                    Some(Value::Const(id)) => simple.get(id).map(|c| Op::Const { dst: *dst, value: c.clone() }),
                    _ => None,
                },
                // Unlike a capture, one that could be unset stays when nothing reads the result.
                Op::GetStatic { dst, index, once: true, .. } => match known.values.iter().find(|(_, held)| **held == Value::Static(*index)) {
                    Some((&src, _)) if src != *dst => Some(Op::Copy { dst: *dst, src }),
                    Some(_) if !args.contains(dst) => Some(Op::Nop),
                    _ => None,
                },
                _ => None,
            };
            if let Some(better) = better {
                *op = better;
                changed = true;
            }
            known.apply(op, &consts);
            let ends = op.ends();
            pc += 1;
            if ends || pc >= f.code.len() || entered.contains(&pc) { break; }
        }
    }
    Some(changed)
}

/// The registers that are arguments of calls.
fn arguments(f: &Function) -> BTreeSet<Reg> {
    let mut args = BTreeSet::new();
    for i in &f.code {
        if let Op::Call { args: Args { regs, .. }, .. } | Op::TailCall { args: Args { regs, .. }, .. } | Op::Construct { args: regs, .. } = &i.op {
            args.extend(regs.iter().copied());
        }
    }
    args
}

/// The operation with reads of what its operands were copied from, unless that costs more than it saves.
fn reading(op: &Op, known: &Known) -> Option<Op> {
    if known.copies.is_empty() { return None; }
    let mut better = op.clone();
    let mut changed = false;
    reads(&mut better, &mut |r| {
        let from = known.at(*r);
        changed |= from != *r;
        *r = from;
    });
    (changed && (fit::placed(&better) || !fit::placed(op))).then_some(better)
}

/// Call `f` with the operands that can be any register that holds the same value.
fn reads(op: &mut Op, f: &mut dyn FnMut(&mut Reg)) {
    match op {
        Op::Copy { src, .. } | Op::Negate { src, .. } | Op::Invert { src, .. } | Op::Truth { src, .. } | Op::IsKind { src, .. }
        | Op::Convert { src, .. } | Op::Increment { src, .. } | Op::Length { src, .. } | Op::NewCell { src, .. } | Op::SetCapturedCell { src, .. } | Op::SetStatic { src, .. }
        | Op::SetGlobal { src, .. } | Op::IsClosure { src, .. } | Op::StepsPlainly { src, .. } | Op::GetPrototype { src, .. } => f(src),
        Op::GetCell { cell, .. } => f(cell),
        Op::CaptureOf { closure, .. } => f(closure),
        Op::Branch { test, .. } | Op::BranchNil { test, .. } => f(test),
        Op::Throw { value, .. } => f(value),
        Op::GetField { on, .. } | Op::FindAccessor { on, .. } | Op::HasAccessor { on, .. } => f(on),
        Op::Instance { class, .. } | Op::FindInitializer { class, .. } => f(class),
        Op::Binary { lhs, rhs, in_place, .. } => {
            if !*in_place { f(lhs); }
            if let Operand::Reg(r) = rhs { f(r); }
        }
        Op::Compare { lhs, rhs, .. } | Op::BranchCompare { lhs, rhs, .. } => { f(lhs); f(rhs); }
        Op::GetIndex { on, key, .. } => { f(on); f(key); }
        Op::SetIndex { on, key, src } | Op::Define { on, key, src, .. } => { f(on); f(key); f(src); }
        Op::SetField { on, src, .. } | Op::SetCell { cell: on, src } => { f(on); f(src); }
        Op::Contains { item, on, .. } => { f(item); f(on); }
        Op::InstanceOf { src, class, .. } => { f(src); f(class); }
        Op::RunsNative { callee, on, .. } => {
            f(callee);
            if let Some(on) = on { f(on); }
        }
        Op::Attempt { on, callee, args, .. } => {
            f(on);
            if let Some(callee) = callee { f(callee); }
            args.iter_mut().for_each(f);
        }
        Op::New { items: regs, .. } | Op::Library { args: regs, .. } | Op::Concat { parts: regs, .. } => regs.iter_mut().for_each(f),
        Op::Return { values } => values.regs.iter_mut().for_each(f),
        Op::Append { to, items } => {
            f(to);
            items.regs.iter_mut().for_each(f);
        }
        Op::Construct { class, args, .. } => {
            f(class);
            args.iter_mut().for_each(f);
        }
        Op::Call { callee, receiver, args, .. } | Op::TailCall { callee, receiver, args } => {
            if let Some(r) = receiver { f(r); }
            f(callee);
            args.regs.iter_mut().for_each(f);
        }
        _ => {}
    }
}

/// Make values where they are copied to.
fn place(f: &mut Function) -> bool {
    if !f.code.iter().any(|i| matches!(i.op, Op::Copy { .. })) { return false; }
    let Ok(flow) = Flow::of(f) else { return false };
    let mut lives = Lives::of(f, pads(f, &flow));
    let mut changed = false;
    for pc in 1..f.code.len() {
        let Some(merge) = lives.merge(f, pc) else { continue };
        // The copies in front of a call are only of use to an output from two on.
        let last = matches!((&f.code[pc].op, f.code.get(pc + 1).map(|i| &i.op), f.code.get(pc + 2).map(|i| &i.op)),
            (Op::Copy { dst, .. }, Some(Op::Copy { dst: arg, .. }), Some(Op::Call { callee, args, .. })) if callee == dst && args.regs[..] == [*arg]);
        if last && lives.merge(f, pc + 1).is_none() { continue; }
        for (at, op) in merge.ops { f.code[at].op = op; }
        f.code[pc].op = Op::Nop;
        for at in merge.at { lives.moves(at, merge.src, merge.dst); }
        changed = true;
    }
    changed
}

/// A value that goes from one register to another for its whole life.
struct Merge {
    src: Reg,
    dst: Reg,
    /// The instructions that it is alive before, with the copy.
    at: BTreeSet<usize>,
    /// Those that make or read it, as they are then.
    ops: Vec<(usize, Op)>,
}

/// Which registers are alive where, kept up to date while values go to other registers.
struct Lives {
    words: usize,
    live: Vec<u64>,
    before: Vec<Vec<usize>>,
    pads: Vec<Vec<usize>>,
    handlers: BTreeSet<usize>,
    args: BTreeSet<Reg>,
    /// Registers that others see too: parameters, and those that a debugger shows.
    seen: BTreeSet<Reg>,
    /// The function says when some values go.
    timed: bool,
}

fn writes(op: &Op, r: Reg) -> bool {
    let mut found = false;
    op.visit(&mut |x, written| found |= written && x == r);
    found
}

fn uses(op: &Op, r: Reg) -> bool {
    let mut found = false;
    op.visit(&mut |x, written| found |= !written && x == r);
    found
}

impl Lives {
    fn of(f: &Function, pads: Vec<Vec<usize>>) -> Self {
        let words = f.regs.div_ceil(64).max(1);
        let mut before = vec![vec![]; f.code.len()];
        for (pc, i) in f.code.iter().enumerate() {
            for to in successors(pc, &i.op) { if let Some(all) = before.get_mut(to) { all.push(pc); } }
        }
        Self {
            words, live: liveness(f, &pads, words), before, handlers: pads.iter().flatten().copied().collect(), args: arguments(f),
            seen: f.locals.iter().map(|l| l.reg).chain(0..inputs(f)).collect(),
            timed: f.code.iter().any(|i| matches!(i.op, Op::Release { .. })), pads,
        }
    }

    /// Whether `r` is read from the instruction `at` on before it is written.
    fn at(&self, at: usize, r: Reg) -> bool { self.live.get(at * self.words..(at + 1) * self.words).is_some_and(|row| bit(row, r)) }

    fn moves(&mut self, at: usize, src: Reg, dst: Reg) {
        let row = &mut self.live[at * self.words..(at + 1) * self.words];
        row[src / 64] &= !(1 << (src % 64));
        row[dst / 64] |= 1 << (dst % 64);
    }

    /// Where the value that the copy at `pc` takes from `src` is alive, and the instructions that make it. None when
    /// `dst` is in use somewhere there, or a handler reads one of the two.
    fn life(&self, f: &Function, pc: usize, dst: Reg, src: Reg) -> Option<(BTreeSet<usize>, BTreeSet<usize>)> {
        let (mut at, mut makers, mut work) = (BTreeSet::from([pc]), BTreeSet::new(), vec![pc]);
        while let Some(here) = work.pop() {
            // It would be what the register holds at the start, or an exception.
            if here == 0 || self.handlers.contains(&here) || at.len() > MOST_BETWEEN { return None; }
            let op = &f.code[here].op;
            let remakes = writes(op, src);
            if here != pc && (self.at(here, dst) || writes(op, dst) && !remakes || self.pads[here].iter().any(|&h| self.at(h, dst) || self.at(h, src))) { return None; }
            let mut from = vec![];
            for &maker in &self.before[here] {
                if !writes(&f.code[maker].op, src) { from.push(maker); } else if makers.insert(maker) { from.extend(successors(maker, &f.code[maker].op).filter(|&to| self.at(to, src))); }
            }
            if here != pc && !remakes { from.extend(successors(here, op).filter(|&to| self.at(to, src))); }
            for next in from { if at.insert(next) { work.push(next); } }
        }
        Some((at, makers))
    }

    /// What the copy at `pc` takes, without that copy.
    fn merge(&self, f: &Function, pc: usize) -> Option<Merge> {
        let Op::Copy { dst, src } = f.code.get(pc)?.op else { return None };
        if dst == src || self.seen.contains(&src) || successors(pc, &f.code[pc].op).any(|to| self.at(to, src)) { return None; }
        let (at, makers) = self.life(f, pc, dst, src)?;
        let readers: Vec<usize> = at.iter().copied().filter(|&p| p != pc && uses(&f.code[p].op, src)).collect();
        let next = at.len() == 1 && makers.len() == 1 && makers.contains(&(pc - 1));
        if makers.is_empty() || !next && (self.timed || self.seen.contains(&dst)) { return None; }
        let mut ops = vec![];
        for &p in &makers {
            let old = &f.code[p].op;
            let mut written = 0;
            old.visit(&mut |_, w| written += usize::from(w));
            // These read their operands before they write the result.
            let first = matches!(old, Op::Copy { .. } | Op::Binary { .. } | Op::Increment { .. } | Op::Negate { .. } | Op::Truth { .. } | Op::Convert { .. }
                | Op::GetField { .. } | Op::GetIndex { .. });
            // An attempt writes only on success. Its miss must leave
            // both registers unread, including by the original call.
            if let Some(to) = old.target() {
                if !next || !matches!(old, Op::Attempt { .. }) || self.at(to, src) { return None; }
            }
            if written != 1 || uses(old, dst) && !first || successors(p, old).any(|to| self.at(to, dst)) { return None; }
            if p < pc && leads(f, p, pc) { return None; }
            // A number can stay out of the frame when the copy is not needed for the call, or while it is computed with.
            let number = matches!(old, Op::Binary { .. } | Op::Increment { .. } | Op::Negate { .. } | Op::Invert { .. } | Op::Convert { .. } | Op::Library { .. });
            let constant = matches!(old, Op::Const { value: Const::Num(_) | Const::Int(_) | Const::Int32(_) | Const::Float32(_), .. });
            if number && self.args.contains(&dst) || (number || constant) && !readers.is_empty() { return None; }
            let mut op = if at.contains(&p) { moved(old, src, dst)? } else { old.clone() };
            *result(&mut op)? = dst;
            ops.push((p, op));
        }
        for p in readers.into_iter().filter(|p| !makers.contains(p)) { ops.push((p, moved(&f.code[p].op, src, dst)?)); }
        ops.iter().all(|(p, op)| fit::placed(op) || !fit::placed(&f.code[*p].op)).then_some(Merge { src, dst, at, ops })
    }
}

/// The operation with its reads of `src` from `dst`. None when it needs that register.
fn moved(op: &Op, src: Reg, dst: Reg) -> Option<Op> {
    let mut op = op.clone();
    reads(&mut op, &mut |r| if *r == src { *r = dst; });
    (!uses(&op, src)).then_some(op)
}

/// Whether a call begins at the instruction `at`: only copies are between them, and the one at `pc` is one of those. An
/// output can do such a call without any of what comes before it.
fn leads(f: &Function, at: usize, pc: usize) -> bool {
    let moves = |op: &Op| matches!(op, Op::Nop | Op::Copy { .. } | Op::Const { value: Const::Nil, .. } | Op::GetCapture { .. } | Op::GetCapturedCell { .. } | Op::GetStatic { .. });
    if !matches!(f.code[at].op, Op::GetField { called: true, .. } | Op::New { .. } | Op::Closure { .. }) || !f.code[at + 1..pc].iter().all(|i| moves(&i.op)) { return false; }
    f.code[pc..].iter().find(|i| !moves(&i.op)).is_some_and(|i| matches!(i.op, Op::Call { .. }))
}

/// The register of the one result of an operation that can put it anywhere.
fn result(op: &mut Op) -> Option<&mut Reg> {
    match op {
        Op::Const { dst, .. } | Op::Copy { dst, .. } | Op::NewCell { dst, .. } | Op::GetCell { dst, .. } | Op::GetCapture { dst, .. } | Op::GetCapturedCell { dst, .. } | Op::GetStatic { dst, .. }
        | Op::Closure { dst, .. } | Op::GetGlobal { dst, .. } | Op::Binary { dst, .. } | Op::Negate { dst, .. } | Op::Invert { dst, .. } | Op::Truth { dst, .. }
        | Op::Compare { dst, .. } | Op::IsKind { dst, .. } | Op::RunsNative { dst, .. } | Op::Convert { dst, .. } | Op::Increment { dst, .. } | Op::Length { dst, .. }
        | Op::Concat { dst, .. } | Op::GetIndex { dst, .. } | Op::GetField { dst, .. } | Op::New { dst, .. } | Op::NewSized { dst, .. } | Op::Library { dst, .. }
        | Op::IsClosure { dst, .. } | Op::StepsPlainly { dst, .. } | Op::Intact { dst } | Op::CaptureOf { dst, .. } | Op::FindAccessor { dst, .. } | Op::HasAccessor { dst, .. } | Op::FindInitializer { dst, .. } | Op::Construct { dst, .. }
        | Op::Attempt { dst, .. } | Op::Call { results: Results::To { first: dst, count: 1 }, .. } => Some(dst),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::inline::tests::{checked, looped_main, outcome};
    use crate::ir::{Arith, Builder, Capture, Compare, Local};

    fn main(body: impl FnOnce(&mut Builder)) -> Function {
        let mut b = Builder::new("main", 0);
        body(&mut b);
        b.finish().unwrap()
    }

    /// The program as native output gets it, which has to do the same.
    fn passed(functions: Vec<Function>) -> Module {
        let mut m = checked(functions);
        let before = outcome(&m);
        module(&mut m);
        assert_eq!(outcome(&m), before, "{m}");
        m.fit();
        module(&mut m);
        super::super::verify::module(&m).unwrap();
        assert_eq!(outcome(&m), before, "{m}");
        m
    }

    fn count(m: &Module, what: fn(&Op) -> bool) -> usize { m.functions[0].code.iter().filter(|i| what(&i.op)).count() }
    fn copies(m: &Module) -> usize { count(m, |op| matches!(op, Op::Copy { .. })) }
    fn constants(m: &Module) -> usize { count(m, |op| matches!(op, Op::Const { .. })) }

    /// Gives back what it gets.
    fn same(params: usize) -> Function {
        let mut g = Builder::new("same", params);
        g.function().traits.method = true;
        g.ret([params - 1]);
        g.finish().unwrap()
    }

    #[test]
    fn a_copy_is_read_through_over_blocks_while_neither_changes() {
        for (change, left) in [(None, 0), (Some(false), 1), (Some(true), 1)] {
            let m = passed(vec![looped_main(|b| {
                let (x, y) = (b.reg(), b.reg());
                b.get_global(x, "count");
                b.copy(y, x);
            }, |b, n| {
                b.set_global("log", 1);
                // One of the two changes in the loop.
                if let Some(source) = change { b.binary(usize::from(!source), Arith::Add, 0usize, n); }
            }, |b| b.ret([0]))]);
            let kept = m.functions[0].code.iter().filter(|i| matches!(i.op, Op::Copy { dst: 1, src: 0 })).count();
            assert_eq!(kept, left, "{change:?} {m}");
        }
    }

    #[test]
    fn copies_on_two_paths_have_to_agree() {
        for agree in [false, true] {
            let m = passed(vec![main(|b| {
                let (x, y, z, test) = (b.reg(), b.reg(), b.reg(), b.reg());
                let (other, end) = (b.label(), b.label());
                b.get_global(x, "count");
                b.set_global("log", x);
                b.get_global(y, "count");
                b.get_global(test, "count");
                b.branch(test, false, other);
                b.copy(z, x);
                b.jump(end);
                b.bind(other);
                b.copy(z, if agree { x } else { y });
                b.bind(end);
                b.set_global("log", z);
                b.ret([x]);
            })]);
            assert_eq!(copies(&m) == 0, agree, "{m}");
        }
    }

    #[test]
    fn a_guarded_result_can_skip_its_temporary_only_when_the_miss_allows_it() {
        use crate::ir::{Intrinsic, Kinds};
        for reads_old in [false, true] {
            let mut f = main(|b| {
                let (on, key, result, dst) = (b.reg(), b.reg(), b.reg(), b.reg());
                b.constant(dst, Const::Int(7));
                let other = b.label();
                b.emit(Op::Attempt {
                    dst: result, id: Intrinsic::MapGet, on, kinds: Kinds::of(&[crate::aot_abi::dynamic::ON_MAP]), callee: None, args: vec![key], other,
                });
                b.copy(dst, result);
                b.ret([dst]);
                b.bind(other);
                b.ret([if reads_old { dst } else { on }]);
            });
            assert_eq!(place(&mut f), !reads_old);
            let Op::Attempt { dst, .. } = f.code[1].op else { unreachable!() };
            assert_eq!(dst, if reads_old { 2 } else { 3 });
            assert_eq!(matches!(f.code[2].op, Op::Nop), !reads_old);
        }
    }

    #[test]
    fn a_result_is_computed_where_it_is_copied_to() {
        let m = passed(vec![main(|b| {
            let (x, made, y) = (b.reg(), b.reg(), b.reg());
            b.get_global(x, "count");
            b.binary(made, Arith::Add, x, Const::Num(1.0));
            b.copy(y, made);
            b.binary(made, Arith::Mul, y, y);
            b.copy(x, made);
            b.binary(y, Arith::Add, y, x);
            b.ret([y]);
        })]);
        assert_eq!(copies(&m), 0, "{m}");
    }

    /// `z` gets a value that is computed before `between`.
    fn moved(between: impl FnOnce(&mut Builder, Reg, Reg)) -> usize {
        let f = main(|b| {
            let (made, z) = (b.reg(), b.reg());
            b.constant(z, Const::Num(7.0));
            b.set_global("log", z);
            b.get_global(made, "count");
            between(b, made, z);
            b.copy(z, made);
            b.constant(made, Const::Nil);
            b.binary(z, Arith::Add, z, z);
            b.ret([z]);
        });
        let at = f.code.iter().rposition(|i| matches!(i.op, Op::Copy { .. })).unwrap();
        let mut m = checked(vec![f]);
        let before = outcome(&m);
        place(&mut m.functions[0]);
        assert_eq!(outcome(&m), before, "{m}");
        usize::from(matches!(m.functions[0].code[at].op, Op::Copy { .. }))
    }

    #[test]
    fn a_place_that_is_still_in_use_is_left_alone() {
        assert_eq!(moved(|_, _, _| {}), 0);
        assert_eq!(moved(|b, _, _| {
            let other = b.reg();
            b.set_global("log", other);
        }), 0);
        // The value is read first, there or in its new place.
        assert_eq!(moved(|b, made, _| b.set_global("log", made)), 0);
        // What the place held is read.
        assert_eq!(moved(|b, _, z| b.set_global("log", z)), 1);
        // On a way out, or where an error goes.
        assert_eq!(moved(|b, made, z| {
            let on = b.label();
            b.branch(made, true, on);
            b.ret([z]);
            b.bind(on);
        }), 1);
        assert_eq!(moved(|b, _, z| {
            let (error, handler, on) = (b.reg(), b.label(), b.label());
            b.enter(handler, error);
            b.set_global("log", error);
            b.leave();
            b.jump(on);
            b.bind(handler);
            b.ret([z]);
            b.bind(on);
        }), 1);
    }

    /// `x` gets a value that is made on two ways and copied where they meet. One of them can be a number.
    fn met(number: bool, read: bool, used: bool) -> usize {
        let m = passed(vec![main(|b| {
            let (x, made, test) = (b.reg(), b.reg(), b.reg());
            let (other, end) = (b.label(), b.label());
            b.get_global(x, "count");
            if used { b.set_global("log", x); }
            b.get_global(test, "count");
            b.branch(test, false, other);
            b.get_global(made, "count");
            b.jump(end);
            b.bind(other);
            if number { b.binary(made, Arith::Add, test, test); } else { b.get_global(made, "count"); }
            b.bind(end);
            if read { b.set_global("log", made); }
            if used { b.set_global("log", x); }
            b.copy(x, made);
            b.constant(made, Const::Nil);
            b.set_global("log", made);
            b.ret([x]);
        })]);
        copies(&m)
    }

    #[test]
    fn a_value_that_is_made_on_two_ways_is_made_in_its_place_on_both() {
        assert_eq!([met(false, false, false), met(false, true, false), met(true, false, false)], [0, 0, 0]);
        // The place is in use until then, or a number is read before it goes there.
        assert_eq!([met(false, false, true), met(true, true, false)], [1, 1]);
    }

    #[test]
    fn a_receiver_that_is_looked_at_first_is_put_in_place_at_once() {
        let f = main(|b| {
            let window = b.regs(2);
            let (on, name) = (b.reg(), b.reg());
            b.get_global(on, "count");
            b.set_global("log", on);
            b.get_global(name, "count");
            b.copy(window, on);
            b.copy(window + 1, name);
            b.emit(Op::New { dst: on, kind: crate::aot_abi::dynamic::LIST, items: vec![window, window + 1] });
            b.set_global("log", on);
            b.ret([on]);
        });
        assert_eq!(copies(&passed(vec![f])), 0);
    }

    #[test]
    fn a_handler_reads_what_was_there_before_the_error() {
        let m = passed(vec![main(|b| {
            let (x, y, one, error, handler) = (b.reg(), b.reg(), b.reg(), b.reg(), b.label());
            b.get_global(x, "count");
            b.copy(y, x);
            b.constant(one, Const::Num(1.0));
            b.enter(handler, error);
            b.binary(x, Arith::Add, x, one);
            b.emit(Op::Throw { value: x, keeps_frames: false });
            b.bind(handler);
            b.set_global("log", y);
            b.ret([error]);
        })]);
        assert_eq!(copies(&m), 1, "{m}");
    }

    #[test]
    fn a_constant_is_there_once_and_numbers_are_told_apart() {
        let with = |first: f64, second: f64| passed(vec![main(|b| {
            let (x, y) = (b.reg(), b.reg());
            b.constant(x, Const::Num(first));
            b.set_global("log", x);
            b.constant(y, Const::Num(second));
            b.set_global("log", y);
            b.ret(crate::ir::Args::none());
        })]);
        assert_eq!(constants(&with(0.0, 0.0)), 1);
        assert_eq!(constants(&with(0.0, -0.0)), 2);
        assert_eq!(constants(&with(f64::NAN, f64::NAN)), 1);
    }

    #[test]
    fn a_captured_variable_is_read_once() {
        let mut g = Builder::new("g", 0);
        g.function().captures = 2;
        let (a, b, c) = (g.reg(), g.reg(), g.reg());
        for (r, index) in [(a, 0), (b, 0), (c, 1)] {
            g.emit(Op::GetCapture { dst: r, index });
            g.set_global("log", r);
        }
        g.ret([b]);
        let start = main(|b| {
            let (x, y, f, out) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(x, Const::Num(1.0));
            b.constant(y, Const::Num(2.0));
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(x), Capture::Reg(y)] });
            b.call(out, f, []);
            b.ret([out]);
        });
        let m = passed(vec![start, g.finish().unwrap()]);
        assert_eq!(m.functions[1].code.iter().filter(|i| matches!(i.op, Op::GetCapture { .. })).count(), 2, "{m}");
    }

    #[test]
    fn a_closure_that_changes_has_other_variables() {
        let mut known = Known::default();
        let consts = Consts(BTreeMap::new());
        let read = |dst: Reg| Op::CaptureOf { dst, closure: 0, function: 1, index: 0, cell: false };
        known.apply(&read(1), &consts);
        known.apply(&read(2), &consts);
        assert_eq!(known.at(2), 1);
        known.apply(&Op::GetCapture { dst: 0, index: 3 }, &consts);
        known.apply(&read(3), &consts);
        assert_eq!((known.at(2), known.at(3)), (1, 3));
        // Of a closure that it replaces nothing is known.
        known.apply(&read(0), &consts);
        assert!(!known.values.contains_key(&0));
    }

    /// Calls `same` with something that `make` puts in a register, and keeps the result.
    fn called(make: impl FnOnce(&mut Builder, Reg)) -> Module {
        passed(vec![main(|b| {
            let (f, callee, receiver, arg, out, kept) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.set_global("log", f);
            b.copy(callee, f);
            b.constant(receiver, Const::Nil);
            make(b, arg);
            b.emit(Op::Call { callee, receiver: Some(receiver), args: Args::one(arg), results: Results::one(out) });
            b.copy(kept, out);
            b.set_global("log", kept);
            b.ret([f]);
        }), same(2)])
    }

    #[test]
    fn operands_of_a_call_are_put_in_place_at_once() {
        let m = called(|b, arg| b.get_global(arg, "count"));
        // Of the function, which is read later.
        assert_eq!(copies(&m), 1, "{m}");
        let call = m.functions[0].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
        assert!(fit::placed(&m.functions[0].code[call].op));
        // A number stays in a register of its own, with a copy that such a call can do without.
        let m = called(|b, arg| {
            b.get_global(arg, "count");
            b.binary(arg, Arith::Mul, arg, arg);
        });
        assert_eq!(copies(&m), 2, "{m}");
    }

    #[test]
    fn a_call_begins_at_what_leads_to_it() {
        let lookup = |between: bool| {
            let mut b = Builder::new("f", 0);
            let at = b.regs(6);
            b.emit(Op::GetField { dst: at, on: at + 1, name: Const::text("m"), called: true });
            if between { b.set_global("log", at + 1); }
            b.copy(at + 2, at + 1);
            b.copy(at + 3, at);
            b.call(at + 3, at + 3, []);
            b.ret([at + 3]);
            leads(&b.finish().unwrap(), 0, 2 + usize::from(between))
        };
        assert_eq!([lookup(false), lookup(true)], [true, false]);
    }

    #[test]
    fn operands_that_are_in_a_row_stay_there() {
        let f = main(|b| {
            let first = b.regs(4);
            for r in first..first + 2 { b.get_global(r, "count"); }
            b.copy(first + 2, first + 1);
            b.copy(first + 3, first);
            b.emit(Op::New { dst: first + 2, kind: crate::aot_abi::dynamic::LIST, items: vec![first + 2, first + 3] });
            b.set_global("log", first);
            b.ret([first + 2]);
        });
        let m = passed(vec![f]);
        assert!(m.functions[0].code.iter().any(|i| matches!(&i.op, Op::New { items, .. } if items[0] + 1 == items[1])), "{m}");
        assert!(copies(&m) <= 2, "{m}");
    }

    #[test]
    fn what_a_debugger_shows_and_when_values_go_stays() {
        let kept = |shown: bool, timed: bool| {
            let mut f = main(|b| {
                let (made, other, x) = (b.reg(), b.reg(), b.reg());
                b.get_global(made, "count");
                b.get_global(other, "count");
                b.copy(x, made);
                b.set_global("log", x);
                b.set_global("log", other);
                if timed { b.emit(Op::Release { src: x }); }
                b.ret([other]);
            });
            if shown { f.locals.push(Local { name: "x".into(), reg: 2, from: 0, to: f.code.len() }); }
            place(&mut f);
            f.code.iter().any(|i| matches!(i.op, Op::Copy { .. }))
        };
        assert_eq!([kept(false, false), kept(true, false), kept(false, true)], [false, true, true]);
    }

    #[test]
    fn a_comparison_with_a_hole_still_gives_the_default() {
        let mut g = Builder::new("g", 1);
        g.function().traits.marks_missing = true;
        let (hole, x, given) = (g.reg(), g.reg(), g.label());
        g.copy(x, 0);
        g.constant(hole, Const::Hole);
        g.emit(Op::BranchCompare { op: Compare::Strict, lhs: 0, rhs: hole, when: false, to: given });
        g.constant(x, Const::Num(3.0));
        g.bind(given);
        g.ret([x]);
        let start = main(|b| {
            let (f, one, x, y) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.constant(one, Const::Num(1.0));
            b.call(x, f, []);
            b.call(y, f, [one]);
            b.binary(x, Arith::Sub, x, y);
            b.ret([x]);
        });
        passed(vec![start, g.finish().unwrap()]);
    }
}
