//! Numeric twins: second bodies for functions that only compute with numbers and call
//! each other. A twin keeps its values in machine registers and calls other twins
//! directly. It has no effects, so it can give up at any point (overflow, division by
//! zero, deep recursion) and its caller repeats the call through the general body.
use super::body::typed::{touches, Policy, Typed};
use super::body::Plan;
use super::program::{flags, Build};
use crate::aot_abi::dynamic::{self as abi, Intrinsic, Rules};
use crate::bytecode::jit::translate::{fcc, icc};
use crate::bytecode::{ArithOp, CmpOp};
use crate::ir::{self, successors, Capture, Compare, Const, Flow, Function as Unit, Number, Op, Operand, Results};
use lumen_codegen::{
    BinaryOp as Bin, Block, CheckedOp, ConvOp, FloatCC, FuncRef, Function, FunctionBuilder, IntCC, Signature, Type,
    UnaryOp, Value, Variable,
};
use std::collections::{BTreeMap, BTreeSet, HashMap};

const TWIN: u32 = (1 << 27) + 0x40_0000;
const FAILURES: u32 = (1 << 26) + 0x20_0000;
/// The state module of the failure counters.
const COUNTERS: u32 = 0xd1;
/// Nested direct calls before a twin gives up, which bounds its native stack.
pub(super) const DEPTH: u32 = 400;
/// Failed calls after which a twin is no longer tried.
pub(super) const ATTEMPTS: u32 = 16;
/// The receiver a twin itself was looked up on. Looking up its name there finds it again.
const SELF: u32 = u32::MAX;
const MAX_TWINS: usize = 512;
const MAX_PER_UNIT: usize = 6;
const MAX_ARGS: usize = 12;
/// Registers at and above this number stand for what a cell made at `number - CELL` holds.
const CELL: u32 = 1 << 20;

/// What is known about a register. A register without an entry holds any value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Kind {
    Num, Int, Int32, Bool, Nil, Func(u32), Cell(usize),
    /// The function a method lookup is expected to find, which the call verifies.
    Method(u32),
    /// The receiver of the method in this register, or [`SELF`] in a twin.
    Receiver(u32),
    /// Something that is not a number.
    Object,
}

impl Kind {
    pub(super) fn ty(self) -> Option<Type> {
        Some(match self {
            Self::Num => Type::F64,
            Self::Int => Type::I64,
            Self::Int32 | Self::Bool => Type::I32,
            _ => return None,
        })
    }
    pub(super) fn tag(self) -> Option<u32> {
        Some(match self {
            Self::Num => abi::NUM,
            Self::Int => abi::INT,
            Self::Int32 => abi::INT32,
            Self::Bool => abi::BOOL,
            Self::Nil => abi::NIL,
            _ => return None,
        })
    }
}

pub(super) type Regs = BTreeMap<u32, Kind>;

/// Another function cannot rely on how this one was found.
fn forget_self(key: &mut Key) {
    for k in &mut key.args { if matches!(k, Some(Kind::Receiver(_))) { *k = None; } }
}
#[derive(Clone, Debug)]
pub(super) enum Rhs { Reg(u32), Const(Const) }

/// What an instruction means to the analysis.
#[derive(Clone, Debug)]
pub(super) enum Act {
    Set(u32, Const),
    Copy(u32, u32),
    Func(u32, u32),
    Arith(ArithOp, u32, u32, Rhs),
    Cmp(CmpOp, u32, u32, u32),
    Truth { dst: u32, src: u32, negate: bool },
    Neg(u32, u32),
    /// `R(0) = R(1)` as another kind of number, with the overflow mode of the service.
    Convert(u32, u32, Kind, u32),
    /// The field `name` of `on`, and a copy of `on` in `receiver`.
    Lookup { dst: u32, on: u32, receiver: Option<u32>, name: Vec<u8> },
    Args { first: u32, count: u32 },
    Global(u32, Vec<u8>),
    Upvalue(u32, u32),
    Call { at: u32, args: Vec<u32>, receiver: Option<u32>, want: u32 },
    Goto(usize),
    If { test: u32, when: bool, to: usize },
    IfNil { test: u32, when: bool, to: usize },
    IfCmp { op: CmpOp, x: u32, y: u32, when: bool, to: usize },
    ForPrep(u32, usize),
    ForLoop(u32, usize),
    Return(Option<u32>),
    /// Raises an error from these registers. A twin returns to the general body for it.
    Leave(Vec<u32>),
    Nop,
    /// Records the source line for error reports.
    Line,
    /// A new cell in the first register holding the value of the second.
    NewCell(u32, u32),
    SetCell(u32, u32),
    GetCell(u32, u32),
    /// Store into an upvalue from a register.
    SetUpvalue(u32, u32),
    StoreGlobal(Vec<u8>, u32),
    /// The closure in `closure` captures the cell in `from`, or the upvalue `from` (`outer`).
    Capture { closure: u32, index: u32, from: u32, outer: bool },
    /// Reads and writes these registers and can run any function of the program. The
    /// written values are of the kind `result` when it is known.
    /// When `pure`, running it again changes nothing but the written registers.
    Effect { reads: Vec<u32>, writes: Vec<u32>, result: Option<Kind>, pure: bool },
    /// Can read and write every register.
    Unknown,
}

/// A twin: the function and what is known about every argument it is called with.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key { unit: u32, args: Vec<Option<Kind>> }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Outcome { Pending, Returns(Kind), Rejected }

/// A call site that can use a twin.
#[derive(Clone, Debug)]
pub(super) struct Site {
    pub id: u32,
    /// The counter of the twin's failed calls.
    pub failures: u32,
    /// The argument registers the twin reads, with the kind each must have.
    pub args: Vec<(u32, Kind)>,
    pub result: Kind,
    pub want: u32,
    /// The function the callee must be, when that is only expected.
    pub verify: Option<u32>,
}

/// The operations of every instruction.
pub(super) type Acts = BTreeMap<usize, Vec<Act>>;
/// `(unit, pc)` to call site.
pub(super) type Sites = BTreeMap<(u32, usize), Site>;

type CellSite = (u32, usize);

struct Analysis<'a> {
    ir: &'a ir::Module,
    flows: &'a [Flow],
    rules: Rules,
    /// Image flags and parameter count of each function.
    facts: Vec<(u32, usize)>,
    acts: Vec<Acts>,
    globals: BTreeMap<Vec<u8>, u32>,
    upvalues: BTreeMap<(u32, u32), u32>,
    /// The only function of each name.
    methods: BTreeMap<Vec<u8>, u32>,
    /// Cells that only ever hold one function.
    stable: BTreeSet<CellSite>,
    /// For a function bound to a global: its root, and what that root had bound at each point
    /// where other functions can run.
    order: BTreeMap<u32, (usize, Vec<BTreeSet<u32>>)>,
    root_of: Vec<usize>,
    twins: Vec<(Key, Outcome)>,
    index: BTreeMap<Key, usize>,
}

struct Known { states: BTreeMap<usize, Regs>, returns: Outcome }

/// Keep what both agree on. True when something was lost.
pub(super) fn join(into: &mut Regs, from: &Regs) -> bool {
    let before = into.len();
    into.retain(|r, k| from.get(r) == Some(k));
    into.len() != before
}

pub(super) fn put(regs: &mut Regs, r: u32, k: Option<Kind>) {
    match k { Some(k) => { regs.insert(r, k); } None => { regs.remove(&r); } }
}

fn only(values: &BTreeSet<Option<u32>>) -> Option<u32> {
    if values.len() == 1 { *values.first()? } else { None }
}

pub(super) fn const_kind(value: &Const) -> Option<Kind> {
    Some(match value {
        Const::Nil => Kind::Nil,
        Const::Bool(_) => Kind::Bool,
        Const::Int(_) => Kind::Int,
        Const::Int32(_) => Kind::Int32,
        Const::Num(_) => Kind::Num,
        _ => return None,
    })
}

pub(super) fn rhs_kind(regs: &Regs, rhs: &Rhs) -> Option<Kind> {
    match rhs { Rhs::Reg(r) => regs.get(r).copied(), Rhs::Const(k) => const_kind(k) }
}

