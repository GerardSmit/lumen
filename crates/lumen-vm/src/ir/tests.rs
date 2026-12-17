use super::*;
use crate::bytecode::jit::llvm::Compiler;
use lumen_codegen::llvm::Optimization;

fn module(functions: Vec<Function>) -> Module { Module { functions, init: vec![0], ..Module::default() } }

fn compile(m: Module) -> Result<Vec<u8>, String> {
    let mut c = Compiler::for_function(Optimization::None, "program", None)?;
    c.add_program(m)?;
    let m = c.finish()?;
    m.verify()?;
    m.bitcode()
}

#[test]
fn labels_become_places_and_dead_code_goes() {
    let mut b = Builder::new("f", 1);
    let end = b.label();
    b.jump(end);
    b.constant(0, "never");
    b.bind(end);
    b.ret([0]);
    let mut m = module(vec![b.finish().unwrap()]);
    m.prepare().unwrap();
    assert_eq!(m.functions[0].code.iter().map(|i| i.op.clone()).collect::<Vec<_>>(), [Op::Jump { to: 1 }, Op::Return { values: Args::one(0) }]);
}

#[test]
fn operands_can_be_anywhere() {
    let mut b = Builder::new("f", 3);
    b.call(1, 0, [2, 1]);
    b.emit(Op::Concat { dst: 0, parts: vec![2, 0, 2] });
    b.ret([0]);
    let mut m = module(vec![b.finish().unwrap()]);
    m.prepare().unwrap();
    let f = &m.functions[0];
    let call = f.code.iter().find_map(|i| match &i.op { Op::Call { callee, args, results, .. } => Some((*callee, args.clone(), *results)), _ => None }).unwrap();
    assert_eq!((call.1.regs, call.2), (vec![call.0 + 1, call.0 + 2], Results::one(call.0)));
    assert!(f.code.iter().any(|i| matches!(i.op, Op::Copy { dst: 1, src } if src == call.0)));
}

#[test]
fn consecutive_operands_cost_nothing() {
    let mut b = Builder::new("f", 3);
    b.call(0, 0, [1, 2]);
    b.ret([0]);
    let f = b.finish().unwrap();
    let mut m = module(vec![f.clone()]);
    m.prepare().unwrap();
    assert_eq!((m.functions[0].code.len(), m.functions[0].regs), (f.code.len(), f.regs));
}

fn rejected(build: impl FnOnce(&mut Builder)) -> String {
    let mut b = Builder::new("f", 1);
    build(&mut b);
    b.ret([0]);
    module(vec![b.finish().unwrap()]).prepare().unwrap_err()
}

#[test]
fn mistakes_name_their_place() {
    assert!(rejected(|b| { b.at(7, 0); b.emit(Op::GetCapture { dst: 0, index: 1 }); }).contains("line 7"));
    assert!(rejected(|b| b.emit(Op::Leave)).contains("not entered"));
    assert!(rejected(|b| b.emit(Op::Append { to: 0, items: Args::open(0, 0) })).contains("open values"));
    assert!(rejected(|b| b.emit(Op::Closure { dst: 0, function: 5, captures: vec![] })).contains("missing function"));
    assert!(rejected(|b| b.emit(Op::GetField { dst: 0, on: 0, name: Const::Int(1), called: false })).contains("not text"));
}

