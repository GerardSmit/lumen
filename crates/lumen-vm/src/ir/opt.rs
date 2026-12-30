//! Passes that help every output.
//!
//! They change what an operation computes only where the result is the same, and they leave an
//! operation that can raise an error or run code of the program exactly where it is: never removed,
//! never moved, with its position and its handlers. Registers a debugger shows by name keep their
//! writes.
//!
//! - Constants: operations on known numbers, bools and texts become constants, branches on a
//!   known value become jumps or nothing, and a constant right operand of `Binary` is written as one.
//! - Copies: an operand that holds a copy of another register reads that one, when nothing is known
//!   about the copy that the original lacks.
//! - Typed forms: an operation whose operands have known types becomes the operation made for them,
//!   such as [`Op::Increment`] for adding a small whole number.
//! - Dead operations: an operation without effects whose results nothing reads goes.
//!
//! What is known about constants and copies ends where control can arrive from elsewhere.
use super::infer::{self, Types};
use super::live::{bit, liveness, pads, MAX_WORDS};
use super::{successors, Arith, Compare, Const, Flow, FuncId, Function, Intrinsic, Module, Op, Operand, Reg, Results, Type};
use crate::aot_abi::dynamic::{self as abi, Rules};
use crate::bytecode::ArithOp;
use std::collections::{BTreeMap, BTreeSet};

/// Rounds of removal: an operation that only fed a removed one goes in the next.
const MAX_ROUNDS: usize = 8;

/// Without the types of registers nothing takes the typed forms, and more copies go.
pub(super) fn module(m: &mut Module, typed: bool) {
    let types = if typed { infer::module(m) } else { vec![Types::default(); m.functions.len()] };
    let base = m.rules;
    lumen_os::parallel::each(m.functions.iter_mut().zip(&types), super::MUCH, |(f, _)| f.code.len(), |(f, types)| {
        forward(f, types, base);
        remove_dead(f, types, base, &BTreeSet::new());
    });
}

/// Simplifies function `id` with what it tells about its own registers alone.
pub(super) fn function(m: &mut Module, id: FuncId, typed: bool) -> Result<(), String> {
    let types = if typed { infer::function(m, id) } else { Types::default() };
    let base = m.rules;
    let f = m.functions.get_mut(id).ok_or("no such function")?;
    forward(f, &types, base);
    remove_dead(f, &types, base, &BTreeSet::new());
    let reached = super::prune::reachable(f)?;
    super::prune::function(f, &reached);
    Ok(())
}

#[derive(Default)]
struct Known {
    consts: BTreeMap<Reg, Const>,
    /// Registers that hold a copy of an older register.
    copies: BTreeMap<Reg, Reg>,
    /// The same pairs, with the older register first.
    copied: BTreeSet<(Reg, Reg)>,
}

impl Known {
    fn clear(&mut self) {
        self.consts.clear();
        self.copies.clear();
        self.copied.clear();
    }

    /// The register no longer holds a copy.
    fn separate(&mut self, dst: Reg) {
        if let Some(src) = self.copies.remove(&dst) { self.copied.remove(&(src, dst)); }
    }

    fn apply(&mut self, op: &Op) {
        match op {
            // The register of the exception is only written where the handler starts.
            Op::Enter { .. } => return,
            // Reads of the register keep the narrower type.
            Op::Typed { reg, .. } => {
                self.separate(*reg);
                return;
            }
            _ => {}
        }
        op.visit(&mut |w, written| {
            if !written { return; }
            self.consts.remove(&w);
            if self.copies.is_empty() { return; }
            self.separate(w);
            while let Some(&(_, copy)) = self.copied.range((w, 0)..=(w, Reg::MAX)).next() { self.separate(copy); }
        });
        match op {
            Op::Const { dst, value } if known_const(value) => { self.consts.insert(*dst, value.clone()); }
            Op::Copy { dst, src } if dst != src => {
                if let Some(c) = self.consts.get(src).cloned() { self.consts.insert(*dst, c); }
                self.copies.insert(*dst, *src);
                self.copied.insert((*src, *dst));
            }
            _ => {}
        }
    }
}

pub(super) fn known_const(c: &Const) -> bool {
    matches!(c, Const::Nil | Const::Null | Const::Bool(_) | Const::Int(_) | Const::Int32(_) | Const::Num(_) | Const::Float32(_) | Const::Text(_) | Const::Symbol(_))
}

fn numeric(c: &Const) -> bool { matches!(c, Const::Int(_) | Const::Int32(_) | Const::Num(_)) }

