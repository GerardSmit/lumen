//! Gives functions a body for the types they expect.
//!
//! [`Function::expects`] promises nothing, so its types can only be used behind a test. Where that pays,
//! the code becomes two copies on the same registers. The first one tests the tag of a register where its
//! type is expected, which tells `infer` the type from there on. A failed test continues at the same
//! instruction of the second copy, the code as it was. So nothing runs twice, nothing is raised and no
//! value changes.
//!
//! The second copy is the price: a test has to replace several that the operations behind it make.
use super::infer::{self, Types};
use super::{opt, Compare, Const, Expected, Flow, FuncId, Function, Global, Inst, Intrinsic, Library, Local, Module, Op, Operand, Reg, Rules, Type};

/// Larger functions keep one body.
const MAX_CODE: usize = 400;
/// How many expectations of one function are tried.
const MAX_EXPECTED: usize = 32;
/// How many tests of operations one test of a tag has to replace.
const WORTH: usize = 2;
/// What a call of the runtime counts for, in tests.
const CALL: usize = 4;
/// How often an operation in a loop counts.
const LOOP: usize = 4;
/// The number of instructions of a test.
const TEST: usize = 3;

/// Use the expectations of every function and drop them.
pub(super) fn module(m: &mut Module) {
    let mut types: Option<Vec<Types>> = None;
    let mut alone: Option<Module> = None;
    for id in 0..m.functions.len() {
        let expects = std::mem::take(&mut m.functions[id].expects);
        if expects.is_empty() || m.init.contains(&id) || !repeats(&m.functions[id]) { continue; }
        let expects = testable(&m.functions[id], expects);
        if expects.is_empty() { continue; }
        let types = &types.get_or_insert_with(|| infer::module(m))[id];
        let alone = alone.get_or_insert_with(|| single(m));
        if let Some(f) = specialized(m, id, types, expects, alone) { m.functions[id] = f; }
    }
}

/// Whether the code can exist twice. A suspended function continues at one place, and a closure, class or
/// cell is told apart by the instruction that creates it.
fn repeats(f: &Function) -> bool {
    let t = &f.traits;
    f.code.len() <= MAX_CODE && f.frame_handler.is_none() && !(t.generator || t.asynchronous || t.promise)
        && !f.code.iter().any(|i| matches!(i.op, Op::Closure { .. } | Op::NewCell { .. } | Op::NewClass { .. }))
}

/// The expectations a tag decides, in the order of the code. Those in a loop would be tested every time,
/// those with an active handler would leave it entered in one copy and left in the other, and a call of
/// the runtime would lose the open values that wait for the next one.
fn testable(f: &Function, mut expects: Vec<Expected>) -> Vec<Expected> {
    let Ok(flow) = Flow::of(f) else { return vec![] };
    let mut skipped = looped(f);
    for &((state, at), _) in &flow.nodes { skipped[at] |= !flow.handlers(state).is_empty(); }
    let mut open = false;
    for (at, i) in f.code.iter().enumerate() {
        skipped[at] |= open;
        let (takes, leaves) = i.op.open();
        open = leaves || open && !takes;
    }
    expects.retain(|e| skipped.get(e.at) == Some(&false) && infer::type_tag(e.ty).is_some());
    expects.sort_by_key(|e| e.at);
    expects.truncate(MAX_EXPECTED);
    expects
}

/// The instructions between a branch backwards and its target.
pub(super) fn looped(f: &Function) -> Vec<bool> {
    let mut looped = vec![false; f.code.len()];
    for (at, i) in f.code.iter().enumerate() {
        if let Some(to) = i.op.target().filter(|&to| to <= at) { looped[to..=at].fill(true); }
    }
    looped
}

/// A module for one function at a time, which has what its types depend on.
fn single(m: &Module) -> Module {
    let library = Library { hooks: m.library.hooks.clone(), ..Library::default() };
    Module { rules: m.rules, usual: m.usual, library, layouts: m.layouts.clone(), ..Module::default() }
}

