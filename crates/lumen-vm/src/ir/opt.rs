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
//! - Dead operations: an operation without effects goes when at most others that go read its results.
//!
//! What is known about constants and copies ends where control can arrive from elsewhere.
use super::infer::{self, Types};
use super::live::{pads, unread};
use super::{Arith, Compare, Const, Flow, FuncId, Function, Module, Op, Operand, Reg, Results, Type};
use crate::aot_abi::dynamic::{self as abi, Rules};
use crate::bytecode::ArithOp;

pub(super) fn module(m: &mut Module) {
    let types = infer::module(m);
    let base = m.rules;
    lumen_os::parallel::each(m.functions.iter_mut().zip(&types), super::MUCH, |(f, _)| f.code.len(), |(f, types)| {
        forward(f, types, base);
        remove_dead(f, types, base);
    });
}

/// Simplifies function `id` with what it tells about its own registers alone.
pub(super) fn function(m: &mut Module, id: FuncId) -> Result<(), String> {
    let types = infer::function(m, id);
    let base = m.rules;
    let f = m.functions.get_mut(id).ok_or("no such function")?;
    forward(f, &types, base);
    remove_dead(f, &types, base);
    let reached = super::prune::reachable(f)?;
    super::prune::function(f, &reached);
    Ok(())
}

/// What a register holds since the write in step `since`.
#[derive(Clone, Default)]
struct Held {
    /// The step that last wrote the register.
    written: u32,
    since: u32,
    value: Option<Const>,
    /// The older register it holds a copy of, which has not been written after `since`.
    copy: Option<Reg>,
}

/// What is known of the registers, by the steps since the start of the function.
struct Known {
    held: Vec<Held>,
    step: u32,
    /// Nothing from before this step is known.
    start: u32,
    /// Whether some register holds a copy.
    copies: bool,
}

impl Known {
    fn new(regs: usize) -> Self { Self { held: vec![Held::default(); regs], step: 1, start: 1, copies: false } }

    fn clear(&mut self) {
        self.step += 1;
        self.start = self.step;
        self.copies = false;
    }

    fn value(&self, r: Reg) -> Option<&Const> { self.held.get(r).filter(|h| h.since >= self.start)?.value.as_ref() }

    fn original(&self, r: Reg) -> Option<Reg> {
        if !self.copies { return None; }
        let held = self.held.get(r).filter(|h| h.since >= self.start)?;
        held.copy.filter(|&from| self.held[from].written <= held.since)
    }

    fn apply(&mut self, op: &Op) {
        match op {
            // The register of the exception is only written where the handler starts.
            Op::Enter { .. } => return,
            // Reads of the register keep the narrower type.
            Op::Typed { reg, .. } => {
                if let Some(h) = self.held.get_mut(*reg) { h.copy = None; }
                return;
            }
            _ => {}
        }
        let (value, copy) = match op {
            Op::Const { value, .. } if known_const(value) => (Some(value.clone()), None),
            Op::Copy { dst, src } if dst != src => (self.value(*src).cloned(), Some(*src)),
            _ => (None, None),
        };
        self.step += 1;
        self.copies |= copy.is_some();
        let (held, step) = (&mut self.held, self.step);
        op.visit(&mut |w, written| {
            if let Some(h) = held.get_mut(w).filter(|_| written) { *h = Held { written: step, since: step, value: value.clone(), copy }; }
        });
    }
}

fn known_const(c: &Const) -> bool {
    matches!(c, Const::Nil | Const::Null | Const::Bool(_) | Const::Int(_) | Const::Int32(_) | Const::Num(_) | Const::Float32(_) | Const::Text(_))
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
    let mut known = Known::new(f.regs);
    for pc in 0..n {
        if leader[pc] { known.clear(); }
        let inst = &mut f.code[pc];
        let rules = inst.rules.or(own).unwrap_or(base);
        let ty = |r: Reg| types.get(pc, r);
        if let Some(op) = fold(&inst.op, rules, &known, &ty) { inst.op = op; }
        propagate(&mut inst.op, &known, &ty);
        known.apply(&inst.op);
    }
}

fn jump_if(taken: bool, to: usize) -> Op { if taken { Op::Jump { to } } else { Op::Nop } }

/// What a replacement of the operation computes the same, when there is one.
fn fold(op: &Op, rules: Rules, known: &Known, ty: &dyn Fn(Reg) -> Type) -> Option<Op> {
    let c = |r: &Reg| known.value(*r);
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
        Op::Convert { dst, src, to, .. } => match c(src) {
            Some(k) => Op::Const { dst: *dst, value: convert(k, *to)? },
            None if ty(*src) != Type::Any && ty(*src) == infer::convert_type(*to) => Op::Copy { dst: *dst, src: *src },
            None => return None,
        },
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
fn propagate(op: &mut Op, known: &Known, ty: &dyn Fn(Reg) -> Type) {
    if !known.copies { return; }
    let at = |r: &mut Reg| {
        if ty(*r) == Type::Any {
            if let Some(original) = known.original(*r) { *r = original; }
        }
    };
    match op {
        Op::Binary { lhs, rhs, in_place, .. } => {
            if !*in_place { at(lhs); }
            if let Operand::Reg(r) = rhs { at(r); }
        }
        Op::Negate { src, .. } | Op::Invert { src, .. } | Op::Truth { src, .. } | Op::Convert { src, .. }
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
            || n == ArithOp::Div && !rules.has(Rules::ZERO_DIVISION_THROWS),
        Some(Type::Int | Type::Int32) => matches!(n, ArithOp::Add | ArithOp::Sub | ArithOp::Mul) && wraps(rules),
        _ => false,
    }
}

/// Whether the operation does nothing but write its results, and always succeeds.
fn pure(op: &Op, rules: Rules, types: &Types, pc: usize) -> bool {
    let ty = |r: &Reg| types.get(pc, *r);
    match op {
        Op::Const { .. } | Op::Copy { .. } | Op::Clear { .. } | Op::NewCell { .. } | Op::Closure { .. } | Op::GetCapture { .. }
        | Op::ArgCount { .. } | Op::NewTarget { .. } | Op::RestList { .. } | Op::Literal { .. } => true,
        Op::Varargs { results: Results::To { .. } } => true,
        Op::GetGlobal { optional, .. } => *optional,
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
        _ => false,
    }
}

fn remove_dead(f: &mut Function, types: &Types, base: Rules) {
    if f.code.is_empty() { return; }
    let Ok(flow) = Flow::of(f) else { return };
    let mut named = vec![false; f.regs];
    for l in &f.locals { named[l.reg] = true; }
    let own = f.rules;
    let idle: Vec<bool> = f.code.iter().enumerate().map(|(pc, i)| {
        let mut shown = false;
        i.op.visit(&mut |r, written| shown |= written && named[r]);
        !shown && pure(&i.op, i.rules.or(own).unwrap_or(base), types, pc)
    }).collect();
    let unread = unread(f, &pads(f, &flow), &idle);
    for (i, _) in f.code.iter_mut().zip(unread).filter(|(_, unread)| *unread) { i.op = Op::Nop; }
}
