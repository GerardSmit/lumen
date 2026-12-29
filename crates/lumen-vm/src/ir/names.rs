//! Fields that objects only have themselves, under a name made while the program runs (`abi::OWN_NAME`). Code that makes
//! such a name at most once gets a constant for it. The operations on these fields are then those of any other field with
//! a known name, so what is known about shapes serves them, too.
use super::{opt, settled, splice::{replace, Straight}, statics, Const, FuncId, Function, Module, Op, Reg};
use crate::aot_abi::dynamic::{Intrinsic, OWN_NAME};
use std::collections::{BTreeMap, BTreeSet};

pub(crate) fn module(m: &mut Module) -> Result<(), String> {
    let makes = |f: &Function| f.code.iter().any(|i| matches!(i.op, Op::Library { id: Intrinsic::OwnName, .. }));
    if !m.functions.iter().any(makes) { return Ok(()); }
    let mut changed = BTreeSet::new();
    for (n, (id, pc, dst, text)) in named(m).into_iter().enumerate() {
        // The runtime ends its names with a number alone.
        let name = [OWN_NAME, &text, b"\x01c", n.to_string().as_bytes()].concat();
        m.functions[id].code[pc].op = Op::Const { dst, value: Const::Text(name) };
        changed.insert(id);
    }
    if changed.is_empty() { return Ok(()); }
    changed.extend(settled::constants(m));
    for id in changed {
        fields(&mut m.functions[id]);
        opt::function(m, id, true)?;
    }
    Ok(())
}

/// The places that make a name of a known text and run at most once, with that text.
fn named(m: &Module) -> Vec<(FuncId, usize, Reg, Vec<u8>)> {
    let mut out = vec![];
    for (id, again) in statics::once(m, &settled::module(m)) {
        let f = &m.functions[id];
        let straight = Straight::of(f);
        for (pc, i) in f.code.iter().enumerate() {
            let Op::Library { dst, id: Intrinsic::OwnName, args } = &i.op else { continue };
            if again[pc] || args.len() != 1 { continue; }
            if let Some(Const::Text(text)) = constant(f, &straight, pc, args[0]) { out.push((id, pc, *dst, text.clone())); }
        }
    }
    out
}

fn constant<'f>(f: &'f Function, straight: &Straight, pc: usize, r: Reg) -> Option<&'f Const> {
    match &f.code[straight.origin(f, pc, r)?.0].op { Op::Const { value, .. } => Some(value), _ => None }
}

fn fields(f: &mut Function) {
    let straight = Straight::of(f);
    let mut found: BTreeMap<usize, Op> = f.code.iter().enumerate().filter_map(|(pc, i)| {
        let Op::Library { dst, id, args } = &i.op else { return None };
        let (&on, &key) = (args.first()?, args.get(1)?);
        let name = || constant(f, &straight, pc, key).filter(|name| name.is_own_name()).cloned();
        Some((pc, match (id, &args[2..]) {
            (Intrinsic::GetOwn, []) => Op::GetField { dst: *dst, on, name: name()?, called: false },
            (Intrinsic::SetOwn, &[src]) => Op::SetField { on, name: name()?, src },
            (Intrinsic::AddOwn, &[src]) => name().map(|_| Op::Define { on, key, src, enumerable: true })?,
            _ => return None,
        }))
    }).collect();
    if found.is_empty() { return; }
    replace(f, |pc, op, out| match (found.remove(&pc), op) {
        (Some(field @ Op::GetField { .. }), _) => out.push(field),
        (Some(field), Op::Library { dst, .. }) => out.extend([field, Op::Const { dst, value: Const::Nil }]),
        (_, op) => out.push(op),
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Capture, Results};

    /// `main` makes a name, in a loop with `again`, and a closure that uses it for all operations on such fields.
    fn program(again: bool) -> Module {
        let mut main = Builder::new("main", 0);
        let (text, name, cell, user) = (main.reg(), main.reg(), main.reg(), main.reg());
        let head = main.here();
        main.constant(text, Const::text("x"));
        main.emit(Op::library(name, Intrinsic::OwnName, [text]));
        main.emit(Op::NewCell { dst: cell, src: name });
        main.emit(Op::Closure { dst: user, function: 1, captures: vec![Capture::Reg(cell)] });
        main.set_global("user", user);
        if again { main.branch(user, true, head); }
        main.ret([]);
        let mut user = Builder::new("user", 2);
        user.function().captures = 1;
        let (key, old, unused) = (user.reg(), user.reg(), user.reg());
        user.emit(Op::GetCapturedCell { dst: key, index: 0 });
        user.emit(Op::library(unused, Intrinsic::AddOwn, [0, key, 1]));
        user.emit(Op::library(old, Intrinsic::GetOwn, [0, key]));
        user.emit(Op::library(unused, Intrinsic::SetOwn, [0, key, 1]));
        user.ret([old]);
        Module { init: vec![0], functions: [main, user].into_iter().map(|b| b.finish().unwrap()).collect(), ..Module::default() }
    }

    fn counts(m: &Module) -> [usize; 2] {
        let ops = |which: fn(&Op) -> bool| m.functions[1].code.iter().filter(|i| which(&i.op)).count();
        [ops(|op| matches!(op, Op::GetField { name, .. } | Op::SetField { name, .. } if name.is_own_name()) || matches!(op, Op::Define { enumerable: true, .. })),
            ops(|op| matches!(op, Op::Library { .. }))]
    }

    #[test]
    fn a_name_made_once_is_a_constant() {
        let mut m = program(false);
        module(&mut m).unwrap();
        assert_eq!(counts(&m), [3, 0], "{m}");
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::Library { .. })), "{m}");
    }

    #[test]
    fn variables_that_share_a_register_are_told_apart() {
        let mut main = Builder::new("main", 0);
        let (shared, value, closure) = (main.reg(), main.reg(), main.reg());
        for function in 1..3 {
            main.constant(value, Const::Num(function as f64));
            main.emit(Op::NewCell { dst: shared, src: value });
            main.emit(Op::Closure { dst: closure, function, captures: vec![Capture::Reg(shared)] });
            main.set_global("user", closure);
        }
        // A call can want a place behind its receiver, which is the last register here.
        let receiver = main.reg();
        main.constant(receiver, Const::Nil);
        main.emit(Op::Call { callee: closure, receiver: Some(receiver), args: Args::none(), results: Results::To { first: closure, count: 0 } });
        main.ret([]);
        let user = |name| {
            let mut b = Builder::new(name, 0);
            b.function().captures = 1;
            let r = b.reg();
            b.emit(Op::GetCapturedCell { dst: r, index: 0 });
            b.ret([r]);
            b.finish().unwrap()
        };
        let mut m = Module { init: vec![0], functions: vec![main.finish().unwrap(), user("first"), user("second")], ..Module::default() };
        m.check().unwrap();
        let known = |m: &Module| {
            let mut m = m.clone();
            settled::constants(&mut m);
            m.functions[1..].iter().filter(|f| f.code.iter().any(|i| matches!(i.op, Op::Const { value: Const::Num(_), .. }))).count()
        };
        assert_eq!(known(&m), 0, "{m}");
        m.separate().unwrap();
        super::super::verify::module(&m).unwrap();
        assert_eq!(known(&m), 2, "{m}");
    }

    #[test]
    fn a_name_made_again_stays_apart() {
        let mut m = program(true);
        module(&mut m).unwrap();
        assert_eq!(counts(&m), [0, 3], "{m}");
    }
}
