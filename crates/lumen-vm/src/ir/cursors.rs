//! Steps through the positions, elements and entries of a container without an iterator.
//!
//! A call of a declared method such as [`Intrinsic::ListEntries`] makes an iterator that a loop, a list being
//! built or an assignment to several registers often is the only one to use. Then a position in a register does what
//! that iterator does: each step compares it with the length, which the program can change meanwhile, and reads the
//! element. A pair is only made where something needs it whole. The entries of a map or set are iterated
//! themselves, without the iterator between them and the loop.
//!
//! The same is done for a loop over a value that is a plain list each time it is asked ([`Op::StepsPlainly`]): the
//! position is a number of the function then, and nothing in the loop that only reads can be the end of what is known
//! of other containers. A small loop is there twice then, so that nothing in the one over a list has to do with what an
//! iterator gives.
//!
//! One test at the call tells whether the receiver is an ordinary container and the method that of the library
//! ([`Op::RunsNative`]). When it is not, the call and everything that uses its result happen as they were written.
use super::bodies::Splice;
use super::definitions::function;
use super::generators::{private, stepped, steps_of, taker, Step, Stepped};
use super::live::{entered, pads, Ends};
use super::settled::{self, Settled};
use super::splice::{taken_apart, Straight};
use super::{opt, Args, Compare, Const, Flow, FuncId, Function, Inst, Intrinsic, Module, Op, Over, Reg, Results, Rules, Spread};
use crate::aot_abi::{dynamic as abi, ZERO_BASED};

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;
/// Registers that an assignment fills in place.
const MOST_TAKEN: usize = 8;
/// Instructions of a loop that is there twice, once for a plain list and once for an iterator.
const MOST_COPIED: usize = 120;
/// A position behind every element.
const PAST: i64 = 1 << 53;

pub(crate) fn module(m: &mut Module) {
    if !m.rule_sets().iter().any(|r| r.has(Rules::ITERATOR_RECORDS)) { return; }
    let declared = m.library.methods.iter().any(|&(_, _, id)| list(id) || over(id).is_some());
    let settled = m.functions.iter().any(|f| f.traits.generator).then(|| settled::module(m));
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        let loops: Vec<usize> = f.code.iter().enumerate().filter(|(_, i)| matches!(i.op, Op::Iterate { over: Over::Default, .. })).map(|(pc, _)| pc).collect();
        let mut changed = false;
        // What a loop or a call gets lies behind it, so those before it stay where they are.
        for pc in loops.into_iter().rev() {
            if let Some(f) = counted(m, settled.as_ref(), id, pc) {
                m.functions[id] = f;
                changed = true;
            }
        }
        let f = &m.functions[id];
        let calls: Vec<usize> = f.code.iter().enumerate().filter(|(_, i)| declared && matches!(&i.op, Op::Call { receiver: Some(_), args, .. } if args.regs.is_empty() && !args.open))
            .map(|(pc, _)| pc).collect();
        for pc in calls.into_iter().rev() {
            if let Some(f) = rewritten(m, id, pc) {
                m.functions[id] = f;
                changed = true;
            }
        }
        // A failure leaves a function that does the same.
        if changed { let _ = opt::function(m, id, true); }
    }
}

fn list(id: Intrinsic) -> bool { matches!(id, Intrinsic::ListKeys | Intrinsic::ListValues | Intrinsic::ListEntries) }

/// What the iterator of a map or set that the function makes yields.
fn over(id: Intrinsic) -> Option<Over> {
    Some(match id {
        Intrinsic::MapKeys => Over::Keys,
        Intrinsic::MapValues => Over::Values,
        Intrinsic::MapEntries => Over::Pairs,
        _ => return None,
    })
}

/// The registers that take the place of an iterator.
struct Temps {
    /// The list is stepped through in place.
    plain: Reg,
    /// The container, and the next position in a list.
    on: Reg,
    at: Reg,
    count: Reg,
    /// The two parts of an entry.
    index: Reg,
    item: Reg,
    /// Whether each of the functions for maps and sets runs.
    others: Reg,
}

struct Writer<'a> {
    f: &'a Function,
    out: Splice,
    /// The instruction whose position and rules the next operations have.
    site: usize,
    t: Temps,
    id: Option<Intrinsic>,
    doubles: bool,
}

