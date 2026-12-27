//! A copy made for a single call site knows how many arguments the
//! caller forwarded. Keep the list call for every other initializer.
use super::{Args, BTreeMap, Const, FuncId, Function, Intrinsic, Module, Op, Reg, Results, Sequence, Straight, FREE};
use crate::ir::{successors, Compare};

#[derive(Clone)]
pub(super) struct Forward {
    pub pc: usize,
    pub count: usize,
    class: Reg,
    member: Const,
    method: FuncId,
}

/// Initialize keeps the receiver when the result is nil. ConstructorCall
/// gives the actual result, even if it is a primitive. Only substitute for
/// a checked method whose normal returns all give nil.
fn no_result(g: &Function) -> bool {
    let straight = Straight::of(g);
    g.code.iter().enumerate().all(|(pc, i)| match &i.op {
        Op::Return { values } => !values.open && values.regs.first().is_none_or(|&r|
            straight.origin(g, pc, r).is_some_and(|(at, _)| matches!(g.code[at].op, Op::Const { value: Const::Nil, .. }))),
        Op::NewTarget { .. } | Op::TailCall { .. } => false,
        _ => true,
    })
}

#[derive(Clone, PartialEq)]
enum Source {
    Rest, Nil, Test, Name(Const), Parent, Own(Reg, Const),
}

/// Follow all paths to the call. Nothing can expose or mutate the
/// list, run user code between the own read and call, or overwrite the
/// parent register. A path with a nil callee will fail IsClosure.
fn inputs(f: &Function, pc: usize, callee: Reg, list: Reg) -> Option<(Reg, Const)> {
    if f.frame_handler.is_some() || f.code.iter().enumerate().any(|(at, i)|
        matches!(i.op, Op::Enter { .. }) || i.op.target().is_some_and(|to| to <= at)) { return None; }
    let mut work = vec![(0, BTreeMap::<Reg, Source>::new())];
    let mut found = None;
    let mut fuel = 256usize;
    while let Some((at, mut regs)) = work.pop() {
        fuel = fuel.checked_sub(1)?;
        if at == pc {
            if matches!(regs.get(&callee), Some(Source::Nil)) { continue; }
            let Source::Own(class, key) = regs.get(&callee)? else { return None };
            if regs.get(&list) != Some(&Source::Rest) { return None; }
            let pair = (*class, key.clone());
            if found.as_ref().is_some_and(|old| old != &pair) { return None; }
            found = Some(pair);
            continue;
        }
        let op = &f.code.get(at)?.op;
        let own = |args: &[Reg]| {
            let &[on, key] = args else { return None };
            let Source::Name(k) = regs.get(&key)? else { return None };
            (regs.get(&on) == Some(&Source::Parent)).then(|| Source::Own(on, k.clone()))
        };
        let set = match op {
            Op::RestList { dst, tuple: false } => Some((*dst, Source::Rest)),
            Op::Const { dst, value: Const::Nil } => Some((*dst, Source::Nil)),
            Op::Const { dst, value: Const::Bool(_) } => Some((*dst, Source::Test)),
            Op::Const { dst, value: c @ Const::Text(_) } => Some((*dst, Source::Name(c.clone()))),
            Op::Copy { dst, src } => regs.get(src).cloned().map(|v| (*dst, v)),
            Op::GetPrototype { dst, src } if !matches!(regs.get(src), Some(Source::Rest))
                && !regs.values().any(|v| matches!(v, Source::Own(..))) => Some((*dst, Source::Parent)),
            Op::Library { dst, id: Intrinsic::GetOwn, args } => Some((*dst, own(args)?)),
            Op::Library { dst, id: Intrinsic::HasOwn, args } => { own(args)?; Some((*dst, Source::Test)) }
            Op::Compare { dst, op: Compare::Same, .. } => Some((*dst, Source::Test)),
            Op::Nop | Op::Const { .. } | Op::GetCapture { .. } | Op::NewTarget { .. }
            | Op::BranchNil { .. } | Op::Jump { .. } => None,
            Op::Branch { test, .. } if regs.get(test) == Some(&Source::Test) => None,
            _ => return None,
        };
        op.visit(&mut |r, w| if w {
            regs.remove(&r);
            regs.retain(|_, v| !matches!(v, Source::Own(on, _) if *on == r));
        });
        if let Some((r, v)) = set {
            if matches!(v, Source::Own(on, _) if on == r) { return None; }
            regs.insert(r, v);
        }
        for to in successors(at, op).filter(|&to| to <= pc) { work.push((to, regs.clone())); }
    }
    found
}

pub(super) fn plan(m: &Module, id: FuncId, count: usize, expected: &BTreeMap<(FuncId, usize), FuncId>) -> Option<Forward> {
    let f = &m.functions[id];
    let t = &f.traits;
    if !t.method || !t.variadic || t.generator || t.asynchronous || t.promise || t.elsewhere || t.collects_named
        || t.traced || count > 16 { return None; }
    let (pc, args) = f.code.iter().enumerate().find_map(|(pc, i)| match &i.op {
        Op::Library { id: Intrinsic::ConstructorCall, args, .. } => Some((pc, args)),
        _ => None,
    })?;
    let rules = m.rules_at(f, pc);
    if rules.has(super::Rules::FIELD_ROLES) || rules.has(super::Rules::CHECKED_ARITY) || rules.has(super::Rules::TRACE_FRAMES)
        || (0..pc).any(|at| m.rules_at(f, at) != rules) { return None; }
    let &[callee, _, list, _] = args.as_slice() else { return None };
    let method = *expected.get(&(id, pc))?;
    let g = &m.functions[method];
    let t = &g.traits;
    if !t.method || t.generator || t.asynchronous || t.promise || t.elsewhere || t.variadic || t.traced || t.collects_named
        || g.code.len() > super::MOST_CALLED || !no_result(g) { return None; }
    let (class, member) = inputs(f, pc, callee, list)?;
    Some(Forward { pc, class, member, count, method })
}

