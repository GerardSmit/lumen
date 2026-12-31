use super::*;
use crate::bytecode::jit::llvm::Compiler;
use lumen_llvm::Optimization;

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
    m.fit();
    let f = &m.functions[0];
    let call = f.code.iter().find_map(|i| match &i.op { Op::Call { callee, args, results, .. } => Some((*callee, args.clone(), *results)), _ => None }).unwrap();
    assert_eq!((call.1.regs, call.2), (vec![call.0 + 1, call.0 + 2], Results::one(call.0)));
    assert!(f.code.iter().any(|i| matches!(i.op, Op::Copy { dst: 1, src } if src == call.0)));
}

#[test]
fn asking_for_a_field_reads_its_operands_anywhere_in_native_code() {
    let mut b = Builder::new("f", 3);
    b.emit(Op::library(0, Intrinsic::HasAttribute, [2, 1]));
    b.ret([0]);
    let mut m = module(vec![b.finish().unwrap()]);
    m.prepare().unwrap();
    let asked = |m: &Module| m.functions[0].code.iter().find_map(|i| match &i.op { Op::Library { args, .. } => Some(args.clone()), _ => None }).unwrap();
    let mut native = m.clone();
    native.fit_native();
    assert_eq!((asked(&native), native.functions[0].regs), (vec![2, 1], 3));
    m.fit();
    assert_eq!(asked(&m), [3, 4]);
    let types = infer::module(&native);
    assert_eq!(types[0].get(1, 0), Type::Bool);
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

#[test]
fn a_value_ends_where_it_is_read_for_the_last_time() {
    let mut b = Builder::new("f", 1);
    let (x, y, z) = (b.reg(), b.reg(), b.reg());
    b.get_global(x, "g");
    b.copy(y, x);
    b.copy(z, y);
    b.ret([z, y]);
    let f = b.finish().unwrap();
    let ends = live::Ends::of(&f);
    let at = |is: &dyn Fn(&Op) -> bool| f.code.iter().position(|i| is(&i.op)).unwrap();
    let (first, second) = (at(&|op| *op == Op::Copy { dst: y, src: x }), at(&|op| *op == Op::Copy { dst: z, src: y }));
    let ret = at(&|op| matches!(op, Op::Return { .. }));
    // The parameter stays; `x` ends at its copy, `y` at the return.
    assert!(!ends.ends(first, 0));
    assert!(ends.ends(first, x));
    assert!(!ends.ends(second, y));
    assert!(ends.ends(ret, y) && ends.ends(ret, z));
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
    assert!(rejected(|b| b.emit(Op::NextAsync { dst: 0, iterator: 0, has: 0 })).contains("not asynchronous"));
    assert!(rejected(|b| b.emit(Op::Append { to: 0, items: Args::open(0, 0) })).contains("open values"));
    assert!(rejected(|b| b.emit(Op::Closure { dst: 0, function: 5, captures: vec![] })).contains("missing function"));
    assert!(rejected(|b| b.emit(Op::GetField { dst: 0, on: 0, name: Const::Int(1), called: false })).contains("not text"));
    assert!(rejected(|b| b.get_global(0, Const::Symbol("each".into()))).contains("not text"));
    assert!(rejected(|b| b.constant(0, Const::Tuple(vec![instance(vec![])]))).contains("inside another constant"));
    assert!(rejected(|b| b.emit(Op::Binary { dst: 0, op: Arith::Add, lhs: 0, rhs: instance(vec![]).into(), in_place: false })).contains("an instance as an operand"));
}

fn instance(fields: Vec<(&str, Const)>) -> Const {
    let fields = fields.into_iter().map(|(name, value)| (name.to_owned(), value)).collect();
    Const::Value(Box::new(Instance { prototype: "proto".into(), fields }))
}

#[test]
fn instances_are_made_where_values_are_tables() {
    use crate::aot_abi::dynamic::VALUE;
    let mut b = Builder::new("f", 1);
    b.at(3, 0);
    b.constant(0, instance(vec![("x", Const::Num(1.5)), ("inner", instance(vec![("y", Const::Int(2))])), ("z", Const::Int(3))]));
    b.ret([0]);
    let mut m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::Const { value: Const::Value(_), .. })), 1);

    m.spell();
    let f = &m.functions[0];
    let global = |dst| Op::GetGlobal { dst, name: Const::text("proto"), optional: false };
    let set = |on, name: &str, src| Op::SetField { on, name: Const::text(name), src };
    let made: Vec<Op> = f.code[..f.code.len() - 1].iter().map(|i| i.op.clone()).collect();
    assert_eq!(made, [
        global(1), Op::NewObject { dst: 0, kind: VALUE, proto: 1 },
        Op::Const { dst: 1, value: Const::Num(1.5) }, set(0, "x", 1),
        global(2), Op::NewObject { dst: 1, kind: VALUE, proto: 2 }, Op::Const { dst: 2, value: Const::Int(2) }, set(1, "y", 2), set(0, "inner", 1),
        Op::Const { dst: 1, value: Const::Int(3) }, set(0, "z", 1),
    ]);
    assert_eq!(f.regs, 3);
    assert!(f.code.iter().all(|i| i.at.line == 3));
}

const PRIVATE: Private = Private { class: 0, index: 1, shared: false };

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
        Op::GetStatic { dst: 0, index: 0, unset: false, once: false }, Op::SetGlobal { name: name(), src: 0 }, Op::GetStatic { dst: 1, index: 1, unset: true, once: true }, Op::SetGlobal { name: name(), src: 1 }, Op::SetStatic { index: 1, src: 0 },
        Op::Closure { dst: 2, function: 0, captures: vec![Capture::Reg(2), Capture::Outer(0)] }, Op::Closure { dst: 2, function: 1, captures: vec![] },
        Op::GetGlobal { dst: 0, name: name(), optional: true }, Op::SetGlobal { name: name(), src: 0 },
        Op::Binary { dst: 0, op: Arith::Shl, lhs: 1, rhs: Operand::Reg(2), in_place: false }, Op::Binary { dst: 0, op: Arith::Add, lhs: 1, rhs: Const::Num(1.0).into(), in_place: true },
        Op::Negate { dst: 0, src: 1 }, Op::Invert { dst: 0, src: 1 }, Op::Truth { dst: 0, src: 1, negate: true }, Op::Compare { dst: 0, op: Compare::Same, lhs: 1, rhs: 2 },
        Op::Convert { dst: 0, src: 1, to: abi::INT32, narrow: Narrow::Check }, Op::Length { dst: 0, src: 1 }, Op::Concat { dst: 0, parts: vec![] }, Op::Format { dst: 1, src: 2, quoted: true, spec: Some(0) },
        Op::GetIndex { dst: 0, on: 1, key: 2 }, Op::SetIndex { on: 0, key: 1, src: 2 }, Op::GetField { dst: 0, on: 1, name: name(), called: true }, Op::SetField { on: 0, name: name(), src: 1 },
        Op::Method { dst: 0, on: 2, name: name() }, Op::Delete { on: 0, key: 1, existed: 2 }, Op::Contains { dst: 0, item: 1, on: 2 },
        Op::GetSlice { dst: 0, on: 1, range: [4, 2, 3] }, Op::SetSlice { on: 0, range: [1, 2, 3], src: 4 }, Op::GetParent { dst: 0, receiver: 1, after: 2, name: name() },
        Op::Accessor { on: 0, key: 1, function: 2, setter: true, enumerable: false }, Op::CheckSet { src: 0, name: name() }, Op::Release { src: 0 }, Op::New { dst: 0, kind: abi::MAP, items: vec![1, 2, 3, 4] }, Op::NewObject { dst: 0, kind: abi::OBJECT, proto: 1 }, Op::text(2, "name"), Op::NewInstance { dst: 0, proto: 1, items: vec![2, 3] }, Op::NewInstance { dst: 0, proto: 1, items: vec![] }, Op::NewSized { dst: 0, kind: abi::MAP, items: 1, keys: 2 }, Op::Reached,
        Op::NewClass { dst: 0, name: name(), bases: vec![1], members: None }, Op::GetPrivate { dst: 0, on: 1, class: 2, member: PRIVATE }, Op::SetPrivate { on: 0, class: 1, member: PRIVATE, src: 2 }, Op::NewFilled { dst: 0, count: 1, fill: Const::Nil }, Op::NewRepeated { dst: 0, kind: abi::LIST, count: 1, fill: 2 },
        Op::Append { to: 0, items: Args::run(1, 2) }, Op::Extend { to: 0, from: 1 }, Op::SetRun { on: 0, at: 1, items: Args::one(2) }, Op::CopyValue { dst: 0, src: 1 },
        Op::GetPrototype { dst: 0, src: 1 }, Op::SetPrototype { on: 0, proto: 1 }, Op::InstanceOf { dst: 0, src: 1, class: 2 },
        Op::Call { callee: 1, receiver: Some(0), args: Args::one(2), results: Results::Open }, Op::Append { to: 0, items: Args::open(1, 1) },
        Op::CallList { dst: 0, callee: 1, receiver: None, parts: vec![Part::All(2)], names: Some(3) }, Op::Construct { dst: 0, class: 3, args: vec![1, 5] },
        Op::Expand { dst: 5, src: 2 }, Op::CallList { dst: 0, callee: 1, receiver: Some(3), parts: vec![Part::One(2), Part::All(5), Part::One(0)], names: None },
        Op::ConstructList { dst: 0, class: 3, parts: vec![Part::All(5), Part::One(1)] }, Op::NewList { dst: 1, parts: vec![Part::One(0), Part::All(5)] },
        Op::InitializeList { ran: 0, class: 3, member: name(), object: 1, target: 4, parts: vec![Part::All(5), Part::One(2)] },
        Op::Initialize { ran: 0, class: 3, member: name(), object: 1, target: 4, args: vec![5, 2] },
        Op::Instance { dst: 0, init: 2, class: 0, asks: false }, Op::Instance { dst: 1, init: 2, class: 0, asks: true }, Op::FindInitializer { dst: 1, class: 1, member: name(), asks: false }, Op::FindInitializer { dst: 0, class: 1, member: name(), asks: true },
        Op::HasAccessor { dst: 0, on: 1, name: name(), setter: false, function: 1 }, Op::SetGlobal { name: name(), src: 0 }, Op::HasAccessor { dst: 1, on: 1, name: name(), setter: true, function: 0 }, Op::SetGlobal { name: name(), src: 1 }, Op::FindAccessor { dst: 1, on: 1, name: name(), setter: false }, Op::FindAccessor { dst: 0, on: 1, name: name(), setter: true },
        Op::Varargs { results: Results::To { first: 1, count: 2 } }, Op::RestList { dst: 0, tuple: true }, Op::ArgCount { dst: 0 }, Op::RestCount { dst: 0 },
        Op::Intact { dst: 0, steps: false }, Op::Intact { dst: 0, steps: true }, Op::IsClosure { dst: 0, src: 1, function: 0 }, Op::StepsPlainly { dst: 0, src: 1 }, Op::RunsBound { dst: 0, src: 1, index: 2 }, Op::CaptureOf { dst: 0, closure: 1, function: 0, index: 1, cell: true },
        Op::Iterate { dst: 0, src: 1, over: Over::Pairs }, Op::Next { dst: 1, iterator: 0, has: 2 }, Op::Unpack { first: 1, count: 3, src: 0, how: Spread::Rest(1) },
        Op::CloseIterator { iterator: 0, result: Some((1, 2)) }, Op::Yield { values: Args::one(0), results: Results::one(1) }, Op::Await { dst: 0, src: 1 }, Op::Delegate { dst: 0, src: 1 },
        Op::Increment { dst: 0, src: 1, by: -1 }, Op::Increment { dst: 2, src: 2, by: 1 }, Op::Define { on: 0, key: 1, src: 2, enumerable: false },
        Op::NewCopy { dst: 0, kind: abi::OBJECT, from: 1, room: 2 }, Op::NewCopy { dst: 1, kind: abi::MAP, from: 1, room: 0 }, Op::DefineField { on: 0, name: name(), src: 2 },
        Op::IterateAsync { dst: 0, src: 1 }, Op::NextAsync { dst: 1, iterator: 0, has: 2 }, Op::NextAsync { dst: 0, iterator: 0, has: 2 }, Op::CloseAsync { iterator: 0 },
        Op::IsKind { dst: 4, src: 1, kinds: Kinds::of(&[abi::ON_TEXT, abi::ON_NIL]), negate: true }, Op::SetGlobal { name: name(), src: 4 },
        Op::RunsNative { dst: 0, callee: 1, id: Intrinsic::ListMap, on: Some(2) }, Op::SetGlobal { name: name(), src: 0 },
        Op::RunsNative { dst: 1, callee: 1, id: Intrinsic::Floor, on: None }, Op::SetGlobal { name: name(), src: 1 },
        Op::library(0, Intrinsic::Length, [1]), Op::Line { line: 3, chunk: name() },
        Op::Literal { dst: 0, value: Const::Spelled(std::sync::Arc::new("{ a: [1, .5, 'x'], \"b\": !0, }".into())).into(), maps: abi::OBJECT },
        Op::Literal { dst: 0, value: Const::Map(vec![(name(), Const::List(vec![Const::Int(1)]))]).into(), maps: abi::OBJECT },
        Op::Literal { dst: 0, value: Const::Regex { source: b"a+".into(), flags: b"g".into() }.into(), maps: abi::OBJECT },
    ];
    b.extend(ops);
    let (again, done, pad) = (b.label(), b.label(), b.label());
    let original = b.label();
    b.emit(Op::GuardInstance { dst: 7, class: 1, values: vec![2], span: 1, other: original });
    b.bind(original);
    let (asks, found) = (b.label(), b.label());
    b.emit(Op::GetInherited { dst: 5, proto: 1, name: name(), other: asks });
    b.emit(Op::Jump { to: found });
    b.bind(asks);
    b.emit(Op::GetField { dst: 5, on: 0, name: name(), called: true });
    b.bind(found);
    b.enter(pad, 3);
    b.emit(Op::ForPrep { at: 0, exit: done });
    b.bind(again);
    use Intrinsic as I;
    for (id, kind) in [(I::ListPush, abi::ON_LIST), (I::ListPop, abi::ON_LIST), (I::TextSlice, abi::ON_LIST), (I::TextConcat, abi::ON_LIST),
        (I::ListReverse, abi::ON_LIST), (I::ListShift, abi::ON_LIST), (I::TextUnitAt, abi::ON_TEXT), (I::MapGet, abi::ON_MAP),
        (I::TextCodePointAt, abi::ON_TEXT), (I::TextCharAt, abi::ON_TEXT), (I::TextAt, abi::ON_LIST), (I::TextSlice, abi::ON_TEXT),
        (I::TextBetween, abi::ON_TEXT), (I::TextSubstringBack, abi::ON_TEXT), (I::TextConcat, abi::ON_TEXT), (I::TextRepeat, abi::ON_TEXT),
        (I::TextLower, abi::ON_TEXT), (I::TextUpper, abi::ON_TEXT), (I::TextTrim, abi::ON_TEXT), (I::TextTrimStart, abi::ON_TEXT),
        (I::TextTrimEnd, abi::ON_TEXT), (I::TextPadStart, abi::ON_TEXT), (I::TextPadEnd, abi::ON_TEXT), (I::TextJoin, abi::ON_LIST),
        (I::PatternSplit, abi::ON_TEXT), (I::PatternReplace, abi::ON_TEXT), (I::PatternReplaceAll, abi::ON_TEXT), (I::TextFindLast, abi::ON_LIST),
        (I::NumberToRadix, abi::ON_NUMBER), (I::NumberToFixed, abi::ON_NUMBER),
        (I::TextFind, abi::ON_TEXT), (I::TextContains, abi::ON_TEXT), (I::TextStartsWith, abi::ON_TEXT), (I::TextEndsWith, abi::ON_TEXT), (I::TextCollate, abi::ON_TEXT),
        (I::PatternTest, abi::ON_REGEX), (I::PatternExec, abi::ON_REGEX),
        (I::MapHas, abi::ON_SET), (I::MapSet, abi::ON_MAP), (I::MapDelete, abi::ON_MAP), (I::SetAdd, abi::ON_SET)] {
        for callee in [None, Some(3)] {
            let (other, end) = (b.label(), b.label());
            let args = (5..5 + attempted(id).unwrap().end()).collect();
            b.emit(Op::Attempt { dst: 4, id, on: 1, kinds: Kinds::of(&[kind]), callee, args, other });
            b.emit(Op::SetGlobal { name: name(), src: 4 });
            b.emit(Op::Jump { to: end });
            b.bind(other);
            b.emit(Op::Nop);
            b.bind(end);
        }
    }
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
    b.emit(Op::TailCall { callee: 4, receiver: None, args: Args::one(0) });
    b.bind(step);
    b.emit(Op::ForInNext { at: 0, count: 2 });
    b.emit(Op::ForInLoop { at: 0, body });
    b.fail(abi::OVERFLOW);
    b.bind(pad);
    b.emit(Op::Throw { value: 3, keeps_frames: true });
    let mut f = b.finish().unwrap();
    f.traits.asynchronous = true;
    let mut g = Builder::new("g", 2);
    g.emit(Op::NewTarget { dst: 0 });
    g.emit(Op::Running { dst: 1 });
    g.ret([0, 1]);
    let m = Module { statics: 2, ..module(vec![f, g.finish().unwrap()]) };
    let shown = m.to_string();
    let text = compile(m).unwrap_or_else(|why| panic!("{why}\n{shown}"));
    for name in [
        "lumen_d1_unpack", "lumen_d1_await", "lumen_d1_set_slice", "lumen_d1_increment", "lumen_d1_define", "lumen_d1_get_private", "lumen_d1_set_private", "lumen_d1_new_target",
        "lumen_d1_iterate_async", "lumen_d1_next_async", "lumen_d1_close_iterator", "lumen_d1_is_kind", "lumen_d1_runs_native", "lumen_d1_get_static", "lumen_d1_set_static",
    ] {
        assert!(text.windows(name.len()).any(|w| w == name.as_bytes()), "{name}");
    }
}

