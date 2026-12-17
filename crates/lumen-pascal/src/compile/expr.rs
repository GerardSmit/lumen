//! Expressions, variables and calls.

use std::rc::Rc;

use lumen_common::smuggle::cmp_utf16;
use lumen_vm::bytecode::{op::RegType, ArithOp, Label, Op};

use crate::ast::{BinOp, Expr, ExprKind, Ident, ParamMode, Pos, UnOp};
use crate::env::{Builtin, HostProc, Member};
use crate::extops::{self, Bits, Conv};
use crate::obj::SetBits;
use crate::ops;
use crate::types::{same, same_sig, IntTy, RealTy, Sig, Type, TypeRef};
use crate::value::Value;

use super::{default_value, fail, is_class, ordinal, same_ref, Compiler, Slot, Sym, C, DOUBLE};

#[derive(Clone, Debug)]
pub(super) enum Loc {
    Const(Value),
    /// A temporary, or the register of a variable (which is not to be written).
    Reg(u8),
}

#[derive(Clone, Debug)]
pub(super) struct Val {
    pub ty: TypeRef,
    pub loc: Loc,
}

/// Something that can be read and, except for a value, assigned. The registers stay allocated
/// until the caller resets the stack.
#[derive(Clone)]
pub(super) enum Place {
    Slot(Slot),
    /// Array, index from 0.
    Elem(u8, u8),
    Field(u8, u32),
    /// A character of a string variable, index from 1.
    Char(Box<Place>, u8),
    Prop { get: Option<Rc<HostProc>>, set: Option<Rc<HostProc>>, obj: u8, args: Vec<u8>, pos: Pos },
    Value(Loc),
}

type Found = Option<(Place, TypeRef)>;

/// The function a call runs.
enum Callee {
    Slot(Slot),
    Const(Value),
    Reg(u8),
}

/// How a value becomes one of another type.
enum How {
    Same,
    Op(Conv),
    /// Checked to be an instance of the class.
    As(u32),
    No,
}

fn real_conv(r: RealTy) -> Conv {
    match r {
        RealTy::Single => Conv::F32,
        RealTy::Double => Conv::F64,
        RealTy::Currency => Conv::Currency,
    }
}

fn round_real(r: RealTy, x: f64) -> f64 {
    match r {
        RealTy::Single => x as f32 as f64,
        RealTy::Double => x,
        RealTy::Currency => (x * 10000.0).round() / 10000.0,
    }
}

fn is_wide(t: IntTy) -> bool {
    matches!(t, IntTy::I64 | IntTy::U64)
}

fn fits(from: IntTy, to: IntTy) -> bool {
    if is_wide(to) {
        return true;
    }
    let (a, b) = (from.range(), to.range());
    !is_wide(from) && a.0 >= b.0 && a.1 <= b.1
}

fn is_text(t: &Type) -> bool {
    matches!(t, Type::Str | Type::Char)
}

fn int(t: IntTy) -> TypeRef {
    Rc::new(Type::Int(t))
}

fn boolean() -> TypeRef {
    Rc::new(Type::Bool)
}

fn constant(ty: TypeRef, v: Value) -> Val {
    Val { ty, loc: Loc::Const(v) }
}

/// A constant as a value of another type; `None` when the types do not fit.
pub(super) fn convert_const(v: &Value, from: &Type, to: &Type) -> Option<Value> {
    Some(match (v, to) {
        (Value::Int(n), Type::Int(t)) if matches!(from, Type::Int(_)) => Value::Int(t.wrap(*n)),
        (Value::Int(n), Type::Real(r)) if matches!(from, Type::Int(_)) => Value::Float(round_real(*r, *n as f64)),
        (Value::Float(x), Type::Real(r)) => Value::Float(round_real(*r, *x)),
        (Value::Char(c), Type::Str | Type::Variant) => ops::char_string(*c),
        (Value::Str(_), Type::Str) | (Value::Bool(_), Type::Bool) | (Value::Char(_), Type::Char) => v.clone(),
        (Value::Int(_), Type::Enum(_)) if matches!(from, Type::Enum(_)) => v.clone(),
        (Value::Set(_), Type::Set(_)) => v.clone(),
        (Value::Nil, Type::Class(_) | Type::Proc(_) | Type::Array(_) | Type::ConstArray) => Value::Nil,
        (_, Type::Variant) => v.clone(),
        _ if same(from, to) => v.clone(),
        _ => return None,
    })
}