/// The function with a second body, when some of its expectations are worth their tests.
fn specialized(m: &Module, id: FuncId, before: &Types, expects: Vec<Expected>, alone: &mut Module) -> Option<Function> {
    let f = &m.functions[id];
    let rules = m.function_rules(f);
    let looped = looped(f);
    let texts = expects.iter().any(|e| e.ty == Type::Text);
    let (mut kept, mut best) = (Vec::new(), 0);
    for e in expects {
        kept.push(e);
        let (both, places) = split(f, &kept, rules);
        alone.functions = vec![both];
        let now = saved(f, &places, before, &infer::function(alone, 0), &looped);
        if now < best + WORTH { kept.pop(); } else { best = now; }
    }
    if kept.is_empty() || !texts && numeric(m, f, before) { return None; }
    alone.functions = vec![split(f, &kept, rules).0];
    opt::function(alone, 0, true).ok()?;
    alone.functions.pop()
}

/// The copy with the tests and behind it the code as it was, and where each instruction starts in the
/// first one, tests included.
fn split(f: &Function, expects: &[Expected], rules: Rules) -> (Function, Vec<usize>) {
    let n = f.code.len();
    let places: Vec<usize> = (0..=n).map(|at| at + TEST * expects.partition_point(|e| e.at < at)).collect();
    let general = places[n];
    let (tag, want) = (f.regs, f.regs + 1);
    let number = |n: u32| if rules.has(Rules::DOUBLE_NUMBERS) { Const::Num(f64::from(n)) } else { Const::Int(i64::from(n)) };
    let moved = |inst: &Inst, place: &dyn Fn(usize) -> usize| {
        let mut inst = inst.clone();
        if let Some(to) = inst.op.target_mut() { *to = place(*to); }
        inst
    };
    let mut code = Vec::with_capacity(general + n);
    let mut tests = expects.iter().peekable();
    for (at, inst) in f.code.iter().enumerate() {
        while let Some(e) = tests.next_if(|e| e.at == at) {
            let expected = infer::type_tag(e.ty).map_or(Const::Nil, number);
            code.extend([
                Op::library(tag, Intrinsic::TagOf, [e.reg]),
                Op::Const { dst: want, value: expected },
                Op::BranchCompare { op: Compare::Ne, lhs: tag, rhs: want, when: true, to: general + at },
            ].map(|op| Inst { op, at: inst.at, rules: None }));
        }
        code.push(moved(inst, &|to| places[to]));
    }
    code.extend(f.code.iter().map(|inst| moved(inst, &|to| general + to)));
    let locals = f.locals.iter().flat_map(|l| [
        Local { from: places[l.from], to: places[l.to], ..l.clone() },
        Local { from: general + l.from, to: general + l.to, ..l.clone() },
    ]).collect();
    (Function { code, locals, regs: f.regs + 2, ..f.clone() }, places)
}

/// How many tests the first copy of `f` leaves out with the types `after` over `f` with the types `before`.
fn saved(f: &Function, places: &[usize], before: &Types, after: &Types, looped: &[bool]) -> usize {
    let mut sum = 0;
    for (at, i) in f.code.iter().enumerate() {
        // The tests of an instruction come before it.
        let copy = places[at + 1] - 1;
        let was = |r: Reg| before.get(at, r);
        let is = |r: Reg| match after.get(copy, r) { Type::Any => was(r), ty => ty };
        let (tests, ty) = saving(&i.op, &was, &is);
        // A loop keeps numbers in machine registers whatever is known of them.
        sum += if looped[at] && !number(ty) { LOOP * tests } else { tests };
    }
    sum
}

fn number(ty: Type) -> bool { matches!(ty, Type::Int32 | Type::Int | Type::Float32 | Type::Num) }