#[test]
fn a_static_has_to_be_one_of_the_module() {
    let with = |op| {
        let mut b = Builder::new("f", 0);
        b.reg();
        b.emit(op);
        b.ret([0]);
        Module { statics: 1, ..module(vec![b.finish().unwrap()]) }.check()
    };
    let read = |index| with(Op::GetStatic { dst: 0, index, unset: true, once: false });
    assert!(read(0).is_ok() && with(Op::SetStatic { index: 0, src: 0 }).is_ok());
    assert!(read(1).is_err() && with(Op::SetStatic { index: 1, src: 0 }).is_err());
}

#[test]
fn retained_function_text_lowers_with_the_closure() {
    let mut main = Builder::new("main", 0);
    let (f, s) = (main.reg(), main.reg());
    main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    main.emit(Op::library(s, Intrinsic::FunctionSource, [f]));
    main.set_global("spelling", s);
    main.ret(Args::none());
    let mut body = Builder::new("identity", 1);
    body.ret([0]);
    let mut body = body.finish().unwrap();
    body.source = Some(FunctionSource { text: Arc::from("x => x"), start: 0, end: 6 });
    let mut m = module(vec![main.finish().unwrap(), body]);
    compile(m.clone()).unwrap();
    m.functions[1].source.as_mut().unwrap().end = 7;
    assert!(m.check().unwrap_err().contains("function source range"));
}

#[test]
fn an_initializer_runs_on_an_object_that_is_there() {
    let mut main = Builder::new("main", 0);
    let f = main.reg();
    main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    main.set_global("f", f);
    main.ret(Args::none());
    let mut b = Builder::new("f", 4);
    let ran = b.reg();
    b.emit(Op::Initialize { ran, class: 0, member: Const::text("start"), object: 1, target: 2, args: vec![3] });
    b.ret(vec![ran, 1]);
    let text = compile(module(vec![main.finish().unwrap(), b.finish().unwrap()])).unwrap();
    for name in ["lumen_d1_initialize_enter", "lumen_d1_construct_leave"] {
        assert!(text.windows(name.len()).any(|w| w == name.as_bytes()), "{name}");
    }
}

#[test]
fn a_returned_call_is_a_call_for_one_value_and_its_return() {
    let mut b = Builder::new("tail", 2);
    let again = b.here();
    let done = b.label();
    b.branch(0, false, done);
    b.emit(Op::TailCall { callee: 1, receiver: None, args: Args::one(0) });
    b.bind(done);
    b.jump(again);
    let mut m = module(vec![b.finish().unwrap()]);
    m.return_calls();
    let code: Vec<_> = m.functions[0].code.iter().map(|i| &i.op).filter(|op| !matches!(op, Op::Line { .. })).collect();
    assert!(matches!(code[..], [
        Op::Branch { to: 3, .. },
        Op::Call { callee: 1, receiver: None, results: Results::To { first: 1, count: 1 }, .. },
        Op::Return { .. }, Op::Jump { to: 0 },
    ]), "{code:?}");
    compile(m).unwrap();
}

fn lowers(f: Function) -> Module {
    let m = module(vec![f]);
    let shown = m.to_string();
    let mut prepared = m.clone();
    prepared.prepare().unwrap_or_else(|why| panic!("{why}\n{shown}"));
    compile(m).unwrap_or_else(|why| panic!("{why}\n{shown}"));
    prepared
}

fn count(m: &Module, is: impl Fn(&Op) -> bool) -> usize { m.functions[0].code.iter().filter(|i| is(&i.op)).count() }

fn work(b: &mut Builder, name: &str) {
    let mark = b.mark();
    let t = b.reg();
    b.get_global(t, name);
    b.call(t, t, Args::none());
    b.release(mark);
}

#[test]
fn jumps_leave_a_loop_through_blocks_that_run_last() {
    let mut b = Builder::new("f", 1);
    let (head, end, kept, next, catch, done) = (b.label(), b.label(), b.label(), b.label(), b.label(), b.label());
    let error = b.reg();
    b.open_targets(&[end]);
    b.bind(head);
    b.open_targets(&[head]);
    b.open_finally();
    b.branch(0, false, kept);
    b.exit(end);
    b.bind(kept);
    b.branch(0, true, next);
    b.exit(head);
    b.bind(next);
    b.open_try(catch, error);
    work(&mut b, "body");
    b.exit(head);
    b.close_try();
    b.jump(done);
    b.bind(catch);
    b.exit(end);
    b.bind(done);
    b.begin_last();
    work(&mut b, "after");
    b.end_last();
    b.close_targets();
    b.jump(head);
    b.close_targets();
    b.bind(end);
    b.ret([0]);
    let m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::BranchCompare { .. })), 3);
    assert_eq!(count(&m, |op| matches!(op, Op::Throw { keeps_frames: true, .. })), 1);
}

#[test]
fn a_return_passes_every_block_that_runs_last() {
    let mut b = Builder::new("f", 2);
    b.open_finally();
    b.open_finally();
    b.exit_return([0, 1]);
    b.begin_last();
    work(&mut b, "inner");
    b.end_last();
    b.begin_last();
    work(&mut b, "outer");
    b.end_last();
    let m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::Unpack { count: 2, .. })), 2);
    assert_eq!(count(&m, |op| matches!(op, Op::Return { .. })), 2);

    let mut b = Builder::new("g", 1);
    b.open_finally();
    b.exit_return([0]);
    b.begin_last();
    b.end_last();
    lowers(b.finish().unwrap());
}

#[test]
fn a_way_out_of_the_last_part_replaces_the_pending_one() {
    let mut b = Builder::new("f", 1);
    b.open_finally();
    work(&mut b, "body");
    b.begin_last();
    b.exit_return([0]);
    b.end_last();
    let m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::Throw { .. })), 0);
    assert_eq!(count(&m, |op| matches!(op, Op::Return { .. })), 1);

    let mut b = Builder::new("g", 1);
    let (head, end) = (b.label(), b.label());
    b.open_targets(&[head, end]);
    b.bind(head);
    b.open_finally();
    work(&mut b, "body");
    b.exit(head);
    b.begin_last();
    b.exit(end);
    b.end_last();
    b.jump(head);
    b.close_targets();
    b.bind(end);
    let m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::Throw { .. })), 0);
}

fn iterator_loop(name: &str, asynchronous: bool) -> Function {
    let mut b = Builder::new(name, 1);
    let (it, value, has) = (b.reg(), b.reg(), b.reg());
    let (head, end, kept, next, catch, again) = (b.label(), b.label(), b.label(), b.label(), b.label(), b.label());
    let cleanup = if asynchronous { Cleanup::AsyncIterator(it) } else { Cleanup::Iterator(it) };
    b.emit(if asynchronous { Op::IterateAsync { dst: it, src: 0 } } else { Op::Iterate { dst: it, src: 0, over: Over::Default } });
    b.open_targets(&[end]);
    b.bind(head);
    b.emit(if asynchronous { Op::NextAsync { dst: value, iterator: it, has } } else { Op::Next { dst: value, iterator: it, has } });
    b.branch(has, false, end);
    b.open_cleanup(cleanup);
    b.open_targets(&[again]);
    b.branch(value, false, kept);
    b.exit(end);
    b.bind(kept);
    b.branch(value, true, next);
    b.exit(again);
    b.bind(next);
    b.branch(value, true, catch);
    b.exit_return([value]);
    b.bind(catch);
    work(&mut b, "body");
    b.bind(again);
    b.close_targets();
    b.close_cleanup();
    b.jump(head);
    b.close_targets();
    b.bind(end);
    let mut f = b.finish().unwrap();
    f.traits.asynchronous = asynchronous;
    f
}

#[test]
fn an_iterator_is_closed_by_every_way_out_but_the_end() {
    let m = lowers(iterator_loop("f", false));
    assert_eq!(count(&m, |op| matches!(op, Op::CloseIterator { .. })), 3);
    let m = lowers(iterator_loop("g", true));
    assert_eq!(count(&m, |op| matches!(op, Op::CloseAsync { .. })), 3);
}

#[test]
fn a_generator_can_yield_inside_what_it_guards() {
    let mut b = Builder::new("f", 1);
    let (it, got) = (b.reg(), b.reg());
    b.emit(Op::Iterate { dst: it, src: 0, over: Over::Default });
    b.open_cleanup(Cleanup::Iterator(it));
    b.open_finally();
    b.emit(Op::Yield { values: Args::one(0), results: Results::one(got) });
    b.exit_return([got]);
    b.begin_last();
    work(&mut b, "after");
    b.end_last();
    b.close_cleanup();
    let mut f = b.finish().unwrap();
    f.traits.generator = true;
    let m = lowers(f);
    assert_eq!(count(&m, |op| matches!(op, Op::CloseIterator { .. })), 2);
}

