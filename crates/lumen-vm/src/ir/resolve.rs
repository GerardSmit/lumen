//! Resolves the uses of the library that the program cannot change, before it runs.
//!
//! `ir/infer.rs` says which operations read a declared name that still holds what was declared, and which
//! calls run a library function. Such a read of a constant becomes the constant, and such a call the operation
//! itself: the arguments stay where they are and in their order, and the receiver, which a function of a
//! namespace never gets, goes. The reads that then nobody needs go too.
use super::infer::{self, Found, Types};
use super::{opt, prune, Function, Intrinsic, Module, Op, Results, Rules, Type};
use crate::aot_abi::dynamic as abi;
use std::collections::BTreeSet;

/// For a whole program: nothing else can store in its library.
pub(crate) fn module(m: &mut Module) {
    let types = infer::module(m);
    let base = m.rules;
    lumen_os::parallel::each(m.functions.iter_mut().zip(types), super::MUCH, |(f, _)| f.code.len(), |(f, types)| function(f, &types, base));
}

/// Whether the operation does all that a call of the function does. A function that calls what it is given needs the
/// call: suspending there and the message for something that cannot be called depend on it. One that only steps through
/// what it is given does not.
pub(super) fn stands_alone(id: Intrinsic, count: usize) -> bool {
    use Intrinsic as I;
    if id.output().is_some() { return true; }
    match id {
        I::Floor | I::Ceil | I::Round | I::RoundEven | I::RoundAway | I::Truncate | I::Sqrt | I::Abs | I::Min | I::Max | I::Sin | I::Cos
        | I::Tan | I::Asin | I::Acos | I::Atan | I::Atan2 | I::Exp | I::Log | I::Log2 | I::Log10 | I::Pow | I::Hypot | I::Sign | I::Fmod
        | I::IsNan | I::IsFinite | I::IsInfinite | I::IsInteger | I::IsSafeInteger | I::Cbrt | I::Sinh | I::Cosh | I::Tanh | I::Expm1
        | I::Log1p | I::Asinh | I::Acosh | I::Atanh | I::Clamp | I::Lerp | I::Degrees | I::Radians | I::RandomNext => true,
        I::BitAnd | I::BitOr | I::BitXor | I::BitNot | I::BitShiftLeft | I::BitShiftRight | I::BitArithmeticShiftRight | I::BitCountLeadingZeros
        | I::BitCountTrailingZeros | I::BitPopCount | I::BitCountLeadingZeros32 | I::MultiplyInt32 | I::ToFloat32 | I::BitExtract
        | I::BitReplace | I::BitRotateLeft | I::BitRotateRight | I::BitByteSwap | I::BitTest => true,
        I::NumberOf | I::ToNumber | I::ToText | I::ToBool | I::ParseInteger | I::ParseNumber | I::TextFromUnits | I::TextFromCodePoints => true,
        I::IsList | I::HasOwn | I::IsFrozen | I::Freeze | I::ObjectKeys | I::ObjectValues | I::ObjectEntries | I::ObjectAssign | I::ObjectCreate
        | I::OwnKeys | I::SymbolKeys | I::GetMetatable | I::InheritsFrom | I::ListOf | I::ListConstruct | I::MapFrom | I::SetFrom
        | I::SortValues | I::SortPlaces | I::SortDone => true,
        I::BufferReadU8 | I::BufferWriteU8 | I::BufferReadF32 | I::BufferReadF64 | I::BufferWriteF32 | I::BufferWriteF64 | I::BufferLength
        | I::TypedGet | I::TypedPut | I::TypedBuffer | I::TypedByteOffset | I::TypedByteLength => true,
        I::ClockWall | I::ClockEpoch | I::ClockMonotonic | I::DateParts | I::TimeField | I::TimeWith | I::TimeParse | I::TimeText | I::Globals => true,
        // The next arguments can be functions.
        I::JsonParse | I::JsonStringify | I::ListFrom => count == 1,
        _ => false,
    }
}

