//! Calls that take arguments out of lists ([`Op::CallList`], [`Op::ConstructList`]) without a copy of a plain list: the
//! call reads it where it is, or, when the function is known, its elements become ordinary arguments of an ordinary
//! call, which later passes know as well as any other.
//!
//! One test per list tells whether it is a plain one ([`Op::StepsPlainly`]). What was written stays as the other way.
use super::together;
use crate::ir::bodies::Splice;
use crate::ir::live::entered;
use crate::ir::specialize::looped;
use crate::ir::{expect, infer, natives, opt, Args, Compare, Const, FuncId, Function, Inst, Module, Op, Part, Reg, Results, Rules, Spread};
use std::collections::{BTreeMap, BTreeSet};

/// Functions of more instructions, and those with more registers, keep what they have.
const MOST_CODE: usize = 4_000;
const MOST_REGS: usize = 8_000;
/// Instructions of a function that can come to stand in a loop of another one.
const MOST_OUTSIDE: usize = 80;
/// Instructions from the first list of a call to the call, which are there twice afterwards.
const MOST_BETWEEN: usize = 32;
/// Arguments that a known function gets out of a list one by one.
const MOST_TAKEN: usize = 8;
/// Registers that a call needs, besides those for the arguments out of a list.
const FREE: usize = 2;

/// A call that can read its lists where they are.
struct Site {
    call: usize,
    /// What holds each list when its [`Op::Expand`] would make one of it, from the first of those until the call.
    lists: Vec<Reg>,
    /// The function that is mostly called, and how many of its arguments come out of the last list.
    known: Option<(FuncId, usize)>,
}

pub(crate) fn module(m: &mut Module) {
    // Which operations can suspend is settled by now.
    if m.suspends || !m.functions.iter().any(|f| f.code.iter().any(|i| matches!(i.op, Op::Expand { .. }))) { return; }
    let types = infer::module(m);
    let expected = expect::callees(m, &types);
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        let (inside, entered) = (looped(f), entered(f));
        let once = f.code.len() > MOST_OUTSIDE || m.init.contains(&id);
        let found: BTreeMap<usize, Site> = (0..f.code.len()).filter(|&pc| !once || inside[pc])
            .filter_map(|pc| site(m, id, pc, &entered, &types[id], &expected)).collect();
        if found.is_empty() { continue; }
        if let Some(f) = with(m, f, &found) { m.functions[id] = f; }
        // A failure leaves a function that does the same.
        let _ = opt::function(m, id);
    }
}

/// The call at `pc`, with the place of the first [`Op::Expand`] for it.
fn site(m: &Module, id: FuncId, pc: usize, entered: &BTreeSet<usize>, types: &infer::Types, expected: &BTreeMap<(FuncId, usize), FuncId>) -> Option<(usize, Site)> {
    let f = &m.functions[id];
    let (parts, receiver, direct) = match &f.code[pc].op {
        Op::CallList { parts, receiver, names, .. } => (parts, receiver.is_some(), names.is_none()),
        Op::ConstructList { parts, .. } => (parts, true, m.rules_at(f, pc).has(Rules::PROTOTYPE_FIELD)),
        _ => return None,
    };
    if !parts.iter().any(|p| matches!(p, Part::All(_))) { return None; }
    let places = together(f, pc, parts, entered)?;
    let first = places[0];
    if pc - first > MOST_BETWEEN || entered.range(first + 1..=pc).next().is_some() { return None; }
    // What stands between the lists and the call runs no code that could change them.
    let between = |at: usize| match &f.code[at].op {
        Op::Expand { .. } => places.contains(&at),
        op => op.target().is_none() && !op.ends() && (natives::still(op) || opt::pure(op, m.rules_at(f, at), types, at)),
    };
    if !(first..pc).all(between) { return None; }
    let lists = places.iter().map(|&at| {
        let Op::Expand { mut src, .. } = f.code[at].op else { return None };
        for i in f.code[first..at].iter().rev() {
            match i.op {
                Op::Copy { dst, src: from } if dst == src => src = from,
                ref op if op.writes(src) => return None,
                _ => {}
            }
        }
        (!f.code[first..pc].iter().any(|i| i.op.writes(src))).then_some(src)
    }).collect::<Option<Vec<Reg>>>()?;
    let known = expected.get(&(id, pc)).copied().filter(|_| direct).and_then(|g| Some((g, taken(m, g, parts, receiver)?)));
    Some((first, Site { call: pc, lists, known }))
}

