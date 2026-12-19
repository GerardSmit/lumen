//! Expressions: literals, operators, constant folding, sets and arrays, and the jumps of a
//! condition.

use std::rc::Rc;

use lumen_common::smuggle::cmp_utf16;
use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Compare, Const, Op, Reg};

use crate::ast::{BinOp, Expr, ExprKind, Pos, UnOp};
use crate::extops::Conv;
use crate::obj::SetBits;
use crate::ops;
use crate::types::{same, same_sig, IntTy, RealTy, Type, TypeRef};
use crate::value::Value;

use super::emit::{as_int, convert_to, int, null_arith, select};
use super::function::{Func, Sym};
use super::place::{Loc, Val};
use super::types::{boolean, double, int_type, is_text, is_wide, ordinal, real_conv, round_real};
use super::{Ir, C};

fn constant(ty: TypeRef, v: Value) -> Val {
    Val { ty, loc: Loc::Const(v) }
}

/// The outcome of a comparison: known now, or two registers and the operator.
pub(super) enum Compared {
    Const(bool),
    Regs(Compare, Reg, Reg),
}

impl Ir<'_> {
    /// `e` in a register, as a `to`.
    pub(super) fn value_as(&mut self, e: &Expr, to: &TypeRef) -> C<Reg> {
        let v = self.value(e, Some(to))?;
        let v = self.convert(v, to, e.pos)?;
        self.reg(&v, e.pos)
    }

    /// `e` as a `to` in register `dst`, copied when it is a record or static array and `copy`.
    pub(super) fn value_into(&mut self, e: &Expr, to: &TypeRef, dst: Reg, copy: bool) -> C<()> {
        let mark = self.mark();
        let v = self.value(e, Some(to))?;
        let v = self.convert(v, to, e.pos)?;
        let r = self.reg(&v, e.pos)?;
        if copy && to.is_copied() {
            self.at(e.pos);
            self.b().emit(Op::CopyValue { dst, src: r });
        } else {
            self.b().copy(dst, r);
        }
        self.release(mark);
        Ok(())
    }

    /// `want` is the type the value is used as: it decides what `[..]` and a procedure's name
    /// mean. The result still has its own type.
    pub(super) fn value(&mut self, e: &Expr, want: Option<&TypeRef>) -> C<Val> {
        let pos = e.pos;
        self.check_stack(pos)?;
        Ok(match &e.kind {
            ExprKind::Int(n) => constant(int_type(if i32::try_from(*n).is_ok() { IntTy::I32 } else { IntTy::I64 }), Value::Int(*n)),
            ExprKind::Real(x) => constant(double(), Value::Float(*x)),
            ExprKind::Str(s) => constant(Rc::new(Type::Str), Value::str(s)),
            ExprKind::Char(c) => constant(Rc::new(Type::Char), Value::Char(*c)),
            ExprKind::Nil => constant(Rc::new(Type::Nil), Value::Nil),
            ExprKind::AddrOf(x) => self.proc_value(x)?,
            ExprKind::Unary(op, x) => self.unary(*op, x, pos)?,
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b, pos)?,
            ExprKind::List(items) => self.list(items, want, pos)?,
            ExprKind::Name(n) => {
                if let Some(Type::Proc(w)) = want.map(|t| &**t) {
                    let named = match self.lookup(&n.to_ascii_lowercase()) {
                        Some(Sym::Proc(s, _)) => same_sig(&s, w),
                        Some(Sym::Host(h)) => same_sig(&h.sig, w),
                        _ => false,
                    };
                    if named {
                        return self.proc_value(e);
                    }
                }
                self.read(e)?
            }
            ExprKind::Field(..) | ExprKind::Index(..) | ExprKind::Call(..) | ExprKind::Deref(_) => self.read(e)?,
        })
    }

    fn read(&mut self, e: &Expr) -> C<Val> {
        let (p, ty) = self.place(e)?;
        let loc = self.load(&p, e.pos)?;
        Ok(Val { ty, loc })
    }

    /// A procedure as a value.
    pub(super) fn proc_value(&mut self, e: &Expr) -> C<Val> {
        if let ExprKind::Name(n) = &e.kind {
            match self.lookup(&n.to_ascii_lowercase()) {
                Some(Sym::Proc(sig, slot)) => {
                    let loc = self.load(&super::place::Place::Slot(slot), e.pos)?;
                    return Ok(Val { ty: Rc::new(Type::Proc(sig)), loc });
                }
                Some(Sym::Host(h)) => {
                    return Ok(constant(Rc::new(Type::Proc(Rc::new(h.sig.clone()))), h.func.clone()));
                }
                _ => {}
            }
        }
        let v = self.read(e)?;
        if matches!(*v.ty, Type::Proc(_)) {
            Ok(v)
        } else {
            Err(crate::error::CompileError::new(e.pos, "'@' needs a procedure"))
        }
    }

    fn unary(&mut self, op: UnOp, x: &Expr, pos: Pos) -> C<Val> {
        let mark = self.mark();
        let v = self.value(x, None)?;
        match (op, &*v.ty) {
            (UnOp::Neg, Type::Int(t)) => {
                if let Loc::Const(Value::Int(n)) = v.loc {
                    return Ok(constant(v.ty.clone(), Value::Int(t.wrap(n.wrapping_neg()))));
                }
            }
            (UnOp::Neg, Type::Real(_)) => {
                if let Loc::Const(Value::Float(n)) = v.loc {
                    return Ok(constant(v.ty.clone(), Value::Float(-n)));
                }
            }
            (UnOp::Not, Type::Bool) => {
                if let Loc::Const(Value::Bool(b)) = v.loc {
                    return Ok(constant(v.ty.clone(), Value::Bool(!b)));
                }
            }
            (UnOp::Not, Type::Int(t)) => {
                if let Loc::Const(Value::Int(n)) = v.loc {
                    return Ok(constant(v.ty.clone(), Value::Int(t.wrap(!n))));
                }
            }
            (_, Type::Variant) => {}
            _ => return Err(crate::error::CompileError::new(pos, "Type mismatch")),
        }
        let r = self.reg(&v, pos)?;
        self.release(mark);
        let d = self.alloc();
        self.at(pos);
        match op {
            UnOp::Neg => self.negate(d, r),
            UnOp::Not => match &*v.ty {
                Type::Int(_) => self.b().emit(Op::Invert { dst: d, src: r }),
                _ => self.b().emit(Op::Truth { dst: d, src: r, negate: true }),
            },
        }
        self.wrap(&v.ty, d);
        Ok(Val { ty: v.ty, loc: Loc::Reg(d) })
    }

    /// `d` gets the negation of `r`; NULL stays NULL.
    fn negate(&mut self, d: Reg, r: Reg) {
        let null = self.alloc();
        self.b().constant(null, Const::Null);
        let holds = self.alloc();
        self.b().compare(holds, Compare::Same, r, null);
        let any = as_int(self.b(), holds);
        let one = int(self.b(), 1);
        let operand = select(self.b(), any, r, one);
        let negated = self.alloc();
        self.b().emit(Op::Negate { dst: negated, src: operand });
        let chosen = select(self.b(), any, negated, null);
        self.b().copy(d, chosen);
    }

    /// Cuts the result of an operation in `r` to its type.
    pub(super) fn wrap(&mut self, ty: &Type, r: Reg) {
        match ty {
            Type::Int(t) if !is_wide(*t) => convert_to(self.b(), r, r, t.conv()),
            Type::Real(t) if *t != RealTy::Double => convert_to(self.b(), r, r, real_conv(*t)),
            _ => {}
        }
    }

    /// `[a, b..c]` as a set or an array.
    fn list(&mut self, items: &[(Expr, Option<Expr>)], want: Option<&TypeRef>, pos: Pos) -> C<Val> {
        let want = match want.map(|t| &**t) {
            Some(Type::Set(_) | Type::Array(_) | Type::ConstArray | Type::StaticArray { .. }) => want.cloned(),
            _ => None,
        };
        let want = match want {
            Some(w) => w,
            None => {
                // The first element decides: an enumeration, character or boolean makes a set.
                let first = match items.first() {
                    Some((e, _)) => Some(self.type_of(e)?),
                    None => None,
                };
                match first {
                    Some(t) if matches!(*t, Type::Enum(_) | Type::Char | Type::Bool) => Rc::new(Type::Set(t)),
                    Some(t) if items.iter().any(|i| i.1.is_some()) && t.is_ordinal() => Rc::new(Type::Set(int_type(IntTy::U8))),
                    None => Rc::new(Type::Set(int_type(IntTy::U8))),
                    _ => Rc::new(Type::Array(Rc::new(Type::Variant))),
                }
            }
        };
        match &*want {
            Type::Set(elem) => self.set_list(items, elem, &want, pos),
            Type::StaticArray { lo, hi, .. } if hi - lo + 1 != items.len() as i64 => {
                Err(crate::error::CompileError::new(pos, format!("{} elements expected, {} found", hi - lo + 1, items.len())))
            }
            Type::Array(elem) | Type::StaticArray { elem, .. } => self.array_list(items, elem, &want, pos),
            _ => self.array_list(items, &Rc::new(Type::Variant), &want, pos),
        }
    }

    fn array_list(&mut self, items: &[(Expr, Option<Expr>)], elem: &TypeRef, ty: &TypeRef, pos: Pos) -> C<Val> {
        let d = self.alloc();
        let first = self.b().regs(items.len());
        for (k, (e, hi)) in items.iter().enumerate() {
            if let Some(h) = hi {
                return Err(crate::error::CompileError::new(h.pos, "a range is not an array element"));
            }
            self.value_into(e, elem, first + k, true)?;
        }
        self.at(pos);
        let kind = if matches!(**ty, Type::StaticArray { .. }) { abi::VALUE } else { abi::LIST };
        self.b().emit(Op::New { dst: d, kind, items: lumen_vm::ir::run(first, items.len()) });
        self.release(d + 1);
        Ok(Val { ty: ty.clone(), loc: Loc::Reg(d) })
    }

    fn set_list(&mut self, items: &[(Expr, Option<Expr>)], elem: &TypeRef, ty: &TypeRef, pos: Pos) -> C<Val> {
        // Constant elements go into one constant set only when every element is constant.
        let mut bits = SetBits::default();
        let mut all_const = true;
        let mut vals: Vec<(Val, Option<Val>)> = Vec::new();
        for (lo, hi) in items {
            let a = self.member_ordinal(lo, elem)?;
            let b = match hi {
                Some(h) => Some(self.member_ordinal(h, elem)?),
                None => None,
            };
            let hi_loc = b.as_ref().map(|v| v.loc.clone()).unwrap_or_else(|| a.loc.clone());
            if let (Loc::Const(x), Loc::Const(y)) = (&a.loc, &hi_loc) {
                if let (Some(x), Some(y)) = (ordinal(x), ordinal(y)) {
                    for n in x.max(0)..=y.min(255) {
                        bits.set(n, true);
                    }
                }
            } else {
                all_const = false;
            }
            vals.push((a, b));
        }
        if all_const {
            return Ok(constant(ty.clone(), ops::new_set(bits)));
        }
        let d = self.alloc();
        let acc = self.alloc();
        self.at(pos);
        self.b().emit(Op::New { dst: acc, kind: abi::SET, items: vec![] });
        for (a, b) in &vals {
            let mark = self.mark();
            let part = self.alloc();
            let ra = self.reg(a, pos)?;
            match b {
                None => self.b().emit(Op::New { dst: part, kind: abi::SET, items: vec![ra] }),
                Some(b) => {
                    let rb = self.reg(b, pos)?;
                    let one = int(self.b(), 1);
                    let stop = self.alloc();
                    self.b().binary(stop, Arith::Add, rb, one);
                    let span = self.alloc();
                    self.b().library(span, Intrinsic::Range, [ra, stop]);
                    self.b().library(part, Intrinsic::SetFrom, [span]);
                }
            }
            self.b().library(acc, Intrinsic::SetUnion, [acc, part]);
            self.release(mark);
        }
        self.b().copy(d, acc);
        self.release(d + 1);
        Ok(Val { ty: ty.clone(), loc: Loc::Reg(d) })
    }

    /// The ordinal (as an integer) of an expression used with a set of `elem`.
    fn member_ordinal(&mut self, e: &Expr, elem: &TypeRef) -> C<Val> {
        let v = self.value(e, Some(elem))?;
        let ok = match (&*v.ty, &**elem) {
            (Type::Int(_), Type::Int(_)) | (Type::Variant, _) => true,
            (a, b) => same(a, b) || matches!((a, b), (Type::Enum(_), Type::Enum(_))),
        };
        if !ok {
            return Err(self.mismatch(e.pos, &v.ty, elem));
        }
        self.to_ordinal(v, e.pos)
    }

    /// An ordinal value as an integer.
    pub(super) fn to_ordinal(&mut self, v: Val, pos: Pos) -> C<Val> {
        let ty = match &*v.ty {
            Type::Int(_) => return Ok(v),
            Type::Enum(_) => return Ok(Val { ty: int_type(IntTy::I32), loc: v.loc }),
            Type::Bool | Type::Char | Type::Variant => int_type(IntTy::I32),
            _ => return Err(crate::error::CompileError::new(pos, "ordinal type expected")),
        };
        if let Loc::Const(c) = &v.loc {
            if let Some(n) = ordinal(c) {
                return Ok(constant(ty, Value::Int(n)));
            }
        }
        let how = match &*v.ty {
            Type::Bool => Conv::OrdBool,
            Type::Char => Conv::OrdChar,
            _ => Conv::Ord,
        };
        self.conv(v, how, ty, pos)
    }

    /// The type of an expression, found by compiling it into a function that is thrown away.
    pub(super) fn type_of(&mut self, e: &Expr) -> C<TypeRef> {
        let mut probe = Func::new("", 0);
        probe.withs = self.f().withs.clone();
        self.funcs.push(probe);
        let v = self.value(e, None);
        self.funcs.pop();
        Ok(v?.ty)
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, pos: Pos) -> C<Val> {
        match op {
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let mark = self.mark();
                return Ok(match self.compare(op, a, b, pos)? {
                    Compared::Const(x) => constant(boolean(), Value::Bool(x)),
                    Compared::Regs(cmp, x, y) => {
                        self.release(mark);
                        let d = self.alloc();
                        self.at(pos);
                        self.b().compare(d, cmp, x, y);
                        Val { ty: boolean(), loc: Loc::Reg(d) }
                    }
                });
            }
            BinOp::In => {
                let mark = self.mark();
                let v = self.value(a, None)?;
                let want = match &*v.ty {
                    Type::Int(_) | Type::Variant => Rc::new(Type::Set(int_type(IntTy::U8))),
                    _ => Rc::new(Type::Set(v.ty.clone())),
                };
                let x = self.to_ordinal(v, a.pos)?;
                let x = self.reg(&x, a.pos)?;
                let s = self.value(b, Some(&want))?;
                if !matches!(*s.ty, Type::Set(_)) {
                    return Err(crate::error::CompileError::new(b.pos, "'in' needs a set"));
                }
                let s = self.reg(&s, b.pos)?;
                self.release(mark);
                let d = self.alloc();
                self.at(pos);
                self.b().emit(Op::Contains { dst: d, item: x, on: s });
                return Ok(Val { ty: boolean(), loc: Loc::Reg(d) });
            }
            BinOp::Is | BinOp::As => {
                let v = self.value(a, None)?;
                let Some(t) = self.type_arg(b) else { return Err(crate::error::CompileError::new(b.pos, "class expected")) };
                let Type::Class(_) = *t else { return Err(crate::error::CompileError::new(b.pos, "class expected")) };
                if !matches!(*v.ty, Type::Class(_) | Type::Variant) {
                    return Err(crate::error::CompileError::new(a.pos, "object expected"));
                }
                let r = self.reg(&v, a.pos)?;
                return if op == BinOp::Is { self.is_class_of(r, &t, pos) } else { self.as_class(r, t, pos) };
            }
            _ => {}
        }
        let mark = self.mark();
        let x = self.value(a, None)?;
        if matches!(op, BinOp::And | BinOp::Or) && matches!(*x.ty, Type::Bool) {
            return self.short_circuit(op, x, b, pos, mark);
        }
        let y = self.value(b, Some(&x.ty))?;
        self.arith(op, x, y, pos, mark)
    }

    fn short_circuit(&mut self, op: BinOp, x: Val, b: &Expr, _pos: Pos, mark: Reg) -> C<Val> {
        let bool_ty = boolean();
        if let Loc::Const(Value::Bool(v)) = x.loc {
            if v == (op == BinOp::Or) {
                return Ok(x);
            }
            let y = self.value(b, None)?;
            return self.convert(y, &bool_ty, b.pos);
        }
        self.release(mark);
        let d = self.alloc();
        self.into(&x, d)?;
        let end = self.b().label();
        self.b().branch(d, op == BinOp::Or, end);
        self.value_into(b, &bool_ty, d, false)?;
        self.b().bind(end);
        Ok(Val { ty: bool_ty, loc: Loc::Reg(d) })
    }

    fn arith(&mut self, op: BinOp, x: Val, y: Val, pos: Pos, mark: Reg) -> C<Val> {
        let bad = |c: &Self| Err(crate::error::CompileError::new(pos, format!("Type mismatch: {} and {}", c.rt.env.type_name(&x.ty), c.rt.env.type_name(&y.ty))));
        let ty: TypeRef = match (&*x.ty, &*y.ty) {
            (a, b) if op == BinOp::Add && is_text(a) && is_text(b) => Rc::new(Type::Str),
            (Type::Set(_), Type::Set(_)) if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) => x.ty.clone(),
            (Type::Variant, b) if b.is_number() || matches!(b, Type::Variant | Type::Str | Type::Char | Type::Bool) => x.ty.clone(),
            (a, Type::Variant) if a.is_number() || matches!(a, Type::Str | Type::Char | Type::Bool) => y.ty.clone(),
            // The dialect's rule: the result of an integer operation has the type of the left side.
            (Type::Int(_), Type::Int(_)) => x.ty.clone(),
            (a, b) if a.is_number() && b.is_number() => {
                if !matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div) {
                    return bad(self);
                }
                if matches!(a, Type::Real(_)) {
                    x.ty.clone()
                } else {
                    y.ty.clone()
                }
            }
            (Type::Bool, Type::Bool) if op == BinOp::Xor => x.ty.clone(),
            _ => return bad(self),
        };
        if let (Loc::Const(a), Loc::Const(b)) = (&x.loc, &y.loc) {
            if let Some(v) = fold(op, a, b, &ty) {
                self.release(mark);
                return Ok(constant(ty, v));
            }
        }
        let (x, y) = match &*ty {
            Type::Variant => {
                let variant: TypeRef = Rc::new(Type::Variant);
                (self.convert(x, &variant, pos)?, self.convert(y, &variant, pos)?)
            }
            Type::Real(_) => (self.convert(x, &double(), pos)?, self.convert(y, &double(), pos)?),
            _ => (x, y),
        };
        let mut ra = self.reg(&x, pos)?;
        let mut rb = self.reg(&y, pos)?;
        if let (BinOp::Shl | BinOp::Shr, Type::Int(t)) = (op, &*ty) {
            if !is_wide(*t) {
                // Narrow operands shift as 32-bit values do: the count modulo 32, without the sign.
                let mask = self.int(31);
                let n = self.alloc();
                self.b().binary(n, Arith::And, rb, mask);
                rb = n;
                if op == BinOp::Shr {
                    let u = self.alloc();
                    convert_to(self.b(), u, ra, Conv::U32);
                    ra = u;
                }
            }
        }
        let variant = matches!(*ty, Type::Variant) && matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod);
        if variant {
            let arith = match op {
                BinOp::Add => Arith::Add,
                BinOp::Sub => Arith::Sub,
                BinOp::Mul => Arith::Mul,
                BinOp::Mod => Arith::Mod,
                _ => Arith::Div,
            };
            let result = self.alloc();
            self.at(pos);
            null_arith(self.b(), result, ra, rb, arith);
            self.release(mark);
            let d = self.alloc();
            self.b().copy(d, result);
            return Ok(Val { ty, loc: Loc::Reg(d) });
        }
        self.release(mark);
        let d = self.alloc();
        self.at(pos);
        let bitwise = match op {
            BinOp::And => Some(Arith::And),
            BinOp::Or => Some(Arith::Or),
            BinOp::Xor => Some(Arith::Xor),
            BinOp::Shl => Some(Arith::Shl),
            BinOp::Shr => Some(Arith::UShr),
            _ => None,
        };
        if let Some(k) = bitwise {
            self.b().binary(d, k, ra, rb);
            match &*ty {
                Type::Bool => convert_to(self.b(), d, d, Conv::Bool),
                Type::Int(_) if k != Arith::And => self.wrap(&ty, d),
                Type::Int(_) => {}
                _ => {}
            }
            return Ok(Val { ty, loc: Loc::Reg(d) });
        }
        if matches!(*ty, Type::Set(_)) {
            let set_op = match op {
                BinOp::Add => Intrinsic::SetUnion,
                BinOp::Sub => Intrinsic::SetDifference,
                _ => Intrinsic::SetIntersection,
            };
            self.b().library(d, set_op, [ra, rb]);
            return Ok(Val { ty, loc: Loc::Reg(d) });
        }
        if matches!(*ty, Type::Str) {
            self.b().emit(Op::Concat { dst: d, parts: vec![ra, rb] });
            return Ok(Val { ty, loc: Loc::Reg(d) });
        }
        let arith = match op {
            BinOp::Add => Arith::Add,
            BinOp::Sub => Arith::Sub,
            BinOp::Mul => Arith::Mul,
            BinOp::Mod => Arith::Mod,
            _ => Arith::Div,
        };
        self.b().binary(d, arith, ra, rb);
        if op != BinOp::Mod {
            self.wrap(&ty, d);
        }
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    fn compare(&mut self, op: BinOp, a: &Expr, b: &Expr, pos: Pos) -> C<Compared> {
        let x = self.value(a, None)?;
        let y = self.value(b, Some(&x.ty))?;
        let eq = matches!(op, BinOp::Eq | BinOp::Ne);
        let ok = match (&*x.ty, &*y.ty) {
            (Type::Variant, t) | (t, Type::Variant) => !matches!(t, Type::Record(_) | Type::Proc(_)),
            (s, t) if s.is_number() && t.is_number() => true,
            (s, t) if is_text(s) && is_text(t) => true,
            (Type::Bool, Type::Bool) | (Type::Enum(_), Type::Enum(_)) => true,
            (Type::Set(_), Type::Set(_)) => eq || matches!(op, BinOp::Le | BinOp::Ge),
            (Type::Nil, t) | (t, Type::Nil) => eq && matches!(t, Type::Class(_) | Type::Proc(_) | Type::Array(_) | Type::Nil),
            (Type::Class(_), Type::Class(_)) => eq,
            (Type::Proc(s), Type::Proc(t)) => eq && same_sig(s, t),
            _ => false,
        };
        if !ok {
            return Err(self.mismatch(b.pos, &y.ty, &x.ty));
        }
        if let (Loc::Const(p), Loc::Const(q)) = (&x.loc, &y.loc) {
            let order = match (p, q) {
                (Value::Float(p), Value::Float(q)) => p.partial_cmp(q),
                (Value::Float(p), Value::Int(q)) => p.partial_cmp(&(*q as f64)),
                (Value::Int(p), Value::Float(q)) => (*p as f64).partial_cmp(q),
                (Value::Str(_), _) | (_, Value::Str(_)) => ops::text(p).zip(ops::text(q)).map(|(p, q)| cmp_utf16(&p, &q)),
                (p, q) => ordinal(p).zip(ordinal(q)).map(|(p, q)| p.cmp(&q)),
            };
            if let Some(o) = order {
                return Ok(Compared::Const(match op {
                    BinOp::Eq => o.is_eq(),
                    BinOp::Ne => o.is_ne(),
                    BinOp::Lt => o.is_lt(),
                    BinOp::Le => o.is_le(),
                    BinOp::Gt => o.is_gt(),
                    _ => o.is_ge(),
                }));
            }
        }
        let variant = matches!(*x.ty, Type::Variant) || matches!(*y.ty, Type::Variant);
        let (x, y) = if variant {
            let t: TypeRef = Rc::new(Type::Variant);
            (self.convert(x, &t, pos)?, self.convert(y, &t, pos)?)
        } else {
            (x, y)
        };
        let ra = self.reg(&x, a.pos)?;
        let rb = self.reg(&y, b.pos)?;
        Ok(Compared::Regs(compare_op(op), ra, rb))
    }

    /// Jumps to `target` when the condition `e` is `when`; code falls through otherwise.
    pub(super) fn branch_if(&mut self, e: &Expr, when: bool, target: lumen_vm::ir::Label) -> C<()> {
        let mark = self.mark();
        match &e.kind {
            ExprKind::Unary(UnOp::Not, x) => self.branch_if(x, !when, target)?,
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), a, b) => {
                let is_or = *op == BinOp::Or;
                if is_or == when {
                    self.branch_if(a, when, target)?;
                    self.branch_if(b, when, target)?;
                } else {
                    let skip = self.b().label();
                    self.branch_if(a, !when, skip)?;
                    self.branch_if(b, when, target)?;
                    self.b().bind(skip);
                }
            }
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), a, b) => {
                match self.compare(*op, a, b, e.pos)? {
                    Compared::Const(v) => {
                        if v == when {
                            self.b().jump(target);
                        }
                    }
                    Compared::Regs(cmp, x, y) => {
                        self.at(e.pos);
                        self.b().emit(Op::BranchCompare { op: cmp, lhs: x, rhs: y, when, to: target });
                    }
                }
            }
            _ => {
                let v = self.value(e, None)?;
                let v = self.convert(v, &boolean(), e.pos)?;
                match v.loc {
                    Loc::Const(Value::Bool(b)) => {
                        if b == when {
                            self.b().jump(target);
                        }
                    }
                    _ => {
                        let r = self.reg(&v, e.pos)?;
                        self.at(e.pos);
                        self.b().branch(r, when, target);
                    }
                }
            }
        }
        self.release(mark);
        Ok(())
    }
}

