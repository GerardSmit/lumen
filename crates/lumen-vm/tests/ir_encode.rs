//! Modules made with the IR builder, written as bytecode with `ir::encode`, and run on the toy
//! language of `support/toy.rs`.

mod support;

use std::rc::Rc;

use lumen_vm::bytecode::Proto;
use lumen_vm::ir::encode::{self, Out, Placed, Target};
use lumen_vm::ir::{Args, Arith, Builder, Capture, Compare, Const, Function, Module, Op, Results};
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
            _ => Ok(false),
        }
    }
}

fn encode(functions: Vec<Function>) -> Result<Vec<Rc<Proto<Toy>>>, String> {
    let mut m = Module { functions, init: vec![0], ..Module::default() };
    m.prepare()?;
    encode::module(&mut m, &ToyTarget)
}

fn run(protos: &[Rc<Proto<Toy>>], args: &[Value]) -> Vec<Value> {
    let mut toy = Toy::default();
    toy.set_global("error", Value::Native(n_error));
    toy.set_global("sumdiff", Value::Native(n_sumdiff));
    run_fn(&mut toy, func(protos[0].clone()), args).unwrap_or_else(|e| panic!("threw {e:?}"))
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