pub(super) fn comparable(op: CmpOp, x: Option<Kind>, y: Option<Kind>) -> bool {
    match (x, y) {
        (Some(Kind::Bool), Some(Kind::Bool)) => matches!(op, CmpOp::Eq | CmpOp::Ne),
        (Some(Kind::Num), Some(Kind::Num)) | (Some(Kind::Int | Kind::Int32), Some(Kind::Int | Kind::Int32)) => true,
        _ => false,
    }
}

/// The kind a counted loop in the three registers from `a` runs on.
pub(super) fn counter_kind(regs: &Regs, a: u32) -> Option<Kind> {
    let kind = *regs.get(&a).filter(|k| matches!(k, Kind::Num | Kind::Int))?;
    (a + 1..a + 3).all(|r| regs.get(&r) == Some(&kind)).then_some(kind)
}

/// Whether registers can convert between these kinds.
pub(super) fn converts(from: Kind, to: Kind) -> bool {
    matches!(from, Kind::Num | Kind::Int | Kind::Int32 | Kind::Bool) && matches!(to, Kind::Num | Kind::Int | Kind::Int32)
}

/// What an operation on these operands produces, when registers can compute it.
pub(super) fn arith_kind(rules: Rules, op: ArithOp, x: Kind, y: Kind) -> Option<Kind> {
    use Kind::{Int, Int32, Num};
    let true_division = op == ArithOp::Div && rules.has(Rules::TRUE_DIVISION);
    if op == ArithOp::Pow { return None; }
    Some(match (x, y) {
        (Int, Int) if true_division => Num,
        (Int32, Int32) if true_division => return None,
        (Int, Int) => Int,
        (Int32, Int32) => Int32,
        (Num, Num) | (Num, Int) | (Int, Num) => Num,
        _ => return None,
    })
}

impl<'a> Analysis<'a> {
    fn unit(&self, n: u32) -> &'a Unit { &self.ir.functions[n as usize] }
    /// The name a lookup finds a function by.
    fn method_name(&self, u: u32) -> &[u8] {
        let name: &str = &self.unit(u).name;
        name.rsplit([':', '.']).next().unwrap_or(name).as_bytes()
    }
    fn acts_at(&self, u: u32, pc: usize) -> Vec<Act> {
        self.acts[u as usize].get(&pc).cloned().unwrap_or_default()
    }