/// How many arguments `g` gets out of the list that ends `parts`, when it cannot tell that there were others.
fn taken(m: &Module, g: FuncId, parts: &[Part], receiver: bool) -> Option<usize> {
    let g = &m.functions[g];
    let t = &g.traits;
    if t.variadic || t.marks_missing || t.collects_named || t.elsewhere || g.only_named != 0 || t.method && !receiver
        || g.code.iter().any(|i| matches!(i.op, Op::ArgCount { .. })) { return None; }
    let (Part::All(_), ones) = parts.split_last()? else { return None };
    if !ones.iter().all(|p| matches!(p, Part::One(_))) { return None; }
    let count = g.params.checked_sub(usize::from(t.method) + ones.len())?;
    (count <= MOST_TAKEN).then_some(count)
}

fn with(m: &Module, f: &Function, found: &BTreeMap<usize, Site>) -> Option<Function> {
    let free = f.regs;
    let mut out = Splice::default();
    let mut places = Vec::with_capacity(f.code.len() + 1);
    let mut ends: BTreeMap<usize, usize> = BTreeMap::new();
    for (pc, i) in f.code.iter().enumerate() {
        if let Some(done) = ends.remove(&pc) { out.bind(done); }
        places.push(out.code.len());
        if let Some(site) = found.get(&pc) {
            let done = out.label();
            ends.insert(site.call + 1, done);
            site.write(&mut out, f, m.rules_at(f, site.call), pc, free, done);
        }
        out.code.push(i.clone());
    }
    places.push(out.code.len());
    let mut f = f.clone();
    f.regs += FREE + found.values().filter_map(|s| s.known).map(|(_, count)| count).max().unwrap_or(0);
    out.finish(&mut f, &places)?;
    Some(f)
}

impl Site {
    /// The call that needs no copies, before the first [`Op::Expand`] at `first`. The registers from `free` are free,
    /// and `done` is what follows the call.
    fn write(&self, out: &mut Splice, f: &Function, rules: Rules, first: usize, free: Reg, done: usize) {
        let call = &f.code[self.call];
        let inst = |op: Op| Inst { op, at: call.at, rules: call.rules };
        let (usual, whole) = (out.label(), out.label());
        for &src in &self.lists {
            out.code.push(inst(Op::StepsPlainly { dst: free, src }));
            out.branch(inst(Op::Branch { test: free, when: false, to: 0 }), usual);
        }
        let mut lists = self.lists.iter();
        let mut in_place = |parts: &[Part]| -> Vec<Part> {
            parts.iter().map(|p| if let Part::All(_) = p { lists.next().map_or(*p, |&r| Part::All(r)) } else { *p }).collect()
        };
        let op = match &call.op {
            Op::CallList { dst, callee, receiver, parts, names } => Op::CallList { dst: *dst, callee: *callee, receiver: *receiver, parts: in_place(parts), names: *names },
            Op::ConstructList { dst, class, parts } => Op::ConstructList { dst: *dst, class: *class, parts: in_place(parts) },
            _ => unreachable!("another operation than was found"),
        };
        out.code.extend(f.code[first..self.call].iter().filter(|i| !matches!(i.op, Op::Expand { .. })).cloned());
        if let (Some((g, count)), Some(&list)) = (self.known, self.lists.last()) {
            let (length, wanted, taken) = (free, free + 1, free + FREE);
            let (callee, args) = direct(&op, (taken..taken + count).collect());
            out.code.push(inst(Op::IsClosure { dst: free, src: callee, function: g }));
            out.branch(inst(Op::Branch { test: free, when: false, to: 0 }), whole);
            if rules.has(Rules::CHECKED_ARITY) {
                let value = if rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(count as f64) } else { Const::Int(count as i64) };
                out.code.extend([Op::Length { dst: length, src: list }, Op::Const { dst: wanted, value }].map(inst));
                out.branch(inst(Op::BranchCompare { op: Compare::Eq, lhs: length, rhs: wanted, when: false, to: 0 }), whole);
            }
            if count > 0 { out.code.push(inst(Op::Unpack { first: taken, count, src: list, how: Spread::Pad })); }
            out.code.push(inst(args));
            if count > 0 { out.code.push(inst(Op::Clear { first: taken, count })); }
            out.branch(inst(Op::Jump { to: 0 }), done);
        }
        out.bind(whole);
        out.code.push(inst(op));
        out.branch(inst(Op::Jump { to: 0 }), done);
        out.bind(usual);
    }
}