fn forward(f: &mut Function, types: &Types, base: Rules) {
    let n = f.code.len();
    let mut leader = vec![false; n];
    if let Some(first) = leader.first_mut() { *first = true; }
    for i in &f.code {
        if let Some(to) = i.op.target() { leader[to] = true; }
        if let Op::Enter { handler, .. } = i.op { leader[handler] = true; }
    }
    if let Some(h) = f.frame_handler { leader[h.at] = true; }
    let own = f.rules;
    let mut known = Known::default();
    for pc in 0..n {
        if leader[pc] { known.clear(); }
        let inst = &mut f.code[pc];
        let rules = inst.rules.or(own).unwrap_or(base);
        let ty = |r: Reg| types.get(pc, r);
        if let Some(op) = fold(&inst.op, rules, &known.consts, &ty) { inst.op = op; }
        propagate(&mut inst.op, &known.copies, &ty);
        known.apply(&inst.op);
    }
}

fn jump_if(taken: bool, to: usize) -> Op { if taken { Op::Jump { to } } else { Op::Nop } }

/// What a replacement of the operation computes the same, when there is one.
fn fold(op: &Op, rules: Rules, consts: &BTreeMap<Reg, Const>, ty: &dyn Fn(Reg) -> Type) -> Option<Op> {
    let c = |r: &Reg| consts.get(r);
    Some(match op {
        Op::Binary { dst, op: a, lhs, rhs, in_place } => {
            let right = match rhs { Operand::Const(k) => Some(k), Operand::Reg(r) => c(r) };
            if let (Some(x), Some(y)) = (c(lhs), right) {
                if let Some(value) = fold_binary(rules, *a, x, y) { return Some(Op::Const { dst: *dst, value }); }
            }
            let form = match (rhs, right) {
                (Operand::Reg(_), Some(k)) if numeric(k) => Operand::Const(k.clone()),
                _ => rhs.clone(),
            };
            if let Some(op) = increment(*dst, *a, *lhs, &form, ty(*lhs)) { return Some(op); }
            if form == *rhs { return None; }
            Op::Binary { dst: *dst, op: *a, lhs: *lhs, rhs: form, in_place: *in_place }
        }
        Op::Negate { dst, src } => Op::Const {
            dst: *dst,
            value: match c(src)? {
                Const::Num(x) if x.is_finite() => Const::Num(-*x),
                Const::Int(n) => Const::Int(n.checked_neg()?),
                Const::Int32(n) => Const::Int32(n.checked_neg()?),
                _ => return None,
            },
        },
        Op::Increment { dst, src, by: 0 } if matches!(ty(*src), Type::Num | Type::Int | Type::Int32 | Type::Float32) => {
            Op::Copy { dst: *dst, src: *src }
        }
        Op::Invert { dst, src } => {
            let input = c(src)?;
            let value = match infer::invert_type(rules, infer::const_type(input)?)? {
                Type::Num => Const::Num(rules.invert_number(input.bit_number()?)),
                _ => match input {
                    Const::Int(n) => Const::Int(!*n),
                    Const::Int32(n) => Const::Int32(!*n),
                    _ => return None,
                },
            };
            Op::Const { dst: *dst, value }
        }
        Op::Truth { dst, src, negate } => match c(src) {
            Some(k) => Op::Const { dst: *dst, value: Const::Bool(truth(rules, k)? != *negate) },
            None if !*negate && ty(*src) == Type::Bool => Op::Copy { dst: *dst, src: *src },
            None => return None,
        },
        Op::Compare { dst, op: cmp, lhs, rhs } => Op::Const { dst: *dst, value: Const::Bool(compare(*cmp, c(lhs)?, c(rhs)?)?) },
        Op::IsKind { dst, src, kinds, negate } => {
            let kind = c(src).and_then(infer::const_kind).or_else(|| infer::type_kind(ty(*src)))?;
            Op::Const { dst: *dst, value: Const::Bool(kinds.has(kind) != *negate) }
        }
        Op::Convert { dst, src, to, .. } => match c(src) {
            Some(k) => Op::Const { dst: *dst, value: convert(k, *to)? },
            None if ty(*src) != Type::Any && ty(*src) == infer::convert_type(*to) => Op::Copy { dst: *dst, src: *src },
            None => return None,
        },
        Op::Library { dst, id: Intrinsic::ToKey, args } => match args[..] {
            [src] if infer::is_key(ty(src)) => if src == *dst { Op::Nop } else { Op::Copy { dst: *dst, src } },
            _ => return None,
        },
        Op::GetIndex { dst, on, key } => Op::GetField { dst: *dst, on: *on, name: field_name(rules, c(key)?)?, called: false },
        Op::SetIndex { on, key, src } => Op::SetField { on: *on, name: field_name(rules, c(key)?)?, src: *src },
        Op::Branch { test, when, to } => jump_if(truth(rules, c(test)?)? == *when, *to),
        Op::BranchNil { test, when, empty, to } => {
            let is_nil = match c(test)? {
                Const::Nil => true,
                Const::Null => *empty,
                _ => false,
            };
            jump_if(is_nil == *when, *to)
        }
        Op::BranchCompare { op: cmp, lhs, rhs, when, to } => jump_if(compare(*cmp, c(lhs)?, c(rhs)?)? == *when, *to),
        _ => return None,
    })
}

