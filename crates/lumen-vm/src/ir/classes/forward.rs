//! A copy made for a single call site knows how many arguments the
//! caller handed on. The list call stays for every other initializer.
use super::{Expected, FuncId, Function, Module, Op, Part, Reg, Rules, With};
use crate::ir::successors;
use std::collections::BTreeSet;

#[derive(Clone)]
pub(super) struct Forward {
    pub pc: usize,
    pub count: usize,
    pub method: FuncId,
    /// The copy of the method to call where that asks for the class.
    pub told: Option<With>,
}

/// Whether `list` is the list of the extra arguments on all paths to `pc`, and nothing on the way there could look at it
/// or change it.
fn passed(f: &Function, pc: usize, list: Reg) -> bool {
    if f.frame_handler.is_some() || f.code.iter().enumerate().any(|(at, i)|
        matches!(i.op, Op::Enter { .. }) || i.op.target().is_some_and(|to| to <= at)) { return false; }
    let mut work = vec![(0, BTreeSet::<Reg>::new())];
    let mut fuel = 256usize;
    while let Some((at, mut lists)) = work.pop() {
        if fuel == 0 { return false; }
        fuel -= 1;
        if at == pc {
            if !lists.contains(&list) { return false; }
            continue;
        }
        let op = &f.code[at].op;
        let held = match *op {
            Op::RestList { dst, tuple: false } => Some(dst),
            Op::Copy { dst, src } if lists.contains(&src) => Some(dst),
            _ => None,
        };
        // This one only asks how the list would be iterated.
        let asks = matches!(op, Op::StepsPlainly { .. });
        let mut seen = false;
        op.visit(&mut |r, written| if !written { seen |= lists.contains(&r); });
        if seen && held.is_none() && !asks { return false; }
        op.visit(&mut |r, written| if written { lists.remove(&r); });
        lists.extend(held);
        for to in successors(at, op).filter(|&to| to <= pc) { work.push((to, lists.clone())); }
    }
    true
}

