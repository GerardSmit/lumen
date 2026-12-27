//! Calls that take arguments out of lists ([`Op::CallList`], [`Op::ConstructList`], [`Op::InitializeList`]) without a
//! copy of a plain list: the call reads it where it is, or, when the function is known, its elements become ordinary
//! arguments of an ordinary call, which later passes know as well as any other. A new list ([`Op::NewList`]) gets its
//! values straight from the plain ones too.
//!
//! One test per list tells whether it is a plain one ([`Op::StepsPlainly`]). What was written stays as the other way.
use super::together;
use crate::aot_abi::{dynamic as abi, ONE_BASED};
use crate::ir::bodies::Splice;
use crate::ir::live::{entered, Ends};
use crate::ir::specialize::looped;
use crate::ir::splice::{replace_with, taken_apart, Sequence};
use crate::ir::{expect, infer, natives, opt, Args, Compare, Const, FuncId, Function, Hook, Inst, Module, Op, Part, Reg, Results, Rules, Spread, Type};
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
/// Elements that are read one by one where a list is taken apart.
const MOST_READ: usize = 4;
/// Registers that a call needs, besides those for the arguments out of a list.
const FREE: usize = 3;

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

/// Let an [`Op::Unpack`] ask first whether it takes a plain list apart. One that the function made and that nothing else
/// sees then need not be there. Of any other the elements are read one by one when it has that many, so that what
/// is known of reads holds for them: the list is only looked at, and numbers get into machine registers.
pub(crate) fn unpacked(m: &mut Module) {
    if !m.library.hooks.iter().any(|(h, _)| *h == Hook::Iterate) { return; }
    for id in 0..m.functions.len() {
        let f = &m.functions[id];
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
        if !f.code.iter().any(|i| matches!(i.op, Op::Unpack { how: Spread::Pad, .. })) { continue; }
        let made = made(f);
        let inside = looped(f);
        let once = f.code.len() > MOST_OUTSIDE || m.init.contains(&id);
        // A step over entries does not make the pair that is taken apart right behind it.
        let (ends, entered) = (Ends::of(f), entered(f));
        let steps: BTreeSet<usize> = (0..f.code.len()).filter_map(|pc| taken_apart(f, m, &ends, &entered, pc)).collect();
        let found: BTreeMap<usize, Rules> = (0..f.code.len()).filter_map(|pc| {
            let rules = m.rules_at(f, pc);
            let Op::Unpack { first, count, src, how: Spread::Pad } = f.code[pc].op else { return None };
            let read = (1..=MOST_READ).contains(&count) && !(first..first + count).contains(&src) && !steps.contains(&pc);
            (count <= MOST_TAKEN && (read || made.contains(&src)) && (!once || inside[pc])
                && rules.has(Rules::PROTOTYPE_FIELD) && !rules.has(Rules::ITERATES_PAIRS)).then_some((pc, rules))
        }).collect();
        if found.is_empty() { continue; }
        let f = &mut m.functions[id];
        let test = f.regs;
        let (length, key) = (test + 1, test + 2);
        f.regs += 3;
        replace_with(f, |pc, op, out| {
            let mut s = Sequence::default();
            match op {
                Op::Unpack { first, count, src, .. } if found.contains_key(&pc) => {
                    let (usual, over) = (s.label(), s.label());
                    s.op(Op::StepsPlainly { dst: test, src });
                    s.branch(Op::Branch { test, when: false, to: 0 }, usual);
                    if made.contains(&src) {
                        s.op(Op::Unpack { first, count, src, how: Spread::Items });
                    } else {
                        let rules = found[&pc];
                        let number = |n: usize| if rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(n as f64) } else { Const::Int(n as i64) };
                        s.op(Op::Length { dst: length, src });
                        s.op(Op::Const { dst: key, value: number(count) });
                        s.branch(Op::BranchCompare { op: Compare::Lt, lhs: length, rhs: key, when: true, to: 0 }, usual);
                        for n in 0..count {
                            s.op(Op::Const { dst: key, value: number(n + usize::from(rules.index() == ONE_BASED)) });
                            s.op(Op::GetIndex { dst: first + n, on: src, key });
                        }
                    }
                    s.jump(over);
                    s.bind(usual);
                    s.op(op);
                    s.bind(over);
                }
                op => s.op(op),
            }
            s.finish(out)
        });
    }
}

/// The registers that can hold a list from an [`Op::New`] of the function.
fn made(f: &Function) -> BTreeSet<Reg> {
    let mut out: BTreeSet<Reg> = f.code.iter().filter_map(|i| if let Op::New { dst, kind: abi::LIST, .. } = i.op { Some(dst) } else { None }).collect();
    if out.is_empty() { return out; }
    loop {
        let before = out.len();
        for i in &f.code { if let Op::Copy { dst, src } = i.op { if out.contains(&src) { out.insert(dst); } } }
        if out.len() == before { return out; }
    }
}