fn suited(rules: Rules) -> bool {
    rules.has(Rules::ITERATOR_RECORDS) && !rules.has(Rules::FIELD_ROLES) && !rules.has(Rules::TRACE_FRAMES) && rules.index() == ZERO_BASED
}

/// The function `id` where the loop over the iterator that the instruction at `at` makes counts instead, for a plain
/// list. The iterator stays for everything else. `settled` is there when the program has generators.
fn counted(m: &Module, settled: Option<&Settled>, id: FuncId, at: usize) -> Option<Function> {
    let f = &m.functions[id];
    let Op::Iterate { dst: it, src, over: Over::Default } = f.code[at].op else { return None };
    let rules = m.rules_at(f, at);
    if !suited(rules) || !rules.has(Rules::DOUBLE_NUMBERS) { return None; }
    // What a method gave is mostly an iterator, and those have ways of their own.
    let straight = Straight::of(f);
    if let Some((made, _)) = straight.origin(f, at, src) {
        if let Op::Call { callee, receiver, args, .. } = &f.code[made].op {
            if receiver.is_some() && args.regs.is_empty() { return None; }
            let called = settled.and_then(|settled| function(settled, &straight, id, f, made, *callee));
            if called.is_some_and(|(g, ..)| m.functions[g].traits.generator) { return None; }
        }
    }
    let found = steps_of(f, at, at)?;
    let [s] = &found.steps[..] else { return None };
    let out = s.out?;
    let last = f.code.iter().enumerate().skip(s.pc + 2).filter(|(_, i)| i.op.target() == Some(s.pc)).map(|(pc, _)| pc).max()?;
    let r = f.regs;
    let t = Temps { plain: r, on: r + 1, at: r + 2, count: r + 3, index: r + 4, item: r + 4, others: r + 4 };
    let over = Ends::of(f).free_at(out, it);
    let mut w = Writer { f, out: Splice::default(), site: at, t, id: Some(Intrinsic::ListValues), doubles: true };
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let twice = apart(f, s.pc, last);
    let head = w.out.label();
    let copies = if twice { w.out.labels(last + 1 - s.pc) } else { 0 };
    for pc in 0..f.code.len() {
        places.push(w.out.code.len());
        w.site = pc;
        if pc == at {
            let (other, after) = (w.out.label(), w.out.label());
            // It has a number for the iterator too, so that it is one wherever it is read.
            w.op(Op::Const { dst: w.t.at, value: w.number(0) });
            w.op(Op::StepsPlainly { dst: w.t.plain, src });
            w.branch(Op::Branch { test: w.t.plain, when: false, to: 0 }, other);
            w.op(Op::Copy { dst: w.t.on, src });
            w.op(Op::Const { dst: it, value: Const::Nil });
            w.branch(Op::Jump { to: 0 }, after);
            w.out.bind(other);
            w.keep();
            w.out.bind(after);
        } else if pc == s.pc {
            let (other, end) = (w.out.label(), w.out.label());
            w.branch(Op::Branch { test: w.t.plain, when: false, to: 0 }, if twice { copies } else { other });
            w.out.bind(head);
            w.op(Op::Length { dst: w.t.count, src: w.t.on });
            w.branch(Op::BranchCompare { op: Compare::Lt, lhs: w.t.at, rhs: w.t.count, when: false, to: 0 }, end);
            w.op(Op::GetIndex { dst: s.dst, on: w.t.on, key: w.t.at });
            w.op(Op::Increment { dst: w.t.at, src: w.t.at, by: 1 });
            if s.flagged { w.op(Op::Const { dst: s.has, value: Const::Bool(true) }); }
            w.op(Op::Jump { to: s.pc + 2 });
            w.out.bind(end);
            w.ended(s, over);
            w.out.bind(other);
            if !twice { w.keep(); }
        } else if found.closes.contains(&pc) {
            if twice && (s.pc..=last).contains(&pc) { w.op(Op::Const { dst: w.t.on, value: Const::Nil }); } else { w.close(); }
        } else if twice && f.code[pc].op.target() == Some(s.pc) && (s.pc..=last).contains(&pc) {
            w.branch(f.code[pc].op.clone(), head);
        } else {
            w.keep();
        }
    }
    places.push(w.out.code.len());
    if twice {
        for pc in s.pc..=last {
            w.site = pc;
            w.out.bind(copies + pc - s.pc);
            let mut op = f.code[pc].op.clone();
            match op.target_mut().copied() {
                Some(to) if (s.pc..=last).contains(&to) => w.branch(op, copies + to - s.pc),
                _ => w.op(op),
            }
        }
        if !matches!(f.code[last].op, Op::Jump { .. }) { w.op(Op::Jump { to: last + 1 }); }
    }
    let out = w.out;
    let mut f = f.clone();
    f.regs = r + 4;
    out.finish(&mut f, &places)?;
    Some(f)
}