/// How many tests an operation leaves out when its operands are what `is` says instead of what `was`
/// says, and the type that saves them.
fn saving(op: &Op, was: &dyn Fn(Reg) -> Type, is: &dyn Fn(Reg) -> Type) -> (usize, Type) {
    let learned = |r: Reg| usize::from(was(r) == Type::Any && is(r) != Type::Any);
    let numbers = |r: Reg| if number(is(r)) { learned(r) } else { 0 };
    match op {
        Op::Binary { lhs, rhs, .. } => {
            let (other, tests) = match rhs {
                Operand::Reg(r) => (is(*r), numbers(*r)),
                Operand::Const(c) => (infer::const_type(c).unwrap_or(Type::Any), 0),
            };
            // The runtime joins texts.
            if is(*lhs) == Type::Text || other == Type::Text { (0, Type::Text) } else { (numbers(*lhs) + tests, Type::Num) }
        }
        Op::Compare { op, lhs, rhs, .. } | Op::BranchCompare { op, lhs, rhs, .. } => {
            let text = |of: &dyn Fn(Reg) -> Type| of(*lhs) == Type::Text || of(*rhs) == Type::Text;
            if text(is) {
                let equality = matches!(op, Compare::Eq | Compare::Ne | Compare::Strict);
                (if equality && !text(was) { CALL } else { 0 }, Type::Text)
            } else if is(*lhs) == Type::Bool && is(*rhs) == Type::Bool {
                (learned(*lhs) + learned(*rhs), Type::Bool)
            } else {
                (numbers(*lhs) + numbers(*rhs), Type::Num)
            }
        }
        Op::Truth { src: r, .. } | Op::Branch { test: r, .. } | Op::BranchNil { test: r, .. } =>
            (if is(*r) == Type::Text { 0 } else { learned(*r) }, is(*r)),
        Op::Negate { src: r, .. } | Op::Invert { src: r, .. } | Op::Increment { src: r, .. } | Op::Convert { src: r, .. }
        | Op::GetIndex { key: r, .. } | Op::SetIndex { key: r, .. } => (numbers(*r), Type::Num),
        _ => (0, Type::Any),
    }
}

/// Whether machine registers may be able to hold every value of the function, which has no texts. The
/// lowering makes such functions a body that expects numbers by itself, and tests of tags would keep it
/// from doing so.
fn numeric(m: &Module, f: &Function, types: &Types) -> bool {
    if f.traits.marks_missing || f.traits.collects_named || f.only_named > 0 { return false; }
    let native = |name: &[u8]| Global::any_intrinsic(&m.library.globals, |n, _| n.as_bytes() == name)
        || m.library.methods.iter().any(|(_, n, id)| *id == Intrinsic::MapGet && n.as_bytes() == name);
    let text = |at: usize, r: Reg| types.get(at, r) == Type::Text;
    let needs_values = |(at, i): (usize, &Inst)| match &i.op {
        Op::Concat { .. } | Op::Literal { .. } | Op::Format { .. } | Op::Length { .. } | Op::Library { .. } | Op::IsKind { .. } | Op::NewObject { .. } | Op::NewInstance { .. } | Op::NewSized { .. }
        | Op::NewCopy { .. } | Op::DefineField { .. }
        | Op::NewFilled { .. } | Op::NewRepeated { .. } | Op::RestList { .. } | Op::NewTarget { .. } | Op::Append { .. } | Op::Extend { .. }
        | Op::SetRun { .. } | Op::CopyValue { .. } | Op::Delete { .. } | Op::Contains { .. } | Op::GetSlice { .. } | Op::SetSlice { .. }
        | Op::Define { .. } | Op::Accessor { .. } | Op::GetParent { .. } | Op::GetPrivate { .. } | Op::SetPrivate { .. }
        | Op::GetPrototype { .. } | Op::SetPrototype { .. } | Op::InstanceOf { .. } | Op::Construct { .. } | Op::Initialize { .. } | Op::Instance { .. } | Op::FindAccessor { .. } | Op::HasAccessor { .. } | Op::FindInitializer { .. } | Op::CallList { .. } | Op::ConstructList { .. } | Op::NewList { .. } | Op::InitializeList { .. } | Op::Expand { .. }
        | Op::TailCall { .. } | Op::Iterate { .. } | Op::Next { .. } | Op::CloseIterator { .. } | Op::Unpack { .. }
        | Op::ForInPrep { .. } | Op::ForInNext { .. } | Op::ForInLoop { .. } => true,
        Op::Binary { lhs, rhs, .. } => text(at, *lhs) || match rhs {
            Operand::Reg(r) => text(at, *r),
            Operand::Const(c) => matches!(c, Const::Text(_)),
        },
        Op::GetField { name: Const::Text(name), called: true, .. } => !native(name),
        _ => false,
    };
    // Such a body can stop before a write that others see, so what comes after one says nothing.
    let writes = f.code.iter().any(|i| matches!(i.op, Op::SetIndex { .. } | Op::SetCell { .. } | Op::SetCapturedCell { .. } | Op::SetStatic { .. } | Op::SetGlobal { .. }));
    writes || !f.code.iter().enumerate().any(needs_values)
}