pub(super) fn operation(dst: usize, id: Intrinsic, args: Vec<usize>, rules: Rules, ty: &dyn Fn(usize) -> Type) -> Op {
    use Intrinsic as I;
    match (id, &args[..]) {
        (I::NumberOf | I::ToNumber, &[src]) if ty(src) == Type::Num => Op::Copy { dst, src },
        (I::ToText, &[src]) if ty(src) == Type::Text => Op::Copy { dst, src },
        (I::ToBool, &[src]) => Op::Truth { dst, src, negate: false },
        // A sequence can be a map where fields are keys and positions start at one.
        (I::ListConstruct | I::ListOf, []) if !(rules.has(Rules::FIELDS_ARE_KEYS) && rules.index() == crate::aot_abi::ONE_BASED) =>
            Op::New { dst, kind: abi::LIST, items: args },
        _ => Op::Library { dst, id, args },
    }
}

fn function(f: &mut Function, types: &Types, base: Rules) {
    if f.traits.elsewhere || types.library().is_empty() { return; }
    let mut known = BTreeSet::new();
    // Where results go that nobody asked for.
    let unused = f.regs;
    for (at, found) in types.library() {
        let pc = *at as usize;
        let rules = f.code[pc].rules.or(f.rules).unwrap_or(base);
        let ty = |r: usize| types.get(pc, r);
        let op = match (found, &mut f.code[pc].op) {
            (Found::Value(value), Op::GetGlobal { dst, .. } | Op::GetField { dst, .. }) => Op::Const { dst: *dst, value: value.clone() },
            (Found::Read | Found::Value(_), _) => {
                known.insert(pc);
                continue;
            }
            (Found::Runs(id), Op::Call { args, results: Results::To { first, count }, .. }) if stands_alone(*id, args.regs.len()) => {
                let dst = if *count == 0 { unused } else { *first };
                if dst == unused {
                    // Registers have numbers of 16 bits in the end, and calls still get some.
                    if unused >= usize::from(u16::MAX) / 2 { continue; }
                    f.regs = unused + 1;
                }
                operation(dst, *id, std::mem::take(&mut args.regs), rules, &ty)
            }
            (Found::Runs(id), Op::Construct { dst, args, .. }) if stands_alone(*id, args.len()) =>
                operation(*dst, *id, std::mem::take(args), rules, &ty),
            (Found::Runs(_), Op::Call { receiver, .. }) => {
                *receiver = None;
                continue;
            }
            _ => continue,
        };
        f.code[pc].op = op;
    }
    opt::remove_dead(f, types, base, &known);
    if let Ok(reached) = prune::reachable(f) { prune::function(f, &reached); }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::{Args, Builder, Capture, Compare, Const, Global};

    const RULES: Rules = Rules::DOUBLE_NUMBERS.with(Rules::FIELDS_ARE_KEYS).with(Rules::UNBOUND_NAMES_THROW);

    fn native(name: &str, id: Intrinsic) -> (String, Global) { (name.into(), Global::Value(Const::Native(id))) }

    fn program(functions: Vec<Function>) -> Module {
        let mut m = Module { rules: RULES, functions, init: vec![0], ..Module::default() };
        m.library.globals = vec![
            ("math".into(), Global::Library(vec![
                native("floor", Intrinsic::Floor), native("max", Intrinsic::Max), native("min", Intrinsic::Min),
                ("ROOT".into(), Global::Value(Const::Num(1.5))),
            ])),
            ("number".into(), Global::Callable { call: Intrinsic::NumberOf, construct: None, fields: vec![native("whole", Intrinsic::IsInteger)] }),
            ("list".into(), Global::Callable { call: Intrinsic::ListConstruct, construct: Some(Intrinsic::ListConstruct), fields: vec![native("from", Intrinsic::ListFrom)] }),
            ("set".into(), Global::Callable { call: Intrinsic::OnlyConstructs, construct: Some(Intrinsic::SetFrom), fields: vec![] }),
            ("host".into(), Global::Library(vec![native("globals", Intrinsic::Globals)])),
            ("missing".into(), Global::Value(Const::Num(f64::NAN))),
            native("whole", Intrinsic::IsInteger),
        ];
        m.library.hooks = vec![(crate::ir::Hook::Call, "%call".into()), (crate::ir::Hook::Construct, "%construct".into())];
        m
    }

    fn resolved(functions: Vec<Function>) -> Vec<Vec<Op>> {
        let mut m = program(functions);
        m.check().unwrap();
        module(&mut m);
        m.functions.iter().map(|f| f.code.iter().map(|i| i.op.clone()).collect()).collect()
    }

    #[test]
    fn plain_output_bindings_use_the_shared_intrinsic_call() {
        for id in [Intrinsic::Print, Intrinsic::PrintTabs, Intrinsic::PrintJoined, Intrinsic::Write, Intrinsic::PrintError] {
            let mut b = Builder::new("entry", 0);
            let (f, value) = (b.reg(), b.reg());
            b.get_global(f, "output");
            b.constant(value, "message");
            b.emit(Op::Call { callee: f, receiver: None, args: Args::one(value), results: Results::NONE });
            b.ret([]);
            let mut m = program(vec![b.finish().unwrap()]);
            m.library.globals.push(native("output", id));
            module(&mut m);
            assert!(m.functions[0].code.iter().any(|i| matches!(i.op, Op::Library { id: found, .. } if found == id)));
        }
    }

    /// `r = math.name(args)` the way a frontend writes it, with the receiver.
    fn call(b: &mut Builder, name: &str, args: &[usize]) -> usize {
        let (on, f, out) = (b.reg(), b.reg(), b.reg());
        b.get_global(on, "math");
        b.emit(Op::GetField { dst: f, on, name: Const::text(name), called: true });
        b.emit(Op::Call { callee: f, receiver: Some(on), args: Args::from(args.to_vec()), results: Results::one(out) });
        out
    }

    fn runs(ops: &[Op], id: Intrinsic) -> bool { ops.iter().any(|op| matches!(op, Op::Library { id: found, .. } if *found == id)) }

    /// A program that computes `math.floor(unknown)` after `other` did something.
    fn after(other: impl FnOnce(&mut Builder)) -> bool {
        let mut b = Builder::new("main", 0);
        let x = b.reg();
        b.get_global(x, "unknown");
        other(&mut b);
        let out = call(&mut b, "floor", &[x]);
        b.ret([out]);
        runs(&resolved(vec![b.finish().unwrap()])[0], Intrinsic::Floor)
    }

    #[test]
    fn calls_and_constants_of_an_untouched_library_need_no_reads() {
        let mut b = Builder::new("main", 0);
        let (x, on, root) = (b.reg(), b.reg(), b.reg());
        b.get_global(x, "unknown");
        b.get_global(on, "math");
        b.get_field(root, on, "ROOT");
        let small = call(&mut b, "min", &[x, root]);
        let out = call(&mut b, "max", &[x, small, root]);
        b.ret([out]);
        let ops = resolved(vec![b.finish().unwrap()]).remove(0);
        assert_eq!(ops, [
            Op::GetGlobal { dst: x, name: Const::text("unknown"), optional: false }, Op::Const { dst: root, value: Const::Num(1.5) },
            Op::library(small, Intrinsic::Min, [x, root]), Op::library(out, Intrinsic::Max, [x, small, root]), Op::Return { values: Args::one(out) },
        ]);
    }

    #[test]
    fn collections_of_one_value_need_no_call_but_functions_do() {
        let ops = |build: &dyn Fn(&mut Builder, usize) -> usize| {
            let mut b = Builder::new("main", 0);
            let x = b.reg();
            b.get_global(x, "unknown");
            let out = build(&mut b, x);
            b.ret([out]);
            resolved(vec![b.finish().unwrap()]).remove(0)
        };
        let from = |b: &mut Builder, args: Vec<usize>| {
            let (on, f, out) = (b.reg(), b.reg(), b.reg());
            b.get_global(on, "list");
            b.emit(Op::GetField { dst: f, on, name: Const::text("from"), called: true });
            b.emit(Op::Call { callee: f, receiver: Some(on), args: Args::from(args), results: Results::one(out) });
            out
        };
        assert!(runs(&ops(&|b, x| from(b, vec![x])), Intrinsic::ListFrom));
        assert!(!runs(&ops(&|b, x| from(b, vec![x, x])), Intrinsic::ListFrom));
        for count in 0..2 {
            let made = ops(&|b, x| {
                let (class, out) = (b.reg(), b.reg());
                b.get_global(class, "set");
                b.emit(Op::Construct { dst: out, class, args: vec![x; count] });
                out
            });
            assert!(runs(&made, Intrinsic::SetFrom), "{count}");
        }
    }

    #[test]
    fn uses_that_change_nothing_leave_a_namespace_known() {
        assert!(after(|_| {}));
        // Another name of it, or another namespace.
        for (on, name) in [("math", "round"), ("number", "floor")] {
            assert!(after(|b| {
                let (t, v) = (b.reg(), b.reg());
                b.get_global(t, on);
                b.constant(v, Const::Num(1.0));
                b.set_field(t, name, v);
            }));
        }
        assert!(after(|b| {
            let (t, same) = (b.reg(), b.reg());
            b.get_global(t, "math");
            b.compare(same, Compare::Strict, t, 0);
            b.emit(Op::Truth { dst: same, src: t, negate: false });
        }));
        // The table of the globals, read and stored to by name.
        assert!(after(|b| {
            let (host, f, globals, v) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.get_global(host, "host");
            b.get_field(f, host, "globals");
            b.call(globals, f, []);
            b.get_field(v, globals, "math");
            b.set_field(globals, "mine", globals);
        }));
    }

    #[test]
    fn what_could_change_a_name_keeps_the_lookup() {
        let math = |b: &mut Builder| { let t = b.reg(); b.get_global(t, "math"); t };
        assert!(!after(|b| { let t = math(b); b.set_field(t, "floor", 0); }));
        assert!(!after(|b| b.set_global("math", 0)));
        assert!(!after(|b| { let t = math(b); b.emit(Op::SetIndex { on: t, key: 0, src: 0 }); }));
        assert!(!after(|b| { let t = math(b); b.set_global("kept", t); b.emit(Op::GetGlobal { dst: t, name: Const::text("kept"), optional: true }); }));
        assert!(!after(|b| { let t = math(b); b.call(0, 0, [t]); }));
        assert!(!after(|b| { let t = math(b); b.set_field(0, "it", t); }));
        assert!(!after(|b| { let t = math(b); b.emit(Op::New { dst: 0, kind: abi::LIST, items: vec![t] }); }));
        // A function nobody knows gets it as its receiver.
        assert!(!after(|b| {
            let t = math(b);
            b.set_field(t, "mine", 0);
            let f = b.reg();
            b.emit(Op::GetField { dst: f, on: t, name: Const::text("mine"), called: true });
            b.emit(Op::Call { callee: f, receiver: Some(t), args: Args::none(), results: Results::NONE });
        }));
        // Whoever has the table of the globals can store under any name.
        assert!(!after(|b| {
            let (host, f, globals) = (b.reg(), b.reg(), b.reg());
            b.get_global(host, "host");
            b.get_field(f, host, "globals");
            b.call(globals, f, []);
            b.emit(Op::SetIndex { on: globals, key: 0, src: 0 });
        }));
        assert!(!after(|b| { let t = b.reg(); b.get_global(t, "host"); b.call(0, 0, [t]); }));
        assert!(!after(|b| { let t = b.reg(); b.library(t, Intrinsic::NilToGlobals, [0]); b.emit(Op::SetIndex { on: t, key: 0, src: 0 }); }));
    }

    #[test]
    fn a_declared_function_takes_the_place_of_a_library_name() {
        assert!(!after(|b| {
            let (name, unused) = (b.reg(), b.reg());
            b.constant(name, "math");
            b.library(unused, Intrinsic::DeclareFunction, [name, 0]);
        }));
    }

    #[test]
    fn a_register_with_something_else_on_another_path_matters_only_when_it_is_read() {
        for read in [false, true] {
            let known = after(|b| {
                let (t, end) = (b.reg(), b.label());
                b.constant(t, Const::Num(1.0));
                b.branch(0, true, end);
                b.get_global(t, "math");
                b.bind(end);
                if read { b.emit(Op::SetIndex { on: t, key: 0, src: 0 }); }
            });
            assert_eq!(known, !read);
        }
    }

    #[test]
    fn a_store_in_another_function_is_seen_before_anything_is_resolved() {
        for name in ["floor", "other"] {
            let mut b = Builder::new("main", 0);
            let (x, f) = (b.reg(), b.reg());
            b.get_global(x, "unknown");
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
            b.call(f, f, [x]);
            let out = call(&mut b, "floor", &[x]);
            b.ret([out]);
            let mut g = Builder::new("changes", 1);
            let t = g.reg();
            g.get_global(t, "math");
            g.set_field(t, name, 0);
            g.ret([]);
            let ops = resolved(vec![b.finish().unwrap(), g.finish().unwrap()]);
            assert_eq!(runs(&ops[0], Intrinsic::Floor), name == "other");
        }
    }

    /// `math` and one of its functions, held by a variable that a closure captures by value or in a cell.
    fn captured(cell: bool, overwritten: bool) -> bool {
        let mut b = Builder::new("main", 0);
        let (held, value, f) = (b.reg(), b.reg(), b.reg());
        if cell {
            b.constant(value, Const::Hole);
            b.emit(Op::NewCell { dst: held, src: value });
        }
        let on = b.reg();
        b.get_global(on, "math");
        b.emit(Op::GetField { dst: value, on, name: Const::text("floor"), called: false });
        b.emit(if cell { Op::SetCell { cell: held, src: value } } else { Op::Copy { dst: held, src: value } });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(held)] });
        if overwritten {
            b.get_global(value, "unknown");
            if cell { b.emit(Op::SetCell { cell: held, src: value }); } else {
                b.copy(held, value);
                b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(held)] });
            }
        }
        b.ret([f]);
        let mut g = Builder::new("inner", 1);
        g.function().captures = 1;
        let f = g.reg();
        g.emit(if cell { Op::GetCapturedCell { dst: f, index: 0 } } else { Op::GetCapture { dst: f, index: 0 } });
        g.call(f, f, [0]);
        g.ret([f]);
        runs(&resolved(vec![b.finish().unwrap(), g.finish().unwrap()])[1], Intrinsic::Floor)
    }

    #[test]
    fn library_functions_are_followed_through_captured_variables() {
        for cell in [false, true] {
            assert!(captured(cell, false), "cell {cell}");
            assert!(!captured(cell, true), "cell {cell}");
        }
    }

    #[test]
    fn a_namespace_in_a_cell_is_known_while_every_read_of_it_is_followed() {
        // A read that can find it empty and goes on is not followed.
        for (early, moved) in [(false, false), (true, false), (false, true)] {
            let mut b = Builder::new("main", 0);
            let (cell, value, f, x) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(value, Const::Hole);
            b.emit(Op::NewCell { dst: cell, src: value });
            b.get_global(x, "unknown");
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(cell)] });
            if early {
                b.set_global("inner", f);
                b.emit(Op::GetCell { dst: value, cell, unset: true });
                b.set_global("found", value);
            }
            b.get_global(value, "math");
            b.emit(Op::SetCell { cell, src: value });
            b.emit(Op::GetCell { dst: value, cell, unset: !early });
            let out = call(&mut b, "floor", &[x]);
            b.ret([f, out]);
            let mut g = Builder::new("inner", 1);
            g.function().captures = 1;
            let (on, f, out) = (g.reg(), g.reg(), g.reg());
            g.emit(Op::GetCapturedCell { dst: on, index: 0 });
            g.emit(Op::GetField { dst: f, on, name: Const::text("max"), called: true });
            g.emit(Op::Call { callee: f, receiver: Some(on), args: Args::from(vec![0, 0]), results: Results::one(out) });
            if moved { g.set_field(0, "kept", on); }
            g.ret([out]);
            let ops = resolved(vec![b.finish().unwrap(), g.finish().unwrap()]);
            let known = !early && !moved;
            assert_eq!((runs(&ops[0], Intrinsic::Floor), runs(&ops[1], Intrinsic::Max)), (known, known), "{early} {moved}");
        }
    }

    #[test]
    fn cells_hold_joined_types_and_forget_a_namespace_that_shares_one() {
        for (name, ty, known) in [(Some("ROOT"), Type::Num, true), (Some("floor"), Type::Any, true), (None, Type::Any, false)] {
            let mut b = Builder::new("main", 0);
            let (cell, value, f, x) = (b.reg(), b.reg(), b.reg(), b.reg());
            b.constant(value, Const::Num(2.0));
            b.emit(Op::NewCell { dst: cell, src: value });
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(cell)] });
            b.get_global(x, "math");
            match name { Some(name) => b.get_field(value, x, name), None => b.copy(value, x) }
            b.emit(Op::SetCell { cell, src: value });
            let out = call(&mut b, "floor", &[f]);
            b.ret([f, out]);
            let mut g = Builder::new("inner", 0);
            g.function().captures = 1;
            let v = g.reg();
            g.emit(Op::GetCapturedCell { dst: v, index: 0 });
            g.ret([v]);
            let functions = vec![b.finish().unwrap(), g.finish().unwrap()];
            assert_eq!(infer::module(&program(functions.clone()))[1].result, ty);
            assert_eq!(runs(&resolved(functions)[0], Intrinsic::Floor), known);
        }
    }

    #[test]
    fn a_receiver_that_may_be_the_globals_is_followed_into_closures() {
        for by_name in [true, false] {
            let mut b = Builder::new("main", 1);
            let (this, f, x) = (b.reg(), b.reg(), b.reg());
            b.library(this, Intrinsic::NilToGlobals, [0]);
            b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(this)] });
            b.get_global(x, "unknown");
            let out = call(&mut b, "floor", &[x]);
            b.ret([f, out]);
            let mut g = Builder::new("inner", 1);
            g.function().captures = 1;
            let on = g.reg();
            g.emit(Op::GetCapture { dst: on, index: 0 });
            g.emit(if by_name { Op::SetField { on, name: Const::text("mine"), src: 0 } } else { Op::SetIndex { on, key: 0, src: 0 } });
            g.ret([]);
            let ops = resolved(vec![b.finish().unwrap(), g.finish().unwrap()]);
            assert_eq!(runs(&ops[0], Intrinsic::Floor), by_name);
        }
    }

    #[test]
    fn a_closure_that_a_known_function_returns_uses_a_known_library() {
        let mut b = Builder::new("main", 0);
        let (make, f, x) = (b.reg(), b.reg(), b.reg());
        b.emit(Op::Closure { dst: make, function: 1, captures: vec![] });
        b.call(f, make, []);
        b.constant(x, Const::Num(2.5));
        b.call(x, f, [x]);
        b.ret([x]);
        let mut g = Builder::new("make", 0);
        let (on, f) = (g.reg(), g.reg());
        g.get_global(on, "math");
        g.emit(Op::Closure { dst: f, function: 2, captures: vec![Capture::Reg(on)] });
        g.ret([f]);
        let mut h = Builder::new("inner", 1);
        h.function().captures = 1;
        let (on, f, out) = (h.reg(), h.reg(), h.reg());
        h.emit(Op::GetCapture { dst: on, index: 0 });
        h.emit(Op::GetField { dst: f, on, name: Const::text("floor"), called: true });
        h.emit(Op::Call { callee: f, receiver: Some(on), args: Args::one(0), results: Results::one(out) });
        h.ret([out]);
        let functions: Vec<_> = [b, g, h].into_iter().map(|b| b.finish().unwrap()).collect();
        assert_eq!(infer::module(&program(functions.clone()))[0].result, Type::Num);
        assert!(runs(&resolved(functions)[2], Intrinsic::Floor));
    }

    #[test]
    fn conversions_and_constructions_become_operations() {
        let mut b = Builder::new("main", 0);
        let (x, f, n, l, whole) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.get_global(x, "unknown");
        b.get_global(f, "number");
        b.call(n, f, [x]);
        b.get_global(f, "list");
        b.emit(Op::Construct { dst: l, class: f, args: vec![] });
        b.get_global(f, "whole");
        b.call(whole, f, [n]);
        b.get_global(f, "missing");
        b.ret([n, l, whole, f]);
        let ops = resolved(vec![b.finish().unwrap()]).remove(0);
        assert!(runs(&ops, Intrinsic::NumberOf) && runs(&ops, Intrinsic::IsInteger));
        assert!(ops.contains(&Op::New { dst: l, kind: abi::LIST, items: vec![] }));
        assert!(ops.iter().any(|op| matches!(op, Op::Const { value: Const::Num(n), .. } if n.is_nan())));
        assert_eq!(ops.iter().filter(|op| matches!(op, Op::GetGlobal { .. })).count(), 1);
    }

    #[test]
    fn a_result_nobody_asked_for_does_not_overwrite_the_callee() {
        let mut b = Builder::new("main", 0);
        let (f, on) = (b.reg(), b.reg());
        b.get_global(on, "math");
        b.get_field(f, on, "max");
        b.emit(Op::Call { callee: f, receiver: None, args: Args::one(f), results: Results::NONE });
        b.ret([f]);
        let ops = resolved(vec![b.finish().unwrap()]).remove(0);
        assert!(ops.iter().any(|op| matches!(op, Op::Library { id: Intrinsic::Max, dst, .. } if *dst != f)));
        assert!(ops.contains(&Op::Const { dst: f, value: Const::Native(Intrinsic::Max) }), "{ops:?}");
        // Nothing reads the namespace any more.
        assert!(!ops.iter().any(|op| matches!(op, Op::GetGlobal { .. } | Op::GetField { .. })), "{ops:?}");
    }

    #[test]
    fn a_library_call_that_stays_a_call_has_no_receiver() {
        let mut b = Builder::new("main", 1);
        // The second argument can be a function that it calls.
        let list = call(&mut b, "each", &[0, 0]);
        b.ret([list]);
        let mut m = program(vec![b.finish().unwrap()]);
        let Some((_, Global::Library(members))) = m.library.globals.iter_mut().find(|(name, _)| name == "math") else { panic!("no namespace") };
        members.push(("each".into(), Global::Value(Const::Native(Intrinsic::ListFrom))));
        m.check().unwrap();
        module(&mut m);
        let ops: Vec<&Op> = m.functions[0].code.iter().map(|i| &i.op).collect();
        assert!(ops.iter().any(|op| matches!(op, Op::Call { receiver: None, .. })), "{ops:?}");
        assert!(ops.iter().any(|op| matches!(op, Op::Const { value: Const::Native(Intrinsic::ListFrom), .. })), "{ops:?}");
    }
}