/// The name of the field that a key stands for on any value. A text that can spell a number can also mean an element.
fn field_name(rules: Rules, key: &Const) -> Option<Const> {
    if !rules.has(Rules::FIELDS_ARE_KEYS) || rules.has(Rules::FIELD_ROLES) || rules.has(Rules::BINDS_METHODS) { return None; }
    match key {
        Const::Text(name) if name.first().is_some_and(|c| !c.is_ascii_digit()) => Some(key.clone()),
        Const::Symbol(_) => Some(key.clone()),
        _ => None,
    }
}

/// `x + n` and `x - n` for a small whole `n` on a number whose kind the constant matches.
fn increment(dst: Reg, op: Arith, lhs: Reg, rhs: &Operand, lhs_type: Type) -> Option<Op> {
    let Operand::Const(k) = rhs else { return None };
    let sign = match op {
        Arith::Add => 1,
        Arith::Sub => -1,
        _ => return None,
    };
    let n: i64 = match (lhs_type, k) {
        (Type::Int, Const::Int(n)) | (Type::Num, Const::Int(n)) => *n,
        (Type::Int32, Const::Int32(n)) => i64::from(*n),
        (Type::Num, Const::Num(x)) if x.fract() == 0.0 && x.abs() < 2147483648.0 => *x as i64,
        _ => return None,
    };
    let by = i32::try_from(n.checked_mul(sign)?).ok().filter(|by| *by != 0)?;
    Some(Op::Increment { dst, src: lhs, by })
}

/// The result of `op` on two constants, when it is one whatever runs around it.
pub fn fold_binary(rules: Rules, op: Arith, x: &Const, y: &Const) -> Option<Const> {
    const EXACT: u64 = 1 << 53;
    let float = |c: &Const| match c {
        Const::Num(n) => Some(*n),
        Const::Int(n) if n.unsigned_abs() <= EXACT => Some(*n as f64),
        _ => None,
    };
    if op.number().is_none() {
        if rules.number_bits() {
            return rules.bitwise_number(op as u32, x.bit_number()?, y.bit_number()?).map(Const::Num);
        }
        if let (Const::Int32(a), Const::Int32(b)) = (x, y) {
            return rules.bitwise_i32(op as u32, *a, *b).map(Const::Int32);
        }
    }
    match (x, y) {
        (Const::Int(a), Const::Int(b)) => Some(Const::Int(match op {
            Arith::Add => a.checked_add(*b)?,
            Arith::Sub => a.checked_sub(*b)?,
            Arith::Mul => a.checked_mul(*b)?,
            Arith::And => a & b,
            Arith::Or => a | b,
            Arith::Xor => a ^ b,
            _ => return None,
        })),
        (Const::Int32(a), Const::Int32(b)) => Some(Const::Int32(match op {
            Arith::Add => a.checked_add(*b)?,
            Arith::Sub => a.checked_sub(*b)?,
            Arith::Mul => a.checked_mul(*b)?,
            _ => return None,
        })),
        (Const::Num(_) | Const::Int(_), Const::Num(_) | Const::Int(_)) => {
            let (a, b) = (float(x)?, float(y)?);
            let value = match op {
                Arith::Add => a + b,
                Arith::Sub => a - b,
                Arith::Mul => a * b,
                Arith::Div if b != 0.0 => a / b,
                _ => return None,
            };
            value.is_finite().then_some(Const::Num(value))
        }
        _ => None,
    }
}