    /// Of the values that instructions put in registers, those which every path only uses as
    /// `user` allows: `None` forbids the use, `Some(true)` consumes the value.
    fn confined(&self, u: u32, made: Vec<(usize, u32)>, user: impl Fn(usize, &Act, u32) -> Option<bool>) -> BTreeMap<usize, u32> {
        let flow = &self.flows[u as usize];
        let code = &self.unit(u).code;
        let acts = &self.acts[u as usize];
        let mut pads: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
        for (&(state, pc), &out) in &flow.nodes {
            pads.entry(pc).or_default().extend(flow.handlers(state).iter().chain(flow.handlers(out)).map(|h| h.at));
        }
        let next = |pc: usize| -> Vec<usize> { successors(pc, &code[pc].op).chain(pads.get(&pc).into_iter().flatten().copied()).collect() };
        made.into_iter().filter(|&(pc, r)| {
            let (mut work, mut seen) = (next(pc), BTreeSet::new());
            'paths: while let Some(at) = work.pop() {
                if !seen.insert(at) { continue; }
                let Some(acts) = acts.get(&at) else { return false };
                for act in acts {
                    match touches(act) {
                        None => return false,
                        Some((reads, _)) if reads.contains(&r) => match user(at, act, r) {
                            None => return false,
                            Some(true) => continue 'paths,
                            Some(false) => {}
                        },
                        Some((_, writes)) if writes.contains(&r) => continue 'paths,
                        Some(_) => {}
                    }
                }
                work.extend(next(at));
            }
            true
        }).collect()
    }

    /// The attribute reads whose result is only called.
    fn callees(&self, u: u32) -> BTreeMap<usize, u32> {
        let made = self.unit(u).code.iter().enumerate().filter_map(|(pc, i)| match &i.op {
            Op::Library { dst, id: Intrinsic::GetAttribute, args } if args.len() == 3 => Some((pc, *dst as u32)),
            _ => None,
        }).collect();
        let code = &self.unit(u).code;
        // A lookup that found nothing leaves HOLE, so it can be told apart without a bound method.
        let hole = |pc: usize, r: usize| matches!(pc.checked_sub(1).map(|n| &code[n].op), Some(Op::Const { dst, value: Const::Hole }) if *dst == r);
        self.confined(u, made, |pc, act, r| match (act, &code[pc].op) {
            (Act::Call { at, args, receiver: None, .. }, _) if *at == r && !args.contains(&r) => Some(true),
            (_, Op::Compare { op: Compare::Same, lhs, rhs, .. }) if *lhs as u32 == r && hole(pc, *rhs) => Some(false),
            _ => None,
        })
    }

    /// The new iterators only `Next` reads.
    fn iterators(&self, u: u32) -> BTreeMap<usize, u32> {
        let code = &self.unit(u).code;
        let made = code.iter().enumerate().filter_map(|(pc, i)| match i.op { Op::Iterate { dst, .. } => Some((pc, dst as u32)), _ => None }).collect();
        self.confined(u, made, |pc, _, r| match code[pc].op {
            Op::Next { dst, iterator, has } if iterator as u32 == r && dst != iterator && has != iterator => Some(false),
            _ => None,
        })
    }

    /// What an instruction means.
    fn decode(&self, op: &Op) -> Vec<Act> {
        let text = |name: &Const| match name { Const::Text(t) => Some(t.clone()), _ => None };
        let range = |first: usize, count: usize| (first as u32..(first + count) as u32).collect::<Vec<_>>();
        // Anything else only uses its operands, but can run other functions.
        let used = || {
            let (mut reads, mut writes) = (vec![], vec![]);
            op.visit(&mut |r, written| if written { writes.push(r as u32) } else { reads.push(r as u32) });
            (reads, writes)
        };
        let effect = || { let (reads, writes) = used(); Act::Effect { reads, writes, result: None, pure: false } };
        let object = || { let (reads, writes) = used(); Act::Effect { reads, writes, result: Some(Kind::Object), pure: false } };
        vec![match op {
            Op::Nop | Op::Enter { .. } | Op::Leave => Act::Nop,
            Op::Const { dst, value } => Act::Set(*dst as u32, value.clone()),
            Op::Copy { dst, src } => Act::Copy(*dst as u32, *src as u32),
            Op::Clear { first, count: 1 } => Act::Set(*first as u32, Const::Nil),
            Op::NewCell { dst, src } => Act::NewCell(*dst as u32, *src as u32),
            Op::GetCell { dst, cell, .. } => Act::GetCell(*dst as u32, *cell as u32),
            Op::SetCell { cell, src } => Act::SetCell(*cell as u32, *src as u32),
            Op::GetCapturedCell { dst, index } => Act::Upvalue(*dst as u32, *index as u32),
            Op::SetCapturedCell { index, src } => Act::SetUpvalue(*index as u32, *src as u32),
            Op::Closure { dst, function, captures } => {
                let closure = *dst as u32;
                return std::iter::once(Act::Func(closure, *function as u32)).chain(captures.iter().enumerate().map(|(n, c)| {
                    let (from, outer) = match c { Capture::Reg(r) => (*r, false), Capture::Outer(r) => (*r, true) };
                    Act::Capture { closure, index: n as u32, from: from as u32, outer }
                })).collect();
            }
            Op::GetGlobal { dst, name, .. } => text(name).map_or_else(effect, |name| Act::Global(*dst as u32, name)),
            Op::SetGlobal { name, src } => text(name).map_or(Act::Unknown, |name| Act::StoreGlobal(name, *src as u32)),
            Op::Binary { dst, op, lhs, rhs, .. } => op.number().map_or_else(effect, |op| {
                let rhs = match rhs { Operand::Reg(r) => Rhs::Reg(*r as u32), Operand::Const(k) => Rhs::Const(k.clone()) };
                Act::Arith(op, *dst as u32, *lhs as u32, rhs)
            }),
            Op::Negate { dst, src } => Act::Neg(*dst as u32, *src as u32),
            Op::Truth { dst, src, negate } => Act::Truth { dst: *dst as u32, src: *src as u32, negate: *negate },
            Op::Compare { dst, op, lhs, rhs } => op.number().map_or_else(effect, |op| Act::Cmp(op, *dst as u32, *lhs as u32, *rhs as u32)),
            Op::Convert { dst, src, to, narrow } => match *to {
                abi::INT => Act::Convert(*dst as u32, *src as u32, Kind::Int, *narrow as u32),
                abi::INT32 => Act::Convert(*dst as u32, *src as u32, Kind::Int32, *narrow as u32),
                abi::NUM => Act::Convert(*dst as u32, *src as u32, Kind::Num, *narrow as u32),
                _ => effect(),
            },
            Op::GetField { dst, on, name, .. } => text(name).map_or_else(effect, |name| Act::Lookup { dst: *dst as u32, on: *on as u32, receiver: None, name }),
            Op::Method { dst, on, name } =>
                text(name).map_or_else(effect, |name| Act::Lookup { dst: *dst as u32, on: *on as u32, receiver: Some(*dst as u32 + 1), name }),
            Op::Concat { .. } | Op::New { .. } | Op::NewObject { .. } | Op::NewClass { .. } | Op::NewFilled { .. } | Op::NewRepeated { .. }
            | Op::RestList { .. } | Op::Iterate { .. } => object(),
            Op::Call { callee, receiver, args, results: Results::To { count, .. } } if !args.open => Act::Call {
                at: *callee as u32, args: args.regs.iter().map(|&r| r as u32).collect(), receiver: receiver.map(|r| r as u32), want: *count as u32 + 1,
            },
            Op::Return { values } if !values.open && values.regs.len() < 2 => Act::Return(values.regs.first().map(|&r| r as u32)),
            Op::Varargs { results: Results::To { first, count } } => Act::Args { first: *first as u32, count: *count as u32 },
            Op::Throw { value, .. } => Act::Leave(vec![*value as u32]),
            Op::Fail { .. } => Act::Leave(vec![]),
            Op::Line { .. } => Act::Line,
            Op::Jump { to } => Act::Goto(*to),
            Op::Branch { test, when, to } => Act::If { test: *test as u32, when: *when, to: *to },
            Op::BranchNil { test, when, to, .. } => Act::IfNil { test: *test as u32, when: *when, to: *to },
            Op::BranchCompare { op, lhs, rhs, when, to } =>
                op.number().map_or(Act::Unknown, |op| Act::IfCmp { op, x: *lhs as u32, y: *rhs as u32, when: *when, to: *to }),
            Op::ForPrep { at, exit } => Act::ForPrep(*at as u32, *exit),
            Op::ForLoop { at, body } => Act::ForLoop(*at as u32, *body),
            // The lowering of the first operation covers the whole instruction.
            Op::ForInPrep { at, to } => return vec![self.advance(range(*at, 3), range(*at, 3)), Act::Goto(*to)],
            Op::ForInNext { at, count } => self.advance(range(*at, 3), range(*at, 3 + count)),
            Op::ForInLoop { at, body } => return vec![
                Act::Effect { reads: range(at + 3, 1), writes: range(at + 2, 1), result: None, pure: false },
                Act::IfNil { test: *at as u32 + 3, when: false, to: *body },
            ],
            Op::Library { dst, id, args } => Act::Effect {
                reads: args.iter().map(|&r| r as u32).collect(), writes: vec![*dst as u32],
                result: match id {
                    Intrinsic::Length if self.rules.has(Rules::DOUBLE_NUMBERS) => Some(Kind::Num),
                    Intrinsic::Length => Some(Kind::Int),
                    _ => None,
                },
                pure: matches!(id, Intrinsic::Length | Intrinsic::IsList | Intrinsic::TagOf | Intrinsic::MapSize),
            },
            Op::CallList { .. } | Op::Construct { .. } if self.ir.suspends => Act::Unknown,
            Op::Call { .. } | Op::TailCall { .. } | Op::Return { .. } | Op::Varargs { .. } | Op::Yield { .. } | Op::Await { .. } | Op::Delegate { .. } => Act::Unknown,
            _ => effect(),
        }]
    }

    /// A generic loop can suspend in its generator.
    fn advance(&self, reads: Vec<u32>, writes: Vec<u32>) -> Act {
        if self.ir.suspends { Act::Unknown } else { Act::Effect { reads, writes, result: None, pure: false } }
    }

    /// The twin a call would use, and the registers of its arguments.
    fn key(&self, at: u32, callee: u32, regs: &Regs, args: &[u32], receiver: Option<u32>, guess: Option<Kind>) -> Option<(Key, Vec<u32>)> {
        let (flags, params) = self.facts[callee as usize];
        if flags & (abi::GENERATOR_BODY | abi::ASYNC_BODY | abi::COLLECT_NAMED) != 0 { return None; }
        let mut from = Vec::new();
        if flags & abi::METHOD_BODY != 0 { from.extend(receiver); }
        from.extend_from_slice(args);
        let surplus = from.len() > params && !self.unit(callee).traits.variadic;
        if from.len() > MAX_ARGS || from.len() < params || (surplus && self.rules.has(Rules::CHECKED_ARITY)) { return None; }
        let known = |r: &u32| match regs.get(r) {
            Some(&Kind::Receiver(SELF)) if args.first().or(receiver.as_ref()) == Some(r) || receiver == Some(*r) => Some(Kind::Receiver(SELF)),
            Some(&Kind::Receiver(of)) if of == at && from.first() == Some(r) => Some(Kind::Receiver(SELF)),
            Some(Kind::Cell(_) | Kind::Func(_) | Kind::Method(_) | Kind::Receiver(_) | Kind::Object) => None,
            Some(&k) => Some(k),
            None if receiver == Some(*r) => None,
            None => guess,
        };
        Some((Key { unit: callee, args: from.iter().map(known).collect() }, from))
    }

    fn demand(&mut self, key: &Key) -> Outcome {
        if let Some(&n) = self.index.get(key) { return self.twins[n].1; }
        if self.twins.len() >= MAX_TWINS || self.twins.iter().filter(|(k, _)| k.unit == key.unit).count() >= MAX_PER_UNIT {
            return Outcome::Rejected;
        }
        self.index.insert(key.clone(), self.twins.len());
        self.twins.push((key.clone(), Outcome::Pending));
        Outcome::Pending
    }

    /// Whether the global function `callee` is certainly bound whenever `caller` runs.
    fn bound(&self, caller: u32, callee: u32) -> bool {
        if caller == callee { return true; }
        let Some((root, points)) = self.order.get(&callee) else { return false };
        if self.order.get(&caller).is_some_and(|(other, _)| other == root) {
            return points.iter().all(|stored| !stored.contains(&caller) || stored.contains(&callee));
        }
        *root <= self.root_of[caller as usize] && points.iter().all(|stored| stored.contains(&callee))
    }

    /// Apply one operation to what is known. False when the path waits for another twin, Err
    /// when a twin cannot contain the operation.
    fn apply(&mut self, u: u32, pc: usize, key: Option<&Key>, act: &Act, regs: &mut Regs) -> Result<bool, ()> {
        let twin = key.is_some();
        match act {
            Act::Set(r, value) => {
                let k = const_kind(value);
                if twin && k.is_none() { return Err(()); }
                put(regs, *r, k);
            }
            Act::Copy(a, b) => { let k = regs.get(b).copied(); put(regs, *a, k); }
            Act::Func(a, n) => put(regs, *a, Some(Kind::Func(*n))),
            Act::Arith(op, a, x, y) => {
                let k = match (regs.get(x), rhs_kind(regs, y)) { (Some(&x), Some(y)) => arith_kind(self.rules, *op, x, y), _ => None };
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::Cmp(op, a, x, y) => {
                let fine = comparable(*op, regs.get(x).copied(), regs.get(y).copied());
                if twin && !fine { return Err(()); }
                put(regs, *a, fine.then_some(Kind::Bool));
            }
            Act::IfCmp { op, x, y, .. } =>
                if twin && !comparable(*op, regs.get(x).copied(), regs.get(y).copied()) { return Err(()); },
            Act::Truth { dst, src, .. } => {
                if twin && !regs.contains_key(src) { return Err(()); }
                put(regs, *dst, Some(Kind::Bool));
            }
            Act::Neg(a, b) => {
                let k = regs.get(b).copied().filter(|&k| k == Kind::Num || k == Kind::Int);
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::If { test, .. } | Act::IfNil { test, .. } => if twin && !regs.contains_key(test) { return Err(()); },
            Act::Args { first, count } => for i in 0..*count {
                let at = self.facts[u as usize].1 + i as usize;
                put(regs, first + i, key.and_then(|key| key.args.get(at).copied().unwrap_or(Some(Kind::Nil))));
            },
            Act::Global(a, name) => {
                let k = self.globals.get(name).copied();
                if twin && !k.is_some_and(|n| self.bound(u, n)) { return Err(()); }
                put(regs, *a, k.map(Kind::Func));
            }
            Act::Upvalue(a, n) => {
                let k = self.upvalues.get(&(u, *n)).copied();
                if twin && k != Some(u) { return Err(()); }
                put(regs, *a, k.map(Kind::Func));
            }
            Act::Call { at, args, receiver, want } => {
                if !twin {
                    for r in *at..at + want.max(&2) - 1 { regs.remove(&r); }
                    return Ok(true);
                }
                let Some(&Kind::Func(callee)) = regs.get(at) else { return Err(()) };
                if *want > 2 { return Err(()); }
                let (mut key, _) = self.key(*at, callee, regs, args, *receiver, None).ok_or(())?;
                if callee != u { forget_self(&mut key); }
                match self.demand(&key) {
                    Outcome::Pending => return Ok(false),
                    Outcome::Rejected => return Err(()),
                    Outcome::Returns(k) => put(regs, *at, (*want == 2).then_some(k)),
                }
            }
            Act::ForPrep(a, _) | Act::ForLoop(a, _) =>
                if twin && counter_kind(regs, *a).is_none() { return Err(()); },
            Act::Convert(a, b, to, _) => {
                let k = regs.get(b).is_some_and(|&from| converts(from, *to)).then_some(*to);
                if twin && k.is_none() { return Err(()); }
                put(regs, *a, k);
            }
            Act::Lookup { dst, on, receiver, name } => {
                let own = regs.get(on) == Some(&Kind::Receiver(SELF)) && name == self.method_name(u);
                if twin && !own { return Err(()); }
                let found = if own { Some(Kind::Func(u)) } else { self.methods.get(name).map(|&n| Kind::Method(n)) };
                let of = Some(Kind::Receiver(if own { SELF } else { *dst }));
                put(regs, *dst, found);
                if let Some(r) = receiver { put(regs, *r, of); }
                else if !own && on + 1 == *dst { put(regs, *on, of); }
            }
            Act::Goto(_) | Act::Return(_) | Act::Leave(_) | Act::Nop | Act::Line => {}
            _ if twin => return Err(()),
            Act::NewCell(a, b) => {
                let k = regs.get(b).copied().filter(|k| matches!(k, Kind::Func(_)));
                regs.insert(*a, Kind::Cell(pc));
                put(regs, CELL + pc as u32, k);
            }
            Act::SetCell(cell, v) => if let Some(&Kind::Cell(site)) = regs.get(cell) {
                let k = regs.get(v).copied().filter(|k| matches!(k, Kind::Func(_)));
                put(regs, CELL + site as u32, k);
            },
            Act::GetCell(a, cell) => {
                let k = match regs.get(cell) {
                    Some(&Kind::Cell(site)) if self.stable.contains(&(u, site)) => regs.get(&(CELL + site as u32)).copied(),
                    _ => None,
                };
                put(regs, *a, k);
            }
            Act::Effect { writes, .. } => for r in writes { regs.remove(r); },
            Act::SetUpvalue(..) | Act::StoreGlobal(..) | Act::Capture { .. } => {}
            Act::Unknown => regs.retain(|&r, _| r >= CELL),
        }
        Ok(true)
    }

    /// What is known before every reachable instruction, for a twin or for the general body.
    fn flow(&mut self, u: u32, key: Option<&Key>) -> Result<Known, ()> {
        let f = self.unit(u);
        let mut first = Regs::new();
        if let Some(key) = key {
            for (r, k) in key.args.iter().take(self.facts[u as usize].1).enumerate() { put(&mut first, r as u32, *k); }
        }
        let mut states = BTreeMap::from([(0usize, first)]);
        let mut work = vec![0usize];
        if let (None, Some(h)) = (key, f.frame_handler) {
            states.entry(h.at).or_default().clear();
            work.push(h.at);
        }
        let mut returns = Outcome::Pending;
        while let Some(pc) = work.pop() {
            let mut regs = states[&pc].clone();
            let op = &f.code[pc].op;
            let mut edges: Vec<(usize, Regs)> = Vec::new();
            let mut live = true;
            for act in self.acts_at(u, pc) {
                live = self.apply(u, pc, key, &act, &mut regs)?;
                if !live { break; }
                match act {
                    Act::Goto(to) => { edges.push((to, regs.clone())); live = false; }
                    Act::If { to, .. } | Act::IfNil { to, .. } | Act::IfCmp { to, .. }
                    | Act::ForPrep(_, to) | Act::ForLoop(_, to) => edges.push((to, regs.clone())),
                    Act::Return(src) => {
                        if key.is_some() {
                            let k = match src { Some(r) => regs.get(&r).copied(), None => Some(Kind::Nil) };
                            let k = k.filter(|k| k.tag().is_some()).ok_or(())?;
                            if returns != Outcome::Pending && returns != Outcome::Returns(k) { return Err(()); }
                            returns = Outcome::Returns(k);
                        }
                        live = false;
                    }
                    Act::Leave(_) => live = false,
                    _ => {}
                }
                if !live { break; }
            }
            if live && !op.ends() { edges.push((pc + 1, regs)); }
            if key.is_none() {
                // Control that the operations do not describe starts from nothing.
                let described: BTreeSet<usize> = edges.iter().map(|e| e.0).collect();
                let handler = match op { Op::Enter { handler, .. } => Some(*handler), _ => None };
                for to in successors(pc, op).chain(handler) {
                    if !described.contains(&to) { edges.push((to, Regs::new())); }
                }
            }
            for (to, regs) in edges {
                match states.get_mut(&to) {
                    None => { states.insert(to, regs); work.push(to); }
                    Some(old) => if join(old, &regs) { work.push(to); },
                }
            }
        }
        Ok(Known { states, returns })
    }

    /// Find the globals and captured variables that only ever hold one function.
    fn bindings(&mut self, roots: &[u32]) {
        let mut stores: BTreeMap<Vec<u8>, BTreeSet<Option<u32>>> = BTreeMap::new();
        let mut cells: BTreeMap<CellSite, BTreeSet<Option<u32>>> = BTreeMap::new();
        // Which cell or outer upvalue each captured variable is.
        let mut captures: BTreeMap<(u32, u32), BTreeSet<Result<CellSite, (u32, u32)>>> = BTreeMap::new();
        let mut written: BTreeSet<(u32, u32)> = BTreeSet::new();
        // Functions with a cell this analysis lost track of.
        let mut opaque: BTreeSet<u32> = BTreeSet::new();
        for u in 0..self.acts.len() as u32 {
            let Ok(flow) = self.flow(u, None) else { opaque.insert(u); continue };
            let joins: BTreeSet<usize> = self.unit(u).code.iter()
                .filter_map(|i| match i.op { Op::Enter { handler, .. } => Some(handler), _ => i.op.target() }).collect();
            // Registers that hold a closure nothing can have run since it was made.
            let mut fresh: BTreeSet<u32> = BTreeSet::new();
            // Registers that were only cleared, while a module body has not run anything.
            let mut blank: Option<BTreeSet<u32>> = roots.contains(&u).then(BTreeSet::new);
            let mut before = None;
            for (&pc, state) in &flow.states {
                let mut regs = state.clone();
                if joins.contains(&pc) || before.is_some_and(|b: usize| b + 1 != pc) { fresh.clear(); blank = None; }
                before = Some(pc);
                for act in self.acts_at(u, pc) {
                    let func = |r: &u32| match regs.get(r) { Some(&Kind::Func(n)) => Some(n), _ => None };
                    match &act {
                        // Declaring a name before anything runs is not a second value for it.
                        Act::StoreGlobal(_, v) if blank.as_ref().is_some_and(|b| b.contains(v)) && func(v).is_none() => {}
                        Act::StoreGlobal(name, v) => { stores.entry(name.clone()).or_default().insert(func(v)); }
                        Act::NewCell(_, v) if regs.get(v) == Some(&Kind::Nil) => {}
                        Act::NewCell(_, v) => { cells.entry((u, pc)).or_default().insert(func(v)); }
                        // A closure stored right where it is made cannot have run before.
                        Act::SetCell(cell, v) => match regs.get(cell) {
                            Some(&Kind::Cell(site)) => {
                                cells.entry((u, site)).or_default().insert(func(v).filter(|_| fresh.contains(v)));
                            }
                            _ => { opaque.insert(u); }
                        },
                        Act::SetUpvalue(n, _) => { written.insert((u, *n)); }
                        Act::Capture { closure, index, from, outer } => {
                            let source = match regs.get(from) {
                                _ if *outer => Some(Err((u, *from))),
                                Some(&Kind::Cell(site)) => Some(Ok((u, site))),
                                _ => { opaque.insert(u); None }
                            };
                            match (func(closure), source) {
                                (Some(child), Some(source)) => { captures.entry((child, *index)).or_default().insert(source); }
                                (Some(child), None) => { written.insert((child, *index)); }
                                (None, _) if *outer => { written.insert((u, *from)); }
                                (None, _) => { opaque.insert(u); }
                            }
                        }
                        _ => {}
                    }
                    match &act {
                        Act::Func(a, _) => { fresh.insert(*a); }
                        Act::Copy(a, b) => if fresh.contains(b) { fresh.insert(*a); } else { fresh.remove(a); },
                        Act::Set(a, _) | Act::NewCell(a, _) | Act::GetCell(a, _) | Act::Upvalue(a, _) => { fresh.remove(a); }
                        Act::Capture { .. } | Act::SetCell(..) | Act::SetUpvalue(..) | Act::StoreGlobal(..) | Act::Nop | Act::Line => {}
                        _ => fresh.clear(),
                    }
                    match (&act, &mut blank) {
                        (Act::Set(r, Const::Nil | Const::Hole), Some(blank)) => { blank.insert(*r); }
                        (Act::Set(r, _) | Act::Func(r, _) | Act::Copy(r, _) | Act::NewCell(r, _), Some(blank)) => { blank.remove(r); }
                        (Act::StoreGlobal(..) | Act::Capture { .. } | Act::SetCell(..) | Act::Nop | Act::Line, _) => {}
                        _ => blank = None,
                    }
                    let _ = self.apply(u, pc, None, &act, &mut regs);
                }
            }
        }
        let mentioned = self.mentions();
        self.globals = stores.into_iter().filter(|(name, _)| !mentioned.contains(name))
            .filter_map(|(name, values)| Some((name, only(&values)?))).collect();
        let sources = |start: (u32, u32)| {
            let (mut out, mut seen, mut work) = (BTreeSet::new(), BTreeSet::new(), vec![start]);
            while let Some(at) = work.pop() {
                if !seen.insert(at) { continue; }
                for source in captures.get(&at).into_iter().flatten() {
                    match source { Ok(site) => { out.insert(*site); } Err(outer) => work.push(*outer) }
                }
            }
            (out, seen)
        };
        // A variable written through any closure has an unknown value.
        let poisoned: BTreeSet<CellSite> = written.iter().flat_map(|&at| sources(at).0).collect();
        self.stable = cells.iter().filter(|(site, values)| {
            !poisoned.contains(site) && !opaque.contains(&site.0) && only(values).is_some()
        }).map(|(&site, _)| site).collect();
        self.upvalues = captures.keys().filter_map(|&at| {
            let (sites, through) = sources(at);
            if sites.is_empty() || !sites.is_subset(&self.stable) || !through.is_disjoint(&written) { return None; }
            let values: BTreeSet<Option<u32>> = sites.iter().flat_map(|site| cells[site].iter().copied()).collect();
            Some((at, only(&values)?))
        }).collect();
    }

    /// Texts a program uses for anything but reading, storing or calling by that name. Such a
    /// text can reach a global through reflection.
    fn mentions(&self) -> BTreeSet<Vec<u8>> {
        fn add(value: &Const, out: &mut BTreeSet<Vec<u8>>) {
            match value {
                Const::Text(t) => { out.insert(t.clone()); }
                Const::List(v) | Const::Tuple(v) | Const::Set(v) | Const::FrozenSet(v) => v.iter().for_each(|c| add(c, out)),
                Const::Map(v) => v.iter().for_each(|(k, c)| { add(k, out); add(c, out); }),
                _ => {}
            }
        }
        let mut out = BTreeSet::new();
        for i in self.ir.functions.iter().flat_map(|f| &f.code) {
            match &i.op {
                Op::Const { value, .. } | Op::SetField { name: value, .. } | Op::GetParent { name: value, .. }
                | Op::NewFilled { fill: value, .. } | Op::Binary { rhs: Operand::Const(value), .. } => add(value, &mut out),
                _ => {}
            }
        }
        out
    }

    /// Record which functions each root has bound wherever it can run something else.
    fn ordering(&mut self, roots: &[u32]) {
        for (n, &root) in roots.iter().enumerate() {
            let code = &self.unit(root).code;
            let mut stored: BTreeMap<usize, BTreeSet<u32>> = BTreeMap::from([(0, BTreeSet::new())]);
            let mut work = vec![0usize];
            let mut points: BTreeMap<(usize, usize), BTreeSet<u32>> = BTreeMap::new();
            let mut owned = BTreeSet::new();
            while let Some(pc) = work.pop() {
                let mut have = stored[&pc].clone();
                for (n, act) in self.acts_at(root, pc).into_iter().enumerate() {
                    match &act {
                        Act::StoreGlobal(name, _) => if let Some(&f) = self.globals.get(name) { have.insert(f); owned.insert(f); },
                        Act::Call { .. } | Act::Effect { .. } | Act::Unknown | Act::Arith(..) | Act::Cmp(..) | Act::IfCmp { .. } => {
                            points.entry((pc, n)).and_modify(|old| old.retain(|f| have.contains(f))).or_insert_with(|| have.clone());
                        }
                        _ => {}
                    }
                }
                let handler = match code[pc].op { Op::Enter { handler, .. } => Some(handler), _ => None };
                for to in successors(pc, &code[pc].op).chain(handler) {
                    match stored.get_mut(&to) {
                        None => { stored.insert(to, have.clone()); work.push(to); }
                        Some(old) => {
                            let before = old.len();
                            old.retain(|f| have.contains(f));
                            if old.len() != before { work.push(to); }
                        }
                    }
                }
            }
            let points: Vec<_> = points.into_values().collect();
            for f in owned { self.order.insert(f, (n, points.clone())); }
        }
    }

    /// Settle what every twin returns, and reject those with an operation they cannot contain.
    fn solve(&mut self) {
        loop {
            let mut changed = false;
            let mut n = 0;
            while n < self.twins.len() {
                let (key, old) = self.twins[n].clone();
                if old != Outcome::Rejected {
                    let before = self.twins.len();
                    let new = self.flow(key.unit, Some(&key)).map_or(Outcome::Rejected, |f| f.returns);
                    changed |= new != old || self.twins.len() != before;
                    self.twins[n].1 = new;
                }
                n += 1;
            }
            if changed { continue; }
            // What never returns a value has no twin.
            for t in &mut self.twins { if t.1 == Outcome::Pending { t.1 = Outcome::Rejected; changed = true; } }
            if !changed { return; }
        }
    }
}

/// Find and define the twins of a program. Returns the call sites that can use them, and what the
/// analysis found about each function.
pub(super) fn define(build: &mut Build<'_>) -> Result<(Sites, Vec<Plan>), String> {
    let m = build.ir;
    let units = m.functions.len();
    let flows = m.functions.iter().map(Flow::of).collect::<Result<Vec<_>, _>>()?;
    let facts = m.functions.iter().map(|f| (flags(&f.traits), f.params)).collect();
    let roots: Vec<u32> = m.init.iter().map(|&id| id as u32).collect();
    let mut a = Analysis {
        ir: m, flows: &flows, rules: m.rules, facts, acts: vec![],
        globals: BTreeMap::new(), upvalues: BTreeMap::new(), methods: BTreeMap::new(), stable: BTreeSet::new(), order: BTreeMap::new(),
        root_of: vec![0; units], twins: vec![], index: BTreeMap::new(),
    };
    a.acts = m.functions.iter().map(|f| f.code.iter().enumerate().map(|(pc, i)| (pc, a.decode(&i.op))).collect()).collect();
    for (n, &root) in roots.iter().enumerate() {
        let (mut work, mut seen) = (vec![root], BTreeSet::new());
        while let Some(u) = work.pop() {
            if seen.insert(u) { a.root_of[u as usize] = n; work.extend(a.unit(u).code.iter().filter_map(|i| match i.op { Op::Closure { function, .. } => Some(function as u32), _ => None })); }
        }
    }
    let mut shared = BTreeSet::new();
    for u in 0..units as u32 {
        let name = a.method_name(u).to_vec();
        if a.methods.insert(name.clone(), u).is_some() { shared.insert(name); }
    }
    a.methods.retain(|name, _| !shared.contains(name));
    a.bindings(&roots);
    a.ordering(&roots);
    // An argument nothing is known about is expected to be the usual number.
    let guess = Some(match m.usual { Number::Double => Kind::Num, Number::Int => Kind::Int, Number::Int32 => Kind::Int32 });
    let mut wanted = Vec::new();
    for u in 0..units as u32 {
        let Ok(flow) = a.flow(u, None) else { continue };
        for (&pc, state) in &flow.states {
            let mut regs = state.clone();
            for act in a.acts_at(u, pc) {
                if let Act::Call { at, args, receiver, want: want @ 1..=2 } = &act {
                    if let Some(&(Kind::Func(callee) | Kind::Method(callee))) = regs.get(at) {
                        let verify = matches!(regs[at], Kind::Method(_)).then_some(callee);
                        if let Some((key, from)) = a.key(*at, callee, &regs, args, *receiver, guess) {
                            a.demand(&key);
                            wanted.push(((u, pc), key, from, *want, verify));
                        }
                    }
                }
                let _ = a.apply(u, pc, None, &act, &mut regs);
            }
        }
    }
    a.solve();
    let typed: Vec<_> = (0..units).map(|u| {
        let usual = a.facts[u].0 & (abi::GENERATOR_BODY | abi::ASYNC_BODY) == 0;
        let policy = Policy { rules: a.rules, guess: guess?, suspends: m.suspends };
        usual.then(|| Typed::of(&m.functions[u], &flows[u], &a.acts[u], policy))?
    }).collect();
    let callees: Vec<_> = (0..units as u32).map(|u| a.callees(u)).collect();
    let iterators: Vec<_> = (0..units as u32).map(|u| a.iterators(u)).collect();
    let mut bodies = Vec::new();
    for n in 0..a.twins.len() {
        let (key, outcome) = a.twins[n].clone();
        let Outcome::Returns(result) = outcome else { continue };
        let flow = a.flow(key.unit, Some(&key)).map_err(|()| "unstable numeric analysis")?;
        bodies.push((n as u32, lower(&mut a, &key, result, &flow)?));
    }
    let (twins, index) = (a.twins, a.index);
    for (n, f) in &bodies { build.module.declare_local(TWIN + n, &f.sig)?; }
    for (n, f) in &bodies {
        build.module.define_local(TWIN + n, f, &[], &[], 0, false)?;
        build.module.numeric_binding(COUNTERS, *n, FAILURES + n, 0.0)?;
    }
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        for (n, f) in &bodies { eprintln!("[llvm] numeric twin {n} of {}: {:?}", f.name, twins[*n as usize]); }
    }
    let sites = wanted.into_iter().filter_map(|(at, key, from, want, verify)| {
        let n = *index.get(&key)?;
        let Outcome::Returns(result) = twins[n].1 else { return None };
        let args = from.iter().zip(&key.args).filter_map(|(&r, k)| Some((r, k.filter(|k| k.tag().is_some())?))).collect();
        Some((at, Site { id: TWIN + n as u32, failures: FAILURES + n as u32, args, result, want, verify }))
    }).collect();
    let plans = flows.into_iter().zip(typed).zip(iterators.into_iter().zip(callees))
        .map(|((flow, typed), (iterators, callees))| Plan { flow, typed, iterators, callees }).collect();
    Ok((sites, plans))
}