/// What `op` calls, and the same call with the values in `taken` in the place of the list that ends its arguments.
fn direct(op: &Op, taken: Vec<Reg>) -> (Reg, Op) {
    let all = |parts: &[Part]| -> Vec<Reg> { parts.iter().filter_map(|p| if let Part::One(r) = p { Some(*r) } else { None }).chain(taken.iter().copied()).collect() };
    match op {
        Op::CallList { dst, callee, receiver, parts, .. } => (*callee, Op::Call { callee: *callee, receiver: *receiver, args: Args::from(all(parts)), results: Results::one(*dst) }),
        Op::ConstructList { dst, class, parts } => (*class, Op::Construct { dst: *dst, class: *class, args: all(parts) }),
        _ => unreachable!("another operation than was found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::aot_abi::dynamic as abi;
    use crate::ir::Builder;

    /// A function that calls the one in its first parameter in a loop, with the arguments that `parts` gives.
    fn calls(between: impl FnOnce(&mut Builder, Reg), parts: impl FnOnce(Reg, Reg) -> Vec<Part>) -> Function {
        let mut b = Builder::new("calls", 3);
        let [list, out, more] = [b.reg(), b.reg(), b.reg()];
        let again = b.label();
        b.bind(again);
        b.emit(Op::Expand { dst: list, src: 1 });
        between(&mut b, more);
        b.emit(Op::CallList { dst: out, callee: 0, receiver: None, parts: parts(list, more), names: None });
        b.branch(out, true, again);
        b.ret([out]);
        b.finish().unwrap()
    }

    fn written(f: Function) -> Vec<Op> {
        let mut m = Module::default();
        m.functions = vec![f];
        module(&mut m);
        m.functions.remove(0).code.into_iter().map(|i| i.op).collect()
    }

    fn reads_in_place(code: &[Op]) -> bool { code.iter().any(|op| matches!(op, Op::CallList { parts, .. } if parts.contains(&Part::All(1)))) }

    #[test]
    fn a_plain_list_is_read_where_it_is() {
        let code = written(calls(|_, _| {}, |list, _| vec![Part::One(2), Part::All(list)]));
        assert!(reads_in_place(&code) && code.iter().any(|op| matches!(op, Op::Expand { .. })), "{code:?}");
        assert!(code.iter().any(|op| matches!(op, Op::StepsPlainly { src: 1, .. })));
        let code = written(calls(|b, r| b.copy(r, 2), |list, more| vec![Part::All(list), Part::One(more)]));
        assert!(reads_in_place(&code), "{code:?}");
    }

    #[test]
    fn a_list_that_can_change_before_the_call_is_copied() {
        let runs = |b: &mut Builder, r: Reg| { b.emit(Op::Call { callee: 2, receiver: None, args: Args::none(), results: Results::one(r) }); };
        assert!(!reads_in_place(&written(calls(runs, |list, more| vec![Part::All(list), Part::One(more)]))));
        let other = |b: &mut Builder, _: Reg| b.emit(Op::New { dst: 1, kind: abi::LIST, items: vec![] });
        assert!(!reads_in_place(&written(calls(other, |list, _| vec![Part::All(list)]))));
    }
}