#[test]
fn open_values_can_only_leave_handlers() {
    let mut b = Builder::new("f", 1);
    let (catch, error) = (b.label(), b.reg());
    b.open_try(catch, error);
    b.emit(Op::Call { callee: 0, receiver: None, args: Args::none(), results: Results::Open });
    b.exit_return(Args::open(0, 0));
    b.close_try();
    b.bind(catch);
    lowers(b.finish().unwrap());
}

fn unbalanced(build: impl FnOnce(&mut Builder)) -> String {
    let mut b = Builder::new("f", 1);
    build(&mut b);
    b.finish().unwrap_err()
}

#[test]
fn unbalanced_exits_are_errors() {
    assert!(unbalanced(|b| b.close_try()).starts_with("f:"));
    assert!(unbalanced(|b| b.close_cleanup()).contains("open_cleanup"));
    assert!(unbalanced(|b| b.close_targets()).contains("open_targets"));
    assert!(unbalanced(|b| b.end_last()).contains("begin_last"));
    assert!(unbalanced(|b| { b.open_finally(); b.end_last(); }).contains("begin_last"));
    assert!(unbalanced(|b| b.exit(3)).contains("not open"));
    assert!(unbalanced(|b| b.open_targets(&[1])).contains("never closed"));
    assert!(unbalanced(|b| {
        b.open_finally();
        b.exit_return(Args::open(0, 0));
        b.begin_last();
        b.end_last();
    })
    .contains("collect"));
}

fn writer(name: &str, rules: Option<Rules>) -> Function {
    use crate::aot_abi::dynamic as abi;
    let mut b = Builder::new(name, 0);
    let (on, key, value) = (b.reg(), b.reg(), b.reg());
    b.emit(Op::New { dst: on, kind: abi::MAP, items: vec![] });
    b.constant(key, "k");
    b.emit(Op::Const { dst: value, value: Const::Int(1) });
    b.emit(Op::SetIndex { on, key, src: value });
    b.ret([on]);
    let mut f = b.finish().unwrap();
    f.rules = rules;
    f
}

fn calls_second(mut main: Function) -> Function {
    let t = main.regs;
    main.regs += 1;
    let at = main.code.len() - 1;
    let inst = |op| Inst { op, at: Position::default(), rules: None };
    main.code.splice(at..at, [
        inst(Op::Closure { dst: t, function: 1, captures: vec![] }),
        inst(Op::Call { callee: t, receiver: None, args: Args::none(), results: Results::one(t) }),
    ]);
    main
}

fn lowers_module(m: Module) -> Module {
    let shown = m.to_string();
    let mut prepared = m.clone();
    prepared.prepare().unwrap_or_else(|why| panic!("{why}\n{shown}"));
    compile(m).unwrap_or_else(|why| panic!("{why}\n{shown}"));
    prepared
}

#[test]
fn a_function_can_follow_rules_the_module_does_not() {
    let (strict, lax) = (Rules::default(), Rules::default().with(Rules::IGNORED_WRITES));
    let m = Module { rules: strict, init: vec![0], functions: vec![calls_second(writer("strict", None)), writer("quiet", Some(lax))], ..Module::default() };
    let m = lowers_module(m);
    let (strict_function, lax_function) = (&m.functions[0], &m.functions[1]);
    let write = |f: &Function| f.code.iter().position(|i| matches!(i.op, Op::SetIndex { .. })).unwrap();
    assert_eq!(m.rules_at(strict_function, write(strict_function)), strict);
    assert_eq!(m.rules_at(lax_function, write(lax_function)), lax);
    assert_eq!(m.rule_sets(), [strict, lax]);
}

#[test]
fn an_operation_can_follow_rules_of_its_own() {
    use crate::aot_abi::dynamic as abi;
    let (strict, lax) = (Rules::default(), Rules::default().with(Rules::IGNORED_WRITES));
    let mut b = Builder::new("mixed", 0);
    let (on, key, value) = (b.reg(), b.reg(), b.reg());
    b.emit(Op::New { dst: on, kind: abi::MAP, items: vec![] });
    b.constant(key, "k");
    b.emit(Op::Const { dst: value, value: Const::Int(1) });
    b.rules(Some(lax));
    b.emit(Op::SetIndex { on, key, src: value });
    b.rules(None);
    b.emit(Op::SetIndex { on, key, src: value });
    b.ret([on]);
    let mut f = b.finish().unwrap();
    f.rules = Some(strict);
    let m = lowers_module(Module { rules: strict, init: vec![0], functions: vec![f], ..Module::default() });
    let f = &m.functions[0];
    let writes: Vec<usize> = (0..f.code.len()).filter(|&pc| matches!(f.code[pc].op, Op::SetIndex { .. })).collect();
    assert_eq!(writes.len(), 2);
    assert_eq!((m.rules_at(f, writes[0]), m.rules_at(f, writes[1])), (lax, strict));
    assert_eq!(m.rule_sets(), [strict, lax]);
}

#[test]
fn an_operation_beats_its_function_and_the_function_beats_the_module() {
    let (a, b, c) = (Rules::default(), Rules::default().with(Rules::IGNORED_WRITES), Rules::default().with(Rules::SPARSE_LISTS));
    let mut f = writer("f", Some(b));
    f.code[3].rules = Some(c);
    let m = Module { rules: a, functions: vec![f], ..Module::default() };
    let f = &m.functions[0];
    assert_eq!((m.rules_at(f, 0), m.rules_at(f, 3)), (b, c));
    assert_eq!(m.function_rules(f), b);
    assert_eq!(m.function_rules(&Function::default()), a);
    assert_eq!(m.rule_sets(), [a, b, c]);
}

#[test]
fn rules_that_describe_data_cannot_differ() {
    let own = Rules::default().with(Rules::DOUBLE_NUMBERS);
    let why = module(vec![writer("number_maker", Some(own))]).prepare().unwrap_err();
    assert!(why.contains("number_maker") && why.contains("DOUBLE_NUMBERS"), "{why}");

    let mut f = writer("indexer", None);
    f.code[3].rules = Some(Rules::new(1, 0, NumberFormat::Shortest));
    let why = module(vec![f]).prepare().unwrap_err();
    assert!(why.contains("indexer") && why.contains("index base"), "{why}");

    let printed = Module { functions: vec![writer("quiet", Some(Rules::default().with(Rules::IGNORED_WRITES)))], ..Module::default() }.to_string();
    assert!(printed.contains("IGNORED_WRITES"), "{printed}");
}

/// A function of `params` parameters named `a`, `b`, ... that returns its first parameter.
fn signature(params: usize) -> Builder {
    let mut b = Builder::new("f", params);
    b.function().names = (0..params).map(|i| char::from(b'a' + i as u8).to_string()).collect();
    b.ret([0]);
    b
}

#[test]
fn constant_defaults_belong_to_the_function_and_are_printed() {
    let mut b = signature(3);
    b.function().required = 1;
    b.function().defaults = vec![None, Some(Const::Int(7)), Some(Const::text("fallback"))];
    let f = b.finish().unwrap();
    let shown = lowers(f.clone()).to_string();
    assert!(shown.contains("a, b = 7i64, c = \"fallback\""), "{shown}");

    let twin = Function { name: "g".into(), ..f.clone() };
    compile(Module { functions: vec![f, twin], init: vec![0], ..Module::default() }).unwrap();
}

#[test]
fn a_default_that_is_code_asks_whether_the_parameter_was_given() {
    let mut b = Builder::new("f", 2);
    b.function().traits.marks_missing = true;
    b.function().required = 1;
    let given = b.label();
    b.branch_given(1, given);
    b.constant(1, "computed");
    b.bind(given);
    b.ret([1]);
    let m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::BranchGiven { param: 1, to } if *to == 2)), 1);
    assert!(m.to_string().contains("marks-missing"));
}

#[test]
fn a_register_that_held_what_may_be_unset_is_set_after_every_way_wrote_it() {
    let mut b = Builder::new("f", 1);
    b.function().captures = 1;
    let r = b.reg();
    b.emit(Op::GetCapture { dst: r, index: 0 });
    let (other, end) = (b.label(), b.label());
    b.branch(0, true, other);
    b.constant(r, Const::Int(1));
    b.jump(end);
    b.bind(other);
    b.constant(r, Const::Int(2));
    b.bind(end);
    b.ret([r]);
    let f = b.finish().unwrap();
    let holes = super::inline::Holes::of(&f);
    let ret = f.code.iter().rposition(|i| matches!(i.op, Op::Return { .. })).unwrap();
    assert!(holes.at(&f, 1, r));
    assert!(!holes.at(&f, ret, r), "{f:?}");
}

#[test]
fn only_a_variable_that_can_be_unset_is_checked() {
    let checks = |m: &Module| count(m, |op| matches!(op, Op::CheckSet { .. }));
    let mut b = Builder::new("f", 1);
    let (x, y) = (b.reg(), b.reg());
    b.constant(x, Const::Hole);
    b.constant(y, Const::Hole);
    let end = b.label();
    b.constant(x, Const::Int(1));
    b.branch(0, true, end);
    b.copy(y, 0);
    b.bind(end);
    b.check_set(0, "a");
    b.check_set(x, "x");
    b.check_set(y, "y");
    b.check_set(y, "y");
    b.ret([x, y]);
    let m = lowers(b.finish().unwrap());
    assert_eq!(checks(&m), 1, "{m}");

    // A handler sees the variable as it was before the assignment that failed.
    let mut b = Builder::new("f", 1);
    let (x, e) = (b.reg(), b.reg());
    let handler = b.label();
    b.constant(x, Const::Hole);
    b.open_try(handler, e);
    b.call(x, 0, []);
    b.check_set(x, "x");
    b.close_try();
    b.ret([x]);
    b.bind(handler);
    b.check_set(x, "x");
    b.ret([x]);
    let m = lowers(b.finish().unwrap());
    assert_eq!(checks(&m), 1, "{m}");

    // A parameter that was not given is unset until something sets it.
    let mut b = Builder::new("f", 2);
    b.function().traits.marks_missing = true;
    b.function().required = 1;
    let given = b.label();
    b.check_set(1, "b");
    b.branch_given(1, given);
    b.constant(1, "computed");
    b.bind(given);
    b.check_set(1, "b");
    b.ret([1]);
    let m = lowers(b.finish().unwrap());
    assert_eq!(checks(&m), 1, "{m}");
}

#[test]
fn parameters_can_be_positional_only_named_only_and_collect_the_rest() {
    let mut b = signature(4);
    {
        let f = b.function();
        f.only_positional = 1;
        f.only_named = 1;
        f.required = 2;
        f.defaults = vec![None, None, None, Some(Const::Nil)];
        f.traits.collects_named = true;
    }
    b.reg();
    let shown = lowers(b.finish().unwrap()).to_string();
    assert!(shown.contains("positional a, b, c, named d = nil"), "{shown}");
    assert!(shown.contains("collects-named"), "{shown}");
}

#[test]
fn mistakes_in_how_arguments_bind_are_rejected() {
    let said = |why: String, part: &str| assert!(why.contains(part), "{part} in {why}");
    said(rejected(|b| { let at = b.here(); b.branch_given(0, at); }), "does not mark missing parameters");
    said(rejected(|b| { b.function().traits.marks_missing = true; b.function().regs = 3; let at = b.here(); b.branch_given(2, at); }), "no parameter");
    said(rejected(|b| b.function().defaults = vec![Some(Const::Nil)]), "required and has a default");
    said(rejected(|b| { b.function().required = 0; b.function().defaults = vec![Some(Const::List(vec![]))]; }), "can change");
    said(rejected(|b| { b.function().required = 0; b.function().defaults = vec![Some(Const::Map(vec![]))]; }), "can change");
    said(rejected(|b| { b.function().required = 0; b.function().defaults = vec![Some(Const::Set(vec![]))]; }), "can change");
    said(rejected(|b| { b.function().required = 0; b.function().defaults = vec![Some(Const::Tuple(vec![Const::Int(1), Const::List(vec![])]))]; }), "can change");
    said(rejected(|b| { b.function().required = 0; b.function().defaults = vec![None, Some(Const::Nil)]; }), "defaults for 1 parameters");
    said(rejected(|b| { b.function().only_positional = 1; b.function().only_named = 1; }), "cannot be named");
    said(rejected(|b| { b.function().only_named = 1; b.function().names.clear(); }), "must be named");
}

#[test]
fn immutable_constants_are_fine_defaults() {
    let mut b = signature(4);
    b.function().required = 0;
    b.function().defaults = vec![
        Some(Const::Tuple(vec![Const::Int(1), Const::text("x")])), Some(Const::FrozenSet(vec![Const::Int(1)])),
        Some(Const::Bytes(vec![1, 2])), Some(Const::Hole),
    ];
    lowers(b.finish().unwrap());
}

fn layout_field(name: &str, ty: Type) -> (String, Type) { (name.to_string(), ty) }

fn layout_of(name: &str, base: Option<usize>, fields: Vec<(String, Type)>) -> Layout { Layout { name: name.into(), base, fields } }

/// A base class and a class that extends it.
fn layout_classes() -> Vec<Layout> {
    vec![
        layout_of("Base", None, vec![layout_field("x", Type::Int), layout_field("label", Type::Any)]),
        layout_of("Derived", Some(0), vec![layout_field("y", Type::Num)]),
    ]
}