fn truth(rules: Rules, c: &Const) -> Option<bool> {
    let zero_is_false = rules.has(Rules::FALSY_ZERO);
    Some(match c {
        Const::Nil => false,
        Const::Bool(b) => *b,
        Const::Int(n) => !zero_is_false || *n != 0,
        Const::Int32(n) => !zero_is_false || *n != 0,
        Const::Num(x) => !zero_is_false || *x != 0.0 && !(x.is_nan() && rules.has(Rules::FALSY_NAN)),
        Const::Text(t) => !(rules.has(Rules::FALSY_EMPTY_TEXT) && t.is_empty()),
        _ => return None,
    })
}

fn compare(op: Compare, x: &Const, y: &Const) -> Option<bool> {
    use std::cmp::Ordering::{Equal, Greater, Less};
    let by_value = matches!(op, Compare::Eq | Compare::Ne | Compare::Same | Compare::Strict);
    let order = match (x, y) {
        (Const::Int(a), Const::Int(b)) => Some(a.cmp(b)),
        (Const::Int32(a), Const::Int32(b)) => Some(a.cmp(b)),
        (Const::Num(a), Const::Num(b)) if op != Compare::Same => a.partial_cmp(b),
        (Const::Bool(a), Const::Bool(b)) if by_value => Some(a.cmp(b)),
        (Const::Text(a), Const::Text(b)) if by_value => Some(a.cmp(b)),
        _ => None,
    }?;
    Some(match op {
        Compare::Eq | Compare::Same | Compare::Strict => order == Equal,
        Compare::Ne => order != Equal,
        Compare::Lt => order == Less,
        Compare::Le => order != Greater,
        Compare::Gt => order == Greater,
        Compare::Ge => order != Less,
    })
}

fn convert(c: &Const, to: u32) -> Option<Const> {
    Some(match (c, to) {
        (Const::Int(n), abi::NUM) if n.unsigned_abs() <= 1 << 53 => Const::Num(*n as f64),
        (Const::Int32(n), abi::NUM) => Const::Num(f64::from(*n)),
        (Const::Int32(n), abi::INT) => Const::Int(i64::from(*n)),
        _ => return None,
    })
}

/// Read the original of a copy where the copy itself says nothing more.
fn propagate(op: &mut Op, copies: &BTreeMap<Reg, Reg>, ty: &dyn Fn(Reg) -> Type) {
    if copies.is_empty() { return; }
    let at = |r: &mut Reg| {
        if ty(*r) == Type::Any {
            if let Some(&original) = copies.get(&*r) { *r = original; }
        }
    };
    match op {
        Op::Binary { lhs, rhs, in_place, .. } => {
            if !*in_place { at(lhs); }
            if let Operand::Reg(r) = rhs { at(r); }
        }
        Op::Negate { src, .. } | Op::Invert { src, .. } | Op::Truth { src, .. } | Op::IsKind { src, .. } | Op::Convert { src, .. }
        | Op::Increment { src, .. } | Op::Length { src, .. } => at(src),
        Op::Compare { lhs, rhs, .. } | Op::BranchCompare { lhs, rhs, .. } => { at(lhs); at(rhs); }
        Op::Branch { test, .. } | Op::BranchNil { test, .. } => at(test),
        Op::GetIndex { on, key, .. } => { at(on); at(key); }
        Op::SetIndex { on, key, src } => { at(on); at(key); at(src); }
        _ => {}
    }
}

// Dead operations.

/// Integers that wrap instead of raising an error or growing.
fn wraps(rules: Rules) -> bool { !rules.has(Rules::CHECKED_INTEGERS) && !rules.has(Rules::PROMOTE_INTEGERS) }

fn plain(t: Type) -> bool { matches!(t, Type::Bool | Type::Int32 | Type::Int | Type::Float32 | Type::Num | Type::Text) }

/// The group of types that order against each other.
fn group(t: Type) -> u8 {
    match t {
        Type::Int32 | Type::Int | Type::Float32 | Type::Num => 1,
        Type::Text => 2,
        Type::Bool => 3,
        _ => 0,
    }
}

fn pure_binary(rules: Rules, op: Arith, x: Type, y: Type) -> bool {
    let Some(n) = op.number() else {
        return match infer::bitwise_type(rules, x, y) {
            Some(Type::Int) => matches!(op, Arith::And | Arith::Or | Arith::Xor),
            Some(Type::Int32 | Type::Num) => !rules.checks_bit_rhs(),
            _ => false,
        };
    };
    match infer::arith_type(rules, n, x, y) {
        Some(Type::Num) => matches!(n, ArithOp::Add | ArithOp::Sub | ArithOp::Mul)
            || matches!(n, ArithOp::Div | ArithOp::Mod) && !rules.has(Rules::ZERO_DIVISION_THROWS),
        Some(Type::Int | Type::Int32) => matches!(n, ArithOp::Add | ArithOp::Sub | ArithOp::Mul) && wraps(rules),
        _ => false,
    }
}

