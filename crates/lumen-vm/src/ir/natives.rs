//! Runs library functions in place where they are only guessed.
//!
//! `ir/resolve.rs` needs a proof that nothing changed the library. One object that a program gets hold of, such as the
//! namespace itself behind a field of some other object, ends that for all its names. A call that is written like one of
//! a library function then tests what it found ([`Op::RunsNative`]) and does the operation itself. The call stays for
//! anything else.
use super::resolve::{operation, stands_alone};
use super::splice::{replace_with, Sequence, Straight};
use super::{specialize::looped, Const, Function, Global, Intrinsic, Module, Op, Reg, Results, Rules, Type};
use std::collections::BTreeMap;

/// Functions of more instructions, and those with more registers, keep their calls.
const MOST_CODE: usize = 20_000;
const MOST_REGS: usize = 8_000;

/// The functions in namespaces: by name, the namespace and what it is there.
struct Names<'m>(BTreeMap<&'m [u8], Vec<(&'m str, Intrinsic)>>);

impl<'m> Names<'m> {
    fn of(globals: &'m [(String, Global)]) -> Self {
        let mut out: BTreeMap<&[u8], Vec<(&str, Intrinsic)>> = BTreeMap::new();
        for (space, global) in globals {
            let (Global::Library(fields) | Global::Callable { fields, .. }) = global else { continue };
            for (name, field) in fields {
                if let Global::Value(Const::Native(id)) = field { out.entry(name.as_bytes()).or_default().push((space, *id)); }
            }
        }
        Self(out)
    }

    /// The library function that the call at `pc` is written like. Only a guess.
    fn called(&self, f: &Function, straight: &Straight, pc: usize) -> Option<Intrinsic> {
        let Op::Call { callee, args, results: Results::To { count: 0 | 1, .. }, .. } = &f.code[pc].op else { return None };
        if args.open { return None; }
        let (at, r) = straight.origin(f, pc, *callee)?;
        let Op::GetField { dst, on, name: Const::Text(name), .. } = &f.code[at].op else { return None };
        if *dst != r { return None; }
        let named = self.0.get(&name[..])?;
        let space = straight.origin(f, at, *on).and_then(|(at, _)| match &f.code[at].op {
            Op::GetGlobal { name: Const::Text(name), .. } => Some(name),
            _ => None,
        });
        let id = match (space, &named[..]) {
            (Some(space), all) => all.iter().find(|(s, _)| s.as_bytes() == &space[..])?.1,
            // Out of a variable, where only one namespace has the name.
            (None, &[(_, id)]) => id,
            _ => return None,
        };
        stands_alone(id, args.regs.len()).then_some(id)
    }
}

pub(crate) fn module(m: &mut Module) {
    let globals = std::mem::take(&mut m.library.globals);
    let names = Names::of(&globals);
    if !names.0.is_empty() {
        for id in 0..m.functions.len() {
            let f = &m.functions[id];
            if f.traits.elsewhere || f.code.len() > MOST_CODE || f.regs > MOST_REGS { continue; }
            // Code that runs once gains nothing.
            let (once, inside, straight) = (m.init.contains(&id), looped(f), Straight::of(f));
            let found: BTreeMap<usize, (Intrinsic, Rules)> = (0..f.code.len()).filter(|&pc| !once || inside[pc]).filter_map(|pc| {
                let rules = m.rules_at(f, pc);
                // Elsewhere a lookup decides what a function gets.
                if rules.has(Rules::FIELD_ROLES) { return None; }
                Some((pc, (names.called(f, &straight, pc)?, rules)))
            }).collect();
            if found.is_empty() { continue; }
            let f = &mut m.functions[id];
            let free = f.regs;
            f.regs += 2;
            replace_with(f, |pc, op, out| match found.get(&pc) {
                Some(&(id, rules)) => write(free, id, rules, op).finish(out),
                None => {
                    out.push(op);
                    vec![]
                }
            });
        }
    }
    drop(names);
    m.library.globals = globals;
}

/// The call `op` with the operation before it. Two registers from `free` are.
fn write(free: Reg, id: Intrinsic, rules: Rules, op: Op) -> Sequence {
    let mut s = Sequence::default();
    let Op::Call { callee, args, results: Results::To { first, count }, .. } = &op else { unreachable!("another operation than was found") };
    let (test, unused) = (free, free + 1);
    let (usual, over) = (s.label(), s.label());
    s.op(Op::RunsNative { dst: test, callee: *callee, id, on: None });
    s.branch(Op::Branch { test, when: false, to: 0 }, usual);
    s.op(operation(if *count == 0 { unused } else { *first }, id, args.regs.clone(), rules, &|_| Type::Any));
    s.jump(over);
    s.bind(usual);
    s.op(op.clone());
    s.bind(over);
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder};

    fn changed(inside: bool, code: impl FnOnce(&mut Builder)) -> Vec<Op> {
        let mut b = Builder::new("f", 1);
        code(&mut b);
        let mut m = Module { rules: Rules::DOUBLE_NUMBERS, functions: vec![b.finish().unwrap()], init: if inside { vec![] } else { vec![0] }, ..Module::default() };
        let native = |name: &str, id| (name.to_string(), Global::Value(Const::Native(id)));
        m.library.globals = vec![
            ("math".into(), Global::Library(vec![native("floor", Intrinsic::Floor), native("same", Intrinsic::Floor)])),
            ("number".into(), Global::Callable {
                call: Intrinsic::NumberOf, construct: None,
                fields: vec![native("whole", Intrinsic::IsInteger), native("same", Intrinsic::Ceil), native("sorted", Intrinsic::ListSorted)],
            }),
        ];
        module(&mut m);
        crate::ir::verify::module(&m).unwrap_or_else(|why| panic!("{why}\n{m}"));
        assert_eq!(m.library.globals.len(), 2);
        m.functions.remove(0).code.into_iter().map(|i| i.op).collect()
    }

    fn call(b: &mut Builder, space: Option<&str>, name: &str) {
        let (on, f, out) = (b.reg(), b.reg(), b.reg());
        match space { Some(space) => b.get_global(on, space), None => b.copy(on, 0) }
        b.emit(Op::GetField { dst: f, on, name: Const::text(name), called: true });
        b.emit(Op::Call { callee: f, receiver: Some(on), args: Args::one(0), results: Results::one(out) });
        b.ret([out]);
    }

    fn runs(ops: &[Op]) -> Option<Intrinsic> {
        let at = ops.iter().position(|op| matches!(op, Op::RunsNative { on: None, .. }))?;
        let Op::RunsNative { id, .. } = ops[at] else { return None };
        // Anything else that was found is still called.
        assert!(matches!(ops[at + 1], Op::Branch { when: false, .. }) && ops.iter().any(|op| matches!(op, Op::Call { .. })));
        assert!(ops.iter().any(|op| matches!(op, Op::Library { id: run, args, .. } if *run == id && args == &[0])), "{ops:?}");
        Some(id)
    }

    #[test]
    fn a_call_that_is_written_like_a_library_function_tests_for_it() {
        assert_eq!(runs(&changed(true, |b| call(b, Some("number"), "whole"))), Some(Intrinsic::IsInteger));
        assert_eq!(runs(&changed(true, |b| call(b, Some("number"), "same"))), Some(Intrinsic::Ceil));
        assert_eq!(runs(&changed(true, |b| call(b, Some("math"), "same"))), Some(Intrinsic::Floor));
        // From a variable the name alone has to tell.
        assert_eq!(runs(&changed(true, |b| call(b, None, "whole"))), Some(Intrinsic::IsInteger));
        assert_eq!(runs(&changed(true, |b| call(b, None, "same"))), None);
    }

    #[test]
    fn other_names_functions_that_need_a_call_and_code_that_runs_once_keep_their_calls() {
        assert_eq!(runs(&changed(true, |b| call(b, Some("math"), "whole"))), None);
        assert_eq!(runs(&changed(true, |b| call(b, Some("other"), "floor"))), None);
        assert_eq!(runs(&changed(true, |b| call(b, Some("number"), "sorted"))), None);
        assert_eq!(runs(&changed(false, |b| call(b, Some("number"), "whole"))), None);
    }
}