fn mentions(bytes: &[u8], name: &str) -> bool { bytes.windows(name.len()).any(|w| w == name.as_bytes()) }

#[test]
fn layouts_are_checked() {
    let prepare = |layouts: Vec<Layout>| {
        let mut m = module(vec![Builder::new("f", 0).finish().unwrap()]);
        m.layouts = layouts;
        m.prepare()
    };
    assert!(prepare(layout_classes()).is_ok());
    assert!(prepare(vec![layout_of("a", Some(0), vec![])]).unwrap_err().contains("does not come before"));
    assert!(prepare(vec![layout_of("a", None, vec![]), layout_of("b", Some(1), vec![])]).unwrap_err().contains("does not come before"));
    let twice = vec![layout_of("a", None, vec![layout_field("x", Type::Int)]), layout_of("b", Some(0), vec![layout_field("x", Type::Num)])];
    assert!(prepare(twice).unwrap_err().contains("twice"));
    assert!(prepare(vec![layout_of("a", None, vec![layout_field("x", Type::Object(3))])]).unwrap_err().contains("layout 3"));
    assert!(rejected(|b| b.function().param_types = vec![Type::Int, Type::Int]).contains("parameter types"));
    assert!(rejected(|b| b.typed(0, Type::Object(0), false)).contains("layout 0"));
    assert!(rejected(|b| b.emit(Op::UseLayout { class: 0, layout: 0 })).contains("layout 0"));
}

#[test]
fn a_layout_starts_with_the_fields_of_its_base() {
    let m = Module { layouts: layout_classes(), ..Module::default() };
    assert_eq!(m.field_slot(1, b"x"), Some((0, Type::Int)));
    assert_eq!(m.field_slot(1, b"label"), Some((1, Type::Any)));
    assert_eq!(m.field_slot(1, b"y"), Some((2, Type::Num)));
    assert_eq!(m.field_slot(0, b"y"), None);
    assert_eq!(m.field_slot(1, b"other"), None);
}

#[test]
fn length_hooks_can_return_non_numeric_values() {
    for (ty, hook, expected) in [(Type::Any, false, Type::Int), (Type::Any, true, Type::Any), (Type::Text, true, Type::Int)] {
        let mut b = typed_params(&[ty]);
        let dst = b.reg();
        b.emit(Op::Length { dst, src: 0 });
        b.ret([dst]);
        let mut m = module(vec![b.finish().unwrap()]);
        if hook { m.library.hooks.push((Hook::Len, "__len".into())); }
        assert_eq!(infer::module(&m)[0].result, expected);
    }
}

fn check_concat_length(params: &[Type], concat_hook: bool, joined: Type, length: Type) {
    let mut b = typed_params(params);
    let dst = if params.is_empty() { b.reg() } else { 0 };
    let copy = b.reg();
    b.emit(Op::Concat { dst, parts: (0..params.len()).collect() });
    b.emit(Op::Length { dst, src: dst });
    b.copy(copy, dst);
    b.constant(dst, Const::Nil);
    b.ret([copy]);
    let mut m = module(vec![b.finish().unwrap()]);
    m.layouts = layout_classes();
    m.library.hooks.push((Hook::Len, "__len".into()));
    if concat_hook { m.library.hooks.push((Hook::Concat, "__concat".into())); }
    let types = infer::module(&m);
    assert_eq!(types[0].get(1, dst), joined);
    assert_eq!(types[0].get(2, dst), length);
    assert_eq!(types[0].leaves_reference(1, dst), length == Type::Any);
    assert_eq!(types[0].leaves_reference(2, copy), length == Type::Any);
    assert_eq!(types[0].result, length);
}

#[test]
fn concat_hooks_and_single_objects_can_feed_length_hooks() {
    check_concat_length(&[Type::Text, Type::Any], true, Type::Any, Type::Any);
    check_concat_length(&[Type::Object(0), Type::Text], true, Type::Any, Type::Any);
    check_concat_length(&[Type::Text, Type::Any, Type::Int], true, Type::Any, Type::Any);
    check_concat_length(&[Type::Any], false, Type::Any, Type::Any);
    check_concat_length(&[Type::Object(0)], true, Type::Any, Type::Any);
}

#[test]
fn concat_infers_text_when_no_object_can_supply_the_result() {
    check_concat_length(&[], true, Type::Text, Type::Int);
    check_concat_length(&[Type::Text], true, Type::Text, Type::Int);
    check_concat_length(&[Type::Int], false, Type::Text, Type::Int);
    check_concat_length(&[Type::Text, Type::Num, Type::Text], true, Type::Text, Type::Int);
    check_concat_length(&[Type::Any, Type::Any], false, Type::Text, Type::Int);
}

#[test]
fn comparison_result_replaces_an_operand_without_a_second_truth_test() {
    let mut b = Builder::new("compare", 2);
    b.compare(0, Compare::Lt, 0, 1);
    b.emit(Op::Truth { dst: 1, src: 0, negate: true });
    b.ret([1]);
    let bytes = compile(module(vec![b.finish().unwrap()])).unwrap();
    assert!(mentions(&bytes, "lumen_d1_compare"));
    assert!(!mentions(&bytes, "lumen_d1_test"));
}

#[test]
fn scalar_constants_store_directly_and_release_a_previous_owner() {
    let replace = |reuse| {
        let mut b = Builder::new("replace", 1);
        let dst = if reuse { 0 } else { b.reg() };
        b.constant(dst, Const::Num(-0.0));
        b.ret([dst]);
        compile(module(vec![b.finish().unwrap()])).unwrap()
    };
    let fresh = replace(false);
    let reused = replace(true);
    assert!(!mentions(&fresh, "lumen_d1_load"));
    assert!(!mentions(&reused, "lumen_d1_load"));
    // Normal frame cleanup can import Clear even for a fresh constant.
    // Replacing an untyped parameter must keep the release path.
    assert!(mentions(&reused, "lumen_d1_clear"));
}

#[test]
fn strict_equality_produces_a_bool_even_for_unknown_inputs() {
    let mut b = Builder::new("strict", 2);
    let out = b.reg();
    b.compare(out, Compare::Strict, 0, 1);
    b.ret([out]);
    assert_eq!(inferred(vec![b.finish().unwrap()])[0].result, Type::Bool);
}

#[test]
fn empty_equality_tests_tags_and_order_still_calls_the_service() {
    for op in [Compare::Strict, Compare::Eq, Compare::Ne, Compare::Lt] {
        for empty in [Const::Nil, Const::Null] {
            let mut b = Builder::new("compare", 1);
            let rhs = b.reg();
            let done = b.label();
            b.constant(rhs, empty);
            b.emit(Op::BranchCompare { op, lhs: 0, rhs, when: true, to: done });
            b.ret([rhs]);
            b.bind(done);
            b.ret([0]);
            let rules = Rules::default().with(Rules::LOOSE_EQUALITY);
            let bytes = compile(Module { rules, ..module(vec![b.finish().unwrap()]) }).unwrap();
            assert_eq!(mentions(&bytes, "lumen_d1_compare"), op == Compare::Lt);
            assert!(!mentions(&bytes, "lumen_d1_test"));
        }
    }
}

#[test]
fn numeric_truth_uses_float_rules_without_a_service() {
    for ty in [Type::Num, Type::Any] {
        let mut b = typed_params(&[ty]);
        let dst = b.reg();
        b.emit(Op::Truth { dst, src: 0, negate: true });
        b.ret([dst]);
        let rules = Rules::default().with(Rules::FALSY_ZERO).with(Rules::FALSY_NAN);
        let bytes = compile(Module { rules, ..module(vec![b.finish().unwrap()]) }).unwrap();
        assert_eq!(mentions(&bytes, "lumen_d1_test"), ty == Type::Any);
    }
}

#[test]
fn typed_parameters_need_no_tests() {
    let add = |types: &[Type]| {
        let mut b = Builder::new("f", 2);
        b.function().param_types = types.to_vec();
        let sum = b.reg();
        b.binary(sum, Arith::Add, 0, 1);
        b.ret([sum]);
        compile(module(vec![b.finish().unwrap()])).unwrap()
    };
    assert!(mentions(&add(&[]), "lumen_d1_arith"));
    assert!(!mentions(&add(&[Type::Num, Type::Num]), "lumen_d1_arith"));
    assert!(mentions(&add(&[Type::Int, Type::Int]), "lumen_d1_arith"));
}

#[test]
fn a_checked_type_fails_with_type_and_a_proven_one_costs_nothing() {
    let typed = |ty: Type, proven: bool| {
        let mut b = Builder::new("f", 1);
        b.typed(0, ty, proven);
        b.ret([0]);
        compile(module(vec![b.finish().unwrap()])).unwrap()
    };
    assert!(mentions(&typed(Type::Int, false), "lumen_d1_fail"));
    assert!(!mentions(&typed(Type::Int, true), "lumen_d1_fail"));
    assert!(mentions(&typed(Type::Text, false), "lumen_d1_check"));
    assert!(!mentions(&typed(Type::Text, true), "lumen_d1_check"));

    let mut b = Builder::new("f", 2);
    b.typed(0, Type::Num, false);
    b.typed(1, Type::Num, false);
    let sum = b.reg();
    b.binary(sum, Arith::Mul, 0, 1);
    b.ret([sum]);
    let bytes = compile(module(vec![b.finish().unwrap()])).unwrap();
    assert!(mentions(&bytes, "lumen_d1_fail") && !mentions(&bytes, "lumen_d1_arith"));
}

#[test]
fn fields_of_a_class_with_a_layout_are_found_by_place() {
    let mut b = Builder::new("f", 2);
    b.function().param_types = vec![Type::Any, Type::Object(1)];
    let (base, class, value) = (b.reg(), b.reg(), b.reg());
    b.emit(Op::NewClass { dst: base, name: "Base".into(), bases: vec![], members: None });
    b.emit(Op::UseLayout { class: base, layout: 0 });
    b.emit(Op::NewClass { dst: class, name: "Derived".into(), bases: vec![base], members: None });
    b.emit(Op::UseLayout { class, layout: 1 });
    b.constant(value, Const::Num(1.0));
    b.set_field(1, "y", value);
    b.get_field(value, 1, "x");
    b.ret([value]);
    let known = compile(Module { layouts: layout_classes(), ..module(vec![b.finish().unwrap()]) }).unwrap();
    for service in ["lumen_d1_use_layout", "lumen_d1_get_slot", "lumen_d1_set_slot"] { assert!(mentions(&known, service), "{service}"); }
    assert!(!mentions(&known, "lumen_d1_get_field") && !mentions(&known, "lumen_d1_set_field"));

    let mut b = Builder::new("f", 2);
    b.function().param_types = vec![Type::Any, Type::Object(1)];
    let value = b.reg();
    b.get_field(value, 0, "x");
    b.get_field(value, 1, "other");
    b.ret([value]);
    let unknown = compile(Module { layouts: layout_classes(), ..module(vec![b.finish().unwrap()]) }).unwrap();
    assert!(mentions(&unknown, "lumen_d1_get_field") && !mentions(&unknown, "lumen_d1_get_slot"));
}

fn inferred(functions: Vec<Function>) -> Vec<infer::Types> { infer::module(&module(functions)) }

#[test]
fn only_an_attempt_that_succeeds_gives_its_type() {
    let mut b = Builder::new("f", 2);
    let kept = b.reg();
    b.emit(Op::GetGlobal { dst: kept, name: Const::text("list"), optional: false });
    let (other, end) = (b.label(), b.label());
    let kinds = Kinds::of(&[abi::ON_TEXT]);
    b.emit(Op::Attempt { dst: kept, id: Intrinsic::TextFind, on: 0, kinds, callee: None, args: vec![1], other });
    b.set_global("found", kept);
    b.jump(end);
    b.bind(other);
    b.get_global(kept, "other");
    b.bind(end);
    b.ret([0]);
    let types = &inferred(vec![b.finish().unwrap()])[0];
    assert_ne!(types.get(2, kept), Type::Any);
    assert_eq!(types.get(4, kept), Type::Any);
}

/// A program that calls a closure which another function returns, or one of two with `both`.
fn returned_closure(both: bool) -> Vec<Function> {
    let mut main = Builder::new("main", 0);
    let (make, arg, f, out) = (main.reg(), main.reg(), main.reg(), main.reg());
    main.emit(Op::Closure { dst: make, function: 1, captures: vec![] });
    main.constant(arg, Const::Num(1.0));
    main.call(f, make, [arg]);
    main.call(out, f, Args::none());
    main.ret(Args::none());
    let mut b = Builder::new("make", 1);
    let c = b.reg();
    b.emit(Op::Closure { dst: c, function: 2, captures: vec![Capture::Reg(0)] });
    if both {
        let one = b.label();
        b.branch(0, true, one);
        b.emit(Op::Closure { dst: c, function: 3, captures: vec![Capture::Reg(0)] });
        b.bind(one);
    }
    b.ret([c]);
    let inner = || {
        let mut b = Builder::new("inner", 0);
        b.function().captures = 1;
        let dst = b.reg();
        b.emit(Op::GetCapture { dst, index: 0 });
        b.ret([dst]);
        b.finish().unwrap()
    };
    vec![main.finish().unwrap(), b.finish().unwrap(), inner(), inner()]
}

