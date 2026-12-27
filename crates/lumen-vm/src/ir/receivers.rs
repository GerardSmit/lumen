//! Calls functions straight that are called through a method of their own.
//!
//! [`Intrinsic::CallWithReceiver`] and [`Intrinsic::ApplyWithReceiver`] are methods of functions that call the function
//! with a receiver. Where what a call found under such a name is that method ([`Op::RunsNative`]), the call becomes one
//! of the function itself, which later passes know as well as any other. The arguments in a list are those of a
//! [`Op::CallList`], when the list is one that steps plainly: no iterator is asked for here. The call stays as it was
//! written for anything else.
use super::splice::{replace_with, Sequence, Straight};
use super::{specialize::looped, Const, Function, Intrinsic, Module, Op, Part, Reg, Results, Rules};
use crate::aot_abi::dynamic as abi;
use std::collections::BTreeMap;

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;

pub(crate) fn module(m: &mut Module) {
    let methods: Vec<(&[u8], Intrinsic)> = m.library.methods.iter()
        .filter(|(kind, _, id)| *kind == abi::ON_FUNCTION && id.calls_receiver()).map(|(_, name, id)| (name.as_bytes(), *id)).collect();
    if methods.is_empty() { return; }
    let found: Vec<BTreeMap<usize, Intrinsic>> = m.functions.iter().enumerate().map(|(id, f)| {
        if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { return BTreeMap::new(); }
        let calls: Vec<usize> = (0..f.code.len()).filter(|&pc| matches!(f.code[pc].op, Op::Call { receiver: Some(_), .. } | Op::CallList { receiver: Some(_), .. })).collect();
        if calls.is_empty() { return BTreeMap::new(); }
        // Code that runs once gains nothing.
        let (once, inside, straight) = (m.init.contains(&id), looped(f), Straight::of(f));
        calls.into_iter().filter(|&pc| (!once || inside[pc]) && !m.rules_at(f, pc).has(Rules::FIELD_ROLES))
            .filter_map(|pc| Some((pc, method(f, &straight, pc, &methods)?))).collect()
    }).collect();
    for (f, found) in m.functions.iter_mut().zip(found) {
        if found.is_empty() { continue; }
        let free = f.regs;
        f.regs += 2;
        replace_with(f, |pc, op, out| match found.get(&pc) {
            Some(&id) => write(free, id, op).finish(out),
            None => {
                out.push(op);
                vec![]
            }
        });
    }
}

/// The method that the call at `pc` is written like, when it has a form that [`write`] knows. Only a guess.
fn method(f: &Function, straight: &Straight, pc: usize, methods: &[(&[u8], Intrinsic)]) -> Option<Intrinsic> {
    let (Op::Call { callee, .. } | Op::CallList { callee, .. }) = &f.code[pc].op else { return None };
    let (at, r) = straight.origin(f, pc, *callee)?;
    let Op::GetField { dst, name: Const::Text(name), called: true, .. } = &f.code[at].op else { return None };
    if *dst != r { return None; }
    let id = methods.iter().find(|(known, _)| *known == &name[..])?.1;
    let known = match (&f.code[pc].op, id) {
        (Op::Call { args, .. }, Intrinsic::CallWithReceiver) => !args.open,
        (Op::Call { args, results: Results::To { count: 0 | 1, .. }, .. }, _) => !args.open,
        (Op::CallList { parts, names: None, .. }, Intrinsic::CallWithReceiver) => matches!(parts[..], [Part::One(_), ..]),
        _ => false,
    };
    known.then_some(id)
}