fn compare_op(op: BinOp) -> Compare {
    match op {
        BinOp::Eq => Compare::Eq,
        BinOp::Ne => Compare::Ne,
        BinOp::Lt => Compare::Lt,
        BinOp::Le => Compare::Le,
        BinOp::Gt => Compare::Gt,
        _ => Compare::Ge,
    }
}
/// An operation on two constants; `None` where it must happen when the script runs.
pub(super) fn fold(op: BinOp, a: &Value, b: &Value, ty: &Type) -> Option<Value> {
    Some(match (a, b, ty) {
        (Value::Int(x), Value::Int(y), Type::Int(t)) => {
            let (x, y) = (*x, *y);
            Value::Int(t.wrap(match op {
                BinOp::Add => x.wrapping_add(y),
                BinOp::Sub => x.wrapping_sub(y),
                BinOp::Mul => x.wrapping_mul(y),
                BinOp::Div | BinOp::IntDiv if y != 0 => x.wrapping_div(y),
                BinOp::Mod if y != 0 => x.wrapping_rem(y),
                BinOp::And => x & y,
                BinOp::Or => x | y,
                BinOp::Xor => x ^ y,
                BinOp::Shl => x.wrapping_shl(if is_wide(*t) { y as u32 & 63 } else { y as u32 & 31 }),
                BinOp::Shr if is_wide(*t) => ((x as u64) >> (y as u32 & 63)) as i64,
                BinOp::Shr => ((x as u32) >> (y as u32 & 31)) as i64,
                _ => return None,
            }))
        }
        (_, _, Type::Real(t)) => {
            let num = |v: &Value| match v {
                Value::Int(n) => Some(*n as f64),
                Value::Float(x) => Some(*x),
                _ => None,
            };
            let (x, y) = (num(a)?, num(b)?);
            Value::Float(round_real(
                *t,
                match op {
                    BinOp::Add => x + y,
                    BinOp::Sub => x - y,
                    BinOp::Mul => x * y,
                    BinOp::Div if y != 0.0 => x / y,
                    _ => return None,
                },
            ))
        }
        (_, _, Type::Str) if op == BinOp::Add => Value::Str(crate::value::PStr::concat_n(&[&ops::text(a)?, &ops::text(b)?])),
        (Value::Set(_), Value::Set(_), Type::Set(_)) => {
            let (x, y) = (ops::set_bits(a).ok()?.0, ops::set_bits(b).ok()?.0);
            let f = |x: u64, y: u64| match op {
                BinOp::Add => x | y,
                BinOp::Sub => x & !y,
                _ => x & y,
            };
            ops::new_set(SetBits([f(x[0], y[0]), f(x[1], y[1]), f(x[2], y[2]), f(x[3], y[3])]))
        }
        (Value::Bool(x), Value::Bool(y), Type::Bool) if op == BinOp::Xor => Value::Bool(x != y),
        _ => return None,
    })
}