#[test]
fn a_returned_closure_is_known_to_who_calls_it() {
    let calls = |f: &Function| -> Vec<usize> {
        f.code.iter().enumerate().filter(|(_, i)| matches!(i.op, Op::Call { .. })).map(|(pc, _)| pc).collect()
    };
    let functions = returned_closure(false);
    let at = calls(&functions[0]);
    let types = inferred(functions);
    assert_eq!([types[0].callee(at[0]), types[0].callee(at[1])], [Some(1), Some(2)]);
    // What it captured by value has the type it had when the closure was made.
    assert_eq!(types[2].result, Type::Num);
    let functions = returned_closure(true);
    let at = calls(&functions[0]);
    let types = inferred(functions);
    assert_eq!([types[0].callee(at[0]), types[0].callee(at[1])], [Some(1), None]);
}

/// A counter in a cell that `add` changes by its argument. With `early` something runs while the cell is empty.
fn counter(by: Const, early: bool) -> Vec<Function> {
    let mut main = Builder::new("main", 0);
    let (n, cell, add, arg, out) = (main.reg(), main.reg(), main.reg(), main.reg(), main.reg());
    main.constant(n, Const::Nil);
    main.emit(Op::NewCell { dst: cell, src: n });
    main.emit(Op::Closure { dst: add, function: 1, captures: vec![Capture::Reg(cell)] });
    if early {
        main.get_global(out, "other");
        main.call(out, out, Args::none());
    }
    main.constant(n, Const::Num(0.0));
    main.emit(Op::SetCell { cell, src: n });
    main.constant(arg, by);
    main.call(out, add, [arg]);
    main.ret(Args::none());
    let mut b = Builder::new("add", 1);
    b.function().captures = 1;
    let t = b.reg();
    b.emit(Op::GetCapturedCell { dst: t, index: 0 });
    b.binary(t, Arith::Add, t, 0usize);
    b.emit(Op::SetCapturedCell { index: 0, src: t });
    b.ret(Args::none());
    vec![main.finish().unwrap(), b.finish().unwrap()]
}

#[test]
fn a_captured_counter_has_the_type_of_all_that_is_stored_in_it() {
    let read = |by, early| inferred(counter(by, early))[1].get(1, 1);
    assert_eq!(read(Const::Num(2.0), false), Type::Num);
    assert_eq!(read(Const::text("a"), false), Type::Any);
    assert_eq!(read(Const::Num(2.0), true), Type::Any);
}

fn optimized(f: Function) -> Vec<Op> {
    let mut m = module(vec![f]);
    m.prepare().unwrap();
    m.functions[0].code.iter().map(|i| i.op.clone()).collect()
}

fn typed_params(params: &[Type]) -> Builder {
    let mut b = Builder::new("f", params.len());
    b.function().param_types = params.to_vec();
    b
}

#[test]
fn types_survive_a_loop_that_only_keeps_what_it_knew() {
    let mut b = Builder::new("f", 0);
    let r = b.regs(4);
    b.constant(r, Const::Int(0));
    b.constant(r + 1, Const::Int(1));
    let top = b.here();
    b.binary(r, Arith::Add, r, r + 1);
    b.constant(r + 2, Const::Int(10));
    b.compare(r + 3, Compare::Lt, r, r + 2);
    b.branch(r + 3, true, top);
    b.ret([r]);
    let types = inferred(vec![b.finish().unwrap()]);
    assert_eq!(types[0].get(2, r), Type::Int);
    assert_eq!(types[0].get(2, r + 1), Type::Int);
    assert_eq!(types[0].get(5, r + 3), Type::Bool);
    assert_eq!(types[0].get(6, r), Type::Int);
    assert_eq!(types[0].result, Type::Int);
}

#[test]
fn a_loop_releases_on_the_way_in_what_it_only_keeps_numbers_in() {
    let mut b = Builder::new("f", 0);
    let r = b.regs(5);
    b.constant(r + 2, Const::Text(b"before".to_vec()));
    b.constant(r, Const::Int(0));
    b.constant(r + 1, Const::Int(1));
    b.constant(r + 3, Const::Int(10));
    let top = b.here();
    b.binary(r + 2, Arith::Mul, r, r + 1);
    b.binary(r, Arith::Add, r, r + 2);
    b.compare(r + 4, Compare::Lt, r, r + 3);
    b.branch(r + 4, true, top);
    b.ret([r]);
    let f = b.finish().unwrap();
    let head = f.code.iter().position(|i| matches!(i.op, Op::Binary { .. })).unwrap();
    let back = f.code.iter().position(|i| matches!(i.op, Op::Branch { .. })).unwrap();
    let types = inferred(vec![f.clone()]);
    let clean = live::Clean::of(&f, &types[0], &live::Ends::of(&f));
    // The text before the loop keeps the temporary from holding no reference everywhere; the
    // test only ever holds bools.
    assert!(!types[0].plain(r + 2) && types[0].plain(r + 4));
    // Released on the way in, the loop keeps only numbers in it.
    assert!(clean.at(head, r + 2) && clean.at(back, r + 2) && !clean.at(0, r + 2));
    assert_eq!(clean.entering(0, head), Some(vec![r + 2]));
    assert_eq!(clean.entering(back, head), None);
    // The counter only ever holds integers.
    assert!(types[0].plain(r) && clean.at(0, r));
}

#[test]
fn a_loop_whose_way_back_comes_before_the_body_of_an_inner_one_has_that_body_too() {
    // The outer loop goes on where the inner one ends, which is a branch in front of the body of the inner one.
    let mut b = Builder::new("f", 1);
    let (n, test, x) = (b.reg(), b.reg(), b.reg());
    b.constant(n, Const::Int(0));
    let outer = b.here();
    b.constant(x, Const::Int(1));
    b.binary(n, Arith::Add, n, x);
    let inner = b.here();
    b.compare(test, Compare::Lt, n, 0);
    b.branch(test, false, outer);
    b.get_global(x, "source");
    b.jump(inner);
    let f = b.finish().unwrap();
    let writes = |op: fn(&Op) -> bool| f.code.iter().position(|i| op(&i.op)).unwrap();
    let (head, read) = (writes(|op| matches!(op, Op::Binary { .. })) - 1, writes(|op| matches!(op, Op::GetGlobal { .. })));
    let clean = live::Clean::of(&f, &inferred(vec![f.clone()])[0], &live::Ends::of(&f));
    assert!((head..=read + 1).all(|pc| !clean.at(pc, x)));
}

#[test]
fn a_way_into_two_loops_releases_for_both() {
    // Both loops test at their end, which is where control enters them. Only the outer one writes `one`, and only the
    // inner one keeps nothing but numbers in `two`.
    let mut b = Builder::new("f", 0);
    let r = b.regs(6);
    let (n, one, two, test, few, many) = (r, r + 1, r + 2, r + 3, r + 4, r + 5);
    for t in [one, two] { b.constant(t, Const::Text(b"before".to_vec())); }
    b.constant(n, Const::Int(0));
    b.constant(few, Const::Int(10));
    b.constant(many, Const::Int(100));
    let entry = b.label();
    b.jump(entry);
    let outer = b.here();
    b.binary(one, Arith::Mul, n, n);
    b.binary(n, Arith::Add, n, one);
    b.constant(two, Const::Text(b"in the outer loop".to_vec()));
    b.set_global("last", two);
    let inner = b.here();
    b.binary(two, Arith::Mul, n, n);
    b.binary(n, Arith::Add, n, two);
    b.bind(entry);
    b.compare(test, Compare::Lt, n, few);
    b.branch(test, true, inner);
    b.compare(test, Compare::Lt, n, many);
    b.branch(test, true, outer);
    b.ret([n]);
    let f = b.finish().unwrap();
    let jump = f.code.iter().position(|i| matches!(i.op, Op::Jump { .. })).unwrap();
    let Op::Jump { to: entry } = f.code[jump].op else { unreachable!() };
    let clean = live::Clean::of(&f, &inferred(vec![f.clone()])[0], &live::Ends::of(&f));
    assert_eq!(clean.entering(jump, entry), Some(vec![one, two]));
    assert_eq!(clean.entering(entry + 1, entry), None);
}

#[test]
fn a_merge_keeps_only_what_both_paths_agree_on() {
    let mut b = Builder::new("f", 1);
    let r = b.regs(2);
    let (other, end) = (b.label(), b.label());
    b.branch(0, true, other);
    b.constant(r, Const::Int(1));
    b.constant(r + 1, Const::Int(1));
    b.jump(end);
    b.bind(other);
    b.constant(r, Const::Int(2));
    b.constant(r + 1, Const::Num(1.0));
    b.bind(end);
    b.emit(Op::Return { values: Args::from(vec![r, r + 1]) });
    let types = inferred(vec![b.finish().unwrap()]);
    assert_eq!(types[0].get(6, r), Type::Int);
    assert_eq!(types[0].get(6, r + 1), Type::Any);
}

#[test]
fn a_handler_starts_from_what_held_anywhere_in_the_region() {
    let mut b = Builder::new("f", 0);
    let r = b.regs(3);
    let (handler, done) = (b.label(), b.label());
    b.constant(r, Const::Int(1));
    b.enter(handler, r + 2);
    b.constant(r, Const::Num(1.0));
    b.constant(r + 1, Const::Int(5));
    b.leave();
    b.jump(done);
    b.bind(handler);
    b.ret([r]);
    b.bind(done);
    b.ret([r]);
    let types = inferred(vec![b.finish().unwrap()]);
    assert_eq!(types[0].get(6, r), Type::Any);
    assert_eq!(types[0].get(7, r), Type::Num);
}

#[test]
fn a_branch_on_a_tag_tells_the_type_on_one_side() {
    let mut b = Builder::new("f", 1);
    let (tag, want) = (b.reg(), b.reg());
    let other = b.label();
    b.library(tag, Intrinsic::TagOf, [0]);
    b.constant(want, Const::Int(crate::aot_abi::dynamic::INT as i64));
    b.emit(Op::BranchCompare { op: Compare::Eq, lhs: tag, rhs: want, when: false, to: other });
    b.ret([0]);
    b.bind(other);
    b.ret([0]);
    let types = inferred(vec![b.finish().unwrap()]);
    assert_eq!(types[0].get(3, 0), Type::Int);
    assert_eq!(types[0].get(4, 0), Type::Any);
}

#[test]
fn a_test_of_a_class_with_a_layout_tells_the_fields() {
    let mut b = Builder::new("f", 1);
    let (class, test, value) = (b.reg(), b.reg(), b.reg());
    let other = b.label();
    b.emit(Op::NewClass { dst: class, name: "C".into(), bases: vec![], members: None });
    b.emit(Op::UseLayout { class, layout: 0 });
    b.emit(Op::InstanceOf { dst: test, src: 0, class });
    b.branch(test, false, other);
    b.get_field(value, 0, "x");
    b.ret([value]);
    b.bind(other);
    b.ret([0]);
    let mut m = module(vec![b.finish().unwrap()]);
    m.layouts = vec![layout_of("C", None, vec![layout_field("x", Type::Int)])];
    let types = infer::module(&m);
    assert_eq!(types[0].get(4, 0), Type::Object(0));
    assert_eq!(types[0].get(5, value), Type::Int);
    assert_eq!(types[0].get(6, 0), Type::Any);
}

#[test]
fn declared_and_checked_types_hold_from_where_they_are_given() {
    let mut b = typed_params(&[Type::Int, Type::Any]);
    b.typed(1, Type::Num, false);
    b.ret([0, 1]);
    let types = inferred(vec![b.finish().unwrap()]);
    assert_eq!(types[0].get(1, 0), Type::Int);
    assert_eq!(types[0].get(0, 1), Type::Any);
    assert_eq!(types[0].get(1, 1), Type::Num);
}

fn doubler() -> Function {
    let mut b = Builder::new("double", 1);
    let sum = b.reg();
    b.binary(sum, Arith::Add, 0, 0);
    b.ret([sum]);
    b.finish().unwrap()
}

#[test]
fn a_closure_that_is_only_called_gets_the_types_of_its_arguments() {
    let mut b = Builder::new("main", 0);
    let (arg, f, out) = (b.reg(), b.reg(), b.reg());
    b.constant(arg, Const::Int(21));
    b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    b.call(out, f, [arg]);
    b.ret([out]);
    let types = inferred(vec![b.finish().unwrap(), doubler()]);
    assert_eq!(types[1].get(0, 0), Type::Int);
    assert_eq!(types[1].result, Type::Int);
    assert_eq!(types[0].result, Type::Int);
}

#[test]
fn a_function_that_gets_out_of_sight_has_unknown_parameters() {
    let mut b = Builder::new("main", 0);
    let (arg, f, out) = (b.reg(), b.reg(), b.reg());
    b.constant(arg, Const::Int(21));
    b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    b.call(out, f, [arg]);
    b.ret([f]);
    let types = inferred(vec![b.finish().unwrap(), doubler()]);
    assert_eq!(types[1].get(0, 0), Type::Any);
    assert_eq!(types[1].result, Type::Any);
}

