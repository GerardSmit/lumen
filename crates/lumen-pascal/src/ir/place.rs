//! Variables, fields, elements and properties: where a value is read from and written to.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::ir::{Args, Arith, Const, Op, Reg, Results};

use crate::ast::{Expr, ExprKind, Ident, Pos};
use crate::env::{HostProc, Member};
use crate::types::{IntTy, Type, TypeRef};
use crate::value::Value;

use super::emit::{assign_ref, deref, range};
use super::function::{Slot, Sym};
use super::types::int_type;
use super::{fail, proc_name, Ir, C};

#[derive(Clone, Debug)]
pub(super) enum Loc {
    Const(Value),
    /// A temporary, or the register of a variable (which is not to be written).
    Reg(Reg),
}

#[derive(Clone, Debug)]
pub(super) struct Val {
    pub ty: TypeRef,
    pub loc: Loc,
}

/// Something that can be read and, except for a value, assigned. Its registers stay allocated
/// until the caller releases them.
#[derive(Clone)]
pub(super) enum Place {
    Slot(Slot),
    /// An element of the list in the first register, at the position of the second.
    Elem(Reg, Reg),
    /// A field of the record in the register, by its index.
    Field(Reg, usize),
    /// A character of a string, at the position (from 1) in the register.
    Char(Box<Place>, Reg),
    Prop { get: Option<Rc<HostProc>>, set: Option<Rc<HostProc>>, obj: Reg, args: Vec<Reg>, pos: Pos },
    Value(Loc),
}

pub(super) type Found = Option<(Place, TypeRef)>;

/// The function a call runs.
pub(super) enum Callee {
    Slot(Slot),
    Const(Value),
    Reg(Reg),
}