/// A status, then the result when it is a number. The first parameter is the remaining depth.
pub(super) fn signature(args: impl Iterator<Item = Kind>, result: Kind) -> Signature {
    let mut params = vec![Type::I32];
    params.extend(args.filter_map(Kind::ty));
    let mut results = vec![Type::I32];
    results.extend(result.ty());
    Signature::new(params, results)
}

pub(super) type Vars = HashMap<(u32, Type), Variable>;

/// Emits operations on numbers in machine registers.
pub(super) struct Numbers<'b, 'f> {
    pub b: &'b mut FunctionBuilder<'f>,
    pub vars: &'b mut Vars,
    /// Where an operation goes that registers cannot finish.
    pub bail: Block,
    pub rules: Rules,
}

impl Numbers<'_, '_> {
    pub fn var(&mut self, r: u32, ty: Type) -> Variable {
        if let Some(&v) = self.vars.get(&(r, ty)) { return v; }
        let v = self.b.declare_var(ty);
        self.vars.insert((r, ty), v);
        v
    }
    pub fn get(&mut self, r: u32, ty: Type) -> Value {
        let var = self.var(r, ty);
        self.b.use_var(var)
    }
    pub fn set(&mut self, r: u32, v: Value, ty: Type) {
        let var = self.var(r, ty);
        self.b.def_var(var, v);
    }
    pub fn constant(&mut self, k: &Const) -> Option<(Value, Type)> {
        Some(match *k {
            Const::Num(n) => (self.b.f64const(n), Type::F64),
            Const::Int(n) => (self.b.iconst(Type::I64, n), Type::I64),
            Const::Int32(n) => (self.b.iconst(Type::I32, i64::from(n)), Type::I32),
            Const::Bool(v) => (self.b.iconst(Type::I32, i64::from(v)), Type::I32),
            _ => return None,
        })
    }
    pub fn zero(&mut self, ty: Type) -> Value {
        if ty == Type::F64 { self.b.f64const(0.0) } else { self.b.iconst(ty, 0) }
    }
    pub fn bail_if(&mut self, v: Value) { self.branch(v, true, self.bail); }
    pub fn branch(&mut self, v: Value, when: bool, to: Block) {
        let next = self.b.create_block();
        if when { self.b.brif(v, to, &[], next, &[]); } else { self.b.brif(v, next, &[], to, &[]); }
        self.b.switch_to_block(next);
    }

