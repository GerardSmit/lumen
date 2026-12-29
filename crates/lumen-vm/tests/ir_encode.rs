//! Modules made with the IR builder, written as bytecode with `ir::encode`, and run on the toy
//! language of `support/toy.rs`.

mod support;

use std::rc::Rc;

use lumen_vm::bytecode::Proto;
use lumen_vm::ir::encode::{self, Out, Placed, Target};
use lumen_vm::ir::{Args, Arith, Builder, Capture, Compare, Const, Function, Intrinsic, Module, Op, Results, Type};
use support::toy::*;

struct ToyTarget;

impl Target<Toy> for ToyTarget {
    fn constant(&self, value: &Const) -> Result<Value, String> {
        Ok(match value {
            Const::Nil => Value::Nil,
            Const::Bool(b) => Value::Bool(*b),
            Const::Int(i) => Value::Num(*i as f64),
            Const::Num(n) => Value::Num(*n),
            Const::Text(t) => Value::str(&String::from_utf8_lossy(t)),
            other => return Err(format!("the toy language has no constant {other:?}")),
        })
    }

    fn small(&self, value: &Const) -> Option<i16> {
        match value {
            Const::Int(i) => i16::try_from(*i).ok(),
            Const::Num(n) if n.fract() == 0.0 && n.abs() < 1000.0 => Some(*n as i16),
            _ => None,
        }
    }

    fn data(&self, _: &Module, _: usize, _: &Placed) {}