#[test]
fn every_operation_lowers() {
    use crate::aot_abi::dynamic as abi;
    let mut b = Builder::new("f", 0);
    let r = b.regs(8);
    let name = || Const::text("name");
    b.function().captures = 2;
    let ops = [
        Op::Nop, Op::Clear { first: r, count: 3 }, Op::NewCell { dst: 1, src: 0 }, Op::SetCell { cell: 1, src: 0 }, Op::GetCell { dst: 0, cell: 1, unset: true },
        Op::GetCapture { dst: 0, index: 0 }, Op::GetCapturedCell { dst: 0, index: 1 }, Op::SetCapturedCell { index: 1, src: 0 },
        Op::Closure { dst: 2, function: 0, captures: vec![Capture::Reg(2), Capture::Outer(0)] },
        Op::GetGlobal { dst: 0, name: name(), optional: true }, Op::SetGlobal { name: name(), src: 0 },
        Op::Binary { dst: 0, op: Arith::Shl, lhs: 1, rhs: Operand::Reg(2), in_place: false }, Op::Binary { dst: 0, op: Arith::Add, lhs: 1, rhs: Const::Num(1.0).into(), in_place: true },
        Op::Negate { dst: 0, src: 1 }, Op::Invert { dst: 0, src: 1 }, Op::Truth { dst: 0, src: 1, negate: true }, Op::Compare { dst: 0, op: Compare::Same, lhs: 1, rhs: 2 },
        Op::Convert { dst: 0, src: 1, to: abi::INT32, narrow: Narrow::Check }, Op::Length { dst: 0, src: 1 }, Op::Concat { dst: 0, parts: vec![] }, Op::Format { dst: 1, src: 2, quoted: true, spec: Some(0) },
        Op::GetIndex { dst: 0, on: 1, key: 2 }, Op::SetIndex { on: 0, key: 1, src: 2 }, Op::GetField { dst: 0, on: 1, name: name(), called: true }, Op::SetField { on: 0, name: name(), src: 1 },
        Op::Method { dst: 0, on: 2, name: name() }, Op::Delete { on: 0, key: 1, existed: 2 }, Op::Contains { dst: 0, item: 1, on: 2 },
        Op::GetSlice { dst: 0, on: 1, range: [4, 2, 3] }, Op::SetSlice { on: 0, range: [1, 2, 3], src: 4 }, Op::GetParent { dst: 0, receiver: 1, after: 2, name: name() },
        Op::Accessor { on: 0, key: 1, function: 2, setter: true }, Op::New { dst: 0, kind: abi::MAP, items: vec![1, 2, 3, 4] }, Op::NewObject { dst: 0, kind: abi::OBJECT, proto: 1 },
        Op::NewClass { dst: 0, name: name(), bases: vec![1] }, Op::NewFilled { dst: 0, count: 1, fill: Const::Nil }, Op::NewRepeated { dst: 0, kind: abi::LIST, count: 1, fill: 2 },
        Op::Append { to: 0, items: Args::run(1, 2) }, Op::Extend { to: 0, from: 1 }, Op::SetRun { on: 0, at: 1, items: Args::one(2) }, Op::CopyValue { dst: 0, src: 1 },
        Op::GetPrototype { dst: 0, src: 1 }, Op::SetPrototype { on: 0, proto: 1 }, Op::InstanceOf { dst: 0, src: 1, class: 2 },
        Op::Call { callee: 1, receiver: Some(0), args: Args::one(2), results: Results::Open }, Op::Append { to: 0, items: Args::open(1, 1) },
        Op::CallList { dst: 0, callee: 1, list: 2, names: Some(3) }, Op::Construct { dst: 0, class: 3, args: vec![1, 5] },
        Op::Varargs { results: Results::To { first: 1, count: 2 } }, Op::RestList { dst: 0, tuple: true }, Op::ArgCount { dst: 0 },
        Op::Iterate { dst: 0, src: 1, over: Over::Pairs }, Op::Next { dst: 1, iterator: 0, has: 2 }, Op::Unpack { first: 1, count: 3, src: 0, how: Spread::Rest(1) },
        Op::CloseIterator { iterator: 0, result: Some((1, 2)) }, Op::Yield { values: Args::one(0), results: Results::one(1) }, Op::Await { dst: 0, src: 1 }, Op::Delegate { dst: 0, src: 1 },
        Op::library(0, Intrinsic::Length, [1]), Op::Line { line: 3, chunk: name() },
    ];
    b.extend(ops);
    let (again, done, pad) = (b.label(), b.label(), b.label());
    b.enter(pad, 3);
    b.emit(Op::ForPrep { at: 0, exit: done });
    b.bind(again);
    b.emit(Op::BranchNil { test: 4, when: true, empty: true, to: done });
    b.emit(Op::BranchCompare { op: Compare::Strict, lhs: 0, rhs: 1, when: false, to: done });
    b.emit(Op::BranchCompare { op: Compare::Same, lhs: 0, rhs: 1, when: false, to: done });
    b.emit(Op::ForLoop { at: 0, body: again });
    b.bind(done);
    b.leave();
    let (step, body) = (b.label(), b.label());
    b.emit(Op::ForInPrep { at: 0, to: step });
    b.bind(body);
    b.branch(4, true, step);
    b.emit(Op::TailCall { callee: 4, args: Args::one(0) });
    b.bind(step);
    b.emit(Op::ForInNext { at: 0, count: 2 });
    b.emit(Op::ForInLoop { at: 0, body });
    b.fail(abi::OVERFLOW);
    b.bind(pad);
    b.emit(Op::Throw { value: 3, keeps_frames: true });
    let mut f = b.finish().unwrap();
    f.traits.asynchronous = true;
    let m = module(vec![f]);
    let shown = m.to_string();
    let text = compile(m).unwrap_or_else(|why| panic!("{why}\n{shown}"));
    for name in ["lumen_d1_unpack", "lumen_d1_await", "lumen_d1_set_slice"] {
        assert!(text.windows(name.len()).any(|w| w == name.as_bytes()), "{name}");
    }
}