/// The call in `id` that hands on the `count` arguments behind the parameters. `from` are the functions around it, and
/// that itself.
pub(super) fn plan(m: &Module, id: FuncId, count: usize, expected: &Expected, from: &mut Vec<FuncId>) -> Option<Forward> {
    let f = &m.functions[id];
    let t = &f.traits;
    if !t.method || !t.variadic || t.generator || t.asynchronous || t.promise || t.elsewhere || t.collects_named
        || t.traced || count > 16 { return None; }
    let (pc, given) = f.code.iter().enumerate().find_map(|(pc, i)| match &i.op {
        Op::InitializeList { parts, .. } => match parts.split_last()? {
            (&Part::All(list), ones) if ones.iter().all(|p| matches!(p, Part::One(_))) && passed(f, pc, list) => Some((pc, ones.len() + count)),
            _ => None,
        },
        _ => None,
    })?;
    let rules = m.rules_at(f, pc);
    if rules.has(Rules::FIELD_ROLES) || rules.has(Rules::CHECKED_ARITY) || rules.has(Rules::TRACE_FRAMES)
        || (0..pc).any(|at| m.rules_at(f, at) != rules) { return None; }
    let method = *expected.get(&(id, pc))?;
    let g = &m.functions[method];
    let t = &g.traits;
    if !t.method || t.generator || t.asynchronous || t.promise || t.elsewhere || t.traced || t.collects_named { return None; }
    let told = if super::asks(g) {
        Some(With::of(m, method, given, expected, from)?)
    } else {
        if t.variadic || g.code.len() > super::MOST_CALLED { return None; }
        None
    };
    Some(Forward { pc, count, method, told })
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::{Change, FREE};
    use crate::ir::{Builder, Capture, Const, Flow};
    use std::collections::BTreeMap;

    /// Where the list is handed on.
    const HANDS: usize = 4;
    const LIST: Reg = 2;
    const TARGET: Reg = 3;

    /// An initializer that hands on what it is given, `more` first when there is one.
    fn example(more: Option<Reg>) -> Module {
        let mut b = Builder::new("forward", 1);
        b.function().traits.method = true;
        b.function().traits.variadic = true;
        b.function().captures = 1;
        let (home, list, target, class, ran) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        assert_eq!((list, target), (LIST, TARGET));
        let other = b.label();
        b.emit(Op::RestList { dst: list, tuple: false });
        b.emit(Op::NewTarget { dst: target });
        b.emit(Op::GetCapture { dst: home, index: 0 });
        b.emit(Op::GetPrototype { dst: class, src: home });
        let parts = more.map(Part::One).into_iter().chain([Part::All(list)]).collect();
        b.emit(Op::InitializeList { ran, class, member: Const::text("init"), object: 0, target, parts });
        b.branch(ran, false, other);
        b.ret([0]);
        b.bind(other);
        b.ret([ran]);
        let mut p = Builder::new("parent", 3);
        p.function().traits.method = true;
        p.set_field(0, "a", 1);
        p.set_field(0, "b", 2);
        p.constant(1, Const::Nil);
        p.ret([1]);
        Module { functions: vec![b.finish().unwrap(), p.finish().unwrap()], ..Module::default() }
    }

    fn planned(m: &Module, count: usize) -> Option<Forward> { plan(m, 0, count, &BTreeMap::from([((0, HANDS), 1)]), &mut vec![]) }

    #[test]
    fn a_forwarding_copy_passes_the_extras_only_to_the_checked_method() {
        for (more, count) in [(None, 2), (Some(0), 1)] {
            let m = example(more);
            let change = Change::Forward(planned(&m, count).unwrap());
            let mut f = super::super::told(&m.functions[0]);
            let first = f.regs;
            f.regs += change.registers();
            super::super::replace_with(&mut f, |pc, op, out| {
                if pc == HANDS { change.write(first, true, op).finish(out) }
                else { out.push(op); vec![] }
            });
            Flow::of(&f).unwrap();
            let given: Vec<Reg> = more.into_iter().chain((0..count).map(|i| first + FREE + i)).collect();
            let has = |test: &dyn Fn(&Op) -> bool| f.code.iter().any(|i| test(&i.op));
            assert!(has(&|op| matches!(op, Op::FindInitializer { dst, asks: false, .. } if *dst == first)));
            assert!(has(&|op| matches!(op, Op::IsClosure { src, function: 1, .. } if *src == first)));
            assert!(has(&|op| matches!(op, Op::Varargs { results: super::super::Results::To { first: to, count: n } } if (*to, *n) == (first + FREE, count))));
            assert!(has(&|op| matches!(op, Op::Call { args, .. } if args.regs == given)));
            assert!(has(&|op| matches!(op, Op::InitializeList { .. })));
        }
    }

    #[test]
    fn a_method_that_asks_for_the_class_gets_a_copy_that_is_told() {
        let mut m = example(None);
        let mut p = Builder::new("parent", 3);
        p.function().traits.method = true;
        let target = p.reg();
        p.emit(Op::NewTarget { dst: target });
        p.set_field(0, "target", target);
        p.ret([0]);
        m.functions[1] = p.finish().unwrap();
        assert!(planned(&m, 1).is_none(), "it has a parameter more");
        let mut plan = planned(&m, 2).unwrap();
        plan.told.as_mut().unwrap().copy = 2;
        let first = m.functions[0].regs;
        let mut out = vec![];
        Change::Forward(plan).write(first, true, m.functions[0].code[HANDS].op.clone()).finish(&mut out);
        assert!(out.iter().any(|op| matches!(op, Op::FindInitializer { asks: true, .. })));
        let told = out.iter().find_map(|op| match op { Op::Closure { dst, function: 2, captures } => Some((*dst, captures.clone())), _ => None }).unwrap();
        assert_eq!(told.1, [Capture::Reg(TARGET)]);
        assert!(out.iter().any(|op| matches!(op, Op::Call { callee, args, .. } if *callee == told.0 && args.regs == [first + FREE, first + FREE + 1])));
    }

    #[test]
    fn a_list_that_something_sees_or_replaces_keeps_the_call() {
        let mut m = example(None);
        assert!(planned(&m, 2).is_some());
        m.functions[0].code[3].op = Op::StepsPlainly { dst: 1, src: LIST };
        assert!(planned(&m, 2).is_some());
        m.functions[0].code[3].op = Op::SetGlobal { name: Const::text("args"), src: LIST };
        assert!(planned(&m, 2).is_none());
        m.functions[0].code[3].op = Op::Copy { dst: LIST, src: 1 };
        assert!(planned(&m, 2).is_none());
    }
}