/// The call `op` with the one of the function itself before it. Two registers from `free` are.
fn write(free: Reg, id: Intrinsic, op: Op) -> Sequence {
    let mut s = Sequence::default();
    let (usual, over) = (s.label(), s.label());
    let (test, value) = (free, free + 1);
    let (Op::Call { callee, receiver: Some(on), .. } | Op::CallList { callee, receiver: Some(on), .. }) = op else { unreachable!("another operation than was found") };
    s.op(Op::RunsNative { dst: test, callee, id, on: Some(on) });
    s.branch(Op::Branch { test, when: false, to: 0 }, usual);
    match &op {
        Op::Call { args, results, .. } => match (id, &args.regs[..]) {
            (Intrinsic::ApplyWithReceiver, &[receiver, list, ..]) => {
                s.op(Op::StepsPlainly { dst: test, src: list });
                s.branch(Op::Branch { test, when: false, to: 0 }, usual);
                s.op(Op::Expand { dst: value, src: list });
                let dst = match results { Results::To { first, count: 1 } => *first, _ => value };
                s.op(Op::CallList { dst, callee: on, receiver: Some(receiver), parts: vec![Part::All(value)], names: None });
            }
            (_, all) => {
                let receiver = all.first().copied().unwrap_or_else(|| {
                    s.op(Op::Const { dst: value, value: Const::Nil });
                    value
                });
                let rest = if id == Intrinsic::CallWithReceiver { all.get(1..).unwrap_or_default() } else { &[] };
                s.op(Op::Call { callee: on, receiver: Some(receiver), args: rest.to_vec().into(), results: *results });
            }
        },
        Op::CallList { dst, parts, .. } => {
            let Part::One(receiver) = parts[0] else { unreachable!("another operation than was found") };
            s.op(Op::CallList { dst: *dst, callee: on, receiver: Some(receiver), parts: parts[1..].to_vec(), names: None });
        }
        _ => {}
    }
    s.jump(over);
    s.bind(usual);
    s.op(op);
    s.bind(over);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder};

    /// The operations of a function with four parameters that calls `f.name(args)` with its first one as `f`.
    fn changed(name: &str, once: bool, call: impl FnOnce(Reg, Reg) -> Op) -> Vec<Op> {
        let mut b = Builder::new("f", 4);
        let (callee, out) = (b.reg(), b.reg());
        b.emit(Op::GetField { dst: callee, on: 0, name: Const::text(name), called: true });
        b.emit(call(callee, out));
        b.ret([out]);
        let mut m = Module { rules: Rules::DOUBLE_NUMBERS, functions: vec![b.finish().unwrap()], init: if once { vec![0] } else { vec![] }, ..Module::default() };
        m.library.methods = vec![
            (abi::ON_FUNCTION, "with".into(), Intrinsic::CallWithReceiver),
            (abi::ON_FUNCTION, "spread".into(), Intrinsic::ApplyWithReceiver),
            (abi::ON_LIST, "size".into(), Intrinsic::Length),
        ];
        module(&mut m);
        crate::ir::verify::module(&m).unwrap_or_else(|why| panic!("{why}\n{m}"));
        m.functions.remove(0).code.into_iter().map(|i| i.op).collect()
    }

    fn plain(args: Vec<Reg>) -> impl FnOnce(Reg, Reg) -> Op {
        move |callee, out| Op::Call { callee, receiver: Some(0), args: Args::from(args), results: Results::one(out) }
    }

    /// The function, receiver and arguments of the calls, in order.
    fn calls(ops: &[Op]) -> Vec<(Reg, Option<Reg>, Vec<Reg>)> {
        ops.iter().filter_map(|op| match op {
            Op::Call { callee, receiver, args, .. } => Some((*callee, *receiver, args.regs.clone())),
            _ => None,
        }).collect()
    }

    fn tested(ops: &[Op]) -> usize { ops.iter().filter(|op| matches!(op, Op::RunsNative { .. })).count() }

    #[test]
    fn a_call_with_a_receiver_becomes_one_of_the_function() {
        let ops = changed("with", false, plain(vec![1, 2, 3]));
        assert_eq!(calls(&ops), [(0, Some(1), vec![2, 3]), (4, Some(0), vec![1, 2, 3])]);
        assert_eq!(tested(&ops), 1);
        // Without arguments the receiver is nil.
        let ops = changed("with", false, plain(vec![]));
        let (callee, receiver, args) = calls(&ops).remove(0);
        assert!(callee == 0 && args.is_empty());
        assert!(ops.iter().any(|op| matches!(op, Op::Const { dst, value: Const::Nil } if Some(*dst) == receiver)), "{ops:?}");
    }

    #[test]
    fn the_list_of_a_call_becomes_its_parts() {
        let ops = changed("spread", false, plain(vec![1, 2]));
        let list = ops.iter().find_map(|op| match op { Op::Expand { dst, src: 2 } => Some(*dst), _ => None }).unwrap();
        assert!(ops.iter().any(|op| matches!(op, Op::StepsPlainly { src: 2, .. })));
        assert!(ops.iter().any(|op| matches!(op, Op::CallList { callee: 0, receiver: Some(1), parts, .. } if matches!(parts[..], [Part::All(r)] if r == list))), "{ops:?}");
        assert_eq!(calls(&ops), [(4, Some(0), vec![1, 2])]);
        let ops = changed("with", false, |callee, out| Op::CallList {
            dst: out, callee, receiver: Some(0), parts: vec![Part::One(1), Part::All(2)], names: None,
        });
        assert!(ops.iter().any(|op| matches!(op, Op::CallList { callee: 0, receiver: Some(1), parts, .. } if matches!(parts[..], [Part::All(2)]))), "{ops:?}");
    }

    #[test]
    fn other_calls_stay_as_they_were_written() {
        let kept = |ops: Vec<Op>| tested(&ops) == 0 && ops.len() == 3;
        assert!(kept(changed("size", false, plain(vec![1]))));
        assert!(kept(changed("other", false, plain(vec![1]))));
        // Code that runs once, and a receiver that is somewhere in a list.
        assert!(kept(changed("with", true, plain(vec![1]))));
        assert!(kept(changed("with", false, |callee, out| Op::CallList {
            dst: out, callee, receiver: Some(0), parts: vec![Part::All(2)], names: None,
        })));
    }
}