    /// `arith` on operands of these kinds, with integers widened for a float result.
    pub fn mixed(&mut self, op: ArithOp, x: (Value, Kind), y: (Value, Kind), kind: Kind) -> Value {
        // The quotient of two integers is exact only when both are.
        let exact = kind == Kind::Num && x.1 == Kind::Int && y.1 == Kind::Int;
        let [x, y] = [x, y].map(|(v, from)| {
            if kind != Kind::Num || from != Kind::Int { return v; }
            if exact {
                let (half, whole) = (self.b.iconst(Type::I64, 1 << 53), self.b.iconst(Type::I64, 1 << 54));
                let shifted = self.b.binary(Bin::Iadd, v, half);
                let bad = self.b.icmp(IntCC::Ugt, shifted, whole);
                self.bail_if(bad);
            }
            self.b.convert(ConvOp::FromSint, Type::F64, v)
        });
        self.arith(op, x, y, kind)
    }

    pub fn arith(&mut self, op: ArithOp, x: Value, y: Value, kind: Kind) -> Value {
        let floors = self.rules.has(Rules::FLOOR_MOD);
        if kind == Kind::Num {
            if self.rules.has(Rules::ZERO_DIVISION_THROWS) && matches!(op, ArithOp::Div | ArithOp::IDiv | ArithOp::Mod) {
                let zero = self.zero(Type::F64);
                let bad = self.b.fcmp(FloatCC::Eq, y, zero);
                self.bail_if(bad);
            }
            return match op {
                ArithOp::Add => self.b.binary(Bin::Fadd, x, y),
                ArithOp::Sub => self.b.binary(Bin::Fsub, x, y),
                ArithOp::Mul => self.b.binary(Bin::Fmul, x, y),
                ArithOp::Div => self.b.binary(Bin::Fdiv, x, y),
                ArithOp::IDiv => {
                    let q = self.b.binary(Bin::Fdiv, x, y);
                    self.b.unary(if floors { UnaryOp::Floor } else { UnaryOp::Trunc }, q)
                }
                _ => self.float_rem(x, y),
            };
        }
        let ty = if kind == Kind::Int { Type::I64 } else { Type::I32 };
        let checked = match op {
            ArithOp::Add => CheckedOp::IaddOv,
            ArithOp::Sub => CheckedOp::IsubOv,
            _ => CheckedOp::ImulOv,
        };
        match op {
            ArithOp::Mul if kind == Kind::Int => {
                // The product of two 32-bit numbers always fits. The service takes wider ones.
                for v in [x, y] {
                    let (half, whole) = (self.b.iconst(ty, 1 << 31), self.b.iconst(ty, 1 << 32));
                    let shifted = self.b.binary(Bin::Iadd, v, half);
                    let wide = self.b.icmp(IntCC::Uge, shifted, whole);
                    self.bail_if(wide);
                }
                self.b.binary(Bin::Imul, x, y)
            }
            ArithOp::Add | ArithOp::Sub | ArithOp::Mul if kind == Kind::Int || self.rules.has(Rules::CHECKED_INTEGERS) => {
                let (v, overflow) = self.b.checked_binary(checked, x, y);
                self.bail_if(overflow);
                v
            }
            ArithOp::Add => self.b.binary(Bin::Iadd, x, y),
            ArithOp::Sub => self.b.binary(Bin::Isub, x, y),
            ArithOp::Mul => self.b.binary(Bin::Imul, x, y),
            _ => {
                // A divisor of zero raises and one of minus one can overflow.
                let (one, two) = (self.b.iconst(ty, 1), self.b.iconst(ty, 2));
                let shifted = self.b.binary(Bin::Iadd, y, one);
                let bad = self.b.icmp(IntCC::Ult, shifted, two);
                self.bail_if(bad);
                let rem = self.b.binary(Bin::Srem, x, y);
                let quotient = op != ArithOp::Mod;
                let plain = if quotient { self.b.binary(Bin::Sdiv, x, y) } else { rem };
                if !floors || op == ArithOp::Div { return plain; }
                let zero = self.zero(ty);
                let signs = self.b.binary(Bin::Bxor, rem, y);
                let (inexact, apart) = (self.b.icmp(IntCC::Ne, rem, zero), self.b.icmp(IntCC::Slt, signs, zero));
                let adjust = self.b.binary(Bin::Band, inexact, apart);
                let moved = if quotient { self.b.binary(Bin::Isub, plain, one) } else { self.b.binary(Bin::Iadd, rem, y) };
                self.b.select(adjust, moved, plain)
            }
        }
    }