    fn operation(&self, _: &Function, op: &Op, out: &mut Out<'_, Toy>) -> Result<bool, String> {
        match op {
            Op::BranchNil { test, when: true, empty: false, to } => {
                out.ext(EXT_JNIL, *test as u8, 0, 0);
                let pc = out.pc();
                out.aux(0);
                out.refer(pc, *to, |_, _, place| place as u32);
                Ok(true)
            }
            Op::Library { dst, id: Intrinsic::TagOf, args } => {
                out.ext(EXT_TAG, *dst as u8, args[0] as u8, 0);
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}

fn encode(functions: Vec<Function>) -> Result<Vec<Rc<Proto<Toy>>>, String> {
    let mut m = Module { functions, init: vec![0], ..Module::default() };
    m.prepare()?;
    encode::module(&mut m, &ToyTarget)
}

fn toy() -> Toy {
    let mut toy = Toy::default();
    toy.set_global("error", Value::Native(n_error));
    toy.set_global("sumdiff", Value::Native(n_sumdiff));
    toy
}

fn run(protos: &[Rc<Proto<Toy>>], args: &[Value]) -> Vec<Value> {
    run_on(&mut toy(), protos, args)
}

/// Code that ran on one `Toy` knows the places of its globals: it runs on no other.
fn run_on(toy: &mut Toy, protos: &[Rc<Proto<Toy>>], args: &[Value]) -> Vec<Value> {
    run_fn(toy, func(protos[0].clone()), args).unwrap_or_else(|e| panic!("threw {e:?}"))
}

fn one(f: Function, args: &[Value]) -> Value {
    let protos = encode(vec![f]).unwrap_or_else(|why| panic!("{why}"));
    run(&protos, args).into_iter().next().unwrap_or_default()
}

#[test]
fn arithmetic_with_registers_and_constants() {
    let mut b = Builder::new("arith", 2);
    let (s, d) = (b.reg(), b.reg());
    b.binary(s, Arith::Add, 0, 1);
    b.binary(s, Arith::Mul, s, Const::Num(2.0));
    b.binary(d, Arith::Div, 0, 1);
    b.binary(s, Arith::Sub, s, d);
    b.ret([s]);
    assert_eq!(one(b.finish().unwrap(), &[num(6.0), num(3.0)]), num(16.0));
}

#[test]
fn a_compare_that_only_a_branch_reads_becomes_one_instruction() {
    let mut b = Builder::new("sum", 1);
    let (i, s, c) = (b.reg(), b.reg(), b.reg());
    b.constant(i, Const::Int(1));
    b.constant(s, Const::Int(0));
    let (top, end) = (b.here(), b.label());
    b.compare(c, Compare::Gt, i, 0);
    b.branch(c, true, end);
    b.binary(s, Arith::Add, s, i);
    b.binary(i, Arith::Add, i, Const::Int(1));
    b.jump(top);
    b.bind(end);
    b.ret([s]);
    let protos = encode(vec![b.finish().unwrap()]).unwrap();
    let listing = protos[0].disassemble();
    assert!(listing.contains("JumpIfGt") && !listing.contains(" Gt "), "{listing}");
    assert_eq!(run(&protos, &[num(100.0)]), [num(5050.0)]);
}

#[test]
fn counting_loops() {
    let mut b = Builder::new("count", 1);
    let s = b.reg();
    let at = b.regs(3);
    b.constant(s, Const::Int(0));
    b.copy(at, 0);
    b.constant(at + 1, Const::Int(1));
    b.constant(at + 2, Const::Int(1));
    let (body, done) = (b.label(), b.label());
    b.emit(Op::ForPrep { at, exit: done });
    b.bind(body);
    b.binary(s, Arith::Add, s, at + 2);
    b.emit(Op::ForLoop { at, body });
    b.bind(done);
    b.ret([s]);
    assert_eq!(one(b.finish().unwrap(), &[num(10.0)]), num(55.0));
}

#[test]
fn closures_capture_values() {
    let mut main = Builder::new("main", 1);
    let (make, closure, result) = (main.reg(), main.reg(), main.reg());
    main.emit(Op::Closure { dst: make, function: 1, captures: vec![] });
    main.call(closure, make, [0]);
    main.call(result, closure, [0]);
    main.ret([result]);

    let mut maker = Builder::new("make", 1);
    let inner = maker.reg();
    maker.emit(Op::Closure { dst: inner, function: 2, captures: vec![Capture::Reg(0)] });
    maker.ret([inner]);

    let mut add = Builder::new("add", 1);
    add.function().captures = 1;
    let (k, sum) = (add.reg(), add.reg());
    add.emit(Op::GetCapture { dst: k, index: 0 });
    add.binary(sum, Arith::Add, 0, k);
    add.ret([sum]);

    let protos = encode(vec![main.finish().unwrap(), maker.finish().unwrap(), add.finish().unwrap()]).unwrap();
    assert_eq!(run(&protos, &[num(7.0)]), [num(14.0)]);
}

#[test]
fn a_handler_receives_the_exception() {
    let mut b = Builder::new("guarded", 1);
    let (e, g, r) = (b.reg(), b.reg(), b.reg());
    let handler = b.label();
    b.enter(handler, e);
    b.get_global(g, "error");
    b.call(r, g, [0]);
    b.leave();
    b.ret([r]);
    b.bind(handler);
    b.binary(e, Arith::Add, e, Const::Num(1000.0));
    b.ret([e]);
    assert_eq!(one(b.finish().unwrap(), &[num(5.0)]), num(1005.0));
}

#[test]
fn calls_with_several_results() {
    let mut b = Builder::new("both", 2);
    let g = b.regs(3);
    b.get_global(g, "sumdiff");
    b.copy(g + 1, 0);
    b.copy(g + 2, 1);
    b.emit(Op::Call { callee: g, receiver: None, args: Args::run(g + 1, 2), results: Results::To { first: g, count: 2 } });
    b.ret(Args::run(g, 2));
    let protos = encode(vec![b.finish().unwrap()]).unwrap();
    assert_eq!(run(&protos, &[num(5.0), num(3.0)]), [num(8.0), num(2.0)]);
}

#[test]
fn more_registers_than_the_instructions_can_name() {
    let mut b = Builder::new("many", 1);
    let values: Vec<_> = (0..300).map(|_| b.reg()).collect();
    let sum = b.reg();
    for (n, &r) in values.iter().enumerate() { b.binary(r, Arith::Add, 0, Const::Num(n as f64)); }
    b.constant(sum, Const::Int(0));
    for &r in &values { b.binary(sum, Arith::Add, sum, r); }
    b.ret([sum]);
    let protos = encode(vec![b.finish().unwrap()]).unwrap();
    assert!(protos[0].max_stack > 256);
    assert_eq!(run(&protos, &[num(1.0)]), [num(45150.0)]);
}

fn raised(p: &Proto<Toy>) -> bool {
    p.insns().any(|(_, i)| i.op() == Some(lumen_vm::bytecode::Op::Raise))
}

/// `count` registers, each set to the first result of `sumdiff(R(0), n)` (`R(0) + n`), all alive
/// until the end.
fn call_results(b: &mut Builder, count: usize) -> Vec<usize> {
    let values: Vec<_> = (0..count).map(|_| b.reg()).collect();
    let g = b.regs(3);
    for (n, &r) in values.iter().enumerate() {
        b.get_global(g, "sumdiff");
        b.copy(g + 1, 0);
        b.constant(g + 2, Const::Num(n as f64));
        b.emit(Op::Call { callee: g, receiver: None, args: Args::run(g + 1, 2), results: Results::To { first: g, count: 1 } });
        b.copy(r, g);
    }
    values
}

#[test]
fn more_values_alive_across_calls_than_registers_below_them() {
    let mut b = Builder::new("calls", 1);
    let values = call_results(&mut b, 300);
    let sum = b.reg();
    b.constant(sum, Const::Int(0));
    for &r in &values { b.binary(sum, Arith::Add, sum, r); }
    b.ret([sum]);
    let protos = encode(vec![b.finish().unwrap()]).unwrap_or_else(|why| panic!("{why}"));
    assert!(raised(&protos[0]));
    assert_eq!(run(&protos, &[num(1.0)]), [num(45150.0)]);
}

#[test]
fn a_handler_after_a_raised_call_finds_its_registers() {
    let mut b = Builder::new("raised", 1);
    let values = call_results(&mut b, 300);
    let (e, g, r) = (b.reg(), b.reg(), b.reg());
    let handler = b.label();
    b.enter(handler, e);
    b.get_global(g, "error");
    b.call(r, g, [0]);
    b.leave();
    b.ret([r]);
    b.bind(handler);
    for &v in &values { b.binary(e, Arith::Add, e, v); }
    b.ret([e]);
    let protos = encode(vec![b.finish().unwrap()]).unwrap_or_else(|why| panic!("{why}"));
    assert!(raised(&protos[0]));
    assert_eq!(run(&protos, &[num(1.0)]), [num(45151.0)]);
}

#[test]
fn a_huge_function_keeps_the_registers_of_the_ir() {
    let mut b = Builder::new("huge", 1);
    let sum = b.reg();
    b.constant(sum, Const::Int(0));
    let (t, u, c) = (b.reg(), b.reg(), b.reg());
    for n in 0..12000 {
        let skip = b.label();
        b.binary(t, Arith::Add, 0, Const::Num(n as f64));
        b.binary(u, Arith::Mul, t, Const::Num(2.0));
        b.compare(c, Compare::Lt, u, 0);
        b.branch(c, true, skip);
        b.binary(sum, Arith::Add, sum, u);
        b.bind(skip);
    }
    b.ret([sum]);
    assert_eq!(one(b.finish().unwrap(), &[num(1.0)]), num(144012000.0));
}

#[test]
fn branches_past_the_range_of_one_instruction() {
    let mut b = Builder::new("far", 1);
    let acc = b.reg();
    let end = b.label();
    b.constant(acc, Const::Int(0));
    b.branch(0, true, end);
    for _ in 0..40_000 { b.binary(acc, Arith::Add, acc, Const::Num(1.0)); }
    b.bind(end);
    b.ret([acc]);
    let f = b.finish().unwrap();
    let protos = encode(vec![f]).unwrap();
    assert_eq!(run(&protos, &[Value::Bool(true)]), [num(0.0)]);
    assert_eq!(run(&protos, &[Value::Bool(false)]), [num(40_000.0)]);
}

#[test]
fn a_loop_past_the_range_of_one_instruction_is_still_seen_as_one() {
    let mut b = Builder::new("far loop", 1);
    let (acc, turn, more) = (b.reg(), b.reg(), b.reg());
    let head = b.label();
    b.constant(acc, Const::Int(0));
    b.constant(turn, Const::Int(0));
    b.bind(head);
    for _ in 0..40_000 { b.binary(acc, Arith::Add, acc, Const::Num(1.0)); }
    b.binary(turn, Arith::Add, turn, Const::Num(1.0));
    b.compare(more, Compare::Lt, turn, 0);
    b.branch(more, true, head);
    b.ret([acc]);
    let protos = encode(vec![b.finish().unwrap()]).unwrap();
    assert_eq!(run(&protos, &[num(3.0)]), [num(120_000.0)]);
    let backs = protos[0].insns().filter(|(_, i)| i.op() == Some(lumen_vm::bytecode::Op::JumpBack)).count();
    assert_eq!(backs, 1, "the interpreter polls at each JumpBack");
}

#[test]
fn operations_of_the_language_use_its_instructions() {
    let mut b = Builder::new("nil", 1);
    let r = b.reg();
    let is_nil = b.label();
    b.emit(Op::BranchNil { test: 0, when: true, empty: false, to: is_nil });
    b.constant(r, Const::Int(2));
    b.ret([r]);
    b.bind(is_nil);
    b.constant(r, Const::Int(1));
    b.ret([r]);
    let protos = encode(vec![b.finish().unwrap()]).unwrap();
    assert_eq!(run(&protos, &[Value::Nil]), [num(1.0)]);
    assert_eq!(run(&protos, &[num(0.0)]), [num(2.0)]);
}

#[test]
fn an_operation_without_an_instruction_names_its_place() {
    let mut b = Builder::new("thrower", 1);
    b.at(7, 0);
    b.emit(Op::Throw { value: 0, keeps_frames: false });
    let why = encode(vec![b.finish().unwrap()]).err().unwrap();
    assert!(why.contains("thrower") && why.contains("line 7") && why.contains("Throw"), "{why}");
}

#[test]
fn functions_that_create_each_other_are_refused() {
    let mut a = Builder::new("a", 0);
    let r = a.reg();
    a.emit(Op::Closure { dst: r, function: 0, captures: vec![] });
    a.ret([r]);
    let why = encode(vec![a.finish().unwrap()]).err().unwrap();
    assert!(why.contains("cannot encode a") && why.contains("create each other"), "{why}");
}

/// A program whose first function makes the closure `f` of its first arguments, stores it in the global `f`
/// and calls it with all of its `count` arguments.
fn calling(f: Function, count: usize) -> Module {
    let mut main = Builder::new("main", count);
    let (callee, out) = (main.reg(), main.reg());
    main.emit(Op::Closure { dst: callee, function: 1, captures: (0..f.captures).map(Capture::Reg).collect() });
    main.set_global("f", callee);
    main.call(out, callee, (0..count).collect::<Vec<_>>());
    main.ret([out]);
    let mut m = Module { functions: vec![main.finish().unwrap(), f], init: vec![0], ..Module::default() };
    m.prepare().unwrap_or_else(|why| panic!("{why}"));
    m
}

/// The program of [`calling`] as it is and with the bodies for the types that `f` expects, which makes
/// `tested` tests of types.
fn bodies(f: Function, count: usize, tested: usize) -> [Vec<Rc<Proto<Toy>>>; 2] {
    let general = calling(f, count);
    let mut special = general.clone();
    special.declare();
    let tests = |m: &Module| m.functions[1].code.iter().filter(|i| matches!(i.op, Op::Library { id: Intrinsic::TagOf, .. })).count();
    assert_eq!((tests(&general), tests(&special)), (0, tested));
    [general, special].map(|mut m| encode::module(&mut m, &ToyTarget).unwrap_or_else(|why| panic!("{why}")))
}

/// Checks the result of `f` for every list of arguments in both programs of [`bodies`].
fn expecting(f: Function, tested: usize, calls: &[(&[Value], Value)]) {
    for protos in bodies(f, calls[0].0.len(), tested) {
        let mut toy = toy();
        for (args, want) in calls { assert_eq!(run_on(&mut toy, &protos, args), [want.clone()], "{args:?}"); }
    }
}

fn text(s: &str) -> Value { Value::str(s) }

/// `out = "" + (x + x + x) + end`, which uses every way `+` is defined for `x`.
fn thrice(b: &mut Builder, x: usize, end: usize) -> usize {
    let (sum, out) = (b.reg(), b.reg());
    b.binary(sum, Arith::Add, x, x);
    b.binary(sum, Arith::Add, sum, x);
    b.emit(Op::Concat { dst: out, parts: vec![sum, end] });
    out
}

#[test]
fn expected_numbers_and_other_values_give_the_same_result() {
    let mut b = Builder::new("f", 3);
    b.expect(0, Type::Num);
    b.expect(1, Type::Num);
    let (sum, out) = (b.reg(), b.reg());
    b.binary(sum, Arith::Add, 0, 1);
    b.binary(sum, Arith::Add, sum, 0);
    b.binary(sum, Arith::Add, sum, 1);
    b.emit(Op::Concat { dst: out, parts: vec![sum, 2] });
    b.ret([out]);
    expecting(b.finish().unwrap(), 2, &[
        (&[num(2.0), num(3.0), text("!")], text("10!")),
        (&[text("x"), text("y"), text("!")], text("xyxy!")),
    ]);
}

#[test]
fn a_later_test_that_fails_continues_where_it_is() {
    let mut b = Builder::new("f", 2);
    b.expect(0, Type::Num);
    b.expect(1, Type::Bool);
    let (one, out, part) = (b.reg(), b.reg(), b.reg());
    b.constant(one, Const::Num(1.0));
    b.constant(out, "");
    for (piece, number) in [("a", true), ("b", true), ("c", false), ("d", false)] {
        let skip = b.label();
        if number {
            b.emit(Op::BranchCompare { op: Compare::Eq, lhs: 0, rhs: one, when: false, to: skip });
        } else {
            b.branch(1, false, skip);
        }
        b.constant(part, piece);
        b.emit(Op::Concat { dst: out, parts: vec![out, part] });
        b.bind(skip);
    }
    b.ret([out]);
    expecting(b.finish().unwrap(), 2, &[
        (&[num(1.0), Value::Bool(true)], text("abcd")),
        (&[num(2.0), Value::Bool(false)], text("")),
        (&[num(1.0), Value::Nil], text("ab")),
        (&[text("1"), num(3.0)], text("cd")),
    ]);
}

#[test]
fn one_expected_text_is_enough_for_an_equality() {
    let mut b = Builder::new("f", 2);
    b.expect(0, Type::Text);
    b.expect(1, Type::Text);
    let (result, other) = (b.reg(), b.label());
    b.emit(Op::BranchCompare { op: Compare::Eq, lhs: 0, rhs: 1, when: false, to: other });
    b.constant(result, Const::Num(1.0));
    b.ret([result]);
    b.bind(other);
    b.constant(result, Const::Num(2.0));
    b.ret([result]);
    expecting(b.finish().unwrap(), 1, &[
        (&[text("x"), text("x")], num(1.0)),
        (&[text("x"), text("y")], num(2.0)),
        (&[text("1"), num(1.0)], num(2.0)),
        (&[num(1.0), num(1.0)], num(1.0)),
        (&[Value::Nil, text("x")], num(2.0)),
    ]);
}

#[test]
fn a_type_expected_in_the_middle_does_not_run_the_code_before_it_again() {
    let mut b = Builder::new("f", 3);
    let runs = b.reg();
    b.get_field(runs, 2, "runs");
    b.binary(runs, Arith::Add, runs, Const::Num(1.0));
    b.set_field(2, "runs", runs);
    b.expect(0, Type::Num);
    let out = thrice(&mut b, 0, 1);
    b.get_field(runs, 2, "runs");
    b.emit(Op::Concat { dst: out, parts: vec![out, runs] });
    b.ret([out]);
    for protos in bodies(b.finish().unwrap(), 3, 1) {
        let mut toy = toy();
        for (x, want) in [(num(2.0), "6!1"), (text("x"), "xxx!1")] {
            let counter = Value::table();
            if let Value::Table(t) = &counter { t.borrow_mut().map.insert("runs".into(), num(0.0)); }
            assert_eq!(run_on(&mut toy, &protos, &[x, text("!"), counter]), [text(want)]);
        }
    }
}

/// Throws `x + x + x` and returns what the handler makes of it: with `end` behind it.
fn guarded(expected_inside: bool) -> Function {
    let mut b = Builder::new("f", 2);
    let (e, g, sum, handler) = (b.reg(), b.reg(), b.reg(), b.label());
    if !expected_inside { b.expect(0, Type::Num); }
    b.enter(handler, e);
    if expected_inside { b.expect(0, Type::Num); }
    b.binary(sum, Arith::Add, 0, 0);
    b.binary(sum, Arith::Add, sum, 0);
    b.get_global(g, "error");
    b.call(sum, g, [sum]);
    b.leave();
    b.ret([sum]);
    b.bind(handler);
    b.emit(Op::Concat { dst: e, parts: vec![e, 1] });
    b.ret([e]);
    b.finish().unwrap()
}

#[test]
fn handlers_guard_both_bodies() {
    let calls: &[(&[Value], Value)] = &[
        (&[num(2.0), text("!")], text("6!")),
        (&[text("x"), text("!")], text("xxx!")),
    ];
    expecting(guarded(false), 1, calls);
    expecting(guarded(true), 0, calls);
}

#[test]
fn defaults_the_rest_and_captures_are_there_in_both_bodies() {
    let calls: &[(&[Value], Value)] = &[
        (&[num(2.0), text("!")], text("6!")),
        (&[text("x"), text("!")], text("xxx!")),
    ];
    let mut b = Builder::new("f", 2);
    let (missing, given) = (b.label(), b.label());
    b.emit(Op::BranchNil { test: 0, when: true, empty: false, to: missing });
    b.jump(given);
    b.bind(missing);
    b.constant(0, Const::Num(7.0));
    b.bind(given);
    b.expect(0, Type::Num);
    let out = thrice(&mut b, 0, 1);
    b.ret([out]);
    let f = b.finish().unwrap();
    expecting(f.clone(), 1, calls);
    expecting(f, 1, &[(&[Value::Nil, text("!")], text("21!"))]);

    let mut b = Builder::new("f", 1);
    b.function().traits.variadic = true;
    b.expect(0, Type::Num);
    let rest = b.reg();
    b.emit(Op::Varargs { results: Results::one(rest) });
    let out = thrice(&mut b, 0, rest);
    b.ret([out]);
    expecting(b.finish().unwrap(), 1, calls);

    let mut b = Builder::new("f", 2);
    b.function().captures = 1;
    b.expect(0, Type::Num);
    let captured = b.reg();
    b.emit(Op::GetCapture { dst: captured, index: 0 });
    let out = thrice(&mut b, captured, 1);
    let own = thrice(&mut b, 0, out);
    b.ret([own]);
    expecting(b.finish().unwrap(), 1, &[
        (&[num(2.0), text("!")], text("66!")),
        (&[text("x"), text("!")], text("xxxxxx!")),
    ]);
}

#[test]
fn a_recursive_function_tests_every_call() {
    let mut b = Builder::new("f", 2);
    b.expect(0, Type::Num);
    let (one, down, callee, sum, base) = (b.reg(), b.reg(), b.reg(), b.reg(), b.label());
    b.constant(one, Const::Num(1.0));
    b.emit(Op::BranchCompare { op: Compare::Lt, lhs: 0, rhs: one, when: true, to: base });
    b.binary(down, Arith::Sub, 0, one);
    b.get_global(callee, "f");
    b.call(sum, callee, [down, 1]);
    b.binary(sum, Arith::Add, 0, sum);
    b.ret([sum]);
    b.bind(base);
    b.emit(Op::Length { dst: sum, src: 1 });
    b.ret([sum]);
    expecting(b.finish().unwrap(), 1, &[(&[num(3.0), text("ab")], num(8.0))]);
}

#[test]
fn a_tail_call_is_a_marked_call_and_return() {
    let mut b = Builder::new("tail", 2);
    b.emit(Op::TailCall { callee: 0, receiver: None, args: Args::one(1) });
    let protos = encode(vec![b.finish().unwrap()]).unwrap();
    let code = &protos[0].code;
    assert!((1..code.len()).any(|i| lumen_vm::bytecode::insn::in_tail(code[i - 1], code[i])), "{:x?}", (0..code.len()).map(|i| code[i]).collect::<Vec<_>>());
}