/// Whether the operation does nothing but write its results, and always succeeds.
pub(super) fn pure(op: &Op, rules: Rules, types: &Types, pc: usize) -> bool {
    let ty = |r: &Reg| types.get(pc, *r);
    match op {
        Op::Const { .. } | Op::Copy { .. } | Op::Clear { .. } | Op::NewCell { .. } | Op::Closure { .. } | Op::GetCapture { .. }
        | Op::ArgCount { .. } | Op::RestCount { .. } | Op::NewTarget { .. } | Op::Intact { .. } | Op::StepsPlainly { .. } | Op::RunsBound { .. } | Op::Running { .. } | Op::RestList { .. } | Op::Literal { .. } | Op::IsKind { .. } | Op::RunsNative { .. } | Op::IsClosure { .. } | Op::CaptureOf { .. }
        | Op::Instance { .. } | Op::FindAccessor { .. } | Op::HasAccessor { .. } | Op::FindInitializer { .. } => true,
        Op::Varargs { results: Results::To { .. } } => true,
        Op::GetGlobal { optional, .. } => *optional,
        Op::GetStatic { unset, .. } => *unset,
        Op::New { kind, .. } | Op::NewSized { kind, .. } => matches!(*kind, abi::LIST | abi::TUPLE),
        Op::Binary { op: a, lhs, rhs, .. } => {
            let y = match rhs { Operand::Reg(r) => ty(r), Operand::Const(k) => infer::const_type(k).unwrap_or(Type::Any) };
            pure_binary(rules, *a, ty(lhs), y)
        }
        Op::Negate { src, .. } | Op::Increment { src, .. } => match ty(src) {
            Type::Num => true,
            Type::Int | Type::Int32 => wraps(rules),
            _ => false,
        },
        Op::Invert { src, .. } => infer::invert_type(rules, ty(src)).is_some(),
        Op::Compare { op: c, lhs, rhs, .. } => {
            let (x, y) = (ty(lhs), ty(rhs));
            *c == Compare::Same || plain(x) && plain(y) && (matches!(c, Compare::Eq | Compare::Ne | Compare::Strict) || group(x) == group(y))
        }
        Op::Truth { src, .. } => plain(ty(src)),
        Op::Convert { src, to, .. } => {
            let from = ty(src);
            matches!((from, *to), (Type::Int32, abi::INT | abi::NUM) | (Type::Int, abi::NUM))
                || from != Type::Any && from == infer::convert_type(*to)
        }
        Op::Length { src, .. } => ty(src) == Type::Text,
        Op::Library { id, args, .. } => infer::library_computes(rules, *id, &args.iter().map(ty).collect::<Vec<_>>()),
        _ => false,
    }
}

/// `known` are the instructions that are known to do nothing but write their results, besides those that
/// their operands tell it of.
pub(super) fn remove_dead(f: &mut Function, types: &Types, base: Rules, known: &BTreeSet<usize>) {
    let n = f.code.len();
    let words = f.regs.div_ceil(64).max(1);
    if n == 0 || n.saturating_mul(words) > MAX_WORDS { return; }
    let Ok(flow) = Flow::of(f) else { return };
    let pads = pads(f, &flow);
    let named: BTreeSet<Reg> = f.locals.iter().map(|l| l.reg).collect();
    let own = f.rules;
    let mut writes = Vec::new();
    for _ in 0..MAX_ROUNDS {
        let live = liveness(f, &pads, words);
        let mut removed = false;
        for pc in 0..n {
            let inst = &f.code[pc];
            let rules = inst.rules.or(own).unwrap_or(base);
            if !known.contains(&pc) && !pure(&inst.op, rules, types, pc) { continue; }
            writes.clear();
            if !matches!(inst.op, Op::Enter { .. }) { inst.op.visit(&mut |r, written| if written { writes.push(r) }); }
            if writes.is_empty() { continue; }
            let wanted = |w: &Reg| named.contains(w) || successors(pc, &inst.op).any(|s| s < n && bit(&live[s * words..(s + 1) * words], *w));
            if writes.iter().any(wanted) { continue; }
            f.code[pc].op = Op::Nop;
            removed = true;
        }
        if !removed { return; }
    }
}
