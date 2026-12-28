//! The operations that have an instruction of their own in the bytecode.
use super::emit::{Emit, Out};
use crate::bytecode::op::RegType;
use crate::bytecode::{ArithOp, Lang, CAPTURE_REG, CAPTURE_UPVAL, NIL_NULL};
use crate::ir::{float_step, Args, Capture, Compare, Const, Number, Op, Operand, Reg, Results, Type};
use crate::bytecode::Op as B;

fn byte(r: Reg) -> Result<u8, String> { u8::try_from(r).map_err(|_| format!("register {r} does not fit an operand")) }

/// The instruction of a comparison that makes a value, and the one that jumps on it.
pub(super) fn compare(c: Compare) -> Option<(B, B)> {
    Some(match c {
        Compare::Eq => (B::Eq, B::JumpIfEq),
        Compare::Ne => (B::Ne, B::JumpIfNe),
        Compare::Lt => (B::Lt, B::JumpIfLt),
        Compare::Le => (B::Le, B::JumpIfLe),
        Compare::Gt => (B::Gt, B::JumpIfGt),
        Compare::Ge => (B::Ge, B::JumpIfGe),
        Compare::Same | Compare::Strict => return None,
    })
}

fn plain(a: ArithOp) -> B {
    match a {
        ArithOp::Add => B::Add,
        ArithOp::Sub => B::Sub,
        ArithOp::Mul => B::Mul,
        ArithOp::Div => B::Div,
        ArithOp::IDiv => B::IDiv,
        ArithOp::Mod => B::Mod,
        ArithOp::Pow => B::Pow,
    }
}

fn with_constant(a: ArithOp) -> B {
    match a {
        ArithOp::Add => B::AddK,
        ArithOp::Sub => B::SubK,
        ArithOp::Mul => B::MulK,
        ArithOp::Div => B::DivK,
        ArithOp::IDiv => B::IDivK,
        ArithOp::Mod => B::ModK,
        ArithOp::Pow => B::PowK,
    }
}

fn representation(t: Type) -> Option<RegType> {
    Some(match t {
        Type::Int32 => RegType::I32,
        Type::Int => RegType::I64,
        Type::Float32 => RegType::F32,
        Type::Num => RegType::F64,
        _ => return None,
    })
}

/// The registers of an operand list, which the instruction needs behind each other.
fn run(regs: &[Reg]) -> Result<Option<u8>, String> {
    if regs.windows(2).any(|w| w[0] + 1 != w[1]) { return Err("operands are not in consecutive registers".into()); }
    regs.first().map(|&r| byte(r)).transpose()
}

fn count(n: usize) -> Result<u8, String> { u8::try_from(n + 1).map_err(|_| format!("{n} values do not fit one instruction")) }