#[test]
fn a_host_call_takes_part_in_inference_and_keeps_to_declared_types() {
    let mut b = Builder::new("main", 0);
    let (f, arg, target, out) = (b.reg(), b.reg(), b.reg(), b.reg());
    b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    b.set_global("twice", f);
    b.constant(arg, Const::Int(3));
    b.get_global(target, "twice");
    b.call(out, target, [arg]);
    b.ret([out]);
    let mut m = module(vec![b.finish().unwrap(), doubler()]);
    assert_eq!(infer::module(&m)[1].get(0, 0), Type::Int);
    let export = m.export_numeric("twice", 1).unwrap();
    assert_eq!(m.exports, [(export, 2)]);
    assert_eq!(infer::module(&m)[1].get(0, 0), Type::Any);
    let call = m.functions[2].code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
    assert_eq!(infer::module(&m)[2].get(call, 0), Type::Num);

    let mut declared = doubler();
    declared.param_types = vec![Type::Int];
    let mut m = module(vec![doubler(), declared]);
    m.exports = vec![("whole".into(), 1)];
    m.export_numeric("whole", 1).unwrap();
    let converted = |i: &Inst| matches!(i.op, Op::Convert { dst: 0, src: 0, to: crate::aot_abi::dynamic::INT, narrow: Narrow::Check });
    assert!(m.functions[2].code.iter().any(converted));
    m.functions[1].param_types = vec![Type::Text];
    assert!(m.export_numeric("whole", 1).unwrap_err().contains("parameter 1 of whole"));
}

#[test]
fn computed_global_writes_keep_argument_and_result_types_open() {
    let mut b = Builder::new("main", 0);
    let (f, arg, target, out) = (b.reg(), b.reg(), b.reg(), b.reg());
    b.get_global(arg, "environment");
    b.emit(Op::GetField { dst: target, on: arg, name: Const::text("read"), called: true });
    b.call(target, target, [out]);
    b.set_field(target, "other", out);
    b.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    b.set_global("twice", f);
    b.constant(arg, Const::Int(3));
    b.get_global(target, "twice");
    b.call(out, target, [arg]);
    b.ret([out]);
    let mut m = module(vec![b.finish().unwrap(), doubler()]);
    assert_eq!(infer::module(&m)[0].result, Type::Int);
    m.rules = Rules::FIELDS_ARE_KEYS;
    for id in [Intrinsic::Globals, Intrinsic::NilToGlobals] {
        m.library.globals = vec![("environment".into(), Global::Library(vec![
            ("read".into(), Global::Value(Const::Native(id))),
        ]))];
        // A store by name changes nothing but that name.
        assert_eq!(infer::module(&m)[0].result, Type::Int);
        let mut computed = m.clone();
        let at = computed.functions[0].code.iter().position(|i| matches!(i.op, Op::SetField { .. })).unwrap();
        let Op::SetField { on, src, .. } = computed.functions[0].code[at].op else { unreachable!() };
        computed.functions[0].code[at].op = Op::SetIndex { on, key: src, src };
        let types = infer::module(&computed);
        assert_eq!(types[0].result, Type::Any);
        assert_eq!(types[1].get(0, 0), Type::Any);
        assert!(!m.library.reflects);
    }
    m.library.globals.clear();
    let mut expose = Builder::new("realm", 0);
    let at = expose.reg();
    expose.library(at, Intrinsic::Globals, []);
    expose.ret([at]);
    m.functions.push(expose.finish().unwrap());
    m.init.push(2);
    assert_eq!(infer::module(&m)[0].result, Type::Any);
}

#[test]
fn a_recursive_function_finds_the_type_of_its_own_result() {
    let mut main = Builder::new("main", 0);
    let (f, arg, callee, out) = (main.reg(), main.reg(), main.reg(), main.reg());
    main.emit(Op::Closure { dst: f, function: 1, captures: vec![] });
    main.set_global("count", f);
    main.constant(arg, Const::Int(10));
    main.get_global(callee, "count");
    main.call(out, callee, [arg]);
    main.ret([out]);

    let mut b = Builder::new("count", 1);
    let (two, small, one, down, callee, out) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
    let base = b.label();
    b.constant(two, Const::Int(2));
    b.compare(small, Compare::Lt, 0, two);
    b.branch(small, true, base);
    b.constant(one, Const::Int(1));
    b.binary(down, Arith::Sub, 0, one);
    b.get_global(callee, "count");
    b.call(out, callee, [down]);
    b.ret([out]);
    b.bind(base);
    b.ret([0]);
    let types = inferred(vec![main.finish().unwrap(), b.finish().unwrap()]);
    assert_eq!(types[1].get(1, 0), Type::Int);
    assert_eq!(types[1].result, Type::Int);
    assert_eq!(types[0].result, Type::Int);
}

#[test]
fn operations_on_known_numbers_become_constants() {
    let mut b = Builder::new("f", 0);
    let r = b.regs(3);
    b.at(7, 3);
    b.constant(r, Const::Int(2));
    b.constant(r + 1, Const::Int(3));
    b.binary(r + 2, Arith::Add, r, r + 1);
    b.ret([r + 2]);
    let mut m = module(vec![b.finish().unwrap()]);
    m.prepare().unwrap();
    let code = &m.functions[0].code;
    assert_eq!(code.iter().map(|i| i.op.clone()).collect::<Vec<_>>(), [Op::Const { dst: 2, value: Const::Int(5) }, Op::Return { values: Args::one(2) }]);
    assert_eq!(code[0].at.line, 7);
}

#[test]
fn an_element_under_a_known_name_is_a_field() {
    let keys = Rules::FIELDS_ARE_KEYS;
    for (rules, key, named) in [
        (keys, "name", true), (keys, "\0hidden", true), (keys, "-1", true), (keys, "12", false), (keys, "1a", false), (keys, "", false),
        (Rules::default(), "name", false), (keys.with(Rules::FIELD_ROLES), "name", false), (keys.with(Rules::BINDS_METHODS), "name", false),
        (keys, "@each", true), (Rules::default(), "@each", false), (keys.with(Rules::BINDS_METHODS), "@each", false),
    ] {
        let name = key.strip_prefix('@').map_or_else(|| Const::text(key), |symbol| Const::Symbol(symbol.into()));
        let mut b = Builder::new("f", 2);
        let (at, out) = (b.reg(), b.reg());
        b.constant(at, name.clone());
        b.emit(Op::SetIndex { on: 0, key: at, src: 1 });
        b.emit(Op::GetIndex { dst: out, on: 0, key: at });
        b.ret([out]);
        let mut m = module(vec![b.finish().unwrap()]);
        m.rules = rules;
        m.prepare().unwrap();
        let ops: Vec<Op> = m.functions[0].code.iter().map(|i| i.op.clone()).collect();
        let fields = [
            Op::SetField { on: 0, name: name.clone(), src: 1 }, Op::GetField { dst: out, on: 0, name, called: false }, Op::Return { values: Args::one(out) },
        ];
        assert_eq!(ops == fields, named, "{key:?} {ops:?}");
    }
}

#[test]
fn the_kind_of_a_known_value_is_told_before_it_runs() {
    use crate::kind::*;
    let of = |kinds: &[u8]| Kinds::of(kinds);
    for (value, kinds, negate, is) in [
        (Const::text("a"), of(&[ON_TEXT]), false, true),
        (Const::Int(1), of(&[ON_NUMBER, ON_INTEGER]), false, true),
        (Const::Num(1.5), of(&[ON_TEXT]), true, true),
        (Const::Nil, of(&[ON_NIL]).others(), false, false),
        (Const::Null, of(&[ON_NIL]), true, true),
        (Const::Bool(true), Kinds::default(), false, false),
    ] {
        let mut b = Builder::new("f", 0);
        let r = b.regs(2);
        b.constant(r, value);
        b.emit(Op::IsKind { dst: r + 1, src: r, kinds, negate });
        b.ret([r + 1]);
        assert_eq!(optimized(b.finish().unwrap()), [Op::Const { dst: 1, value: Const::Bool(is) }, Op::Return { values: Args::one(1) }]);
    }
    // A parameter that is known to be a number, and one of which nothing is known.
    for (ty, tests) in [(Type::Num, 0), (Type::Any, 1)] {
        let mut b = typed_params(&[ty]);
        let r = b.reg();
        b.emit(Op::IsKind { dst: r, src: 0, kinds: of(&[ON_NUMBER]), negate: false });
        b.ret([r]);
        assert_eq!(optimized(b.finish().unwrap()).iter().filter(|op| matches!(op, Op::IsKind { .. })).count(), tests);
    }
    // What the test tells holds where it is true.
    let mut b = Builder::new("f", 1);
    let (r, other) = (b.reg(), b.label());
    b.emit(Op::IsKind { dst: r, src: 0, kinds: of(&[ON_BOOL]), negate: false });
    b.branch(r, false, other);
    b.ret([0]);
    b.bind(other);
    b.constant(r, Const::Bool(false));
    b.ret([r]);
    assert_eq!(inferred(vec![b.finish().unwrap()])[0].result, Type::Bool);
}

#[test]
fn bitwise_coercion_folds_mixed_words_to_the_inferred_double() {
    let coerces = Rules::COERCES_TO_NUMBER;
    for (rules, op, x, y, expected) in [
        (coerces, Arith::UShr, Const::Int32(-1), Const::Int32(0), 4294967295.0),
        (coerces, Arith::Xor, Const::Int(9_007_199_254_740_993), Const::Int32(5), 5.0),
        (coerces.with(Rules::PROMOTE_INTEGERS), Arith::Shl, Const::Int(1), Const::Int(32), 1.0),
        (coerces, Arith::Shr, Const::Int32(-8), Const::Num(2.5), -2.0),
        (coerces, Arith::And, Const::Float32(-1.0), Const::Num(f64::INFINITY), 0.0),
        (coerces, Arith::Or, Const::Num(f64::NAN), Const::Int32(-1), -1.0),
        (Rules::UNSIGNED_BITS, Arith::Or, Const::Int32(-1), Const::Int(0), 4294967295.0),
    ] {
        let mut b = Builder::new("bits", 0);
        let xreg = b.reg();
        b.constant(xreg, x);
        b.binary(xreg, op, xreg, y);
        b.ret([xreg]);
        let mut m = Module { rules, ..module(vec![b.finish().unwrap()]) };
        assert_eq!(infer::module(&m)[0].result, Type::Num);
        m.prepare().unwrap();
        assert_eq!(m.functions[0].code[0].op, Op::Const { dst: xreg, value: Const::Num(expected) });
        assert!(!m.functions[0].code.iter().any(|i| matches!(i.op, Op::Binary { .. })));
    }
    assert_eq!(infer::binary_type(coerces, Arith::Xor, Type::Int32, Type::Any), Type::Any);
    assert_eq!(infer::binary_type(Rules::PROMOTE_INTEGERS, Arith::Shl, Type::Int, Type::Int), Type::Any);
}

#[test]
fn bitwise_checked_negative_operands_stay_observable_even_when_unused() {
    for (rules, rhs) in [
        (Rules::CHECKED_INTEGERS, Const::Int32(-1)),
        (Rules::MATH_DOMAIN_ERRORS, Const::Int32(-1)),
        (Rules::COERCES_TO_NUMBER.with(Rules::CHECKED_INTEGERS), Const::Num(4294967295.0)),
        (Rules::UNSIGNED_BITS.with(Rules::MATH_DOMAIN_ERRORS), Const::Int(-1)),
    ] {
        let mut b = Builder::new("checked bits", 0);
        let r = b.reg();
        b.constant(r, Const::Int32(0));
        b.binary(r, Arith::Xor, r, rhs);
        b.ret(Args::none());
        let mut m = Module { rules, ..module(vec![b.finish().unwrap()]) };
        m.prepare().unwrap();
        assert!(m.functions[0].code.iter().any(|i| matches!(i.op, Op::Binary { op: Arith::Xor, .. })));
    }
}

#[test]
fn bitwise_complement_observes_each_instructions_rules() {
    let mut b = Builder::new("complement", 0);
    let r = b.reg();
    b.constant(r, Const::Int(1 << 32));
    b.emit(Op::Invert { dst: r, src: r });
    b.emit(Op::Invert { dst: r, src: r });
    b.ret([r]);
    let mut f = b.finish().unwrap();
    f.code[2].rules = Some(Rules::COERCES_TO_NUMBER);
    let mut m = module(vec![f]);
    let types = infer::module(&m);
    assert_eq!(types[0].get(2, r), Type::Int);
    assert_eq!(types[0].result, Type::Num);
    m.prepare().unwrap();
    assert_eq!(m.functions[0].code[0].op, Op::Const { dst: r, value: Const::Num(0.0) });
}

#[test]
fn an_operation_that_can_overflow_is_not_computed_ahead() {
    let mut b = Builder::new("f", 0);
    let r = b.regs(3);
    b.constant(r, Const::Int(i64::MAX));
    b.constant(r + 1, Const::Int(1));
    b.binary(r + 2, Arith::Add, r, r + 1);
    b.ret([r + 2]);
    let code = optimized(b.finish().unwrap());
    assert!(code.iter().any(|op| matches!(op, Op::Binary { op: Arith::Add, .. } | Op::Increment { by: 1, .. })));
    assert!(!code.iter().any(|op| matches!(op, Op::Const { value: Const::Int(_), dst: 2 })));
}

#[test]
fn a_branch_on_a_known_value_goes_one_way() {
    let mut b = Builder::new("f", 0);
    let r = b.regs(2);
    let taken = b.label();
    b.constant(r, Const::Bool(true));
    b.branch(r, true, taken);
    b.constant(r + 1, Const::Int(7));
    b.ret([r + 1]);
    b.bind(taken);
    b.constant(r + 1, Const::Int(8));
    b.ret([r + 1]);
    let code = optimized(b.finish().unwrap());
    assert!(!code.iter().any(|op| matches!(op, Op::Branch { .. })));
    assert!(!code.iter().any(|op| matches!(op, Op::Const { value: Const::Int(7), .. })));
    assert!(code.iter().any(|op| matches!(op, Op::Const { value: Const::Int(8), .. })));
}