    /// The remainder of two whole numbers, the dividend not negative. Other operands give up.
    pub fn float_rem(&mut self, x: Value, y: Value) -> Value {
        let limit = self.b.f64const(9007199254740992.0);
        let (zero, one) = (self.b.f64const(0.0), self.b.f64const(1.0));
        let sign = self.b.binary(Bin::Fcopysign, one, x);
        let tests = [
            self.b.fcmp(FloatCC::Gt, sign, zero), self.b.fcmp(FloatCC::Le, x, limit),
            self.b.fcmp(FloatCC::Ge, y, one), self.b.fcmp(FloatCC::Le, y, limit),
        ];
        let fine = tests[1..].iter().fold(tests[0], |a, &t| self.b.binary(Bin::Band, a, t));
        self.branch(fine, false, self.bail);
        let [a, b] = [x, y].map(|v| {
            let n = self.b.convert(ConvOp::ToSint, Type::I64, v);
            let back = self.b.convert(ConvOp::FromSint, Type::F64, n);
            let bad = self.b.fcmp(FloatCC::Ne, back, v);
            self.bail_if(bad);
            n
        });
        let r = self.b.binary(Bin::Srem, a, b);
        self.b.convert(ConvOp::FromSint, Type::F64, r)
    }

    /// Start or advance the counted loop in `r`. Whether its body runs.
    pub fn counted(&mut self, r: u32, kind: Kind, prepares: bool) -> Value {
        let float = kind == Kind::Num;
        let ty = if float { Type::F64 } else { Type::I64 };
        let [limit, step, mut index] = [r, r + 1, r + 2].map(|r| self.get(r, ty));
        let zero = self.zero(ty);
        let up = if float { self.b.fcmp(FloatCC::Gt, step, zero) } else { self.b.icmp(IntCC::Sgt, step, zero) };
        if prepares {
            let down = if float { self.b.fcmp(FloatCC::Lt, step, zero) } else { self.b.icmp(IntCC::Slt, step, zero) };
            let moves = self.b.binary(Bin::Bor, up, down);
            self.branch(moves, false, self.bail);
        } else {
            index = if float { self.b.binary(Bin::Fadd, index, step) } else {
                let (next, overflow) = self.b.checked_binary(CheckedOp::IaddOv, index, step);
                self.bail_if(overflow);
                next
            };
            self.set(r + 2, index, ty);
        }
        let [below, above] = if float {
            [FloatCC::Le, FloatCC::Ge].map(|cc| self.b.fcmp(cc, index, limit))
        } else {
            [IntCC::Sle, IntCC::Sge].map(|cc| self.b.icmp(cc, index, limit))
        };
        self.b.select(up, below, above)
    }