/// The call at `pc`, with the place of the first [`Op::Expand`] for it.
fn site(m: &Module, id: FuncId, pc: usize, entered: &BTreeSet<usize>, types: &infer::Types, expected: &BTreeMap<(FuncId, usize), FuncId>) -> Option<(usize, Site)> {
    let f = &m.functions[id];
    let (parts, receiver, direct) = match &f.code[pc].op {
        Op::CallList { parts, receiver, names, .. } => (parts, receiver.is_some(), names.is_none()),
        Op::NewList { parts, .. } => (parts, false, false),
        Op::ConstructList { parts, .. } | Op::InitializeList { parts, .. } => (parts, true, m.rules_at(f, pc).has(Rules::PROTOTYPE_FIELD)),
        _ => return None,
    };
    let initializes = matches!(f.code[pc].op, Op::InitializeList { .. });
    if !parts.iter().any(|p| matches!(p, Part::All(_))) { return None; }
    let places = together(f, pc, parts, entered)?;
    let first = places[0];
    if pc - first > MOST_BETWEEN || entered.range(first + 1..=pc).next().is_some() { return None; }
    // What stands between the lists and the call runs no code that could change them.
    let between = |at: usize| match &f.code[at].op {
        Op::Expand { .. } => places.contains(&at),
        // The way of a branch past the call starts at the lists again.
        &Op::BranchNil { to, .. } => to > pc,
        &Op::Branch { test, to, .. } => to > pc && types.get(at, test) == Type::Bool,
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
    if initializes && known.is_none() { return None; }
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
            Op::NewList { dst, parts } => Op::NewList { dst: *dst, parts: in_place(parts) },
            op @ Op::InitializeList { .. } => op.clone(),
            _ => unreachable!("another operation than was found"),
        };
        for i in f.code[first..self.call].iter().filter(|i| !matches!(i.op, Op::Expand { .. })) {
            if i.op.target().is_some() { out.branch(i.clone(), usual); } else { out.code.push(i.clone()); }
        }
        if let (Some((g, count)), Some(&list)) = (self.known, self.lists.last()) {
            // The register of the first test has no other use, so that the way past it can be told from others.
            let (test, wanted, taken) = (free + 1, free + 2, free + FREE);
            let (callee, args) = direct(&op, (taken..taken + count).collect());
            let (callee, whole) = match &op {
                // Where that is not what happens, nothing did.
                Op::InitializeList { class, member, .. } => {
                    out.code.push(inst(Op::FindInitializer { dst: wanted, class: *class, member: member.clone() }));
                    (wanted, usual)
                }
                _ => (callee, whole),
            };
            // What a class constructs with is not in sight. All of the arguments are right for any.
            let constructs = matches!(op, Op::ConstructList { .. });
            if !constructs {
                out.code.push(inst(Op::IsClosure { dst: test, src: callee, function: g }));
                out.branch(inst(Op::Branch { test, when: false, to: 0 }), whole);
            }
            if constructs || rules.has(Rules::CHECKED_ARITY) {
                let value = if rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(count as f64) } else { Const::Int(count as i64) };
                out.code.extend([Op::Length { dst: test, src: list }, Op::Const { dst: wanted, value }].map(inst));
                out.branch(inst(Op::BranchCompare { op: Compare::Eq, lhs: test, rhs: wanted, when: false, to: 0 }), whole);
            }
            if count > 0 { out.code.push(inst(Op::Unpack { first: taken, count, src: list, how: Spread::Items })); }
            out.code.push(inst(args));
            if count > 0 { out.code.push(inst(Op::Clear { first: taken, count })); }
            if let Op::InitializeList { ran, .. } = op {
                out.branch(inst(Op::Branch { test: ran, when: true, to: 0 }), done);
                out.bind(whole);
                out.bind(usual);
                return;
            }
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
        Op::InitializeList { ran, class, member, object, target, parts } =>
            (*class, Op::Initialize { ran: *ran, class: *class, member: member.clone(), object: *object, target: *target, args: all(parts) }),
        _ => unreachable!("another operation than was found"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[test]
    fn a_new_list_gets_its_values_from_the_plain_one() {
        let joins = |between: &dyn Fn(&mut Builder)| {
            let mut b = Builder::new("joins", 2);
            let (list, dst) = (b.reg(), b.reg());
            let again = b.label();
            b.bind(again);
            b.emit(Op::Expand { dst: list, src: 0 });
            between(&mut b);
            b.emit(Op::NewList { dst, parts: vec![Part::All(list), Part::One(1)] });
            b.branch(1, true, again);
            b.ret([dst]);
            written(b.finish().unwrap())
        };
        let in_place = |code: &[Op]| code.iter().any(|op| matches!(op, Op::NewList { parts, .. } if parts[..] == [Part::All(0), Part::One(1)]));
        assert!(in_place(&joins(&|_| {})));
        assert!(!in_place(&joins(&|b| b.emit(Op::Append { to: 0, items: Args::from(vec![1]) }))));
    }

    #[test]
    fn a_constructor_gets_all_of_a_list_in_registers() {
        // What a class constructs with is not known here, so the way with registers is for as many as it expects.
        let mut b = Builder::new("takes", 3);
        b.function().traits.method = true;
        b.set_field(0, "sum", 1);
        b.set_field(0, "other", 2);
        b.ret(Args::none());
        let takes = b.finish().unwrap();
        let mut b = Builder::new("makes", 1);
        let (class, init, list, out) = (b.reg(), b.reg(), b.reg(), b.reg());
        let again = b.label();
        b.emit(Op::NewClass { dst: class, name: "C".into(), bases: vec![], members: None });
        b.emit(Op::Closure { dst: init, function: 1, captures: vec![] });
        b.set_field(class, "init", init);
        b.set_global("C", class);
        b.bind(again);
        b.get_global(class, "C");
        b.emit(Op::Expand { dst: list, src: 0 });
        b.emit(Op::ConstructList { dst: out, class, parts: vec![Part::All(list)] });
        b.branch(out, true, again);
        b.ret([out]);
        let mut m = Module { rules: Rules::PROTOTYPE_FIELD, functions: vec![b.finish().unwrap(), takes], ..Module::default() };
        m.library.hooks.push((Hook::Initialize, "init".into()));
        module(&mut m);
        let code: Vec<&Op> = m.functions[0].code.iter().map(|i| &i.op).collect();
        let length = code.iter().any(|op| matches!(op, Op::Length { src: 0, .. }));
        let made = code.iter().any(|op| matches!(op, Op::Construct { args, .. } if args.len() == 2));
        let usual = code.iter().filter(|op| matches!(op, Op::ConstructList { .. })).count();
        assert!(length && made && usual == 2, "{m}");
    }

    /// The program with what `unpacked` makes of a function that takes a list apart, its own or its parameter.
    fn takes_apart(own: bool, sees: impl FnOnce(&mut Builder, Reg)) -> Module {
        let mut b = Builder::new("takes", 1);
        let (list, first) = (b.reg(), b.regs(2));
        if own { b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![0, 0] }); } else { b.copy(list, 0); }
        sees(&mut b, list);
        b.emit(Op::Unpack { first, count: 2, src: list, how: Spread::Pad });
        b.ret([first, first + 1]);
        let mut m = Module { rules: Rules::PROTOTYPE_FIELD, functions: vec![b.finish().unwrap()], ..Module::default() };
        m.library.hooks.push((Hook::Iterate, "steps".into()));
        unpacked(&mut m);
        m
    }

    fn count(m: &Module, wanted: impl Fn(&Op) -> bool) -> usize { m.functions[0].code.iter().filter(|i| wanted(&i.op)).count() }

    #[test]
    fn a_list_that_nobody_else_sees_is_taken_apart_without_it() {
        let asks = |op: &Op| matches!(op, Op::StepsPlainly { .. });
        // Of somebody else's list the elements are read, when it has that many.
        let m = takes_apart(false, |_, _| {});
        let reads = |op: &Op| matches!(op, Op::GetIndex { .. });
        let measures = |op: &Op| matches!(op, Op::Length { .. });
        let usual = |op: &Op| matches!(op, Op::Unpack { how: Spread::Pad, .. });
        assert_eq!((count(&m, asks), count(&m, measures), count(&m, reads), count(&m, usual)), (1, 1, 2, 1), "{m}");
        let made = |op: &Op| matches!(op, Op::New { .. });
        let mut m = takes_apart(true, |_, _| {});
        assert_eq!((count(&m, asks), count(&m, made)), (1, 1));
        crate::ir::scalars::module(&mut m);
        // It is only made for steps that the program changed.
        let at = |wanted: &dyn Fn(&Op) -> bool| m.functions[0].code.iter().position(|i| wanted(&i.op));
        let asked = at(&|op| matches!(op, Op::Intact { steps: true, .. })).unwrap();
        assert!(count(&m, asks) == 0 && at(&made).is_none_or(|at| at > asked), "{m}");
        // Others can give it steps of its own.
        let mut m = takes_apart(true, |b, list| b.set_global("seen", list));
        crate::ir::scalars::module(&mut m);
        assert_eq!((count(&m, asks), count(&m, |op| matches!(op, Op::Intact { .. }))), (1, 0));
    }
}