#[test]
fn a_branch_on_a_parameter_stays() {
    let mut b = Builder::new("f", 1);
    let r = b.reg();
    let taken = b.label();
    b.branch(0, true, taken);
    b.constant(r, Const::Int(7));
    b.ret([r]);
    b.bind(taken);
    b.constant(r, Const::Int(8));
    b.ret([r]);
    let code = optimized(b.finish().unwrap());
    assert!(code.iter().any(|op| matches!(op, Op::Branch { .. })));
    assert_eq!(code.iter().filter(|op| matches!(op, Op::Const { .. })).count(), 2);
}

#[test]
fn a_copy_is_read_through_where_nothing_is_known_about_it() {
    let mut b = Builder::new("f", 1);
    let (copy, sum) = (b.reg(), b.reg());
    b.copy(copy, 0);
    b.binary(sum, Arith::Add, copy, copy);
    b.ret([sum]);
    let code = optimized(b.finish().unwrap());
    assert_eq!(code, [Op::Binary { dst: 2, op: Arith::Add, lhs: 0, rhs: Operand::Reg(0), in_place: false }, Op::Return { values: Args::one(2) }]);
}

#[test]
fn a_copy_is_not_read_through_past_a_join_or_a_write() {
    let mut b = Builder::new("f", 1);
    let (copy, sum) = (b.reg(), b.reg());
    b.copy(copy, 0);
    let again = b.here();
    b.binary(sum, Arith::Add, copy, copy);
    b.branch(sum, true, again);
    b.ret([sum]);
    let code = optimized(b.finish().unwrap());
    assert!(code.iter().any(|op| matches!(op, Op::Copy { dst: 1, src: 0 })));
    assert!(code.iter().any(|op| matches!(op, Op::Binary { lhs: 1, .. })));

    let mut b = Builder::new("f", 1);
    let (copy, sum) = (b.reg(), b.reg());
    b.copy(copy, 0);
    b.constant(0, Const::Int(1));
    b.binary(sum, Arith::Add, copy, copy);
    b.ret([sum, 0]);
    let code = optimized(b.finish().unwrap());
    assert!(code.iter().any(|op| matches!(op, Op::Binary { lhs: 1, .. })));
}

#[test]
fn an_operation_without_effects_and_results_nobody_reads_goes() {
    let mut b = typed_params(&[Type::Num, Type::Num]);
    let r = b.regs(3);
    b.constant(r, Const::Int(1));
    b.copy(r + 1, 0);
    b.binary(r + 2, Arith::Mul, 0, 1);
    b.ret(Args::none());
    assert_eq!(optimized(b.finish().unwrap()), [Op::Return { values: Args::none() }]);
}

#[test]
fn an_operation_that_can_fail_or_run_code_is_never_removed() {
    let mut b = Builder::new("f", 2);
    let r = b.regs(4);
    b.binary(r, Arith::Add, 0, 1);
    b.call(r + 1, 0, [1]);
    b.get_field(r + 2, 0, "x");
    b.emit(Op::Concat { dst: r + 3, parts: vec![0, 1] });
    b.ret(Args::none());
    let code = optimized(b.finish().unwrap());
    for found in [
        code.iter().any(|op| matches!(op, Op::Binary { .. })),
        code.iter().any(|op| matches!(op, Op::Call { .. })),
        code.iter().any(|op| matches!(op, Op::GetField { .. })),
        code.iter().any(|op| matches!(op, Op::Concat { .. })),
    ] {
        assert!(found);
    }
}

#[test]
fn an_integer_that_can_overflow_under_the_rules_is_not_dropped() {
    let mut b = typed_params(&[Type::Int, Type::Int]);
    let sum = b.reg();
    b.binary(sum, Arith::Add, 0, 1);
    b.ret(Args::none());
    let mut m = Module { rules: Rules::default().with(Rules::CHECKED_INTEGERS), ..module(vec![b.finish().unwrap()]) };
    m.prepare().unwrap();
    assert!(m.functions[0].code.iter().any(|i| matches!(i.op, Op::Binary { .. })));
}

#[test]
fn adding_a_small_whole_number_to_a_number_increments_it() {
    let mut b = typed_params(&[Type::Int]);
    let r = b.reg();
    b.binary(r, Arith::Add, 0, Const::Int(1));
    b.ret([r]);
    assert_eq!(optimized(b.finish().unwrap())[0], Op::Increment { dst: 1, src: 0, by: 1 });

    let mut b = typed_params(&[Type::Num]);
    let r = b.reg();
    b.binary(r, Arith::Sub, 0, Const::Num(2.0));
    b.ret([r]);
    assert_eq!(optimized(b.finish().unwrap())[0], Op::Increment { dst: 1, src: 0, by: -2 });
}

#[test]
fn only_a_number_of_the_same_kind_is_incremented() {
    for (ty, one) in [(Type::Any, Const::Int(1)), (Type::Int, Const::Num(1.0)), (Type::Int, Const::Int(i64::MAX)), (Type::Num, Const::Num(0.5))] {
        let mut b = typed_params(&[ty]);
        let r = b.reg();
        b.binary(r, Arith::Add, 0, one);
        b.ret([r]);
        let code = optimized(b.finish().unwrap());
        assert!(!code.iter().any(|op| matches!(op, Op::Increment { .. })), "{ty:?}");
    }
}

#[test]
fn the_truth_of_a_bool_is_the_bool() {
    let mut b = typed_params(&[Type::Bool]);
    let r = b.reg();
    b.emit(Op::Truth { dst: r, src: 0, negate: false });
    b.ret([r]);
    assert_eq!(optimized(b.finish().unwrap())[0], Op::Copy { dst: 1, src: 0 });

    let mut b = typed_params(&[Type::Bool]);
    let r = b.reg();
    b.emit(Op::Truth { dst: r, src: 0, negate: true });
    b.ret([r]);
    assert!(matches!(optimized(b.finish().unwrap())[0], Op::Truth { negate: true, .. }));

    let mut b = typed_params(&[Type::Any]);
    let r = b.reg();
    b.emit(Op::Truth { dst: r, src: 0, negate: false });
    b.ret([r]);
    assert!(matches!(optimized(b.finish().unwrap())[0], Op::Truth { .. }));
}

/// `fib`, which calls itself through the captured cell that holds it.
fn self_calling_fib() -> Function {
    let mut b = Builder::new("fib", 1);
    let (two, small, one, callee, down, x, y, sum) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
    let base = b.label();
    b.constant(two, Const::Int(2));
    b.compare(small, Compare::Lt, 0, two);
    b.branch(small, true, base);
    b.constant(one, Const::Int(1));
    b.binary(down, Arith::Sub, 0, one);
    b.emit(Op::GetCapturedCell { dst: callee, index: 0 });
    b.call(x, callee, [down]);
    b.binary(down, Arith::Sub, 0, two);
    b.emit(Op::GetCapturedCell { dst: callee, index: 0 });
    b.call(y, callee, [down]);
    b.binary(sum, Arith::Add, x, y);
    b.ret([sum]);
    b.bind(base);
    b.ret([0]);
    let mut f = b.finish().unwrap();
    f.captures = 1;
    f.captured = vec![Captured { name: "fib".into(), cell: true }];
    f
}

/// The numeric twins the native module of a program defines.
fn numeric_twins(functions: Vec<Function>) -> usize {
    let mut c = Compiler::for_function(Optimization::None, "program", None).unwrap();
    c.add_program(module(functions)).unwrap();
    let ir = c.finish().unwrap().ir().unwrap();
    ir.lines().filter(|l| l.starts_with("define ")).filter_map(|l| l.split("@lumen_local_").nth(1)?.split('(').next()?.parse::<u32>().ok())
        .filter(|id| crate::bytecode::jit::llvm::is_twin(*id)).count()
}

#[test]
fn a_closure_holding_a_value_leaves_the_numeric_twin_of_its_neighbour() {
    let program = |calls: bool, holds: bool| {
        let mut b = Builder::new("main", 0);
        let (nil, cell, f, table, g, arg, out) = (b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg(), b.reg());
        b.constant(nil, Const::Nil);
        b.emit(Op::NewCell { dst: cell, src: nil });
        b.emit(Op::Closure { dst: f, function: 1, captures: vec![Capture::Reg(cell)] });
        b.emit(Op::SetCell { cell, src: f });
        if holds {
            b.emit(Op::New { dst: table, kind: crate::aot_abi::dynamic::MAP, items: vec![] });
            b.emit(Op::Closure { dst: g, function: 2, captures: vec![Capture::Reg(table)] });
        }
        b.constant(arg, Const::Int(20));
        if calls { b.call(out, f, [arg]); } else { b.constant(out, Const::Int(0)); }
        b.ret([out]);
        let mut holder = Builder::new("holder", 0);
        holder.ret(Args::none());
        let mut holder = holder.finish().unwrap();
        holder.captures = 1;
        holder.captured = vec![Captured { name: "table".into(), cell: false }];
        numeric_twins(vec![b.finish().unwrap(), self_calling_fib(), holder])
    };
    assert_eq!((program(true, false), program(false, false)), (1, 0));
    assert_eq!((program(true, true), program(false, true)), (1, 0));
}

#[test]
fn services_on_objects_and_names_lower() {
    use Intrinsic as I;
    let services: [(I, usize); 14] = [
        (I::ShareElement, 3), (I::ShareStore, 3), (I::HasGlobal, 1), (I::GetOwn, 2), (I::SetOwn, 3), (I::AddOwn, 3), (I::ToObject, 1),
        (I::GetFieldFor, 3), (I::NameFunction, 2), (I::DeclareFunction, 2), (I::OwnEntry, 2),
        (I::TextAddend, 1), (I::TypedConstructs, 3), (I::OwnName, 1),
    ];
    let mut b = Builder::new("f", 3);
    let out = b.regs(services.len());
    for (n, &(id, count)) in services.iter().enumerate() { b.emit(Op::library(out + n, id, Args::run(0, count))); }
    b.emit(Op::library(0, I::IsClosing, [0]));
    b.ret([out + 3]);
    let m = lowers(b.finish().unwrap());
    assert_eq!(count(&m, |op| matches!(op, Op::Library { .. })), services.len() + 1);
}

#[test]
fn library_functions_lower_for_numbers_and_anything_else() {
    use Intrinsic as I;
    let doubles = Rules::DOUBLE_NUMBERS.with(Rules::COERCES_TO_NUMBER);
    for rules in [Rules::default(), doubles, doubles.with(Rules::SCALED_HYPOT), Rules::MATH_DOMAIN_ERRORS.with(Rules::INTEGRAL_ROUNDING)] {
        for known in [Type::Any, Type::Num, Type::Int, Type::Text, Type::Bool] {
            let mut b = Builder::new("f", 3);
            b.function().param_types = vec![known; 3];
            let head = b.here();
            let mut one = |id| { let dst = b.reg(); b.library(dst, id, [0]); dst };
            let mut made: Vec<Reg> = [I::Floor, I::Round, I::RoundEven, I::RoundAway, I::Sqrt, I::Sign, I::Exp, I::Sin, I::Abs, I::IsNan, I::IsSafeInteger,
                I::BitCountLeadingZeros32, I::ToFloat32, I::NumberOf, I::ToText, I::IsList, I::Hypot, I::Min].into_iter().map(&mut one).collect();
            for (id, args) in [(I::MultiplyInt32, vec![0, 1]), (I::Pow, vec![0, 1]), (I::Atan2, vec![0, 1]), (I::Hypot, vec![0, 1, 2]), (I::Max, vec![0, 1, 2, 0, 1, 2, 0, 1, 2, 0])] {
                let dst = b.reg();
                b.library(dst, id, args);
                made.push(dst);
            }
            // The limits of a number, one inside the other.
            let (low, high) = (b.reg(), b.reg());
            b.constant(high, Const::Num(5.0));
            b.library(high, I::Min, [made[1], high]);
            b.constant(low, Const::Num(0.0));
            b.library(low, I::Max, [low, high]);
            b.branch(made[9], true, head);
            made.push(low);
            b.ret(made);
            let mut m = module(vec![b.finish().unwrap()]);
            m.rules = rules;
            compile(m).unwrap_or_else(|why| panic!("{known:?}: {why}"));
        }
    }
}

#[test]
fn only_values_that_can_be_objects_are_converted_to_keys() {
    let conversions = |from: &dyn Fn(&mut Builder, Reg)| {
        let mut b = Builder::new("f", 1);
        let (value, key) = (b.reg(), b.reg());
        from(&mut b, value);
        b.emit(Op::library(key, Intrinsic::ToKey, [value]));
        b.set_global("key", key);
        b.ret([key]);
        count(&lowers(b.finish().unwrap()), |op| matches!(op, Op::Library { id: Intrinsic::ToKey, .. }))
    };
    assert_eq!(conversions(&|b, to| b.emit(Op::text(to, "name"))), 0);
    assert_eq!(conversions(&|b, to| b.emit(Op::Copy { dst: to, src: 0 })), 1);
    assert_eq!(conversions(&|b, to| b.get_global(to, "anything")), 1);
}