    /// The number in `r` as another kind. `mode` is 2 to fail and 1 to saturate where it
    /// does not fit, else the low bits stay.
    pub fn convert(&mut self, r: u32, from: Kind, to: Kind, mode: u32) -> Result<Value, String> {
        let v = self.get(r, from.ty().ok_or("invalid conversion")?);
        Ok(match (from, to) {
            (Kind::Num, Kind::Num) | (Kind::Int, Kind::Int) | (Kind::Int32 | Kind::Bool, Kind::Int32) => v,
            (Kind::Int32 | Kind::Bool, Kind::Int) => self.b.convert(ConvOp::Sext, Type::I64, v),
            (_, Kind::Num) => self.b.convert(ConvOp::FromSint, Type::F64, v),
            (Kind::Num, _) => {
                // The service decides for values out of range.
                let range = if to == Kind::Int { 9.2e18 } else { 2147483648.0 };
                let (size, range) = (self.b.unary(UnaryOp::Fabs, v), self.b.f64const(range));
                let fits = self.b.fcmp(FloatCC::Lt, size, range);
                self.branch(fits, false, self.bail);
                self.b.convert(ConvOp::ToSint, to.ty().ok_or("invalid conversion")?, v)
            }
            _ => {
                let low = self.b.convert(ConvOp::Wrap, Type::I32, v);
                if mode == 1 || mode == 2 {
                    let back = self.b.convert(ConvOp::Sext, Type::I64, low);
                    let lost = self.b.icmp(IntCC::Ne, back, v);
                    self.bail_if(lost);
                }
                low
            }
        })
    }

    pub fn compare(&mut self, op: CmpOp, (x, kx): (u32, Kind), (y, ky): (u32, Kind)) -> Result<Value, String> {
        let [a, b] = [(x, kx), (y, ky)].map(|(r, k)| k.ty().map(|ty| {
            let v = self.get(r, ty);
            if kx != ky && k == Kind::Int32 { self.b.convert(ConvOp::Sext, Type::I64, v) } else { v }
        }));
        let (a, b) = (a.ok_or("an invalid comparison")?, b.ok_or("an invalid comparison")?);
        Ok(if kx == Kind::Num { self.b.fcmp(fcc(op), a, b) } else { self.b.icmp(icc(op), a, b) })
    }