/// Whether the loop from `first` to `last` is small, and control only gets into it at its start.
fn apart(f: &Function, first: usize, last: usize) -> bool {
    last - first < MOST_COPIED && last + 1 < f.code.len() && f.locals.is_empty()
        && f.code.iter().enumerate().all(|(pc, i)| (first..=last).contains(&pc)
            || i.op.clone().target_mut().is_none_or(|to| *to <= first || *to > last))
}

/// The function `id` without the iterator that its call at `call` makes.
fn rewritten(m: &Module, id: FuncId, call: usize) -> Option<Function> {
    let f = &m.functions[id];
    let Op::Call { callee, receiver: Some(receiver), results: Results::To { first, count: 1 }, .. } = f.code[call].op else { return None };
    let rules = m.rules_at(f, call);
    if !suited(rules) { return None; }
    let (found, _) = Straight::of(f).origin(f, call, callee)?;
    let Op::GetField { name: Const::Text(name), called: true, .. } = &f.code[found].op else { return None };
    let (mut own, mut others) = (None, vec![]);
    for (kind, declared, id) in &m.library.methods {
        if declared.as_bytes() != &name[..] { continue; }
        match *kind {
            abi::ON_LIST if list(*id) => own = Some(*id),
            abi::ON_MAP | abi::ON_SET if over(*id).is_some() && !others.contains(id) => others.push(*id),
            _ => {}
        }
    }
    let (ends, inside) = (Ends::of(f), entered(f));
    let (at, _) = taker(f, &ends, &inside, call)?;
    let iterated = if let Op::Iterate { .. } = f.code[at].op { Some(stepped(f, call)?) } else { None };
    if iterated.is_none() {
        others.clear();
        let pads = pads(f, &Flow::of(f).ok()?);
        match f.code[at].op {
            Op::Extend { to, .. } if private(f, &ends, &pads, &inside, at, to) => {}
            // A failing step leaves the values before it in their registers.
            Op::Unpack { first, count, .. } if (1..=MOST_TAKEN).contains(&count)
                && !pads[at].iter().any(|&h| (first..first + count).any(|r| !ends.free_at(h, r))) => {}
            _ => return None,
        }
    }
    if own.is_none() && others.is_empty() { return None; }
    let r = f.regs;
    let t = Temps { plain: r, on: r + 1, at: r + 2, count: r + 3, index: r + 4, item: r + 5, others: r + 6 };
    let regs = t.others + others.len();
    let mut w = Writer { f, out: Splice::default(), site: call, t, id: own, doubles: rules.has(Rules::DOUBLE_NUMBERS) };
    let mut places = Vec::with_capacity(f.code.len() + 1);
    for pc in 0..f.code.len() {
        places.push(w.out.code.len());
        w.site = pc;
        if pc == call {
            w.call(callee, receiver, first, &others);
        } else if pc == at {
            match &iterated {
                Some(found) => w.iterate(found, &others),
                None => w.taken(),
            }
        } else if let Some((found, s)) = iterated.as_ref().and_then(|i| Some((i, i.steps.iter().find(|s| s.pc == pc)?))).filter(|_| own.is_some()) {
            let Op::Iterate { dst: it, .. } = f.code[found.iterate].op else { return None };
            // Nothing steps on after the end of its only loop.
            let over = found.steps.len() == 1 && s.out.is_some_and(|to| ends.free_at(to, it));
            let apart = taken_apart(f, m, &ends, &inside, pc).filter(|_| own == Some(Intrinsic::ListEntries));
            w.step(s, over, apart);
        } else if own.is_some() && iterated.as_ref().is_some_and(|i| i.closes.contains(&pc)) {
            w.close();
        } else {
            w.keep();
        }
    }
    places.push(w.out.code.len());
    let out = w.out;
    let mut f = f.clone();
    f.regs = regs;
    out.finish(&mut f, &places)?;
    Some(f)
}