#[test]
fn a_native_module_is_named_by_a_register_and_lowers() {
    let binding = Binding { host: "some", records: crate::aot_abi::dynamic::OBJECT, camel: true, exact_doubles: true };
    let mut b = Builder::new("f", 1);
    let (named, by_register) = (b.reg(), b.reg());
    b.bound_module(named, "vecmath", binding);
    b.bound_module_of(by_register, 0, binding);
    b.ret([named]);
    let f = b.finish().unwrap();
    let calls: Vec<&Vec<Reg>> = f.code.iter().filter_map(|i| match &i.op {
        Op::Library { id: Intrinsic::BoundModule, args, .. } => Some(args),
        _ => None,
    }).collect();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|args| args.len() == 5));
    compile(module(vec![f])).unwrap();
}

/// `use(list)` in a function with one parameter and the list of the arguments after it.
fn collects(rules: Rules, uses: impl FnOnce(&mut Builder, Reg)) -> Module {
    let mut b = Builder::new("f", 1);
    b.function().traits.variadic = true;
    let (made, list) = (b.reg(), b.reg());
    b.emit(Op::RestList { dst: made, tuple: false });
    b.copy(list, made);
    uses(&mut b, list);
    let mut m = Module { rules, ..module(vec![b.finish().unwrap()]) };
    m.library.properties.push((abi::ON_LIST, "size".into(), Intrinsic::Length));
    m.prepare().unwrap();
    m.declare();
    m.check().unwrap();
    m
}

#[test]
fn a_list_of_extra_arguments_is_only_made_where_it_is_needed() {
    let lists = |m: &Module| count(m, |op| matches!(op, Op::RestList { .. }));
    let counts = |m: &Module| count(m, |op| matches!(op, Op::RestCount { .. }));
    let rules = Rules::default();
    let m = collects(rules, |b, list| {
        let (n, k) = (b.reg(), b.reg());
        b.emit(Op::Length { dst: n, src: list });
        b.get_field(k, list, "size");
        b.binary(n, Arith::Add, n, k);
        b.ret([n]);
    });
    assert_eq!((lists(&m), counts(&m)), (0, 2));
    compile(m).unwrap();
    // An element that is missing is looked up as before.
    let m = collects(rules, |b, list| {
        let (key, v) = (b.reg(), b.reg());
        b.constant(key, Const::Int(1));
        b.emit(Op::GetIndex { dst: v, on: list, key });
        b.ret([v]);
    });
    let code: Vec<_> = m.functions[0].code.iter().map(|i| &i.op).collect();
    let test = code.iter().position(|op| matches!(op, Op::BranchCompare { .. })).unwrap();
    let Op::BranchCompare { to, .. } = code[test] else { unreachable!() };
    assert!(matches!(code[*to], Op::RestList { .. }) && matches!(code[test + 1], Op::Varargs { results: Results::To { count: 2, .. } }));
    let Op::Jump { to } = code[test + 3] else { panic!("no way around the list") };
    assert!(matches!(code[*to], Op::Return { .. }));
    compile(m).unwrap();
    let kept: [fn(&mut Builder, Reg); 5] = [
        |b, list| b.ret([list]),
        |b, list| { let n = b.reg(); b.get_field(n, list, "other"); b.ret([n]); },
        |b, list| { let n = b.reg(); b.emit(Op::GetIndex { dst: n, on: list, key: 0 }); b.ret([n]); },
        |b, list| { let k = b.reg(); b.constant(k, Const::Int(0)); b.emit(Op::SetIndex { on: list, key: k, src: 0 }); b.emit(Op::Length { dst: k, src: list }); b.ret([k]); },
        |b, list| { let (n, end) = (b.reg(), b.label()); b.branch(0, false, end); b.copy(list, 0); b.bind(end); b.emit(Op::Length { dst: n, src: list }); b.ret([n]); },
    ];
    for uses in kept {
        let m = collects(rules, uses);
        assert_eq!((lists(&m), counts(&m)), (1, 0), "{m}");
    }
}

#[test]
fn a_known_call_passes_the_defaults_of_missing_arguments() {
    let program = |rules: Rules, looks: bool| {
        let mut f = Builder::new("f", 3);
        f.function().defaults = vec![None, Some(Const::Num(2.0)), None];
        f.function().required = 1;
        let n = f.reg();
        if looks { f.emit(Op::ArgCount { dst: n }); } else { f.copy(n, 1); }
        f.ret([n]);
        let mut main = Builder::new("main", 0);
        let (callee, x, out, rest) = (main.reg(), main.reg(), main.reg(), main.reg());
        main.emit(Op::Closure { dst: callee, function: 1, captures: vec![] });
        main.constant(x, Const::Num(1.0));
        main.call(out, callee, [x]);
        main.call(rest, callee, [x, x, x]);
        main.ret([out]);
        let mut m = Module { rules, ..module(vec![main.finish().unwrap(), f.finish().unwrap()]) };
        m.prepare().unwrap();
        m.declare();
        m.check().unwrap();
        let given: Vec<usize> = m.functions[0].code.iter().filter_map(|i| match &i.op { Op::Call { args, .. } => Some(args.regs.len()), _ => None }).collect();
        (m, given)
    };
    let (m, given) = program(Rules::default(), false);
    assert_eq!(given, [3, 3]);
    let code = &m.functions[0].code;
    let at = code.iter().position(|i| matches!(i.op, Op::Call { .. })).unwrap();
    assert!(matches!(code[at - 2].op, Op::Const { value: Const::Num(2.0), .. }) && matches!(code[at - 1].op, Op::Const { value: Const::Nil, .. }));
    compile(m).unwrap();
    assert_eq!(program(Rules::CHECKED_ARITY, false).1, [1, 3]);
    assert_eq!(program(Rules::default(), true).1, [1, 3]);
}

/// `f` in a program that calls it with unknown arguments: before and after it got bodies for the types it
/// expects, with the types after.
fn expecting(f: Function) -> (Function, Function, infer::Types) {
    let mut main = Builder::new("main", 0);
    let args = main.regs(f.params);
    let (callee, out) = (main.reg(), main.reg());
    for r in args..args + f.params { main.get_global(r, "unknown"); }
    main.emit(Op::Closure { dst: callee, function: 1, captures: vec![] });
    main.call(out, callee, Args::run(args, f.params));
    main.ret([out]);
    let mut m = module(vec![main.finish().unwrap(), f]);
    m.prepare().unwrap();
    let before = m.functions[1].clone();
    m.declare();
    m.check().unwrap();
    let after = (m.functions[1].clone(), infer::module(&m).swap_remove(1));
    compile(m).unwrap();
    (before, after.0, after.1)
}

fn tests_types(f: &Function) -> usize { f.code.iter().filter(|i| matches!(i.op, Op::Library { id: Intrinsic::TagOf, .. })).count() }

/// Compares two texts.
fn same_text(b: &mut Builder) {
    let result = b.reg();
    b.compare(result, Compare::Strict, 0, 1);
    b.ret([result]);
}

/// `x * x + x` and the length of `on`, so that numbers alone do not make the function.
fn some_arithmetic(b: &mut Builder, x: Reg, on: Reg) {
    let (sum, length) = (b.reg(), b.reg());
    b.binary(sum, Arith::Mul, x, x);
    b.binary(sum, Arith::Add, sum, x);
    b.emit(Op::Length { dst: length, src: on });
    b.ret([sum, length]);
}

#[test]
fn the_tag_of_a_type_tells_the_type() {
    for ty in [Type::Bool, Type::Int32, Type::Int, Type::Float32, Type::Num, Type::Text] {
        let mut b = Builder::new("f", 1);
        let (tag, want, other) = (b.reg(), b.reg(), b.label());
        b.library(tag, Intrinsic::TagOf, [0]);
        b.constant(want, Const::Int(i64::from(infer::type_tag(ty).unwrap())));
        b.emit(Op::BranchCompare { op: Compare::Ne, lhs: tag, rhs: want, when: true, to: other });
        b.ret([0]);
        b.bind(other);
        b.ret([0]);
        let types = inferred(vec![b.finish().unwrap()]);
        assert_eq!((types[0].get(3, 0), types[0].get(4, 0)), (ty, Type::Any));
    }
    assert_eq!(infer::type_tag(Type::Any), None);
}

#[test]
fn an_expected_type_is_tested_once_and_known_in_one_body() {
    let mut b = Builder::new("f", 2);
    b.expect(0, Type::Num);
    some_arithmetic(&mut b, 0, 1);
    let (before, after, types) = expecting(b.finish().unwrap());
    assert_eq!((tests_types(&before), tests_types(&after)), (0, 1));
    assert!(after.expects.is_empty());
    let products: Vec<Type> = after.code.iter().enumerate()
        .filter(|(_, i)| matches!(i.op, Op::Binary { op: Arith::Mul, .. })).map(|(at, _)| types.get(at, 0)).collect();
    assert_eq!(products, [Type::Num, Type::Any]);
    // The second body is the function as it was.
    let general = after.code.len() - before.code.len();
    assert_eq!(after.code[general..].iter().map(|i| &i.op).collect::<Vec<_>>(), before.code.iter().map(|i| &i.op).collect::<Vec<_>>());
    assert!(after.code.iter().any(|i| i.op.target() == Some(general)));
}

#[test]
fn an_expected_text_pays_for_an_equality_of_unknown_values() {
    let mut b = Builder::new("f", 2);
    b.expect(0, Type::Text);
    b.expect(1, Type::Text);
    same_text(&mut b);
    let (_, after, types) = expecting(b.finish().unwrap());
    assert_eq!(tests_types(&after), 1);
    let compared: Vec<Type> = after.code.iter().enumerate()
        .filter(|(_, i)| matches!(i.op, Op::Compare { .. })).map(|(at, _)| types.get(at, 0)).collect();
    assert_eq!(compared, [Type::Text, Type::Any]);
}

#[test]
fn expectations_that_save_too_little_or_cannot_be_tested_leave_the_function_alone() {
    let expected = |build: &dyn Fn(&mut Builder)| {
        let mut b = Builder::new("f", 2);
        build(&mut b);
        b.finish().unwrap()
    };
    let cases: [(&str, &dyn Fn(&mut Builder)); 10] = [
        ("a value nothing tests", &|b| { b.expect(0, Type::Num); b.ret([0]); }),
        ("one test for another", &|b| { b.expect(0, Type::Bool); b.emit(Op::Truth { dst: 0, src: 0, negate: true }); b.ret([0]); }),
        ("a type without a tag", &|b| { b.expect(0, Type::Any); some_arithmetic(b, 0, 1); }),
        ("a known type", &|b| { b.constant(0, Const::Num(1.0)); b.convert(0, 0, crate::aot_abi::dynamic::NUM, Narrow::Check); b.expect(0, Type::Num); some_arithmetic(b, 0, 1); }),
        ("numbers alone", &|b| {
            b.expect(0, Type::Num);
            b.expect(1, Type::Num);
            b.binary(0, Arith::Mul, 0, 1);
            b.binary(0, Arith::Add, 0, 1);
            b.ret([0]);
        }),
        ("a generator", &|b| { b.function().traits.generator = true; b.expect(0, Type::Num); some_arithmetic(b, 0, 1); }),
        ("an asynchronous function", &|b| { b.function().traits.asynchronous = true; b.expect(0, Type::Num); some_arithmetic(b, 0, 1); }),
        ("a function that makes a cell", &|b| {
            b.expect(0, Type::Num);
            let (cell, held) = (b.reg(), b.reg());
            b.emit(Op::NewCell { dst: cell, src: 1 });
            b.emit(Op::GetCell { dst: held, cell, unset: true });
            some_arithmetic(b, 0, held);
        }),
        ("a guarded place", &|b| {
            let (handler, error) = (b.label(), b.reg());
            b.enter(handler, error);
            b.expect(0, Type::Num);
            b.binary(0, Arith::Mul, 0, 0);
            b.binary(0, Arith::Add, 0, 0);
            b.emit(Op::Length { dst: 1, src: 1 });
            b.leave();
            b.ret([0, 1]);
            b.bind(handler);
            b.ret([error]);
        }),
        ("a loop", &|b| {
            let again = b.here();
            b.expect(0, Type::Bool);
            b.emit(Op::Length { dst: 1, src: 1 });
            b.branch(0, true, again);
            b.ret([1]);
        }),
    ];
    for (why, build) in cases {
        let (before, after, _) = expecting(expected(build));
        assert_eq!(tests_types(&after), 0, "{why}");
        assert_eq!(after.code.iter().map(|i| &i.op).collect::<Vec<_>>(), before.code.iter().map(|i| &i.op).collect::<Vec<_>>(), "{why}");
        assert!(after.expects.is_empty(), "{why}");
    }
}

#[test]
fn a_large_function_keeps_one_body() {
    let writing = |count: usize| {
        let mut b = Builder::new("f", 2);
        b.expect(0, Type::Text);
        for _ in 0..count { b.set_global("g", 1); }
        same_text(&mut b);
        b.finish().unwrap()
    };
    assert_eq!(tests_types(&expecting(writing(10)).1), 1);
    assert_eq!(tests_types(&expecting(writing(1000)).1), 0);
}

#[test]
fn mistakes_in_what_is_expected_are_rejected() {
    assert!(rejected(|b| b.expect(9, Type::Num)).contains("expects register 9"));
    assert!(rejected(|b| b.expect(0, Type::Object(3))).contains("an expected type"));
}