impl<'a> Compiler<'a, '_> {
    // ---- values ---------------------------------------------------------------------------------

    pub(super) fn into(&mut self, v: &Val, dst: u8) {
        match &v.loc {
            Loc::Const(c) => self.load_const(dst, c),
            Loc::Reg(r) => self.mov(dst, *r),
        }
    }

    pub(super) fn reg(&mut self, v: &Val, pos: Pos) -> C<u8> {
        match &v.loc {
            Loc::Reg(r) => Ok(*r),
            Loc::Const(c) => {
                let r = self.alloc(pos)?;
                self.load_const(r, c);
                Ok(r)
            }
        }
    }

    fn how(&self, from: &Type, to: &Type) -> How {
        if same(from, to) {
            return How::Same;
        }
        match (from, to) {
            (Type::Char, Type::Variant) => How::Op(Conv::Str),
            (Type::Proc(_), Type::Variant) => How::No,
            (_, Type::Variant) => How::Same,
            (Type::Int(a), Type::Int(b)) => if fits(*a, *b) { How::Same } else { How::Op(b.conv()) },
            (Type::Int(_), Type::Real(r)) => How::Op(real_conv(*r)),
            (Type::Real(_), Type::Real(RealTy::Double)) => How::Same,
            (Type::Real(_), Type::Real(r)) => How::Op(real_conv(*r)),
            (Type::Char, Type::Str) => How::Op(Conv::Str),
            (Type::Enum(_), Type::Enum(_)) | (Type::Set(_), Type::Set(_)) => How::Same,
            (Type::Nil, Type::Class(_) | Type::Proc(_) | Type::Array(_) | Type::ConstArray) => How::Same,
            (Type::Class(a), Type::Class(b)) if self.rt.env.extends(*a, *b) => How::Same,
            (Type::Array(a) | Type::StaticArray { elem: a, .. }, Type::Array(b)) if same(a, b) => How::Same,
            (Type::Array(a) | Type::StaticArray { elem: a, .. }, Type::ConstArray) if matches!(**a, Type::Variant) => How::Same,
            (Type::ConstArray, Type::Array(b)) if matches!(**b, Type::Variant) => How::Same,
            (Type::Variant, to) => match to {
                Type::Int(t) => How::Op(t.conv()),
                Type::Real(r) => How::Op(real_conv(*r)),
                Type::Bool => How::Op(Conv::Bool),
                Type::Char => How::Op(Conv::CharOf),
                Type::Str => How::Op(Conv::Str),
                Type::Enum(_) => How::Op(Conv::Ord),
                Type::Class(c) => How::As(*c),
                Type::Proc(_) | Type::Nil => How::No,
                _ => How::Same,
            },
            _ => How::No,
        }
    }

    pub(super) fn convert(&mut self, v: Val, to: &TypeRef, pos: Pos) -> C<Val> {
        if same_ref(&v.ty, to) {
            return Ok(v);
        }
        if let Loc::Const(c) = &v.loc {
            if let Some(x) = convert_const(c, &v.ty, to) {
                return Ok(constant(to.clone(), x));
            }
        }
        match self.how(&v.ty, to) {
            How::Same => Ok(Val { ty: to.clone(), loc: v.loc }),
            How::Op(c) => self.conv(v, c, to.clone(), pos),
            How::As(c) => {
                let r = self.reg(&v, pos)?;
                self.class_op(extops::ASCLS, r, c, to.clone(), pos)
            }
            How::No => Err(self.mismatch(pos, &v.ty, to)),
        }
    }

    fn conv(&mut self, v: Val, c: Conv, ty: TypeRef, pos: Pos) -> C<Val> {
        let r = self.reg(&v, pos)?;
        let d = self.alloc(pos)?;
        self.at(pos);
        if matches!(*v.ty, Type::Variant) {
            self.ext(extops::NOTNULL, r, 0, 0);
        }
        self.ext(extops::CONV, d, r, c as u8);
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    fn class_op(&mut self, op: u8, r: u8, class: u32, ty: TypeRef, pos: Pos) -> C<Val> {
        let d = self.alloc(pos)?;
        let name = Value::str(&self.rt.env.classes[class as usize].name.clone());
        let k = self.f().b.konst(name);
        self.at(pos);
        self.ext2(op, d, r, 0, k);
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    /// `e` as a `to` in register `dst`, copied when it is a record or static array.
    pub(super) fn value_into(&mut self, e: &Expr, to: &TypeRef, dst: u8, copy: bool) -> C<()> {
        let mark = self.f().top;
        let v = self.value_at(e, Some(to), Some(dst))?;
        let v = self.convert(v, to, e.pos)?;
        match v.loc {
            Loc::Reg(r) if copy && to.is_copied() => self.ext(extops::COPY, dst, r, 0),
            _ => self.into(&v, dst),
        }
        self.f().top = mark;
        Ok(())
    }

    /// `e` in a register, as a `to`.
    pub(super) fn value_as(&mut self, e: &Expr, to: &TypeRef) -> C<u8> {
        let v = self.value(e, Some(to))?;
        let v = self.convert(v, to, e.pos)?;
        self.reg(&v, e.pos)
    }

    /// `want` is the type the value is used as: it decides what `[..]` and a procedure's name
    /// mean. The result still has its own type.
    pub(super) fn value(&mut self, e: &Expr, want: Option<&TypeRef>) -> C<Val> {
        self.value_at(e, want, None)
    }

    /// `dst`: a register the last instruction of an arithmetic operation may write to.
    fn value_at(&mut self, e: &Expr, want: Option<&TypeRef>, dst: Option<u8>) -> C<Val> {
        let pos = e.pos;
        self.check_stack(pos)?;
        Ok(match &e.kind {
            ExprKind::Int(n) => constant(int(if i32::try_from(*n).is_ok() { IntTy::I32 } else { IntTy::I64 }), Value::Int(*n)),
            ExprKind::Real(x) => constant(Rc::new(DOUBLE), Value::Float(*x)),
            ExprKind::Str(s) => constant(Rc::new(Type::Str), Value::str(s)),
            ExprKind::Char(c) => constant(Rc::new(Type::Char), Value::Char(*c)),
            ExprKind::Nil => constant(Rc::new(Type::Nil), Value::Nil),
            ExprKind::AddrOf(x) => self.proc_value(x)?,
            ExprKind::Unary(op, x) => self.unary(*op, x, pos)?,
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b, pos, dst)?,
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
    fn proc_value(&mut self, e: &Expr) -> C<Val> {
        if let ExprKind::Name(n) = &e.kind {
            match self.lookup(&n.to_ascii_lowercase()) {
                Some(Sym::Proc(sig, slot)) => {
                    let loc = self.load(&Place::Slot(slot), e.pos)?;
                    return Ok(Val { ty: Rc::new(Type::Proc(sig)), loc });
                }
                Some(Sym::Host(h)) => return Ok(constant(Rc::new(Type::Proc(Rc::new(h.sig.clone()))), h.func.clone())),
                _ => {}
            }
        }
        let v = self.read(e)?;
        if matches!(*v.ty, Type::Proc(_)) {
            Ok(v)
        } else {
            fail(e.pos, "'@' needs a procedure")
        }
    }

    fn unary(&mut self, op: UnOp, x: &Expr, pos: Pos) -> C<Val> {
        let mark = self.f().top;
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
            _ => return fail(pos, "Type mismatch"),
        }
        let r = self.reg(&v, pos)?;
        self.f().top = mark;
        let d = self.alloc(pos)?;
        self.at(pos);
        match op {
            UnOp::Neg => {
                self.f().b.abc(Op::Neg, d, r, 0);
            }
            UnOp::Not => self.ext(if matches!(*v.ty, Type::Bool) { extops::NOTB } else { extops::NOT }, d, r, 0),
        }
        self.wrap(&v.ty, d);
        Ok(Val { ty: v.ty, loc: Loc::Reg(d) })
    }

    /// Cuts the result of an operation in `r` to its type.
    fn wrap(&mut self, ty: &Type, r: u8) {
        match ty {
            Type::Int(t) if !is_wide(*t) => self.ext(extops::CONV, r, r, t.conv() as u8),
            Type::Real(t) if *t != RealTy::Double => self.ext(extops::CONV, r, r, real_conv(*t) as u8),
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
                // The first element decides: an enumeration or character makes a set.
                let first = match items.first() {
                    Some((e, _)) => Some(self.type_of(e)?),
                    None => None,
                };
                match first {
                    Some(t) if matches!(*t, Type::Enum(_) | Type::Char | Type::Bool) => Rc::new(Type::Set(t)),
                    Some(t) if items.iter().any(|i| i.1.is_some()) && t.is_ordinal() => Rc::new(Type::Set(int(IntTy::U8))),
                    None => Rc::new(Type::Set(int(IntTy::U8))),
                    _ => Rc::new(Type::Array(Rc::new(Type::Variant))),
                }
            }
        };
        match &*want {
            Type::Set(elem) => self.set_list(items, elem, &want, pos),
            Type::StaticArray { lo, hi, .. } if hi - lo + 1 != items.len() as i64 => {
                fail(pos, format!("{} elements expected, {} found", hi - lo + 1, items.len()))
            }
            Type::Array(elem) | Type::StaticArray { elem, .. } => self.array_list(items, elem, &want, pos),
            _ => self.array_list(items, &Rc::new(Type::Variant), &want, pos),
        }
    }

    fn array_list(&mut self, items: &[(Expr, Option<Expr>)], elem: &TypeRef, ty: &TypeRef, pos: Pos) -> C<Val> {
        if items.len() > 200 {
            return fail(pos, "too many elements");
        }
        let mark = self.f().top;
        let d = self.alloc(pos)?;
        for (e, hi) in items {
            if let Some(h) = hi {
                return fail(h.pos, "a range is not an array element");
            }
            let r = self.alloc(e.pos)?;
            self.value_into(e, elem, r, true)?;
        }
        self.at(pos);
        let make = if matches!(**ty, Type::StaticArray { .. }) { extops::MKSTATIC } else { extops::MKARR };
        self.ext(make, d, d + 1, items.len() as u8);
        self.f().top = mark + 1;
        Ok(Val { ty: ty.clone(), loc: Loc::Reg(d) })
    }

    fn set_list(&mut self, items: &[(Expr, Option<Expr>)], elem: &TypeRef, ty: &TypeRef, pos: Pos) -> C<Val> {
        if items.len() > 100 {
            return fail(pos, "too many elements");
        }
        let mark = self.f().top;
        let d = self.alloc(pos)?;
        let mut bits = SetBits::default();
        let mut all_const = true;
        // Constant elements go into one constant set only when every element is constant.
        let mut vals: Vec<(Val, Val)> = Vec::new();
        for (lo, hi) in items {
            let a = self.member_ordinal(lo, elem)?;
            let b = match hi {
                Some(h) => self.member_ordinal(h, elem)?,
                None => a.clone(),
            };
            if let (Loc::Const(x), Loc::Const(y)) = (&a.loc, &b.loc) {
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
            self.f().top = mark;
            return Ok(constant(ty.clone(), ops::new_set(bits)));
        }
        let first = self.f().top as u8;
        for (a, b) in &vals {
            for v in [a, b] {
                let r = self.alloc(pos)?;
                self.into(v, r);
            }
        }
        self.at(pos);
        self.ext(extops::MKSET, d, first, items.len() as u8);
        self.f().top = mark + 1;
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
    fn to_ordinal(&mut self, v: Val, pos: Pos) -> C<Val> {
        let ty = match &*v.ty {
            Type::Int(_) => return Ok(v),
            Type::Enum(_) => return Ok(Val { ty: int(IntTy::I32), loc: v.loc }),
            Type::Bool | Type::Char | Type::Variant => int(IntTy::I32),
            _ => return fail(pos, "ordinal type expected"),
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
    fn type_of(&mut self, e: &Expr) -> C<TypeRef> {
        let mut probe = super::Func::new("", 0);
        probe.withs = self.f().withs.clone();
        self.funcs.push(probe);
        let v = self.value(e, None);
        self.funcs.pop();
        Ok(v?.ty)
    }

    // ---- operators ------------------------------------------------------------------------------

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, pos: Pos, dst: Option<u8>) -> C<Val> {
        match op {
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let mark = self.f().top;
                return Ok(match self.compare(op, a, b, pos)? {
                    Compared::Const(x) => constant(boolean(), Value::Bool(x)),
                    Compared::Regs(op, x, y) => {
                        self.f().top = mark;
                        let d = self.alloc(pos)?;
                        self.at(pos);
                        self.f().b.abc(op, d, x, y);
                        Val { ty: boolean(), loc: Loc::Reg(d) }
                    }
                });
            }
            BinOp::In => {
                let mark = self.f().top;
                let v = self.value(a, None)?;
                let want = match &*v.ty {
                    Type::Int(_) | Type::Variant => Rc::new(Type::Set(int(IntTy::U8))),
                    _ => Rc::new(Type::Set(v.ty.clone())),
                };
                let x = self.to_ordinal(v, a.pos)?;
                let x = self.reg(&x, a.pos)?;
                let s = self.value(b, Some(&want))?;
                if !matches!(*s.ty, Type::Set(_)) {
                    return fail(b.pos, "'in' needs a set");
                }
                let s = self.reg(&s, b.pos)?;
                self.f().top = mark;
                let d = self.alloc(pos)?;
                self.at(pos);
                self.ext(extops::IN, d, x, s);
                return Ok(Val { ty: boolean(), loc: Loc::Reg(d) });
            }
            BinOp::Is | BinOp::As => {
                let v = self.value(a, None)?;
                let Some(t) = self.type_arg(b) else { return fail(b.pos, "class expected") };
                let Type::Class(c) = *t else { return fail(b.pos, "class expected") };
                if !matches!(*v.ty, Type::Class(_) | Type::Variant) {
                    return fail(a.pos, "object expected");
                }
                let r = self.reg(&v, a.pos)?;
                return if op == BinOp::Is {
                    self.class_op(extops::ISCLS, r, c, boolean(), pos)
                } else {
                    self.class_op(extops::ASCLS, r, c, t, pos)
                };
            }
            _ => {}
        }
        let mark = self.f().top;
        let x = self.value(a, None)?;
        if matches!(op, BinOp::And | BinOp::Or) && matches!(*x.ty, Type::Bool) {
            return self.short_circuit(op, x, b, pos, mark);
        }
        let y = self.value(b, Some(&x.ty))?;
        self.arith(op, x, y, pos, mark, dst)
    }

    fn short_circuit(&mut self, op: BinOp, x: Val, b: &Expr, pos: Pos, mark: usize) -> C<Val> {
        let bool_ty = boolean();
        if let Loc::Const(Value::Bool(v)) = x.loc {
            if v == (op == BinOp::Or) {
                return Ok(x);
            }
            let y = self.value(b, None)?;
            return self.convert(y, &bool_ty, b.pos);
        }
        // `x` may already be the register at `mark`.
        self.f().top = mark;
        let d = self.alloc(pos)?;
        self.into(&x, d);
        let end = self.f().b.jump(if op == BinOp::And { Op::JumpIfNot } else { Op::JumpIf }, d);
        self.value_into(b, &bool_ty, d, false)?;
        self.land(end, pos)?;
        Ok(Val { ty: bool_ty, loc: Loc::Reg(d) })
    }

    fn arith(&mut self, op: BinOp, x: Val, y: Val, pos: Pos, mark: usize, dst: Option<u8>) -> C<Val> {
        let bad = |c: &Self| fail(pos, format!("Type mismatch: {} and {}", c.rt.env.type_name(&x.ty), c.rt.env.type_name(&y.ty)));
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
                if matches!(a, Type::Real(_)) { x.ty.clone() } else { y.ty.clone() }
            }
            (Type::Bool, Type::Bool) if op == BinOp::Xor => x.ty.clone(),
            _ => return bad(self),
        };
        if let (Loc::Const(a), Loc::Const(b)) = (&x.loc, &y.loc) {
            if let Some(v) = fold(op, a, b, &ty) {
                self.f().top = mark;
                return Ok(constant(ty, v));
            }
        }
        // A Char in a Variant operation is a string.
        let variant: TypeRef = Rc::new(Type::Variant);
        let double: TypeRef = Rc::new(DOUBLE);
        let (x, y) = match &*ty {
            Type::Variant => (self.convert(x, &variant, pos)?, self.convert(y, &variant, pos)?),
            Type::Real(_) => (self.convert(x, &double, pos)?, self.convert(y, &double, pos)?),
            _ => (x, y),
        };
        let mut ra = self.reg(&x, pos)?;
        let mut rb = self.reg(&y, pos)?;
        if let (BinOp::Shl | BinOp::Shr, Type::Int(t)) = (op, &*ty) {
            if !is_wide(*t) {
                // Narrow operands shift as 32-bit values do: the count modulo 32, without the sign.
                let mask = self.alloc(pos)?;
                self.load_const(mask, &Value::Int(31));
                let n = self.alloc(pos)?;
                self.ext2(extops::BITS, n, rb, mask, Bits::And as u32);
                rb = n;
                if op == BinOp::Shr {
                    let u = self.alloc(pos)?;
                    self.ext(extops::CONV, u, ra, Conv::U32 as u8);
                    ra = u;
                }
            }
        }
        self.f().top = mark;
        let d = match dst {
            Some(d) if matches!(*ty, Type::Int(_) | Type::Real(_)) => d,
            _ => self.alloc(pos)?,
        };
        self.at(pos);
        let bits = match op {
            BinOp::And => Some(Bits::And),
            BinOp::Or => Some(Bits::Or),
            BinOp::Xor => Some(Bits::Xor),
            BinOp::Shl => Some(Bits::Shl),
            BinOp::Shr => Some(Bits::Shr),
            _ => None,
        };
        if let Some(k) = bits {
            let bit_op = if matches!(*ty, Type::Bool) { extops::BOOLBITS } else { extops::BITS };
            self.ext2(bit_op, d, ra, rb, k as u32);
            if !matches!(k, Bits::And) {
                self.wrap(&ty, d);
            }
            return Ok(Val { ty, loc: Loc::Reg(d) });
        }
        if matches!(*ty, Type::Set(_)) {
            let which = match op {
                BinOp::Add => 0,
                BinOp::Sub => 1,
                _ => 2,
            };
            self.ext2(extops::SETOP, d, ra, rb, which);
            return Ok(Val { ty, loc: Loc::Reg(d) });
        }
        let (plain, kind) = match op {
            BinOp::Add => (Op::Add, ArithOp::Add),
            BinOp::Sub => (Op::Sub, ArithOp::Sub),
            BinOp::Mul => (Op::Mul, ArithOp::Mul),
            BinOp::Mod => (Op::Mod, ArithOp::Mod),
            _ => (Op::Div, ArithOp::Div),
        };
        let typed = match &*ty {
            Type::Int(_) => RegType::I64.binary(kind, RegType::I64),
            Type::Real(_) => RegType::F64.binary(kind, RegType::F64),
            _ => None,
        };
        self.f().b.abc(typed.unwrap_or(plain), d, ra, rb);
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
        let op = match op {
            BinOp::Eq => Op::Eq,
            BinOp::Ne => Op::Ne,
            BinOp::Lt => Op::Lt,
            BinOp::Le => Op::Le,
            BinOp::Gt => Op::Gt,
            _ => Op::Ge,
        };
        Ok(Compared::Regs(op, ra, rb))
    }

    /// Jumps taken when the condition `e` is `sense`; code falls through otherwise.
    pub(super) fn cond(&mut self, e: &Expr, sense: bool) -> C<Vec<Label>> {
        let mark = self.f().top;
        let out = match &e.kind {
            ExprKind::Unary(UnOp::Not, x) => self.cond(x, !sense)?,
            ExprKind::Binary(op @ (BinOp::And | BinOp::Or), a, b) => {
                // `a and b` is false, and `a or b` true, as soon as `a` is.
                if (*op == BinOp::Or) == sense {
                    let mut l = self.cond(a, sense)?;
                    l.extend(self.cond(b, sense)?);
                    l
                } else {
                    let skip = self.cond(a, !sense)?;
                    let l = self.cond(b, sense)?;
                    for s in skip {
                        self.land(s, e.pos)?;
                    }
                    l
                }
            }
            ExprKind::Binary(op @ (BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge), a, b) => {
                match self.compare(*op, a, b, e.pos)? {
                    Compared::Const(v) => self.always(v == sense),
                    Compared::Regs(op, x, y) => {
                        let j = match op {
                            Op::Eq => Op::JumpIfEq,
                            Op::Ne => Op::JumpIfNe,
                            Op::Lt => Op::JumpIfLt,
                            Op::Le => Op::JumpIfLe,
                            Op::Gt => Op::JumpIfGt,
                            _ => Op::JumpIfGe,
                        };
                        self.at(e.pos);
                        vec![self.f().b.cmp_jump(j, x, y, !sense)]
                    }
                }
            }
            _ => {
                let t = boolean();
                let v = self.value(e, None)?;
                let v = self.convert(v, &t, e.pos)?;
                match v.loc {
                    Loc::Const(Value::Bool(b)) => self.always(b == sense),
                    _ => {
                        let r = self.reg(&v, e.pos)?;
                        vec![self.f().b.jump(if sense { Op::JumpIf } else { Op::JumpIfNot }, r)]
                    }
                }
            }
        };
        self.f().top = mark;
        Ok(out)
    }

    fn always(&mut self, jump: bool) -> Vec<Label> {
        if jump {
            vec![self.f().b.jump_far()]
        } else {
            Vec::new()
        }
    }

    // ---- places ---------------------------------------------------------------------------------

    pub(super) fn load(&mut self, p: &Place, pos: Pos) -> C<Loc> {
        match p {
            Place::Slot(Slot::Plain(r)) => Ok(Loc::Reg(*r)),
            Place::Value(l) => Ok(l.clone()),
            p => {
                let d = self.alloc(pos)?;
                self.load_into(p, d, pos)?;
                Ok(Loc::Reg(d))
            }
        }
    }

    pub(super) fn load_into(&mut self, p: &Place, d: u8, pos: Pos) -> C<()> {
        self.at(pos);
        match p {
            Place::Slot(s) => match *s {
                Slot::Plain(r) => self.mov(d, r),
                Slot::Cell(r) => {
                    self.f().b.abc(Op::GetCell, d, r, 0);
                }
                Slot::Ref(r) => self.ext(extops::REFGET, d, r, 0),
                Slot::UpCell(i) => {
                    self.f().b.abc(Op::GetUpvalCell, d, i, 0);
                }
                Slot::UpRef(i) => {
                    self.f().b.abc(Op::GetUpval, d, i, 0);
                    self.ext(extops::REFGET, d, d, 0);
                }
                Slot::Global(g) => self.ext2(extops::LDGLOB, d, 0, 0, g),
            },
            Place::Elem(a, i) => {
                self.f().b.abc(Op::GetIndex, d, *a, *i);
            }
            Place::Field(r, i) => self.ext2(extops::FIELD, d, *r, 0, *i),
            Place::Char(base, i) => {
                let mark = self.f().top;
                let loc = self.load(base, pos)?;
                let s = match loc {
                    Loc::Reg(r) => r,
                    Loc::Const(c) => {
                        let r = self.alloc(pos)?;
                        self.load_const(r, &c);
                        r
                    }
                };
                self.ext(extops::STRGET, d, s, *i);
                self.f().top = mark;
            }
            Place::Prop { get, obj, args, pos, .. } => {
                let Some(get) = get else { return fail(*pos, "the property cannot be read") };
                let mark = self.f().top;
                let base = self.alloc(*pos)?;
                self.load_const(base, &get.func);
                self.prop_args(*obj, args, *pos)?;
                self.at(*pos);
                self.f().b.abc(Op::Call, base, args.len() as u8 + 2, 2);
                self.mov(d, base);
                self.f().top = mark;
            }
            Place::Value(l) => match l {
                Loc::Const(c) => self.load_const(d, c),
                Loc::Reg(r) => self.mov(d, *r),
            },
        }
        Ok(())
    }

    fn prop_args(&mut self, obj: u8, args: &[u8], pos: Pos) -> C<()> {
        for r in std::iter::once(&obj).chain(args) {
            let a = self.alloc(pos)?;
            self.mov(a, *r);
        }
        Ok(())
    }

    /// `p = R(v)`; the value already has the place's type.
    pub(super) fn store(&mut self, p: &Place, v: u8, pos: Pos) -> C<()> {
        self.at(pos);
        match p {
            Place::Slot(s) => match *s {
                Slot::Plain(r) => self.mov(r, v),
                Slot::Cell(r) => {
                    self.f().b.abc(Op::SetCell, r, v, 0);
                }
                Slot::Ref(r) => self.ext(extops::REFSET, r, v, 0),
                Slot::UpCell(i) => {
                    self.f().b.abc(Op::SetUpvalCell, v, i, 0);
                }
                Slot::UpRef(i) => {
                    let mark = self.f().top;
                    let t = self.alloc(pos)?;
                    self.f().b.abc(Op::GetUpval, t, i, 0);
                    self.ext(extops::REFSET, t, v, 0);
                    self.f().top = mark;
                }
                Slot::Global(g) => self.ext2(extops::STGLOB, v, 0, 0, g),
            },
            Place::Elem(a, i) => {
                self.f().b.abc(Op::SetIndex, v, *a, *i);
            }
            Place::Field(r, i) => self.ext2(extops::SETFIELD, v, *r, 0, *i),
            Place::Char(base, i) => {
                let mark = self.f().top;
                let t = self.alloc(pos)?;
                self.load_into(base, t, pos)?;
                self.at(pos);
                self.ext(extops::STRSET, t, *i, v);
                self.store(base, t, pos)?;
                self.f().top = mark;
            }
            Place::Prop { set, obj, args, pos, .. } => {
                let Some(set) = set else { return fail(*pos, "the property is read-only") };
                let mark = self.f().top;
                let base = self.alloc(*pos)?;
                self.load_const(base, &set.func);
                self.prop_args(*obj, args, *pos)?;
                let a = self.alloc(*pos)?;
                self.mov(a, v);
                self.at(*pos);
                self.f().b.abc(Op::Call, base, args.len() as u8 + 3, 1);
                self.f().top = mark;
            }
            Place::Value(_) => return fail(pos, "variable expected"),
        }
        Ok(())
    }

    /// The type an assigned value needs (a property may be written with another type than it is
    /// read with).
    pub(super) fn store_type(&self, p: &Place, ty: &TypeRef) -> TypeRef {
        match p {
            Place::Prop { set: Some(s), .. } => s.sig.params.last().and_then(|p| p.ty.clone()).unwrap_or_else(|| ty.clone()),
            _ => ty.clone(),
        }
    }

    pub(super) fn place(&mut self, e: &Expr) -> C<(Place, TypeRef)> {
        match self.designator(e, false)? {
            Some(x) => Ok(x),
            None => fail(e.pos, "a procedure has no value"),
        }
    }

    /// `stmt`: the expression is a statement, so a procedure variable is called.
    pub(super) fn designator(&mut self, e: &Expr, stmt: bool) -> C<Found> {
        let pos = e.pos;
        self.check_stack(pos)?;
        match &e.kind {
            ExprKind::Name(n) => self.name(n, pos, None, None, stmt),
            ExprKind::Field(obj, m) => self.member_of(obj, m, None, None, stmt),
            ExprKind::Call(f, args) => match &f.kind {
                ExprKind::Name(n) => self.name(n, f.pos, Some(args), None, stmt),
                ExprKind::Field(obj, m) => self.member_of(obj, m, Some(args), None, stmt),
                _ => {
                    let (p, t) = self.place(f)?;
                    self.call_place(&p, &t, args, pos)
                }
            },
            ExprKind::Index(x, idx) => match &x.kind {
                ExprKind::Name(n) => self.name(n, x.pos, None, Some(idx), false),
                ExprKind::Field(obj, m) => self.member_of(obj, m, None, Some(idx), false),
                _ => {
                    let (p, t) = self.place(x)?;
                    self.index(p, t, idx).map(Some)
                }
            },
            ExprKind::Deref(_) => fail(pos, "pointers are not supported"),
            _ => {
                let v = self.value(e, None)?;
                Ok(Some((Place::Value(v.loc), v.ty)))
            }
        }
    }

    /// What follows a variable or result: a call of the procedure it holds, or indices.
    fn then(&mut self, found: Found, args: Option<&[Expr]>, idx: Option<&[Expr]>, pos: Pos, stmt: bool) -> C<Found> {
        match (args, idx) {
            (Some(a), _) => match found {
                Some((p, t)) => self.call_place(&p, &t, a, pos),
                None => fail(pos, "a procedure has no value"),
            },
            (None, Some(i)) => match found {
                Some((p, t)) => self.index(p, t, i).map(Some),
                None => fail(pos, "a procedure has no value"),
            },
            (None, None) => match &found {
                Some((p, t)) if stmt && matches!(**t, Type::Proc(_)) => {
                    let (p, t) = (p.clone(), t.clone());
                    self.call_place(&p, &t, &[], pos)
                }
                _ => Ok(found),
            },
        }
    }

    fn call_place(&mut self, p: &Place, t: &TypeRef, args: &[Expr], pos: Pos) -> C<Found> {
        let Type::Proc(sig) = &**t else { return fail(pos, "this is not a procedure") };
        let callee = match p {
            Place::Slot(s) => Callee::Slot(*s),
            p => match self.load(p, pos)? {
                Loc::Const(c) => Callee::Const(c),
                Loc::Reg(r) => Callee::Reg(r),
            },
        };
        self.call(callee, None, sig, false, args, pos)
    }

    fn name(&mut self, n: &str, pos: Pos, args: Option<&[Expr]>, idx: Option<&[Expr]>, stmt: bool) -> C<Found> {
        let key = n.to_ascii_lowercase();
        for i in (0..self.f().withs.len()).rev() {
            let (r, t) = self.f().withs[i].clone();
            let known = match &*t {
                Type::Record(rec) => rec.field(n).is_some(),
                Type::Class(c) => self.rt.env.member(*c, &key).is_some(),
                _ => false,
            };
            if known {
                return self.member(r, &t, n, pos, args, idx, stmt);
            }
        }
        match self.lookup(&key) {
            Some(Sym::Type(t)) => match args {
                Some([x]) => {
                    let v = self.cast(&t, x, pos)?;
                    self.then(Some((Place::Value(v.loc), v.ty)), None, idx, pos, stmt)
                }
                _ => fail(pos, format!("'{n}' is a type")),
            },
            Some(Sym::Const(t, v)) => self.then(Some((Place::Value(Loc::Const(v)), t)), args, idx, pos, stmt),
            Some(Sym::Var(t, s)) => self.then(Some((Place::Slot(s), t)), args, idx, pos, stmt),
            Some(Sym::Proc(sig, s)) => {
                let r = self.call(Callee::Slot(s), None, &sig, false, args.unwrap_or(&[]), pos)?;
                self.then(r, None, idx, pos, false)
            }
            Some(Sym::Host(p)) => {
                let r = self.host_call(&key, &p, args.unwrap_or(&[]), pos)?;
                self.then(r, None, idx, pos, false)
            }
            Some(Sym::Builtin(b)) => {
                let r = self.builtin(b, n, args.unwrap_or(&[]), pos)?;
                self.then(r, None, idx, pos, false)
            }
            None => fail(pos, format!("Unknown identifier '{n}'")),
        }
    }

    /// A host function; `Abs`, `Max` and `Min` keep integers integers.
    fn host_call(&mut self, key: &str, p: &Rc<HostProc>, args: &[Expr], pos: Pos) -> C<Found> {
        if key == "random" && args.len() == 1 {
            if let Some(crate::env::Symbol::Proc(q)) = self.rt.env.symbols.get("!randomint") {
                let q = q.clone();
                return self.call(Callee::Const(q.func.clone()), None, &q.sig, false, args, pos);
            }
        }
        let special = match key {
            "abs" if args.len() == 1 => "!absint",
            "max" if args.len() == 2 => "!maxint",
            "min" if args.len() == 2 => "!minint",
            _ => return self.call(Callee::Const(p.func.clone()), None, &p.sig, p.varargs, args, pos),
        };
        let Some(crate::env::Symbol::Proc(q)) = self.rt.env.symbols.get(special) else {
            return self.call(Callee::Const(p.func.clone()), None, &p.sig, p.varargs, args, pos);
        };
        let q = q.clone();
        // The arguments' types choose the function, so it is loaded after them.
        let mark = self.f().top;
        let base = self.alloc(pos)?;
        let mut types = Vec::with_capacity(args.len());
        for a in args {
            let d = self.alloc(a.pos)?;
            let v = self.value(a, None)?;
            self.into(&v, d);
            self.f().top = d as usize + 1;
            types.push(v.ty);
        }
        let p = if types.iter().all(|t| matches!(**t, Type::Int(_))) { &q } else { p };
        for (i, (a, (t, want))) in args.iter().zip(types.into_iter().zip(&p.sig.params)).enumerate() {
            let d = base + 1 + i as u8;
            let want = want.ty.clone().unwrap_or_else(|| Rc::new(Type::Variant));
            let v = self.convert(Val { ty: t, loc: Loc::Reg(d) }, &want, a.pos)?;
            self.into(&v, d);
        }
        self.load_const(base, &p.func);
        self.at(pos);
        self.f().b.abc(Op::Call, base, args.len() as u8 + 1, 2);
        self.f().top = mark;
        let d = self.alloc(pos)?;
        self.mov(d, base);
        let ty = p.sig.ret.clone().unwrap_or_else(|| Rc::new(Type::Variant));
        Ok(Some((Place::Value(Loc::Reg(d)), ty)))
    }

    fn type_arg(&mut self, e: &Expr) -> Option<TypeRef> {
        match &e.kind {
            ExprKind::Name(n) => match self.lookup(&n.to_ascii_lowercase()) {
                Some(Sym::Type(t)) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }

    fn member_of(&mut self, obj: &Expr, m: &Ident, args: Option<&[Expr]>, idx: Option<&[Expr]>, stmt: bool) -> C<Found> {
        if let Some(t) = self.type_arg(obj) {
            let Type::Class(c) = *t else { return fail(obj.pos, "class expected") };
            return match self.rt.env.member(c, &m.name) {
                Some(Member::Static(p)) => {
                    let p = p.clone();
                    let r = self.call(Callee::Const(p.func.clone()), None, &p.sig, p.varargs, args.unwrap_or(&[]), m.pos)?;
                    self.then(r, None, idx, m.pos, false)
                }
                Some(Member::Const(t, v)) => {
                    let found = Some((Place::Value(Loc::Const(v.clone())), t.clone()));
                    self.then(found, args, idx, m.pos, stmt)
                }
                Some(_) => fail(m.pos, format!("'{}' needs an object", m.name)),
                None => fail(m.pos, format!("Unknown identifier '{}'", m.name)),
            };
        }
        let (p, t) = self.place(obj)?;
        let loc = self.load(&p, obj.pos)?;
        let r = self.reg(&Val { ty: t.clone(), loc }, obj.pos)?;
        self.member(r, &t, &m.name, m.pos, args, idx, stmt)
    }

    /// Member `m` of the record or object in register `r`.
    #[allow(clippy::too_many_arguments)]
    fn member(&mut self, r: u8, t: &TypeRef, m: &str, pos: Pos, args: Option<&[Expr]>, idx: Option<&[Expr]>, stmt: bool) -> C<Found> {
        let unknown = || fail(pos, format!("Unknown identifier '{m}'"));
        let c = match &**t {
            Type::Record(rec) => {
                let Some((i, ft)) = rec.field(m) else { return unknown() };
                return self.then(Some((Place::Field(r, i as u32), ft.clone())), args, idx, pos, stmt);
            }
            Type::Class(c) => *c,
            Type::Variant => return fail(pos, "calling a Variant is not supported; convert it to its class first"),
            _ => return fail(pos, "record or object expected"),
        };
        match self.rt.env.member(c, m) {
            Some(Member::Method(p)) => {
                let p = p.clone();
                let x = self.call(Callee::Const(p.func.clone()), Some(r), &p.sig, p.varargs, args.unwrap_or(&[]), pos)?;
                self.then(x, None, idx, pos, false)
            }
            Some(Member::Static(p)) => {
                let p = p.clone();
                let x = self.call(Callee::Const(p.func.clone()), None, &p.sig, p.varargs, args.unwrap_or(&[]), pos)?;
                self.then(x, None, idx, pos, false)
            }
            Some(Member::Const(t, v)) => {
                let found = Some((Place::Value(Loc::Const(v.clone())), t.clone()));
                self.then(found, args, idx, pos, stmt)
            }
            Some(Member::Property(p)) => {
                let (get, set, n) = (p.get.clone(), p.set.clone(), p.indices());
                let ty = p.ty().unwrap_or_else(|| Rc::new(Type::Variant));
                if n == 0 {
                    let found = Some((Place::Prop { get, set, obj: r, args: Vec::new(), pos }, ty));
                    return self.then(found, args, idx, pos, stmt);
                }
                let Some(i) = idx else { return fail(pos, format!("'{m}' needs an index")) };
                self.indexed(r, get, set, ty, i, n, pos)
            }
            // Objects are freed when nothing refers to them any more.
            None if m.eq_ignore_ascii_case("free") && args.is_none_or(|a| a.is_empty()) => Ok(None),
            None => unknown(),
        }
    }

    /// An indexed property, with the first `n` of `idx` as its indices.
    #[allow(clippy::too_many_arguments)]
    fn indexed(
        &mut self,
        obj: u8,
        get: Option<Rc<HostProc>>,
        set: Option<Rc<HostProc>>,
        ty: TypeRef,
        idx: &[Expr],
        n: usize,
        pos: Pos,
    ) -> C<Found> {
        if idx.len() < n {
            return fail(pos, format!("{n} indices expected"));
        }
        let types: Vec<TypeRef> = match get.as_ref().or(set.as_ref()) {
            Some(p) => p.sig.params.iter().take(n).map(|p| p.ty.clone().unwrap_or_else(|| Rc::new(Type::Variant))).collect(),
            None => Vec::new(),
        };
        let mut args = Vec::with_capacity(n);
        for (e, t) in idx.iter().zip(&types) {
            args.push(self.value_as(e, t)?);
        }
        let p = Place::Prop { get, set, obj, args, pos };
        if idx.len() > n {
            self.index(p, ty, &idx[n..]).map(Some)
        } else {
            Ok(Some((p, ty)))
        }
    }

    fn index(&mut self, p: Place, t: TypeRef, idx: &[Expr]) -> C<(Place, TypeRef)> {
        let Some((e, rest)) = idx.split_first() else { return Ok((p, t)) };
        let (p, t) = match &*t {
            Type::Str => {
                let i = self.value_as(e, &int(IntTy::I64))?;
                (Place::Char(Box::new(p), i), Rc::new(Type::Char))
            }
            Type::Array(_) | Type::ConstArray | Type::Variant | Type::StaticArray { .. } => {
                let loc = self.load(&p, e.pos)?;
                let arr = self.reg(&Val { ty: t.clone(), loc }, e.pos)?;
                let i = self.value(e, None)?;
                let i = self.to_ordinal(i, e.pos)?;
                let (lo, elem) = match &*t {
                    Type::StaticArray { lo, hi, elem } => {
                        if let Loc::Const(Value::Int(n)) = i.loc {
                            if n < *lo || n > *hi {
                                return fail(e.pos, "index out of range");
                            }
                        }
                        (*lo, elem.clone())
                    }
                    Type::Array(elem) => (0, elem.clone()),
                    _ => (0, Rc::new(Type::Variant)),
                };
                let i = match i.loc {
                    Loc::Const(Value::Int(n)) => constant(i.ty, Value::Int(n.wrapping_sub(lo))),
                    _ if lo != 0 => {
                        let r = self.reg(&i, e.pos)?;
                        let k = self.alloc(e.pos)?;
                        self.load_const(k, &Value::Int(lo));
                        self.f().b.abc(Op::SubI64, k, r, k);
                        Val { ty: i.ty, loc: Loc::Reg(k) }
                    }
                    _ => i,
                };
                let i = self.reg(&i, e.pos)?;
                (Place::Elem(arr, i), elem)
            }
            Type::Class(c) => {
                let Some(d) = self.rt.env.default_property(*c) else {
                    return fail(e.pos, "this class has no default property");
                };
                let (get, set, n) = (d.get.clone(), d.set.clone(), d.indices());
                let ty = d.ty().unwrap_or_else(|| Rc::new(Type::Variant));
                let loc = self.load(&p, e.pos)?;
                let obj = self.reg(&Val { ty: t.clone(), loc }, e.pos)?;
                let Some(found) = self.indexed(obj, get, set, ty, idx, n.max(1), e.pos)? else {
                    return fail(e.pos, "this class has no default property");
                };
                return Ok(found);
            }
            _ => return fail(e.pos, "array or string expected"),
        };
        self.index(p, t, rest)
    }

    // ---- calls ----------------------------------------------------------------------------------

    fn call(&mut self, f: Callee, recv: Option<u8>, sig: &Sig, varargs: bool, args: &[Expr], pos: Pos) -> C<Found> {
        let needed = sig.params.iter().filter(|p| !p.optional).count();
        if args.len() < needed || (args.len() > sig.params.len() && !varargs) {
            return fail(pos, format!("Invalid number of parameters: {} expected, {} found", sig.params.len(), args.len()));
        }
        let mark = self.f().top;
        // A variable in a plain register travels in a cell and comes back after the call.
        let mut travelling: Vec<(u8, u8)> = Vec::new();
        for (p, a) in sig.params.iter().zip(args) {
            if let (true, ExprKind::Name(n)) = (p.by_ref(), &a.kind) {
                if let Some(Sym::Var(_, Slot::Plain(r))) = self.lookup(&n.to_ascii_lowercase()) {
                    if !travelling.iter().any(|t| t.0 == r) {
                        let cell = self.alloc(a.pos)?;
                        self.f().b.abc(Op::NewCell, cell, r, 0);
                        travelling.push((r, cell));
                    }
                }
            }
        }
        let base = self.alloc(pos)?;
        match f {
            Callee::Slot(s) => self.load_into(&Place::Slot(s), base, pos)?,
            Callee::Const(c) => self.load_const(base, &c),
            Callee::Reg(r) => self.mov(base, r),
        }
        if let Some(r) = recv {
            let d = self.alloc(pos)?;
            self.mov(d, r);
        }
        let variant: TypeRef = Rc::new(Type::Variant);
        for (i, a) in args.iter().enumerate() {
            let d = self.alloc(a.pos)?;
            match sig.params.get(i) {
                Some(p) if p.by_ref() => self.reference(a, p.ty.as_ref(), d, &travelling)?,
                Some(p) => {
                    let t = p.ty.as_ref().unwrap_or(&variant);
                    self.value_into(a, t, d, p.mode == ParamMode::Value)?;
                }
                None => self.value_into(a, &variant, d, false)?,
            }
            self.f().top = d as usize + 1;
        }
        self.at(pos);
        let n = self.f().top as u8 - base;
        self.f().b.abc(Op::Call, base, n, if sig.ret.is_some() { 2 } else { 1 });
        for (r, cell) in &travelling {
            self.f().b.abc(Op::GetCell, *r, *cell, 0);
        }
        self.f().top = mark;
        Ok(match &sig.ret {
            None => None,
            Some(t) => {
                let d = self.alloc(pos)?;
                self.mov(d, base);
                Some((Place::Value(Loc::Reg(d)), t.clone()))
            }
        })
    }

    /// The cell or reference a `var` parameter receives.
    fn reference(&mut self, a: &Expr, want: Option<&TypeRef>, d: u8, travelling: &[(u8, u8)]) -> C<()> {
        let (p, t) = self.place(a)?;
        if let Some(w) = want {
            if !same_ref(&t, w) {
                return Err(self.mismatch(a.pos, &t, w));
            }
        }
        self.at(a.pos);
        match p {
            Place::Slot(s) => match s {
                Slot::Plain(r) => match travelling.iter().find(|t| t.0 == r) {
                    Some((_, cell)) => self.mov(d, *cell),
                    None => return fail(a.pos, "variable expected"),
                },
                Slot::Cell(r) | Slot::Ref(r) => self.mov(d, r),
                Slot::UpCell(i) | Slot::UpRef(i) => {
                    self.f().b.abc(Op::GetUpval, d, i, 0);
                }
                Slot::Global(g) => self.ext2(extops::REFGLOB, d, 0, 0, g),
            },
            Place::Elem(arr, i) => self.ext(extops::REFEL, d, arr, i),
            Place::Field(r, i) => self.ext2(extops::REFFLD, d, r, 0, i),
            Place::Char(..) | Place::Prop { .. } | Place::Value(_) => return fail(a.pos, "variable expected"),
        }
        Ok(())
    }

    fn cast(&mut self, t: &TypeRef, x: &Expr, pos: Pos) -> C<Val> {
        let v = self.value(x, Some(t))?;
        if !matches!(self.how(&v.ty, t), How::No) {
            return self.convert(v, t, pos);
        }
        match (&*v.ty, &**t) {
            (f, Type::Int(k)) if f.is_ordinal() => {
                let k = *k;
                let v = self.to_ordinal(v, pos)?;
                self.convert(v, &int(k), pos)
            }
            (f, Type::Enum(_)) if f.is_ordinal() => {
                let v = self.to_ordinal(v, pos)?;
                Ok(Val { ty: t.clone(), loc: v.loc })
            }
            (f, Type::Char | Type::Bool) if f.is_ordinal() => {
                let v = self.to_ordinal(v, pos)?;
                if let Loc::Const(Value::Int(n)) = v.loc {
                    let c = if matches!(**t, Type::Char) { Value::Char(n as u16) } else { Value::Bool(n != 0) };
                    return Ok(constant(t.clone(), c));
                }
                self.conv(v, if matches!(**t, Type::Char) { Conv::Char } else { Conv::Bool }, t.clone(), pos)
            }
            (Type::Class(_), Type::Class(c)) => {
                let c = *c;
                let r = self.reg(&v, pos)?;
                self.class_op(extops::ASCLS, r, c, t.clone(), pos)
            }
            _ => Err(self.mismatch(pos, &v.ty, t)),
        }
    }

    // ---- compiler-expanded functions ------------------------------------------------------------

    fn builtin(&mut self, b: Builtin, name: &str, args: &[Expr], pos: Pos) -> C<Found> {
        let (min, max) = match b {
            Builtin::Break | Builtin::Continue => (0, 0),
            Builtin::SetLength | Builtin::Include | Builtin::Exclude => (2, 2),
            Builtin::Inc | Builtin::Dec => (1, 2),
            Builtin::Copy => (1, 3),
            _ => (1, 1),
        };
        if args.len() < min || args.len() > max {
            return fail(pos, format!("Invalid number of parameters for '{name}'"));
        }
        let val = |v: Val| Ok(Some((Place::Value(v.loc), v.ty)));
        let i32_ty = int(IntTy::I32);
        match b {
            Builtin::Break | Builtin::Continue => {
                self.leave_loop(b == Builtin::Break, pos)?;
                Ok(None)
            }
            Builtin::Length => {
                let v = self.value(&args[0], None)?;
                match (&*v.ty, &v.loc) {
                    (Type::StaticArray { lo, hi, .. }, _) => return val(constant(i32_ty, Value::Int(hi - lo + 1))),
                    (Type::Str, Loc::Const(Value::Str(s))) => return val(constant(i32_ty, Value::Int(ops::str_len(s.as_str()) as i64))),
                    (Type::Char, _) => return val(constant(i32_ty, Value::Int(1))),
                    (Type::Str | Type::Array(_) | Type::ConstArray | Type::Variant, _) => {}
                    _ => return fail(args[0].pos, "array or string expected"),
                }
                let r = self.reg(&v, pos)?;
                let d = self.alloc(pos)?;
                self.at(pos);
                self.ext(extops::LENGTH, d, r, 0);
                val(Val { ty: i32_ty, loc: Loc::Reg(d) })
            }
            Builtin::SetLength => {
                let mark = self.f().top;
                let (p, t) = self.place(&args[0])?;
                let fill = match &*t {
                    Type::Array(e) => default_value(e),
                    Type::Str => Value::Nil,
                    _ => return fail(args[0].pos, "dynamic array or string expected"),
                };
                let n = self.value_as(&args[1], &int(IntTy::I64))?;
                let k = self.alloc(pos)?;
                self.load_const(k, &fill);
                let set_len = if matches!(*t, Type::Str) { extops::SETSTRLEN } else { extops::SETLEN };
                if let Place::Slot(Slot::Plain(r)) = p {
                    self.at(pos);
                    self.ext(set_len, r, n, k);
                } else {
                    let a = self.alloc(pos)?;
                    self.load_into(&p, a, pos)?;
                    if matches!(*t, Type::Array(_)) {
                        // With the variable empty, the array is grown in place instead of copied.
                        let nil = self.alloc(pos)?;
                        self.load_const(nil, &Value::Nil);
                        self.store(&p, nil, pos)?;
                    }
                    self.at(pos);
                    self.ext(set_len, a, n, k);
                    self.store(&p, a, pos)?;
                }
                self.f().top = mark;
                Ok(None)
            }
            Builtin::Low | Builtin::High => {
                let low = b == Builtin::Low;
                if let Some(t) = self.type_arg(&args[0]) {
                    if let Type::StaticArray { lo, hi, .. } = &*t {
                        return val(constant(i32_ty, Value::Int(if low { *lo } else { *hi })));
                    }
                    let Some((lo, hi)) = t.ordinal_range() else { return fail(args[0].pos, "ordinal type expected") };
                    let n = if low { lo } else { hi };
                    let v = match &*t {
                        Type::Bool => Value::Bool(n != 0),
                        Type::Char => Value::Char(n as u16),
                        _ => Value::Int(n),
                    };
                    return val(constant(t, v));
                }
                let v = self.value(&args[0], None)?;
                match &*v.ty {
                    Type::StaticArray { lo, hi, .. } => val(constant(i32_ty, Value::Int(if low { *lo } else { *hi }))),
                    Type::Array(_) | Type::ConstArray | Type::Variant if low => val(constant(i32_ty, Value::Int(0))),
                    Type::Str if low => val(constant(i32_ty, Value::Int(1))),
                    Type::Array(_) | Type::ConstArray | Type::Variant | Type::Str => {
                        let text = matches!(*v.ty, Type::Str);
                        let r = self.reg(&v, pos)?;
                        let d = self.alloc(pos)?;
                        self.at(pos);
                        self.ext(extops::LENGTH, d, r, 0);
                        if !text {
                            let one = self.alloc(pos)?;
                            self.load_const(one, &Value::Int(1));
                            self.f().b.abc(Op::SubI64, d, d, one);
                        }
                        val(Val { ty: i32_ty, loc: Loc::Reg(d) })
                    }
                    t => {
                        let Some((lo, hi)) = t.ordinal_range() else { return fail(args[0].pos, "ordinal or array expected") };
                        val(constant(int(IntTy::I64), Value::Int(if low { lo } else { hi })))
                    }
                }
            }
            Builtin::Inc | Builtin::Dec => {
                let mark = self.f().top;
                let (p, t) = self.place(&args[0])?;
                if !t.is_ordinal() {
                    return fail(args[0].pos, "ordinal variable expected");
                }
                let loc = self.load(&p, pos)?;
                let by = match args.get(1) {
                    Some(e) => self.value_as(e, &int(IntTy::I64))?,
                    None => {
                        let r = self.alloc(pos)?;
                        self.load_const(r, &Value::Int(1));
                        r
                    }
                };
                let dst = match p {
                    Place::Slot(Slot::Plain(r)) if matches!(*t, Type::Int(_) | Type::Enum(_)) => Some(r),
                    _ => None,
                };
                let v = self.step(Val { ty: t.clone(), loc }, by, b == Builtin::Inc, dst, pos)?;
                let r = self.reg(&v, pos)?;
                self.store(&p, r, pos)?;
                self.f().top = mark;
                Ok(None)
            }
            Builtin::Succ | Builtin::Pred => {
                let v = self.value(&args[0], None)?;
                if !v.ty.is_ordinal() {
                    return fail(args[0].pos, "ordinal expected");
                }
                let one = self.alloc(pos)?;
                self.load_const(one, &Value::Int(1));
                let v = self.step(v, one, b == Builtin::Succ, None, pos)?;
                val(v)
            }
            Builtin::Ord => {
                let v = self.value(&args[0], None)?;
                let v = self.to_ordinal(v, args[0].pos)?;
                val(v)
            }
            Builtin::Chr => {
                let v = self.cast(&Rc::new(Type::Char), &args[0], pos)?;
                val(v)
            }
            Builtin::Include | Builtin::Exclude => {
                let mark = self.f().top;
                let (p, t) = self.place(&args[0])?;
                let Type::Set(elem) = &*t else { return fail(args[0].pos, "set variable expected") };
                let v = self.member_ordinal(&args[1], elem)?;
                let n = self.reg(&v, pos)?;
                let s = self.alloc(pos)?;
                self.load_into(&p, s, pos)?;
                self.ext2(extops::SETBIT, s, n, 0, (b == Builtin::Include) as u32);
                self.store(&p, s, pos)?;
                self.f().top = mark;
                Ok(None)
            }
            Builtin::SizeOf => {
                let t = match self.type_arg(&args[0]) {
                    Some(t) => t,
                    None => self.value(&args[0], None)?.ty,
                };
                val(constant(i32_ty, Value::Int(t.size())))
            }
            Builtin::Assigned => {
                let v = match &args[0].kind {
                    ExprKind::Name(_) | ExprKind::Field(..) => self.read(&args[0])?,
                    _ => self.value(&args[0], None)?,
                };
                if !(is_class(&v.ty) || matches!(*v.ty, Type::Proc(_) | Type::Variant | Type::Array(_))) {
                    return fail(args[0].pos, "object or procedure variable expected");
                }
                let r = self.reg(&v, pos)?;
                let nil = self.alloc(pos)?;
                self.load_const(nil, &Value::Nil);
                let d = self.alloc(pos)?;
                self.f().b.abc(Op::Ne, d, r, nil);
                val(Val { ty: boolean(), loc: Loc::Reg(d) })
            }
            Builtin::Copy => self.copy(args, pos),
        }
    }

    /// `v + by` or `v - by` in the type of `v`.
    fn step(&mut self, v: Val, by: u8, up: bool, dst: Option<u8>, pos: Pos) -> C<Val> {
        let ty = v.ty.clone();
        let n = self.to_ordinal(v, pos)?;
        let r = self.reg(&n, pos)?;
        let d = match dst {
            Some(d) => d,
            None => self.alloc(pos)?,
        };
        self.at(pos);
        self.f().b.abc(if up { Op::AddI64 } else { Op::SubI64 }, d, r, by);
        match &*ty {
            Type::Char => self.ext(extops::CONV, d, d, Conv::Char as u8),
            Type::Bool => self.ext(extops::CONV, d, d, Conv::Bool as u8),
            t => self.wrap(t, d),
        }
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    fn copy(&mut self, args: &[Expr], pos: Pos) -> C<Found> {
        let mark = self.f().top;
        let v = self.value(&args[0], None)?;
        let (helper, want): (&str, TypeRef) = match &*v.ty {
            Type::Str | Type::Char | Type::Variant => ("!copystr", Rc::new(Type::Str)),
            Type::Array(_) => ("!copyarr", v.ty.clone()),
            _ => return fail(args[0].pos, "array or string expected"),
        };
        let Some(crate::env::Symbol::Proc(p)) = self.rt.env.symbols.get(helper) else {
            return fail(pos, "Unknown identifier 'Copy'");
        };
        let p = p.clone();
        let v = self.convert(v, &want, args[0].pos)?;
        let src = self.reg(&v, pos)?;
        let base = self.alloc(pos)?;
        self.load_const(base, &p.func);
        let a = self.alloc(pos)?;
        self.mov(a, src);
        // Without a start: from the first element; without a count: to the end.
        let first = if helper == "!copystr" { 1 } else { 0 };
        for (e, default) in [(args.get(1), first), (args.get(2), i32::MAX as i64)] {
            let r = self.alloc(pos)?;
            match e {
                Some(e) => self.value_into(e, &int(IntTy::I32), r, false)?,
                None => self.load_const(r, &Value::Int(default)),
            }
        }
        self.at(pos);
        self.f().b.abc(Op::Call, base, 4, 2);
        self.f().top = mark;
        let d = self.alloc(pos)?;
        self.mov(d, base);
        Ok(Some((Place::Value(Loc::Reg(d)), want)))
    }
}

enum Compared {
    Const(bool),
    Regs(Op, u8, u8),
}

/// An operation on two constants; `None` where it must happen when the script runs.
fn fold(op: BinOp, a: &Value, b: &Value, ty: &Type) -> Option<Value> {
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
            Value::Float(round_real(*t, match op {
                BinOp::Add => x + y,
                BinOp::Sub => x - y,
                BinOp::Mul => x * y,
                BinOp::Div if y != 0.0 => x / y,
                _ => return None,
            }))
        }
        (_, _, Type::Str) if op == BinOp::Add => {
            Value::Str(crate::value::PStr::concat_n(&[&ops::text(a)?, &ops::text(b)?]))
        }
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