impl Forward {
    pub(super) fn write(&self, s: &mut Sequence, t: Reg, dst: Reg, operands: &[Reg], usual: usize, over: usize) {
        let (callee, object, target) = (operands[0], operands[1], operands[3]);
        let (test, init, tmp, first) = (t, t + 1, t + 2, t + FREE);
        let args: Vec<_> = (first..first + self.count).collect();
        let cold = s.label();
        s.op(Op::IsClosure { dst: test, src: callee, function: self.method });
        s.branch(Op::Branch { test, when: false, to: 0 }, usual);
        if self.count != 0 { s.op(Op::Varargs { results: Results::To { first, count: self.count } }); }
        s.op(Op::FindInitializer { dst: init, class: self.class, member: self.member.clone() });
        s.branch(Op::BranchNil { test: init, when: true, empty: false, to: 0 }, cold);
        s.op(Op::Call { callee: init, receiver: Some(object), args: Args::from(args.clone()), results: Results::one(dst) });
        s.op(Op::Clear { first: t, count: FREE + self.count });
        s.jump(over);
        // Teach the same own lookup and parent relationship as a direct
        // initializer. A decline has not run any part of the call.
        s.bind(cold);
        s.op(Op::Copy { dst: tmp, src: object });
        s.op(Op::Initialize { ran: test, class: self.class, member: self.member.clone(), object: tmp, target, args });
        s.op(Op::Clear { first: t + 1, count: FREE - 1 + self.count });
        s.branch(Op::Branch { test, when: false, to: 0 }, usual);
        s.op(Op::Const { dst, value: Const::Nil });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Builder, Flow};

    fn example() -> Module {
        let mut b = Builder::new("forward", 1);
        b.function().traits.method = true;
        b.function().traits.variadic = true;
        b.function().captures = 1;
        let (home, list, target, class) = (b.reg(), b.reg(), b.reg(), b.reg());
        let (key, init, test, result) = (b.reg(), b.reg(), b.reg(), b.reg());
        let (looked, other) = (b.label(), b.label());
        b.emit(Op::RestList { dst: list, tuple: false });
        b.emit(Op::NewTarget { dst: target });
        b.emit(Op::GetCapture { dst: home, index: 0 });
        b.emit(Op::GetPrototype { dst: class, src: home });
        b.constant(key, "init");
        b.constant(init, Const::Nil);
        b.emit(Op::library(test, Intrinsic::HasOwn, [class, key]));
        b.branch(test, false, looked);
        b.emit(Op::library(init, Intrinsic::GetOwn, [class, key]));
        b.bind(looked);
        b.branch_nil(init, true, other);
        b.emit(Op::library(result, Intrinsic::ConstructorCall, [init, 0, list, target]));
        b.ret([result]);
        b.bind(other);
        b.ret([0]);
        let mut p = Builder::new("parent", 3);
        p.function().traits.method = true;
        p.set_field(0, "a", 1);
        p.set_field(0, "b", 2);
        p.constant(1, Const::Nil);
        p.ret([1]);
        Module { functions: vec![b.finish().unwrap(), p.finish().unwrap()], ..Module::default() }
    }

    #[test]
    fn a_forwarding_copy_passes_the_extras_only_to_the_checked_method() {
        let m = example();
        let plan = plan(&m, 0, 2, &BTreeMap::from([((0, 10), 1)])).unwrap();
        assert_eq!((plan.class, plan.member.clone()), (4, Const::text("init")));
        let mut f = super::super::told(&m.functions[0]);
        let first = f.regs;
        f.regs += FREE + plan.count;
        let change = super::super::Change::Forward(plan);
        super::super::replace_with(&mut f, |pc, op, out| {
            if pc == 10 { change.write(first, true, op).finish(out) }
            else { out.push(op); vec![] }
        });
        Flow::of(&f).unwrap();
        let extras = vec![first + FREE, first + FREE + 1];
        assert!(f.code.iter().any(|i| matches!(i.op, Op::IsClosure { src: 6, function: 1, .. })));
        assert!(f.code.iter().any(|i| matches!(&i.op, Op::Call { args, .. } if args.regs == extras)));
        assert!(f.code.iter().any(|i| matches!(&i.op, Op::Initialize { args, .. } if *args == extras)));
        assert!(f.code.iter().any(|i| matches!(i.op, Op::Library { id: Intrinsic::ConstructorCall, .. })));
    }

    #[test]
    fn a_replacement_a_changed_parent_or_an_exposed_list_keeps_the_call() {
        let eligible = |m: &Module| plan(m, 0, 2, &BTreeMap::from([((0, 10), 1)])).is_some();
        let mut m = example();
        m.functions[1].code[2].op = Op::Copy { dst: 1, src: 2 };
        assert!(!eligible(&m));
        let mut m = example();
        m.functions[0].code[9].op = Op::Copy { dst: 4, src: 1 };
        assert!(!eligible(&m));
        m.functions[0].code[9].op = Op::SetGlobal { name: Const::text("args"), src: 2 };
        assert!(!eligible(&m));
    }
}