impl<L: Lang> Out<'_, L> {
    pub(super) fn load_const(&mut self, a: u8, c: &Const) -> Result<(), String> {
        match c {
            Const::Nil => { self.b.abc(B::LoadNil, a, 0, 0); }
            Const::Bool(v) => { self.b.abc(B::LoadBool, a, u8::from(*v), 0); }
            _ => match self.target.small(c) {
                Some(n) => { self.b.load_int(a, i64::from(n)).ok_or("a small integer that does not fit")?; }
                None => {
                    let k = self.constant(c)?;
                    self.b.load_k(a, k);
                }
            },
        }
        Ok(())
    }

    /// The typed form of an arithmetic instruction, when both operands have the same known type.
    fn typed(&self, orig: &Op, num: ArithOp) -> Option<B> {
        let Op::Binary { lhs, rhs: Operand::Reg(rhs), .. } = orig else { return None };
        if !L::TYPED_ARITH { return None; }
        representation(self.type_of(*lhs))?.binary(num, representation(self.type_of(*rhs))?)
    }

    /// `d = l op c`.
    fn arith_const(&mut self, num: ArithOp, d: u8, l: u8, c: &Const) -> Result<(), String> {
        let k = self.constant(c)?;
        match u8::try_from(k) {
            Ok(k) => { self.b.abc(with_constant(num), d, l, k); }
            Err(_) => {
                let t = self.temp()?;
                self.b.load_k(t, k);
                self.b.abc(plain(num), d, l, t);
            }
        }
        Ok(())
    }

    fn values(&mut self, args: &Args, first: Option<u8>) -> Result<(u8, u8), String> {
        let a = match (run(&args.regs)?, args.open) {
            (Some(a), _) => a,
            (None, true) => self.open.ok_or("open values without a place")?,
            (None, false) => first.unwrap_or(0),
        };
        Ok((a, if args.open { 0 } else { count(args.regs.len())? }))
    }

    /// Write the instruction for `m`, which names places and not registers of the IR. False when the
    /// bytecode has none.
    pub(super) fn core(&mut self, i: usize, orig: &Op, m: &Op) -> Result<bool, Emit> {
        match m {
            Op::Nop | Op::Typed { proven: true, .. } => {}
            Op::Const { dst, value } => self.load_const(byte(*dst)?, value)?,
            Op::Release { src } => { self.b.abc(B::LoadNil, byte(*src)?, 0, 0); }
            Op::NewCell { dst, src } => { self.b.abc(B::NewCell, byte(*dst)?, byte(*src)?, 0); }
            Op::GetCell { dst, cell, unset: false } => { self.b.abc(B::GetCell, byte(*dst)?, byte(*cell)?, 0); }
            Op::SetCell { cell, src } => { self.b.abc(B::SetCell, byte(*cell)?, byte(*src)?, 0); }
            Op::GetCapture { dst, index } => { self.b.abc(B::GetUpval, byte(*dst)?, byte(*index)?, 0); }
            Op::GetCapturedCell { dst, index } => { self.b.abc(B::GetUpvalCell, byte(*dst)?, byte(*index)?, 0); }
            Op::SetCapturedCell { index, src } => { self.b.abc(B::SetUpvalCell, byte(*src)?, byte(*index)?, 0); }
            Op::Running { dst } => { self.b.abc(B::Running, byte(*dst)?, 0, 0); }
            Op::Closure { dst, function, captures } => self.write_closure(byte(*dst)?, *function, captures)?,
            Op::GetGlobal { dst, name, optional: false } => {
                let k = self.constant(name)?;
                self.b.keyed(B::GetGlobal, byte(*dst)?, 0, k);
            }
            Op::SetGlobal { name, src } => {
                let k = self.constant(name)?;
                self.b.keyed(B::SetGlobal, byte(*src)?, 0, k);
            }
            Op::Binary { dst, op, lhs, rhs, .. } => {
                let Some(num) = op.number() else { return Ok(false) };
                let (d, l) = (byte(*dst)?, byte(*lhs)?);
                match rhs {
                    Operand::Reg(r) => {
                        let code = self.typed(orig, num).unwrap_or_else(|| plain(num));
                        self.b.abc(code, d, l, byte(*r)?);
                    }
                    Operand::Const(c) => self.arith_const(num, d, l, c)?,
                }
            }
            Op::Increment { dst, src, by } => {
                let Op::Increment { src: source, .. } = orig else { return Ok(false) };
                let by = match (self.type_of(*source), self.usual) {
                    (Type::Int, _) => Const::Int(i64::from(*by)),
                    (Type::Int32, _) => Const::Int32(*by),
                    (Type::Float32, _) => Const::Float32(float_step(*by) as f32),
                    (Type::Num, _) | (_, Number::Double) => Const::Num(float_step(*by)),
                    (_, Number::Int) => Const::Int(i64::from(*by)),
                    (_, Number::Int32) => Const::Int32(*by),
                };
                self.arith_const(ArithOp::Add, byte(*dst)?, byte(*src)?, &by)?;
            }
            Op::Negate { dst, src } => { self.b.abc(B::Neg, byte(*dst)?, byte(*src)?, 0); }
            Op::Truth { dst, src, negate } => {
                let d = byte(*dst)?;
                self.b.abc(B::Not, d, byte(*src)?, 0);
                if !negate { self.b.abc(B::Not, d, d, 0); }
            }
            Op::Compare { dst, op, lhs, rhs } => {
                let Some((code, _)) = compare(*op).filter(|_| self.target.compares(*op)) else { return Ok(false) };
                self.b.abc(code, byte(*dst)?, byte(*lhs)?, byte(*rhs)?);
            }
            Op::IsKind { dst, src, kinds, negate } => {
                self.b.abc(B::IsKind, byte(*dst)?, byte(*src)?, u8::from(*negate));
                self.b.aux(kinds.0);
            }
            Op::Length { dst, src } => { self.b.abc(B::Len, byte(*dst)?, byte(*src)?, 0); }
            Op::Concat { dst, parts } => {
                let first = run(parts)?.ok_or("a concatenation of nothing")?;
                self.b.abc(B::Concat, byte(*dst)?, first, byte(parts[parts.len() - 1])?);
            }
            Op::GetIndex { dst, on, key } => { self.b.abc(B::GetIndex, byte(*dst)?, byte(*on)?, byte(*key)?); }
            Op::SetIndex { on, key, src } => { self.b.abc(B::SetIndex, byte(*src)?, byte(*on)?, byte(*key)?); }
            Op::GetField { dst, on, name, .. } => {
                let k = self.constant(name)?;
                self.b.keyed(B::GetField, byte(*dst)?, byte(*on)?, k);
            }
            Op::SetField { on, name, src } => {
                let k = self.constant(name)?;
                self.b.keyed(B::SetField, byte(*src)?, byte(*on)?, k);
            }
            Op::Method { dst, on, name } => {
                let k = self.constant(name)?;
                self.b.keyed(B::Method, byte(*dst)?, byte(*on)?, k);
            }
            Op::Call { callee, receiver: None, args, results } => {
                let a = byte(*callee)?;
                if run(&args.regs)?.is_some_and(|first| usize::from(first) != usize::from(a) + 1) {
                    return Err("the arguments of a call are not behind its callee".into());
                }
                let b = if args.open { 0 } else { count(args.regs.len())? };
                let c = match results {
                    Results::Open => 0,
                    Results::To { first, count: n } => {
                        if *n > 0 && *first != *callee { return Err("the results of a call do not start at its callee".into()); }
                        count(*n)?
                    }
                };
                self.b.abc(B::Call, a, b, c);
            }
            Op::TailCall { callee, receiver: None, args } => {
                let a = byte(*callee)?;
                run(&args.regs)?;
                self.b.abc(B::TailCall, a, if args.open { 0 } else { count(args.regs.len())? }, 0);
                // Where a language keeps the frame after all, the call returns here.
                self.b.abc(B::Return, a, 0, 0);
                self.last_term = true;
            }
            Op::Return { values } => {
                let (a, b) = self.values(values, None)?;
                self.b.abc(B::Return, a, b, 0);
                self.last_term = true;
            }
            Op::Varargs { results } => match results {
                Results::To { first, count: n } => { self.b.abc(B::Varargs, byte(*first)?, count(*n)?, 0); }
                Results::Open => {
                    let a = self.open_out.ok_or("open values without a place")?;
                    self.b.abc(B::Varargs, a, 0, 0);
                }
            },
            Op::ForPrep { at, exit } => self.branch_to(B::ForNPrep, byte(*at)?, None, *exit)?,
            Op::ForLoop { at, body } => self.branch_to(B::ForNLoop, byte(*at)?, None, *body)?,
            Op::ForInPrep { at, to } => self.branch_to(B::ForGenPrep, byte(*at)?, None, *to)?,
            Op::ForInNext { at, count: n } => {
                let c = u8::try_from((*n).max(1)).map_err(|_| "too many loop variables".to_string())?;
                self.b.abc(B::ForGenCall, byte(*at)?, 0, c);
            }
            Op::ForInLoop { at, body } => self.branch_to(B::ForGenLoop, byte(*at)?, None, *body)?,
            Op::Enter { handler, value, cleanup } => {
                self.handled.push((self.b.pc(), *handler, *cleanup));
                let label = self.b.jump(B::PushHandler, byte(*value)?);
                self.pending.push(super::emit::Pending::Label { label, to: *handler, near: true });
            }
            Op::Leave => { self.b.abc(B::PopHandler, 0, 0, 0); }
            Op::Yield { values, results } => {
                let first = match results { Results::To { first, count: n } if *n > 0 => Some(byte(*first)?), _ => None };
                let (a, b) = self.values(values, first.or(self.open_out))?;
                if values.regs.first().is_some() && first.is_some_and(|f| f != a) {
                    return Err("the values a yield resumes with do not start where it yielded from".into());
                }
                let c = match results {
                    Results::Open => 0,
                    Results::To { count: n, .. } => count(*n)?,
                };
                self.b.abc(B::Yield, a, b, c);
            }
            Op::Jump { to } => self.goto(i, *to)?,
            // Only `JumpBack` is a backedge, where the interpreter counts turns and polls.
            Op::Branch { test, when, to } if *to <= i => {
                let skip = self.b.jump(if *when { B::JumpIfNot } else { B::JumpIf }, byte(*test)?);
                self.goto(i, *to)?;
                self.last_term = false;
                self.b.here(skip).map_err(|e| Emit::Error(e.to_string()))?;
            }
            Op::BranchNil { test, when, empty, to } if *to <= i => {
                let flags = if *empty { NIL_NULL as u8 } else { 0 };
                let skip = self.b.cmp_jump(B::JumpIfNil, byte(*test)?, flags, *when);
                self.goto(i, *to)?;
                self.last_term = false;
                self.b.here(skip).map_err(|e| Emit::Error(e.to_string()))?;
            }
            Op::BranchCompare { op, lhs, rhs, when, to } if *to <= i => {
                let Some((_, code)) = compare(*op) else { return Ok(false) };
                let skip = self.b.cmp_jump(code, byte(*lhs)?, byte(*rhs)?, *when);
                self.goto(i, *to)?;
                self.last_term = false;
                self.b.here(skip).map_err(|e| Emit::Error(e.to_string()))?;
            }
            Op::Branch { test, when, to } => {
                let code = if *when { B::JumpIf } else { B::JumpIfNot };
                self.branch_to(code, byte(*test)?, None, *to)?;
            }
            Op::BranchCompare { op, lhs, rhs, when, to } => {
                let Some((_, code)) = compare(*op) else { return Ok(false) };
                self.branch_to(code, byte(*lhs)?, Some((byte(*rhs)?, !*when)), *to)?;
            }
            Op::BranchNil { test, when, empty, to } => {
                let flags = if *empty { NIL_NULL as u8 } else { 0 };
                self.branch_to(B::JumpIfNil, byte(*test)?, Some((flags, !*when)), *to)?;
            }
            Op::Line { .. } => {}
            _ => return Ok(false),
        }
        Ok(true)
    }

    fn write_closure(&mut self, dst: u8, function: usize, captures: &[Capture]) -> Result<(), String> {
        let proto = (self.protos)(function).ok_or("a closure of a function that has no bytecode")?;
        let child = match self.children.get(&function) {
            Some(&c) => c,
            None => {
                let c = self.b.child(proto.clone());
                self.children.insert(function, c);
                c
            }
        };
        let mut caps = Vec::with_capacity(usize::from(proto.nupvals));
        for c in captures {
            caps.push(match c {
                Capture::Reg(r) => (CAPTURE_REG, byte(*r)?),
                Capture::Outer(n) => (CAPTURE_UPVAL, byte(*n)?),
            });
        }
        let wanted = usize::from(proto.nupvals);
        if caps.len() > wanted { return Err(format!("{} captures for a function that takes {wanted}", caps.len())); }
        if caps.len() < wanted {
            let t = self.temp()?;
            self.b.abc(B::LoadNil, t, 0, 0);
            caps.resize(wanted, (CAPTURE_REG, t));
        }
        self.b.closure(dst, child, &caps);
        Ok(())
    }
}