impl Ir<'_> {
    /// The value of `v` in a register.
    pub(super) fn reg(&mut self, v: &Val, pos: Pos) -> C<Reg> {
        match &v.loc {
            Loc::Reg(r) => Ok(*r),
            Loc::Const(c) => {
                let r = self.alloc();
                self.at(pos);
                self.load_value(c, r)?;
                Ok(r)
            }
        }
    }

    pub(super) fn into(&mut self, v: &Val, dst: Reg) -> C<()> {
        match &v.loc {
            Loc::Const(c) => self.load_value(c, dst),
            Loc::Reg(r) => {
                self.b().copy(dst, *r);
                Ok(())
            }
        }
    }

    pub(super) fn load(&mut self, p: &Place, pos: Pos) -> C<Loc> {
        match p {
            Place::Slot(Slot::Plain(r)) => Ok(Loc::Reg(*r)),
            Place::Value(l) => Ok(l.clone()),
            p => {
                let d = self.alloc();
                self.load_into(p, d, pos)?;
                Ok(Loc::Reg(d))
            }
        }
    }

    /// `d` gets the value of the place.
    pub(super) fn load_into(&mut self, p: &Place, d: Reg, pos: Pos) -> C<()> {
        self.at(pos);
        match p {
            Place::Slot(s) => match *s {
                Slot::Plain(r) => self.b().copy(d, r),
                Slot::Cell(r) | Slot::Ref(r) => deref(self.b(), d, r),
                Slot::UpCell(i) | Slot::UpRef(i) => {
                    let t = self.alloc();
                    self.b().emit(Op::GetCapture { dst: t, index: i });
                    deref(self.b(), d, t);
                }
                Slot::Global(g) => {
                    let list = self.globals_list();
                    let key = self.int(i64::from(g));
                    self.b().emit(Op::GetIndex { dst: d, on: list, key });
                }
                Slot::Proc(n) => super::emit::named(self.b(), d, &proc_name(n)),
            },
            Place::Elem(a, i) => self.b().emit(Op::GetIndex { dst: d, on: *a, key: *i }),
            Place::Field(r, i) => {
                let key = self.int(*i as i64);
                self.b().emit(Op::GetIndex { dst: d, on: *r, key });
            }
            Place::Char(base, i) => {
                let s = match self.load(base, pos)? {
                    Loc::Reg(r) => r,
                    Loc::Const(c) => {
                        let r = self.alloc();
                        self.load_value(&c, r)?;
                        r
                    }
                };
                let one = self.int(1);
                let j = self.alloc();
                self.b().binary(j, Arith::Sub, *i, one);
                self.b().library(d, Intrinsic::TextCharAt, [s, j]);
            }
            Place::Prop { get, obj, args, pos, .. } => {
                let Some(get) = get else { return fail(*pos, "the property cannot be read") };
                let callee = self.alloc();
                self.load_value(&get.func, callee)?;
                let first = self.call_args(*obj, args, *pos)?;
                self.at(*pos);
                self.b().emit(Op::Call { callee, receiver: None, args: Args::run(first, args.len() + 1), results: Results::one(d) });
            }
            Place::Value(l) => match l {
                Loc::Const(c) => self.load_value(c, d)?,
                Loc::Reg(r) => self.b().copy(d, *r),
            },
        }
        Ok(())
    }

    /// Consecutive registers holding `obj` and then `args`; returns the first.
    fn call_args(&mut self, obj: Reg, args: &[Reg], pos: Pos) -> C<Reg> {
        let first = self.b().regs(args.len() + 1);
        self.at(pos);
        self.b().copy(first, obj);
        for (k, a) in args.iter().enumerate() {
            self.b().copy(first + 1 + k, *a);
        }
        Ok(first)
    }

    /// `p` gets the value in `v`, which has the type of the place.
    pub(super) fn store(&mut self, p: &Place, v: Reg, pos: Pos) -> C<()> {
        self.at(pos);
        match p {
            Place::Slot(s) => match *s {
                Slot::Plain(r) => self.b().copy(r, v),
                Slot::Cell(r) | Slot::Ref(r) => assign_ref(self.b(), r, v),
                Slot::UpCell(i) | Slot::UpRef(i) => {
                    let t = self.alloc();
                    self.b().emit(Op::GetCapture { dst: t, index: i });
                    assign_ref(self.b(), t, v);
                }
                Slot::Global(g) => {
                    let list = self.globals_list();
                    let key = self.int(i64::from(g));
                    self.b().emit(Op::SetIndex { on: list, key, src: v });
                }
                Slot::Proc(_) => return fail(pos, "variable expected"),
            },
            Place::Elem(a, i) => self.b().emit(Op::SetIndex { on: *a, key: *i, src: v }),
            Place::Field(r, i) => {
                let key = self.int(*i as i64);
                self.b().emit(Op::SetIndex { on: *r, key, src: v });
            }
            Place::Char(base, i) => {
                let s = match self.load(base, pos)? {
                    Loc::Reg(r) => r,
                    Loc::Const(c) => {
                        let r = self.alloc();
                        self.load_value(&c, r)?;
                        r
                    }
                };
                let (zero, one) = (self.int(0), self.int(1));
                let before = self.alloc();
                self.b().binary(before, Arith::Sub, *i, one);
                let head = self.alloc();
                let head_range = range(self.b(), Some(zero), Some(before));
                self.b().emit(Op::GetSlice { dst: head, on: s, range: [head_range, head_range + 1, head_range + 2] });
                let tail = self.alloc();
                let tail_range = range(self.b(), Some(*i), None);
                self.b().emit(Op::GetSlice { dst: tail, on: s, range: [tail_range, tail_range + 1, tail_range + 2] });
                let joined = self.alloc();
                self.b().emit(Op::Concat { dst: joined, parts: vec![head, v, tail] });
                self.store(base, joined, pos)?;
            }
            Place::Prop { set, obj, args, pos, .. } => {
                let Some(set) = set else { return fail(*pos, "the property is read-only") };
                let callee = self.alloc();
                self.load_value(&set.func, callee)?;
                let mut all = args.clone();
                all.push(v);
                let first = self.call_args(*obj, &all, *pos)?;
                self.at(*pos);
                self.b().emit(Op::Call { callee, receiver: None, args: Args::run(first, all.len() + 1), results: Results::NONE });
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
    pub(super) fn then(&mut self, found: Found, args: Option<&[Expr]>, idx: Option<&[Expr]>, pos: Pos, stmt: bool) -> C<Found> {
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

    pub(super) fn call_place(&mut self, p: &Place, t: &TypeRef, args: &[Expr], pos: Pos) -> C<Found> {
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

    pub(super) fn name(&mut self, n: &str, pos: Pos, args: Option<&[Expr]>, idx: Option<&[Expr]>, stmt: bool) -> C<Found> {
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
            Some(Sym::Type(t)) => match (self.rt.env.constructor(&key, &t), args) {
                (Some(p), Some(args)) => {
                    let r = self.host_call(&key, &p, args, pos)?;
                    self.then(r, None, idx, pos, false)
                }
                (_, Some([x])) => {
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

    pub(super) fn type_arg(&mut self, e: &Expr) -> Option<TypeRef> {
        match &e.kind {
            ExprKind::Name(n) => match self.lookup(&n.to_ascii_lowercase()) {
                Some(Sym::Type(t)) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }

    pub(super) fn member_of(&mut self, obj: &Expr, m: &Ident, args: Option<&[Expr]>, idx: Option<&[Expr]>, stmt: bool) -> C<Found> {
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
    pub(super) fn member(&mut self, r: Reg, t: &TypeRef, m: &str, pos: Pos, args: Option<&[Expr]>, idx: Option<&[Expr]>, stmt: bool) -> C<Found> {
        let unknown = || fail(pos, format!("Unknown identifier '{m}'"));
        let c = match &**t {
            Type::Record(rec) => {
                let Some((i, ft)) = rec.field(m) else { return unknown() };
                return self.then(Some((Place::Field(r, i), ft.clone())), args, idx, pos, stmt);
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
    pub(super) fn indexed(
        &mut self,
        obj: Reg,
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

    pub(super) fn index(&mut self, p: Place, t: TypeRef, idx: &[Expr]) -> C<(Place, TypeRef)> {
        let Some((e, rest)) = idx.split_first() else { return Ok((p, t)) };
        let (p, t) = match &*t {
            Type::Str => {
                let i = self.value_as(e, &int_type(IntTy::I64))?;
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
                let key = match &i.loc {
                    Loc::Const(Value::Int(n)) => self.konst(Const::Int(n.wrapping_sub(lo))),
                    _ => {
                        let r = self.reg(&i, e.pos)?;
                        if lo == 0 {
                            r
                        } else {
                            let k = self.int(lo);
                            let d = self.alloc();
                            self.b().binary(d, Arith::Sub, r, k);
                            d
                        }
                    }
                };
                (Place::Elem(arr, key), elem)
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

}