    pub fn truth(&mut self, r: u32, kind: Kind) -> Value {
        match kind {
            Kind::Bool => self.get(r, Type::I32),
            Kind::Nil => self.b.iconst(Type::I32, 0),
            Kind::Num if self.rules.has(Rules::FALSY_ZERO) => {
                let (v, zero) = (self.get(r, Type::F64), self.b.f64const(0.0));
                if self.rules.has(Rules::FALSY_NAN) {
                    let v = self.b.unary(UnaryOp::Fabs, v);
                    self.b.fcmp(FloatCC::Gt, v, zero)
                } else {
                    self.b.fcmp(FloatCC::Ne, v, zero)
                }
            }
            Kind::Int | Kind::Int32 if self.rules.has(Rules::FALSY_ZERO) => {
                let ty = if kind == Kind::Int { Type::I64 } else { Type::I32 };
                let (v, zero) = (self.get(r, ty), self.b.iconst(ty, 0));
                self.b.icmp(IntCC::Ne, v, zero)
            }
            _ => self.b.iconst(Type::I32, 1),
        }
    }
}

fn lower(a: &mut Analysis<'_>, key: &Key, result: Kind, flow: &Known) -> Result<Function, String> {
    let p = a.unit(key.unit);
    let params = a.facts[key.unit as usize].1;
    let mut f = Function::new(&*p.name, signature(key.args.iter().flatten().copied(), result));
    let mut b = FunctionBuilder::new(&mut f);
    let entry = b.create_entry_block();
    let mut given = b.block_params(entry).to_vec().into_iter();
    let depth = given.next().ok_or("missing depth")?;
    let args: Vec<Option<(Value, Type)>> = key.args.iter()
        .map(|k| k.and_then(Kind::ty).and_then(|ty| Some((given.next()?, ty)))).collect();
    let blocks: BTreeMap<usize, Block> = flow.states.keys().map(|&pc| (pc, b.create_block())).collect();
    let bail = b.create_block();
    let (mut vars, mut refs) = (Vars::new(), BTreeMap::<u32, FuncRef>::new());
    let mut l = Numbers { b: &mut b, vars: &mut vars, bail, rules: a.rules };
    for (r, arg) in args.iter().take(params).enumerate() {
        if let Some((v, ty)) = *arg { l.set(r as u32, v, ty); }
    }
    let spent = l.b.unary(UnaryOp::Eqz, depth);
    l.b.brif(spent, bail, &[], blocks[&0], &[]);
    let at = |pc: usize| blocks.get(&pc).copied().ok_or("a branch leaves the numeric twin");
    let kind = |regs: &Regs, r: u32| regs.get(&r).copied().ok_or("an unknown value in a numeric twin");
    for (&pc, state) in &flow.states {
        l.b.switch_to_block(blocks[&pc]);
        l.b.set_source(p.code[pc].at.line, p.code[pc].at.column);
        let mut regs = state.clone();
        let mut live = true;
        for act in a.acts_at(key.unit, pc) {
            match &act {
                Act::Set(r, k) => if let Some((v, ty)) = l.constant(k) { l.set(*r, v, ty); },
                Act::Copy(d, s) => if let Some(ty) = regs.get(s).copied().and_then(Kind::ty) {
                    let v = l.get(*s, ty);
                    l.set(*d, v, ty);
                },
                Act::Arith(op, d, x, y) => {
                    let (kx, ky) = (kind(&regs, *x)?, rhs_kind(&regs, y).ok_or("an unknown operand")?);
                    let k = arith_kind(a.rules, *op, kx, ky).ok_or("invalid operands")?;
                    let vx = l.get(*x, kx.ty().ok_or("invalid operand")?);
                    let vy = match y {
                        Rhs::Reg(r) => l.get(*r, ky.ty().ok_or("invalid operand")?),
                        Rhs::Const(c) => l.constant(c).ok_or("invalid constant")?.0,
                    };
                    let v = l.mixed(*op, (vx, kx), (vy, ky), k);
                    l.set(*d, v, k.ty().ok_or("invalid result")?);
                }
                Act::Cmp(op, d, x, y) => { let v = l.compare(*op, (*x, kind(&regs, *x)?), (*y, kind(&regs, *y)?))?; l.set(*d, v, Type::I32); }
                Act::IfCmp { op, x, y, when, to } => { let v = l.compare(*op, (*x, kind(&regs, *x)?), (*y, kind(&regs, *y)?))?; l.branch(v, *when, at(*to)?); }
                Act::Truth { dst, src, negate } => {
                    let mut v = l.truth(*src, kind(&regs, *src)?);
                    if *negate { v = l.b.unary(UnaryOp::Eqz, v); }
                    l.set(*dst, v, Type::I32);
                }
                Act::If { test, when, to } => { let v = l.truth(*test, kind(&regs, *test)?); l.branch(v, *when, at(*to)?); }
                Act::IfNil { test, when, to } => {
                    let v = l.b.iconst(Type::I32, i64::from(kind(&regs, *test)? == Kind::Nil));
                    l.branch(v, *when, at(*to)?);
                }
                Act::Neg(d, s) => {
                    let k = kind(&regs, *s)?;
                    let ty = k.ty().ok_or("invalid operand")?;
                    let v = l.get(*s, ty);
                    let v = if k == Kind::Num { l.b.unary(UnaryOp::Fneg, v) } else {
                        let zero = l.zero(ty);
                        l.arith(ArithOp::Sub, zero, v, k)
                    };
                    l.set(*d, v, ty);
                }
                Act::Convert(d, s, to, mode) => {
                    let v = l.convert(*s, kind(&regs, *s)?, *to, *mode)?;
                    l.set(*d, v, to.ty().ok_or("invalid result")?);
                }
                Act::Args { first, count } => for i in 0..*count {
                    if let Some(&Some((v, ty))) = args.get(params + i as usize) { l.set(first + i, v, ty); }
                },
                Act::Call { at: callee, args, receiver, want } => {
                    let Kind::Func(unit) = kind(&regs, *callee)? else { return Err("an unknown callee".into()) };
                    let (mut next, from) = a.key(*callee, unit, &regs, args, *receiver, None).ok_or("an invalid direct call")?;
                    if unit != key.unit { forget_self(&mut next); }
                    let n = a.index[&next];
                    let Outcome::Returns(result) = a.twins[n].1 else { return Err("a rejected callee".into()) };
                    let id = TWIN + n as u32;
                    let target = match refs.get(&id) {
                        Some(&f) => f,
                        None => {
                            let f = l.b.func.import_function(signature(next.args.iter().flatten().copied(), result), id);
                            refs.insert(id, f);
                            f
                        }
                    };
                    let one = l.b.iconst(Type::I32, 1);
                    let mut values = vec![l.b.binary(Bin::Isub, depth, one)];
                    for (&r, k) in from.iter().zip(&next.args) {
                        if let Some(ty) = k.and_then(Kind::ty) { values.push(l.get(r, ty)); }
                    }
                    let out = l.b.call_fn(target, &values);
                    l.bail_if(out[0]);
                    if let (Some(ty), 2) = (result.ty(), *want) { l.set(*callee, out[1], ty); }
                }
                Act::ForPrep(r, to) | Act::ForLoop(r, to) => {
                    let prepares = matches!(act, Act::ForPrep(..));
                    let within = l.counted(*r, counter_kind(&regs, *r).ok_or("an invalid loop")?, prepares);
                    l.branch(within, !prepares, at(*to)?);
                }
                Act::Goto(to) => { l.b.jump(at(*to)?, &[]); live = false; }
                Act::Leave(_) => { l.b.jump(bail, &[]); live = false; }
                Act::Return(src) => {
                    let ok = l.b.iconst(Type::I32, 0);
                    match (src, result.ty()) {
                        (Some(r), Some(ty)) => { let v = l.get(*r, ty); l.b.ret(&[ok, v]); }
                        _ => l.b.ret(&[ok]),
                    }
                    live = false;
                }
                _ => {}
            }
            if !live { break; }
            if a.apply(key.unit, pc, Some(key), &act, &mut regs) != Ok(true) { return Err("inconsistent numeric analysis".into()); }
        }
        if live { l.b.jump(at(pc + 1)?, &[]); }
    }
    l.b.switch_to_block(bail);
    let failed = l.b.iconst(Type::I32, 1);
    match result.ty() {
        Some(ty) => { let v = l.zero(ty); l.b.ret(&[failed, v]); }
        None => l.b.ret(&[failed]),
    }
    b.finish();
    Ok(f)
}