impl Writer<'_> {
    fn inst(&self, op: Op) -> Inst {
        let i = &self.f.code[self.site];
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
    /// The instruction as it was.
    fn keep(&mut self) { self.out.code.push(self.f.code[self.site].clone()); }
    fn number(&self, n: i64) -> Const { if self.doubles { Const::Num(n as f64) } else { Const::Int(n) } }

    fn call(&mut self, callee: Reg, on: Reg, first: Reg, others: &[Intrinsic]) {
        let (known, done) = (self.out.label(), self.out.label());
        let flags = self.id.map(|id| (self.t.plain, id)).into_iter().chain(others.iter().enumerate().map(|(n, &id)| (self.t.others + n, id)));
        let flags: Vec<(Reg, Intrinsic)> = flags.collect();
        // Also where nothing steps with it, so that it is a number wherever it is read.
        if self.id.is_some() { self.op(Op::Const { dst: self.t.at, value: self.number(0) }); }
        for &(dst, id) in &flags { self.op(Op::RunsNative { dst, callee, id, on: Some(on) }); }
        for &(test, _) in &flags { self.branch(Op::Branch { test, when: true, to: 0 }, known); }
        self.keep();
        self.branch(Op::Jump { to: 0 }, done);
        self.out.bind(known);
        self.op(Op::Copy { dst: self.t.on, src: on });
        self.op(Op::Const { dst: first, value: Const::Nil });
        self.out.bind(done);
    }

    fn iterate(&mut self, found: &Stepped, others: &[Intrinsic]) {
        let Op::Iterate { dst, .. } = self.f.code[found.iterate].op else { return self.keep() };
        let (nothing, after) = (self.out.label(), self.out.label());
        if self.id.is_some() { self.branch(Op::Branch { test: self.t.plain, when: true, to: 0 }, nothing); }
        for (n, over) in others.iter().filter_map(|&id| over(id)).enumerate() {
            let next = self.out.label();
            self.branch(Op::Branch { test: self.t.others + n, when: false, to: 0 }, next);
            self.op(Op::Iterate { dst, src: self.t.on, over });
            self.op(Op::Const { dst: self.t.on, value: Const::Nil });
            self.branch(Op::Jump { to: 0 }, after);
            self.out.bind(next);
        }
        self.keep();
        self.branch(Op::Jump { to: 0 }, after);
        self.out.bind(nothing);
        if self.id.is_some() { self.op(Op::Const { dst, value: Const::Nil }); }
        self.out.bind(after);
    }

    /// Nothing is told when such an iterator is left early.
    fn close(&mut self) {
        let (other, after) = (self.out.label(), self.out.label());
        self.branch(Op::Branch { test: self.t.plain, when: false, to: 0 }, other);
        self.op(Op::Const { dst: self.t.on, value: Const::Nil });
        self.branch(Op::Jump { to: 0 }, after);
        self.out.bind(other);
        self.keep();
        self.out.bind(after);
    }

    /// Read what the list has at the position and go on behind it, or go to `end`.
    fn read(&mut self, end: usize) {
        let (on, at, count) = (self.t.on, self.t.at, self.t.count);
        self.op(Op::Length { dst: count, src: on });
        self.branch(Op::BranchCompare { op: Compare::Lt, lhs: at, rhs: count, when: false, to: 0 }, end);
        if self.id != Some(Intrinsic::ListKeys) { self.op(Op::GetIndex { dst: self.t.item, on, key: at }); }
        if self.id != Some(Intrinsic::ListValues) { self.op(Op::Copy { dst: self.t.index, src: at }); }
        self.op(Op::Increment { dst: at, src: at, by: 1 });
    }

    /// What the iterator would have yielded.
    fn value(&mut self, dst: Reg) {
        let (index, item) = (self.t.index, self.t.item);
        self.op(match self.id {
            Some(Intrinsic::ListKeys) => Op::Copy { dst, src: index },
            Some(Intrinsic::ListValues) => Op::Copy { dst, src: item },
            _ => Op::New { dst, kind: abi::LIST, items: vec![index, item] },
        });
    }

    /// An iterator that has ended stays so when the list grows.
    fn end(&mut self) { self.op(Op::Const { dst: self.t.at, value: self.number(PAST) }); }

    /// `over`: nothing steps on after the end. `apart` is the instruction that takes the pair apart.
    fn step(&mut self, s: &Step, over: bool, apart: Option<usize>) {
        let (other, end) = (self.out.label(), self.out.label());
        self.branch(Op::Branch { test: self.t.plain, when: false, to: 0 }, other);
        self.read(end);
        if s.flagged { self.op(Op::Const { dst: s.has, value: Const::Bool(true) }); }
        let f = self.f;
        match (apart, apart.map(|at| &f.code[at].op)) {
            (Some(at), Some(&Op::Unpack { first, count, .. })) => {
                // What lies between runs here too, with the same handlers.
                for i in &f.code[s.pc + 2..at] { self.out.code.push(i.clone()); }
                self.site = at;
                for (n, dst) in (first..first + count).enumerate() {
                    self.op(match n {
                        0 => Op::Copy { dst, src: self.t.index },
                        1 => Op::Copy { dst, src: self.t.item },
                        _ => Op::Const { dst, value: Const::Nil },
                    });
                }
                self.op(Op::Jump { to: at + 1 });
                self.site = s.pc;
            }
            _ => {
                self.value(s.dst);
                self.op(Op::Jump { to: if s.out.is_some() { s.pc + 2 } else { s.pc + 1 } });
            }
        }
        self.out.bind(end);
        self.ended(s, over);
        self.out.bind(other);
        self.keep();
    }

    /// What the step leaves without a value, and on to what follows.
    fn ended(&mut self, s: &Step, over: bool) {
        if over { self.op(Op::Const { dst: self.t.on, value: Const::Nil }); } else { self.end(); }
        if s.emptied { self.op(Op::Const { dst: s.dst, value: Const::Nil }); }
        if s.flagged { self.op(Op::Const { dst: s.has, value: Const::Bool(false) }); }
        self.op(Op::Jump { to: s.out.unwrap_or(s.pc + 1) });
    }

    /// A list being built or an assignment to several registers takes the values.
    fn taken(&mut self) {
        let (other, after) = (self.out.label(), self.out.label());
        self.branch(Op::Branch { test: self.t.plain, when: false, to: 0 }, other);
        match self.f.code[self.site].op {
            Op::Extend { to, .. } => {
                let (head, end) = (self.out.label(), self.out.label());
                self.out.bind(head);
                self.read(end);
                let made = self.t.count;
                self.value(made);
                self.op(Op::Append { to, items: Args::one(made) });
                self.branch(Op::Jump { to: 0 }, head);
                self.out.bind(end);
            }
            Op::Unpack { first, count, how: Spread::Pad | Spread::Items, .. } => for dst in first..first + count {
                let (end, next) = (self.out.label(), self.out.label());
                self.read(end);
                self.value(dst);
                self.branch(Op::Jump { to: 0 }, next);
                self.out.bind(end);
                self.end();
                self.op(Op::Const { dst, value: Const::Nil });
                self.out.bind(next);
            },
            _ => {}
        }
        self.op(Op::Const { dst: self.t.on, value: Const::Nil });
        self.branch(Op::Jump { to: 0 }, after);
        self.out.bind(other);
        self.keep();
        self.out.bind(after);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Arith, Builder, Operand};

    const RULES: Rules = Rules::ITERATOR_RECORDS.with(Rules::DOUBLE_NUMBERS);

    /// A function that uses what `input.name()` gives. Register 0 has a new list.
    fn before(name: &str, uses: impl FnOnce(&mut Builder, Reg)) -> Module {
        use Intrinsic as I;
        let mut b = Builder::new("main", 0);
        let (all, on, callee, made) = (b.reg(), b.reg(), b.reg(), b.reg());
        b.emit(Op::New { dst: all, kind: abi::LIST, items: vec![] });
        b.get_global(on, "input");
        b.emit(Op::GetField { dst: callee, on, name: Const::text(name), called: true });
        b.emit(Op::Call { callee, receiver: Some(on), args: Args::none(), results: Results::one(made) });
        uses(&mut b, made);
        let mut m = Module { functions: vec![b.finish().unwrap()], init: vec![0], rules: RULES, ..Module::default() };
        m.library.methods = [
            (abi::ON_LIST, "keys", I::ListKeys), (abi::ON_LIST, "values", I::ListValues), (abi::ON_LIST, "entries", I::ListEntries),
            (abi::ON_LIST, "copy", I::ListCopy), (abi::ON_MAP, "keys", I::MapKeys), (abi::ON_MAP, "values", I::MapValues),
            (abi::ON_MAP, "entries", I::MapEntries), (abi::ON_SET, "values", I::MapKeys), (abi::ON_MAP, "pairs", I::MapEntries),
        ].iter().map(|&(kind, name, id)| (kind, name.to_string(), id)).collect();
        m.check().unwrap();
        m
    }

    fn program(name: &str, uses: impl FnOnce(&mut Builder, Reg)) -> Module {
        let mut m = before(name, uses);
        module(&mut m);
        m.check().unwrap();
        m
    }

    /// A loop over a value that is a list or not, which leaves out what is not less than ten when it `picks`, and has
    /// `more` operations that change nothing.
    fn direct(picks: bool, more: usize) -> Module {
        let mut b = Builder::new("main", 0);
        let (on, it, v, has, s, ten) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.get_global(on, "input");
        b.constant(s, Const::Num(0.0));
        b.constant(ten, Const::Num(10.0));
        b.emit(Op::Iterate { dst: it, src: on, over: Over::Default });
        let (head, end, add) = (b.here(), b.label(), b.label());
        b.emit(Op::Next { dst: v, iterator: it, has });
        b.branch(has, false, end);
        if picks {
            b.emit(Op::BranchCompare { op: Compare::Lt, lhs: v, rhs: ten, when: true, to: add });
            b.jump(head);
        }
        b.bind(add);
        b.binary(s, Arith::Add, s, v);
        for _ in 0..more { b.emit(Op::Increment { dst: s, src: s, by: 0 }); }
        b.jump(head);
        b.bind(end);
        b.ret([s]);
        let mut m = Module { functions: vec![b.finish().unwrap()], init: vec![0], rules: RULES, ..Module::default() };
        m.check().unwrap();
        module(&mut m);
        m.check().unwrap();
        m
    }

    #[test]
    fn a_loop_over_a_plain_list_counts() {
        let tests = |m: &Module| count(m, |op| matches!(op, Op::StepsPlainly { .. }));
        // A small loop is there twice, and shares nothing with the one over an iterator.
        for (picks, more, bodies) in [(true, 0, 2), (true, MOST_COPIED, 1), (false, 0, 2)] {
            let m = direct(picks, more);
            assert_eq!(tests(&m), 1, "{m}");
            assert_eq!(count(&m, |op| matches!(op, Op::Binary { op: Arith::Add, .. })), bodies, "{m}");
            assert_eq!(run(&m, &[4.0, 50.0, 6.0], None), [[if picks { 10.0 } else { 60.0 }]]);
            assert_eq!(run(&m, &[], None), [[0.0]]);
            // The list grows while it is stepped through.
            assert_eq!(run(&m, &[4.0], Some(5.0)), [[9.0]]);
            // The iterator is there for everything else.
            assert_eq!(count(&m, |op| matches!(op, Op::Next { .. })), 1);
            assert_eq!(count(&m, |op| matches!(op, Op::Iterate { .. })), 1);
        }
    }

    #[test]
    fn what_a_generator_gives_is_no_list() {
        for generator in [false, true] {
            let mut b = Builder::new("main", 0);
            let (callee, from) = (b.reg(), b.reg());
            b.constant(from, Const::Num(1.0));
            b.emit(Op::Closure { dst: callee, function: 1, captures: vec![] });
            b.call(from, callee, [from]);
            sum(false)(&mut b, from);
            let mut g = Builder::new("made", 1);
            g.function().traits.generator = generator;
            g.ret([0]);
            let mut m = Module { functions: vec![b.finish().unwrap(), g.finish().unwrap()], init: vec![0], rules: RULES, ..Module::default() };
            module(&mut m);
            assert_eq!(count(&m, |op| matches!(op, Op::StepsPlainly { .. })), usize::from(!generator), "{m}");
        }
    }

    #[test]
    fn a_loop_with_another_way_in_is_not_copied() {
        let entered = |inside: bool| {
            let mut b = Builder::new("f", 1);
            let (to, head) = (b.label(), b.label());
            b.branch(0, true, to);
            b.bind(head);
            if !inside { b.bind(to); }
            b.emit(Op::Increment { dst: 0, src: 0, by: 1 });
            if inside { b.bind(to); }
            b.branch(0, false, head);
            b.ret([0]);
            apart(&b.finish().unwrap(), 1, 2)
        };
        assert!(entered(false) && !entered(true));
    }

    fn count(m: &Module, which: fn(&Op) -> bool) -> usize { m.functions[0].code.iter().filter(|i| which(&i.op)).count() }
    fn tests(m: &Module) -> usize { count(m, |op| matches!(op, Op::RunsNative { .. })) }

    /// Adds up the values, or the products of the two parts of each.
    fn sum(pairs: bool) -> impl FnOnce(&mut Builder, Reg) {
        move |b, from| {
            let (it, v, has, s, parts, end) = (b.reg(), b.reg(), b.reg(), b.reg(), b.regs(2), b.label());
            b.constant(s, Const::Num(0.0));
            b.emit(Op::Iterate { dst: it, src: from, over: Over::Default });
            let head = b.here();
            b.emit(Op::Next { dst: v, iterator: it, has });
            b.branch(has, false, end);
            if pairs {
                b.emit(Op::Unpack { first: parts, count: 2, src: v, how: Spread::Pad });
                b.binary(v, Arith::Mul, parts, parts + 1);
            }
            b.binary(s, Arith::Add, s, v);
            b.jump(head);
            b.bind(end);
            b.ret([s]);
        }
    }

    /// What the function returns for a list, stepped through in place. `grow` is appended when the first element
    /// was read.
    fn run(m: &Module, input: &[f64], mut grow: Option<f64>) -> Vec<Vec<f64>> {
        let f = &m.functions[0];
        let mut input = input.to_vec();
        let mut regs = vec![Const::Nil; f.regs];
        let (mut pc, mut fuel) = (0, 10_000);
        let num = |c: &Const| if let Const::Num(n) = c { *n } else { panic!("no number: {c:?}") };
        loop {
            fuel -= 1;
            assert!(fuel > 0, "the loop does not end:\n{m}");
            let op = &f.code[pc].op;
            pc += 1;
            match op {
                Op::Nop => {}
                // The list itself is a text here.
                Op::GetGlobal { dst, .. } => regs[*dst] = Const::text("input"),
                Op::GetField { dst, .. } => regs[*dst] = Const::Bool(true),
                Op::RunsNative { dst, id, .. } => regs[*dst] = Const::Bool(list(*id)),
                Op::StepsPlainly { dst, .. } => regs[*dst] = Const::Bool(true),
                Op::Const { dst, value } => regs[*dst] = value.clone(),
                Op::Copy { dst, src } => regs[*dst] = regs[*src].clone(),
                Op::Length { dst, src } => {
                    assert_eq!(regs[*src], Const::text("input"));
                    regs[*dst] = Const::Num(input.len() as f64);
                }
                Op::GetIndex { dst, on, key } => {
                    assert_eq!(regs[*on], Const::text("input"));
                    regs[*dst] = Const::Num(input[num(&regs[*key]) as usize]);
                    input.extend(grow.take());
                }
                Op::New { dst, items, .. } => regs[*dst] = Const::List(items.iter().map(|&r| regs[r].clone()).collect()),
                Op::Append { to, items } => {
                    let v = regs[items.regs[0]].clone();
                    let Const::List(l) = &mut regs[*to] else { panic!("no list") };
                    l.push(v);
                }
                Op::Increment { dst, src, by } => regs[*dst] = Const::Num(num(&regs[*src]) + f64::from(*by)),
                Op::Binary { dst, op, lhs, rhs: Operand::Reg(rhs), .. } => {
                    let (x, y) = (num(&regs[*lhs]), num(&regs[*rhs]));
                    regs[*dst] = Const::Num(if *op == Arith::Mul { x * y } else { x + y });
                }
                Op::Jump { to } => pc = *to,
                Op::Branch { test, when, to } => if (regs[*test] == Const::Bool(true)) == *when { pc = *to; },
                Op::BranchCompare { op: Compare::Lt, lhs, rhs, when, to } => if (num(&regs[*lhs]) < num(&regs[*rhs])) == *when { pc = *to; },
                Op::Return { values } => return values.regs.iter().map(|&r| flat(&regs[r])).collect(),
                op => panic!("{op:?} in\n{m}"),
            }
        }
    }

    fn flat(c: &Const) -> Vec<f64> {
        match c {
            Const::Num(n) => vec![*n],
            Const::List(items) => items.iter().flat_map(flat).collect(),
            _ => vec![],
        }
    }

    #[test]
    fn a_loop_counts_and_makes_no_pair() {
        let entries = program("entries", sum(true));
        assert_eq!(count(&entries, |op| matches!(op, Op::New { .. })), 0, "{entries}");
        assert_eq!(run(&entries, &[4.0, 5.0, 6.0], None), [[17.0]]);
        assert_eq!(run(&entries, &[], None), [[0.0]]);
        assert_eq!(run(&program("keys", sum(false)), &[4.0, 5.0, 6.0], None), [[3.0]]);
        assert_eq!(run(&program("values", sum(false)), &[4.0, 5.0, 6.0], None), [[15.0]]);
        // The length counts at each step.
        assert_eq!(run(&entries, &[4.0, 5.0], Some(7.0)), [[19.0]]);
    }

    #[test]
    fn pairs_that_are_needed_are_made() {
        let m = program("entries", |b, from| {
            let (it, v, has) = (b.reg(), b.reg(), b.reg());
            b.emit(Op::Iterate { dst: it, src: from, over: Over::Default });
            b.emit(Op::Next { dst: v, iterator: it, has });
            b.emit(Op::CloseIterator { iterator: it, result: None });
            b.ret([v]);
        });
        assert_eq!(run(&m, &[4.0], None), [[0.0, 4.0]]);
        assert_eq!(run(&m, &[], None), [Vec::<f64>::new()]);
    }

    #[test]
    fn lists_and_assignments_take_the_values() {
        let build = |b: &mut Builder, from: Reg| {
            b.emit(Op::Extend { to: 0, from });
            b.ret([0]);
        };
        assert_eq!(run(&program("entries", build), &[4.0, 5.0], None), [[0.0, 4.0, 1.0, 5.0]]);
        assert_eq!(run(&program("keys", build), &[4.0, 5.0], None), [[0.0, 1.0]]);
        // Something else has seen the list.
        let m = program("entries", |b, from| {
            let other = b.reg();
            b.get_global(other, "list");
            b.emit(Op::Extend { to: other, from });
            b.ret([other]);
        });
        assert_eq!(tests(&m), 0);
        let spread = |b: &mut Builder, from: Reg| {
            let first = b.regs(3);
            b.emit(Op::Unpack { first, count: 3, src: from, how: Spread::Pad });
            b.ret([first, first + 1, first + 2]);
        };
        assert_eq!(run(&program("values", spread), &[4.0, 5.0], None), [vec![4.0], vec![5.0], vec![]]);
        assert_eq!(run(&program("entries", spread), &[4.0], None), [vec![0.0, 4.0], vec![], vec![]]);
        assert_eq!(run(&program("values", spread), &[4.0], Some(7.0)), [vec![4.0], vec![7.0], vec![]]);
        assert_eq!(run(&program("keys", spread), &[], None), [[0.0; 0]; 3]);
    }

    #[test]
    fn maps_are_iterated_themselves() {
        let m = program("pairs", sum(true));
        assert_eq!(tests(&m), 1);
        assert_eq!(count(&m, |op| matches!(op, Op::Iterate { over: Over::Pairs, .. })), 1);
        assert_eq!(count(&m, |op| matches!(op, Op::Iterate { over: Over::Default, .. })), 1);
        // The list, the map and the set each have a function under this name.
        let m = program("values", sum(false));
        assert_eq!(tests(&m), 3);
        for over in [Over::Keys, Over::Values] {
            assert!(m.functions[0].code.iter().any(|i| matches!(i.op, Op::Iterate { over: o, .. } if o == over)), "{m}");
        }
    }

    #[test]
    fn other_uses_keep_their_iterator() {
        // Something else can step through it.
        assert_eq!(tests(&program("entries", |b, from| { b.set_global("kept", from); sum(true)(b, from); })), 0);
        assert_eq!(tests(&program("entries", |b, from| b.ret([from]))), 0);
        // Another function, and rules under which these functions give lists.
        assert_eq!(tests(&program("copy", sum(false))), 0);
        let mut m = before("entries", sum(true));
        m.rules = Rules::DOUBLE_NUMBERS;
        module(&mut m);
        assert_eq!(tests(&m), 0);
        // The call as it was written is still there.
        let m = program("entries", sum(true));
        assert_eq!(count(&m, |op| matches!(op, Op::Call { .. })), 1);
        assert_eq!(count(&m, |op| matches!(op, Op::Next { .. })), 1);
    }
}
