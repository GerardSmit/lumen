//! Calls: host and script procedures, `var` arguments, casts, and the functions the compiler
//! expands (`Length`, `Inc`, `Include`, `Copy`, ...).

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Arith, Compare, Const, Op, Operand, Reg, Results};

use crate::ast::{Expr, ExprKind, ParamMode, Pos};
use crate::env::{Builtin, HostProc, Symbol};
use crate::extops::Conv;
use crate::types::{IntTy, Sig, Type, TypeRef};
use crate::value::Value;

use super::emit::{deref, make_ref, new_cell, range};
use super::function::{Slot, Sym};
use super::place::{Callee, Found, Loc, Place, Val};
use super::types::{boolean, int_type, same_ref};
use super::{fail, Ir, C};

impl Ir<'_> {
    pub(super) fn call(&mut self, f: Callee, recv: Option<Reg>, sig: &Sig, varargs: bool, args: &[Expr], pos: Pos) -> C<Found> {
        let needed = sig.params.iter().filter(|p| !p.optional).count();
        if args.len() < needed || (args.len() > sig.params.len() && !varargs) {
            return fail(pos, format!("Invalid number of parameters: {} expected, {} found", sig.params.len(), args.len()));
        }
        let mark = self.mark();
        // A variable in a plain register travels in a cell and comes back after the call.
        let mut travelling: Vec<(Reg, Reg)> = Vec::new();
        for (p, a) in sig.params.iter().zip(args) {
            if let (true, ExprKind::Name(n)) = (p.by_ref(), &a.kind) {
                if let Some(Sym::Var(_, Slot::Plain(r))) = self.lookup(&n.to_ascii_lowercase()) {
                    if !travelling.iter().any(|t| t.0 == r) {
                        let cell = self.alloc();
                        self.at(a.pos);
                        new_cell(self.b(), cell, r);
                        travelling.push((r, cell));
                    }
                }
            }
        }
        let base = self.alloc();
        self.at(pos);
        // A known native with its full argument list needs neither a global
        // lookup nor an exported wrapper. Optional arguments need the wrapper's
        // nil padding. Bound members must still resolve through their module.
        #[cfg(feature = "aot-dynamic")]
        let direct = (|| {
            if !self.standalone || recv.is_some() { return None; }
            let Callee::Const(c) = &f else { return None };
            let native = crate::cli::native(c)?;
            if crate::bind::bound_member(native).is_some() { return None; }
            let index = super::library::library(&super::types::native_key(native))?;
            let lib = &super::library::LIBS[index];
            let super::library::Body::Intrinsic(id) = lib.body else { return None };
            (args.len() == usize::from(lib.arity)).then_some(id)
        })();
        #[cfg(not(feature = "aot-dynamic"))]
        let direct: Option<Intrinsic> = None;
        match f {
            _ if direct.is_some() => {}
            Callee::Slot(s) => self.load_into(&Place::Slot(s), base, pos)?,
            Callee::Const(c) => self.load_value(&c, base)?,
            Callee::Reg(r) => self.b().copy(base, r),
        }
        self.release(base + 1);
        if let Some(r) = recv {
            let d = self.alloc();
            self.b().copy(d, r);
        }
        let variant: TypeRef = Rc::new(Type::Variant);
        for (i, a) in args.iter().enumerate() {
            let d = self.alloc();
            match sig.params.get(i) {
                Some(p) if p.by_ref() => self.reference(a, p.ty.as_ref(), d, &travelling)?,
                Some(p) => {
                    let t = p.ty.clone().unwrap_or_else(|| variant.clone());
                    self.value_into(a, &t, d, p.mode == ParamMode::Value)?;
                }
                None => self.value_into(a, &variant, d, false)?,
            }
            self.release(d + 1);
        }
        self.at(pos);
        let count = self.mark() - (base + 1);
        let args = Args::run(base + 1, count);
        if let Some(id) = direct {
            self.b().library(base, id, args.regs);
        } else {
            self.b().emit(Op::Call { callee: base, receiver: None, args, results: Results::one(base) });
        }
        for (r, cell) in &travelling {
            deref(self.b(), *r, *cell);
        }
        match &sig.ret {
            None => {
                self.release(mark);
                Ok(None)
            }
            Some(t) => {
                self.release(base + 1);
                Ok(Some((Place::Value(Loc::Reg(base)), t.clone())))
            }
        }
    }

    /// The cell, or the reference, a `var` parameter receives.
    fn reference(&mut self, a: &Expr, want: Option<&TypeRef>, d: Reg, travelling: &[(Reg, Reg)]) -> C<()> {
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
                    Some((_, cell)) => self.b().copy(d, *cell),
                    None => return fail(a.pos, "variable expected"),
                },
                Slot::Cell(r) | Slot::Ref(r) => self.b().copy(d, r),
                Slot::UpCell(i) | Slot::UpRef(i) => self.b().emit(Op::GetCapture { dst: d, index: i }),
                Slot::Global(g) => {
                    let list = self.globals_list();
                    let key = self.int(i64::from(g));
                    make_ref(self.b(), d, key, list);
                }
                Slot::Proc(_) => return fail(a.pos, "variable expected"),
            },
            Place::Elem(arr, i) => make_ref(self.b(), d, i, arr),
            Place::Field(r, i) => {
                let key = self.int(i as i64);
                make_ref(self.b(), d, key, r);
            }
            Place::Char(..) | Place::Prop { .. } | Place::Value(_) => return fail(a.pos, "variable expected"),
        }
        Ok(())
    }

    pub(super) fn host_call(&mut self, key: &str, p: &Rc<HostProc>, args: &[Expr], pos: Pos) -> C<Found> {
        if key == "random" && args.len() == 1 {
            let q = match self.rt.env.symbols.get("!randomint") {
                Some(Symbol::Proc(q)) => Some(q.clone()),
                _ => None,
            };
            if let Some(q) = q {
                return self.call(Callee::Const(q.func.clone()), None, &q.sig, false, args, pos);
            }
        }
        let special = match key {
            "abs" if args.len() == 1 => "!absint",
            "max" if args.len() == 2 => "!maxint",
            "min" if args.len() == 2 => "!minint",
            _ => return self.call(Callee::Const(p.func.clone()), None, &p.sig, p.varargs, args, pos),
        };
        let q = match self.rt.env.symbols.get(special) {
            Some(Symbol::Proc(q)) => q.clone(),
            _ => return self.call(Callee::Const(p.func.clone()), None, &p.sig, p.varargs, args, pos),
        };
        // The arguments' types choose the function.
        let mut all_int = true;
        for a in args {
            if !matches!(*self.type_of(a)?, Type::Int(_)) {
                all_int = false;
            }
        }
        let chosen = if all_int { q } else { p.clone() };
        self.call(Callee::Const(chosen.func.clone()), None, &chosen.sig, chosen.varargs, args, pos)
    }

    pub(super) fn cast(&mut self, t: &TypeRef, x: &Expr, pos: Pos) -> C<Val> {
        let v = self.value(x, Some(t))?;
        if !matches!(self.how(&v.ty, t), super::types::How::No) {
            return self.convert(v, t, pos);
        }
        match (&*v.ty, &**t) {
            (f, Type::Int(k)) if f.is_ordinal() => {
                let k = *k;
                let v = self.to_ordinal(v, pos)?;
                self.convert(v, &int_type(k), pos)
            }
            (f, Type::Enum(_)) if f.is_ordinal() => {
                let v = self.to_ordinal(v, pos)?;
                Ok(Val { ty: t.clone(), loc: v.loc })
            }
            (f, Type::Char | Type::Bool) if f.is_ordinal() => {
                let v = self.to_ordinal(v, pos)?;
                if let Loc::Const(Value::Int(n)) = v.loc {
                    let c = if matches!(**t, Type::Char) { Value::Char(n as u16) } else { Value::Bool(n != 0) };
                    return Ok(Val { ty: t.clone(), loc: Loc::Const(c) });
                }
                self.conv(v, if matches!(**t, Type::Char) { Conv::Char } else { Conv::Bool }, t.clone(), pos)
            }
            (Type::Class(_), Type::Class(_)) => {
                let r = self.reg(&v, pos)?;
                self.as_class(r, t.clone(), pos)
            }
            _ => Err(self.mismatch(pos, &v.ty, t)),
        }
    }

    fn int_val(&mut self, n: i64) -> Val {
        Val { ty: int_type(IntTy::I32), loc: Loc::Const(Value::Int(n)) }
    }

    pub(super) fn builtin(&mut self, b: Builtin, name: &str, args: &[Expr], pos: Pos) -> C<Found> {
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
        let i32_ty = int_type(IntTy::I32);
        match b {
            Builtin::Break | Builtin::Continue => {
                self.leave_loop(b == Builtin::Break, pos)?;
                Ok(None)
            }
            Builtin::Length => {
                let v = self.value(&args[0], None)?;
                match (&*v.ty, &v.loc) {
                    (Type::StaticArray { lo, hi, .. }, _) => return val(Val { ty: i32_ty, loc: Loc::Const(Value::Int(hi - lo + 1)) }),
                    (Type::Str, Loc::Const(Value::Str(s))) => {
                        let n = crate::ops::str_len(s.as_str()) as i64;
                        return val(Val { ty: i32_ty, loc: Loc::Const(Value::Int(n)) });
                    }
                    (Type::Char, _) => return val(self.int_val(1)),
                    (Type::Str | Type::Array(_) | Type::ConstArray | Type::Variant, _) => {}
                    _ => return fail(args[0].pos, "array or string expected"),
                }
                let r = self.reg(&v, pos)?;
                let d = self.alloc();
                self.at(pos);
                self.b().emit(Op::Length { dst: d, src: r });
                val(Val { ty: i32_ty, loc: Loc::Reg(d) })
            }
            Builtin::SetLength => {
                let mark = self.mark();
                let (p, t) = self.place(&args[0])?;
                let n = self.value_as(&args[1], &int_type(IntTy::I64))?;
                let cur = self.alloc();
                self.load_into(&p, cur, pos)?;
                match &*t {
                    Type::Array(elem) => self.resize(cur, n, elem, pos)?,
                    Type::Str => {
                        let zero = self.int(0);
                        let len = self.alloc();
                        self.b().emit(Op::Length { dst: len, src: cur });
                        let head = self.alloc();
                        let head_range = range(self.b(), Some(zero), Some(n));
                        self.b().emit(Op::GetSlice { dst: head, on: cur, range: [head_range, head_range + 1, head_range + 2] });
                        let missing = self.alloc();
                        self.b().binary(missing, Arith::Sub, n, len);
                        let count = self.alloc();
                        self.b().library(count, Intrinsic::Max, [missing, zero]);
                        let unit = self.konst(Const::text("\0"));
                        let pad = self.alloc();
                        self.b().library(pad, Intrinsic::TextRepeat, [unit, count]);
                        self.b().emit(Op::Concat { dst: cur, parts: vec![head, pad] });
                    }
                    _ => return fail(args[0].pos, "dynamic array or string expected"),
                }
                self.store(&p, cur, pos)?;
                self.release(mark);
                Ok(None)
            }
            Builtin::Low | Builtin::High => {
                let low = b == Builtin::Low;
                if let Some(t) = self.type_arg(&args[0]) {
                    if let Type::StaticArray { lo, hi, .. } = &*t {
                        return val(self.int_val(if low { *lo } else { *hi }));
                    }
                    let Some((lo, hi)) = t.ordinal_range() else { return fail(args[0].pos, "ordinal type expected") };
                    let n = if low { lo } else { hi };
                    let v = match &*t {
                        Type::Bool => Value::Bool(n != 0),
                        Type::Char => Value::Char(n as u16),
                        _ => Value::Int(n),
                    };
                    return val(Val { ty: t, loc: Loc::Const(v) });
                }
                let v = self.value(&args[0], None)?;
                match &*v.ty {
                    Type::StaticArray { lo, hi, .. } => val(self.int_val(if low { *lo } else { *hi })),
                    Type::Array(_) | Type::ConstArray | Type::Variant if low => val(self.int_val(0)),
                    Type::Str if low => val(self.int_val(1)),
                    Type::Array(_) | Type::ConstArray | Type::Variant | Type::Str => {
                        let text = matches!(*v.ty, Type::Str);
                        let r = self.reg(&v, pos)?;
                        let d = self.alloc();
                        self.at(pos);
                        self.b().emit(Op::Length { dst: d, src: r });
                        if !text {
                            let one = self.int(1);
                            self.b().binary(d, Arith::Sub, d, one);
                        }
                        val(Val { ty: i32_ty, loc: Loc::Reg(d) })
                    }
                    t => {
                        let Some((lo, hi)) = t.ordinal_range() else { return fail(args[0].pos, "ordinal or array expected") };
                        val(Val { ty: int_type(IntTy::I64), loc: Loc::Const(Value::Int(if low { lo } else { hi })) })
                    }
                }
            }
            Builtin::Inc | Builtin::Dec => {
                let mark = self.mark();
                let (p, t) = self.place(&args[0])?;
                if !t.is_ordinal() {
                    return fail(args[0].pos, "ordinal variable expected");
                }
                let loc = self.load(&p, pos)?;
                let by = match args.get(1) {
                    Some(e) => self.value_as(e, &int_type(IntTy::I64))?,
                    None => self.int(1),
                };
                let v = self.step(Val { ty: t.clone(), loc }, by, b == Builtin::Inc, pos)?;
                let r = self.reg(&v, pos)?;
                self.store(&p, r, pos)?;
                self.release(mark);
                Ok(None)
            }
            Builtin::Succ | Builtin::Pred => {
                let v = self.value(&args[0], None)?;
                if !v.ty.is_ordinal() {
                    return fail(args[0].pos, "ordinal expected");
                }
                let one = self.int(1);
                let v = self.step(v, one, b == Builtin::Succ, pos)?;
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
                let mark = self.mark();
                let (p, t) = self.place(&args[0])?;
                let Type::Set(elem) = &*t else { return fail(args[0].pos, "set variable expected") };
                let v = self.value(&args[1], Some(elem))?;
                let v = self.to_ordinal(v, args[1].pos)?;
                let n = self.reg(&v, pos)?;
                let single = self.alloc();
                self.b().emit(Op::New { dst: single, kind: abi::SET, items: vec![n] });
                let s = self.alloc();
                self.load_into(&p, s, pos)?;
                self.at(pos);
                let set_op = if b == Builtin::Include { Intrinsic::SetUnion } else { Intrinsic::SetDifference };
                self.b().library(s, set_op, [s, single]);
                self.store(&p, s, pos)?;
                self.release(mark);
                Ok(None)
            }
            Builtin::SizeOf => {
                let t = match self.type_arg(&args[0]) {
                    Some(t) => t,
                    None => self.value(&args[0], None)?.ty,
                };
                val(self.int_val(t.size()))
            }
            Builtin::Assigned => {
                let v = match &args[0].kind {
                    ExprKind::Name(_) | ExprKind::Field(..) => self.read_val(&args[0])?,
                    _ => self.value(&args[0], None)?,
                };
                if !(matches!(*v.ty, Type::Class(_) | Type::Proc(_) | Type::Variant | Type::Array(_))) {
                    return fail(args[0].pos, "object or procedure variable expected");
                }
                let r = self.reg(&v, pos)?;
                let nil = self.konst(Const::Nil);
                let d = self.alloc();
                self.at(pos);
                self.b().compare(d, Compare::Same, r, nil);
                self.b().emit(Op::Truth { dst: d, src: d, negate: true });
                val(Val { ty: boolean(), loc: Loc::Reg(d) })
            }
            Builtin::Copy => self.copy(args, pos),
        }
    }

    fn read_val(&mut self, e: &Expr) -> C<Val> {
        let (p, ty) = self.place(e)?;
        let loc = self.load(&p, e.pos)?;
        Ok(Val { ty, loc })
    }

    /// `v + by` or `v - by` in the type of `v`.
    pub(super) fn step(&mut self, v: Val, by: Reg, up: bool, pos: Pos) -> C<Val> {
        let ty = v.ty.clone();
        let n = self.to_ordinal(v, pos)?;
        let r = self.reg(&n, pos)?;
        let d = self.alloc();
        self.at(pos);
        self.b().binary(d, if up { Arith::Add } else { Arith::Sub }, r, by);
        match &*ty {
            Type::Char => super::emit::convert_to(self.b(), d, d, Conv::Char),
            Type::Bool => super::emit::convert_to(self.b(), d, d, Conv::Bool),
            t => self.wrap(t, d),
        }
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    /// `copy(s, from, count)`: the characters or elements from position `from` (from 1 for a
    /// string, from 0 for an array), `count` of them.
    /// `array` becomes a new array with its first `n` elements, filled up with defaults of `elem`.
    fn resize(&mut self, array: Reg, n: Reg, elem: &TypeRef, pos: Pos) -> C<()> {
        let zero = self.int(0);
        let keep = self.alloc();
        self.at(pos);
        self.b().library(keep, Intrinsic::Max, [n, zero]);
        let first = range(self.b(), None, Some(keep));
        self.b().emit(Op::GetSlice { dst: array, on: array, range: [first, first + 1, first + 2] });
        let fill = self.alloc();
        if !elem.is_copied() {
            self.default_into(elem, fill)?;
            let done = self.alloc();
            self.b().library(done, Intrinsic::ListResize, [array, n, fill]);
            return Ok(());
        }
        // A composite element is a value of its own.
        let at = self.b().regs(3);
        self.b().binary(at, Arith::Sub, n, Operand::Const(Const::Int(1)));
        self.b().constant(at + 1, Const::Int(1));
        self.b().emit(Op::Length { dst: at + 2, src: array });
        let (exit, body) = (self.b().label(), self.b().label());
        self.b().emit(Op::ForPrep { at, exit });
        self.b().bind(body);
        self.default_into(elem, fill)?;
        self.b().emit(Op::Append { to: array, items: Args::one(fill) });
        self.b().emit(Op::ForLoop { at, body });
        self.b().bind(exit);
        Ok(())
    }

    fn copy(&mut self, args: &[Expr], pos: Pos) -> C<Found> {
        let v = self.value(&args[0], None)?;
        let (want, text) = match &*v.ty {
            Type::Str | Type::Char | Type::Variant => (Rc::new(Type::Str), true),
            Type::Array(_) => (v.ty.clone(), false),
            _ => return fail(args[0].pos, "array or string expected"),
        };
        let v = self.convert(v, &want, args[0].pos)?;
        let src = self.reg(&v, pos)?;
        let i32_ty = int_type(IntTy::I32);
        let zero = self.int(0);
        let start0 = match args.get(1) {
            Some(e) => {
                let s = self.value_as(e, &i32_ty)?;
                let d = self.alloc();
                if text {
                    self.b().binary(d, Arith::Sub, s, Operand::Const(Const::Int(1)));
                } else {
                    self.b().copy(d, s);
                }
                self.b().library(d, Intrinsic::Max, [d, zero]);
                d
            }
            None => zero,
        };
        let stop = match args.get(2) {
            Some(e) => {
                let count = self.value_as(e, &i32_ty)?;
                let end = self.alloc();
                self.b().library(end, Intrinsic::Max, [count, zero]);
                self.b().binary(end, Arith::Add, start0, end);
                end
            }
            None => self.konst(Const::Nil),
        };
        self.at(pos);
        let first = range(self.b(), Some(start0), Some(stop));
        let d = self.alloc();
        self.b().emit(Op::GetSlice { dst: d, on: src, range: [first, first + 1, first + 2] });
        Ok(Some((Place::Value(Loc::Reg(d)), want)))
    }
}

