//! Static types: their IR types and default values, conversions between them, the constants of
//! the program and of the host, and the type expressions of declarations.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{run, Args, Compare, Const, Layout, LayoutId, Op, Reg, Type as IrType};

use crate::ast::{self, Expr, Pos, TypeExpr, TypeKind};
use crate::error::CompileError;
use crate::extops::Conv;
use crate::ops::{self, exc};
use crate::types::{same, EnumType, IntTy, RealTy, RecordType, Sig, SigParam, Type, TypeRef};
use crate::value::Value;

use super::emit::convert_to;
use super::function::{Func, Sym};
use super::library::{library, LIB_PREFIX};
use super::place::{Loc, Val};
use super::{fail, Ir, C, HOST_CLASS_PREFIX, MAX_LITERAL};

pub(super) fn ir_type(t: &Type) -> IrType {
    match t {
        Type::Bool => IrType::Bool,
        Type::Int(_) | Type::Enum(_) => IrType::Int,
        Type::Real(RealTy::Single) => IrType::Float32,
        Type::Real(_) => IrType::Num,
        Type::Char | Type::Str => IrType::Text,
        _ => IrType::Any,
    }
}

/// The type a by-value parameter of this type is checked to have on entry: a host can pass a
/// `Variant` of another kind.
pub(super) fn guard_type(t: &Type) -> Option<IrType> {
    match t {
        Type::Int(_) | Type::Enum(_) => Some(IrType::Int),
        Type::Real(_) => Some(IrType::Num),
        Type::Bool => Some(IrType::Bool),
        _ => None,
    }
}

pub(super) fn real_conv(r: RealTy) -> Conv {
    match r {
        RealTy::Single => Conv::F32,
        RealTy::Double => Conv::F64,
        RealTy::Currency => Conv::Currency,
    }
}

pub(super) fn round_real(r: RealTy, x: f64) -> f64 {
    match r {
        RealTy::Single => x as f32 as f64,
        RealTy::Double => x,
        RealTy::Currency => (x * 10000.0).round() / 10000.0,
    }
}

pub(super) fn is_wide(t: IntTy) -> bool {
    matches!(t, IntTy::I64 | IntTy::U64)
}

pub(super) fn fits(from: IntTy, to: IntTy) -> bool {
    if is_wide(to) {
        return true;
    }
    let (a, b) = (from.range(), to.range());
    !is_wide(from) && a.0 >= b.0 && a.1 <= b.1
}

pub(super) fn is_text(t: &Type) -> bool {
    matches!(t, Type::Str | Type::Char)
}

pub(super) fn int_type(t: IntTy) -> TypeRef {
    Rc::new(Type::Int(t))
}

pub(super) fn boolean() -> TypeRef {
    Rc::new(Type::Bool)
}

pub(super) fn double() -> TypeRef {
    Rc::new(Type::Real(RealTy::Double))
}

pub(super) fn same_ref(a: &TypeRef, b: &TypeRef) -> bool {
    Rc::ptr_eq(a, b) || same(a, b)
}

pub(super) fn ordinal(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::Bool(b) => Some(*b as i64),
        Value::Char(c) => Some(*c as i64),
        _ => None,
    }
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

/// How a value becomes one of another type.
pub(super) enum How {
    Same,
    Conv(Conv),
    /// Checked to be an instance of the class.
    As,
    No,
}

fn surrogates(v: &Value) -> bool {
    match v {
        Value::Str(s) => lumen_common::smuggle::may_contain(s.as_str()),
        Value::Char(c) => (0xD800..0xE000).contains(c),
        _ => false,
    }
}

fn unit_list(v: &Value) -> Vec<u16> {
    match v {
        Value::Char(c) => vec![*c],
        Value::Str(s) => lumen_common::smuggle::utf16_units(s.as_str()),
        _ => Vec::new(),
    }
}

fn fields(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(field) = ops::field_get(v, out.len()) {
        out.push(field);
    }
    out
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Char(x), Value::Char(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x.as_str() == y.as_str(),
        (Value::Array(_), Value::Array(_)) => {
            let (x, y) = (ops::items(a), ops::items(b));
            x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| same_value(p, q))
        }
        (Value::Record(_), Value::Record(_)) => {
            let (x, y) = (fields(a), fields(b));
            x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| same_value(p, q))
        }
        (Value::Set(_), Value::Set(_)) => ops::set_bits(a).ok() == ops::set_bits(b).ok(),
        _ => false,
    }
}

/// The key a host function is found by in the library: a class member by its Rust name, as a
/// getter and a setter share the property's name.
pub(super) fn native_key(native: &crate::obj::NativeFn) -> String {
    match native.desc.class() {
        Some(class) => format!("{}.{}", class.name.to_ascii_lowercase(), native.desc.name),
        None => native.name.to_ascii_lowercase(),
    }
}

impl Ir<'_> {
    pub(super) fn mismatch(&self, pos: Pos, from: &Type, to: &Type) -> CompileError {
        let env = &self.rt.env;
        CompileError::new(pos, format!("Type mismatch: {} expected, {} found", env.type_name(to), env.type_name(from)))
    }

    /// The layout of a record type, made once.
    pub(super) fn layout_of(&mut self, rec: &Rc<RecordType>) -> LayoutId {
        let key = Rc::as_ptr(rec);
        if let Some(id) = self.layout_ids.get(&key) {
            return *id;
        }
        let mut fields = Vec::with_capacity(rec.fields.len());
        for (name, t) in &rec.fields {
            let ty = match &**t {
                Type::Record(r) => IrType::Object(self.layout_of(r)),
                other => ir_type(other),
            };
            fields.push((name.to_string(), ty));
        }
        let id = self.layouts.len();
        self.layouts.push(Layout { name: rec.name.to_string(), base: None, fields });
        self.layout_ids.insert(key, id);
        id
    }

    /// `dst` gets the value a variable of type `t` starts with.
    pub(super) fn default_into(&mut self, t: &Type, dst: Reg) -> C<()> {
        match t {
            Type::Bool => self.b().constant(dst, Const::Bool(false)),
            Type::Int(_) | Type::Enum(_) => self.b().constant(dst, Const::Int(0)),
            Type::Real(_) => self.b().constant(dst, Const::Num(0.0)),
            Type::Char => self.b().constant(dst, Const::text("\0")),
            Type::Str => self.b().constant(dst, Const::text("")),
            Type::Set(_) => self.b().emit(Op::New { dst, kind: abi::SET, items: vec![] }),
            Type::StaticArray { lo, hi, elem } => {
                let n = (hi - lo + 1) as usize;
                self.default_array(dst, n, elem)?;
            }
            Type::Record(rec) => {
                let first = self.b().regs(rec.fields.len());
                for (k, (_, ft)) in rec.fields.iter().enumerate() {
                    self.default_into(ft, first + k)?;
                }
                self.b().emit(Op::New { dst, kind: abi::VALUE, items: run(first, rec.fields.len()) });
                let layout = self.layout_of(rec);
                self.b().emit(Op::UseLayout { class: dst, layout });
            }
            Type::Variant | Type::Array(_) | Type::ConstArray | Type::Class(_) | Type::Proc(_) | Type::Nil => {
                self.b().constant(dst, Const::Nil)
            }
        }
        Ok(())
    }

    /// A static array of `n` defaults of `elem`, held apart so that composite elements are not shared.
    fn default_array(&mut self, dst: Reg, n: usize, elem: &TypeRef) -> C<()> {
        if !elem.is_copied() && !matches!(**elem, Type::StaticArray { .. }) {
            let count = self.int(n as i64);
            let fill = self.alloc();
            self.default_into(elem, fill)?;
            self.b().emit(Op::NewRepeated { dst, kind: abi::VALUE, count, fill });
            return Ok(());
        }
        if n <= MAX_LITERAL {
            let first = self.b().regs(n);
            for k in 0..n {
                self.default_into(elem, first + k)?;
            }
            self.b().emit(Op::New { dst, kind: abi::VALUE, items: run(first, n) });
            return Ok(());
        }
        self.b().emit(Op::New { dst, kind: abi::VALUE, items: vec![] });
        let (i, limit) = (self.int(0), self.int(n as i64));
        let top = self.b().here();
        let done = self.b().label();
        self.b().emit(Op::BranchCompare { op: Compare::Ge, lhs: i, rhs: limit, when: true, to: done });
        let mark = self.mark();
        let item = self.alloc();
        self.default_into(elem, item)?;
        self.b().emit(Op::Append { to: dst, items: Args::one(item) });
        self.release(mark);
        self.b().emit(Op::Increment { dst: i, src: i, by: 1 });
        self.b().jump(top);
        self.b().bind(done);
        Ok(())
    }

    /// `dst` gets the constant `v`, built when it is a list or a set.
    pub(super) fn load_value(&mut self, v: &Value, dst: Reg) -> C<()> {
        match v {
            Value::Nil => self.b().constant(dst, Const::Nil),
            Value::Null => self.b().constant(dst, Const::Null),
            Value::Bool(x) => self.b().constant(dst, Const::Bool(*x)),
            Value::Int(n) => self.b().constant(dst, Const::Int(*n)),
            Value::Float(x) => self.b().constant(dst, Const::Num(*x)),
            Value::Str(_) | Value::Char(_) if surrogates(v) => {
                let units = unit_list(v);
                let mark = self.mark();
                let first = self.b().regs(units.len());
                for (k, unit) in units.iter().enumerate() {
                    self.b().constant(first + k, Const::Int(i64::from(*unit)));
                }
                self.b().library(dst, Intrinsic::TextFromUnits, run(first, units.len()));
                self.release(mark);
            }
            Value::Str(s) => self.b().constant(dst, Const::text(s.as_str())),
            Value::Char(c) => self.b().constant(dst, Const::text(&ops::chars_to_string(&[*c]))),
            Value::Array(_) => self.sequence(&ops::items(v), dst)?,
            Value::Record(_) => self.sequence(&fields(v), dst)?,
            Value::Set(_) => self.set_value(v, dst)?,
            Value::Func(_) => self.native_global(v, dst)?,
            Value::Host(_) | Value::Cell(_) | Value::Ref(_) | Value::Exc(_) => {
                return fail(self.cur, "a Pascal host object is not available in a standalone program");
            }
        }
        Ok(())
    }

    fn sequence(&mut self, items: &[Value], dst: Reg) -> C<()> {
        let mark = self.mark();
        if items.len() > 1 && items.iter().all(|v| same_value(v, &items[0])) {
            let count = self.int(items.len() as i64);
            let element = self.alloc();
            self.load_value(&items[0], element)?;
            self.b().emit(Op::NewRepeated { dst, kind: abi::VALUE, count, fill: element });
        } else if items.len() <= MAX_LITERAL {
            let first = self.b().regs(items.len());
            for (k, item) in items.iter().enumerate() {
                self.load_value(item, first + k)?;
            }
            self.b().emit(Op::New { dst, kind: abi::VALUE, items: run(first, items.len()) });
        } else {
            return fail(self.cur, format!("a Pascal constant of {} different elements is too large", items.len()));
        }
        self.release(mark);
        Ok(())
    }

    fn set_value(&mut self, v: &Value, dst: Reg) -> C<()> {
        let bits = ops::set_bits(v).map_err(|_| CompileError::new(self.cur, "invalid Pascal set constant"))?;
        let members: Vec<i64> = (0..256).filter(|&n| bits.has(n)).collect();
        let mark = self.mark();
        let acc = self.alloc();
        self.b().emit(Op::New { dst: acc, kind: abi::SET, items: vec![] });
        for chunk in members.chunks(64) {
            let inner = self.mark();
            let first = self.b().regs(chunk.len());
            for (k, &n) in chunk.iter().enumerate() {
                self.b().constant(first + k, Const::Int(n));
            }
            let part = self.alloc();
            self.b().emit(Op::New { dst: part, kind: abi::SET, items: run(first, chunk.len()) });
            self.b().library(acc, Intrinsic::SetUnion, [acc, part]);
            self.release(inner);
        }
        self.b().copy(dst, acc);
        self.release(mark);
        Ok(())
    }

    /// The host function a value is: its library wrapper, or NIL for one the library lacks.
    fn native_global(&mut self, v: &Value, dst: Reg) -> C<()> {
        let Some(native) = crate::cli::native(v) else {
            return fail(self.cur, "a Pascal procedure constant is not supported in a standalone program");
        };
        if let Some((module, member)) = crate::bind::bound_member(native) {
            if !self.bound.iter().any(|(m, n)| m == module && n == member) {
                self.bound.push((module.to_owned(), member.to_owned()));
            }
            self.natives.insert(super::bound_key(module, member), v.clone());
            super::emit::named(self.b(), dst, &super::bound_global(module, member));
            return Ok(());
        }
        let mut key = native_key(native);
        match library(&key) {
            Some(index) => {
                self.used.insert(index);
            }
            None => {
                self.missing.insert(native.name.to_string());
                // Classes may have members of the same name: each function has a key of its own.
                let same = |other: &Value| crate::cli::native(other).is_some_and(|n| std::ptr::eq(n, native));
                let base = key.clone();
                let mut n = 1;
                while self.natives.get(&key).is_some_and(|other| !same(other)) {
                    n += 1;
                    key = format!("{base}#{n}");
                }
            }
        }
        let name = format!("{LIB_PREFIX}{key}");
        self.natives.insert(key, v.clone());
        super::emit::named(self.b(), dst, &name);
        Ok(())
    }

    pub(super) fn convert(&mut self, v: Val, to: &TypeRef, pos: Pos) -> C<Val> {
        if same_ref(&v.ty, to) {
            return Ok(v);
        }
        if let Loc::Const(c) = &v.loc {
            if let Some(x) = convert_const(c, &v.ty, to) {
                return Ok(Val { ty: to.clone(), loc: Loc::Const(x) });
            }
        }
        match self.how(&v.ty, to) {
            How::Same => Ok(Val { ty: to.clone(), loc: v.loc }),
            How::Conv(c) => self.conv(v, c, to.clone(), pos),
            How::As => {
                let r = self.reg(&v, pos)?;
                self.as_class(r, to.clone(), pos)
            }
            How::No => Err(self.mismatch(pos, &v.ty, to)),
        }
    }

    pub(super) fn how(&self, from: &Type, to: &Type) -> How {
        if same(from, to) {
            return How::Same;
        }
        match (from, to) {
            (Type::Char, Type::Variant) => How::Conv(Conv::Str),
            (Type::Proc(_), Type::Variant) => How::No,
            (_, Type::Variant) => How::Same,
            (Type::Int(a), Type::Int(b)) => {
                if fits(*a, *b) {
                    How::Same
                } else {
                    How::Conv(b.conv())
                }
            }
            (Type::Int(_), Type::Real(r)) => How::Conv(real_conv(*r)),
            (Type::Real(_), Type::Real(RealTy::Double)) => How::Same,
            (Type::Real(_), Type::Real(r)) => How::Conv(real_conv(*r)),
            (Type::Char, Type::Str) => How::Conv(Conv::Str),
            (Type::Enum(_), Type::Enum(_)) | (Type::Set(_), Type::Set(_)) => How::Same,
            (Type::Nil, Type::Class(_) | Type::Proc(_) | Type::Array(_) | Type::ConstArray) => How::Same,
            (Type::Class(a), Type::Class(b)) if self.rt.env.extends(*a, *b) => How::Same,
            (Type::Array(a) | Type::StaticArray { elem: a, .. }, Type::Array(b)) if same(a, b) => How::Same,
            (Type::Array(a) | Type::StaticArray { elem: a, .. }, Type::ConstArray) if matches!(**a, Type::Variant) => How::Same,
            (Type::ConstArray, Type::Array(b)) if matches!(**b, Type::Variant) => How::Same,
            (Type::Variant, to) => match to {
                Type::Int(t) => How::Conv(t.conv()),
                Type::Real(r) => How::Conv(real_conv(*r)),
                Type::Bool => How::Conv(Conv::Bool),
                Type::Char => How::Conv(Conv::CharOf),
                Type::Str => How::Conv(Conv::Str),
                Type::Enum(_) => How::Conv(Conv::Ord),
                Type::Class(_) => How::As,
                Type::Proc(_) | Type::Nil => How::No,
                _ => How::Same,
            },
            _ => How::No,
        }
    }

    /// `v` converted with `c`. A `Variant` must hold a value, not NULL.
    pub(super) fn conv(&mut self, v: Val, c: Conv, ty: TypeRef, pos: Pos) -> C<Val> {
        let r = self.reg(&v, pos)?;
        if matches!(*v.ty, Type::Variant) {
            self.at(pos);
            let ok = self.b().label();
            self.b().emit(Op::BranchNil { test: r, when: false, empty: true, to: ok });
            self.raise(exc::NULL_VARIANT_ERROR, "");
            self.b().bind(ok);
        }
        let d = self.alloc();
        self.at(pos);
        convert_to(self.b(), d, r, c);
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    /// Raises the Pascal error `kind` with `message`.
    pub(super) fn raise(&mut self, kind: u8, message: &str) {
        let k = self.int(i64::from(kind));
        let m = self.konst(Const::text(message));
        super::emit::raise_kind(self.b(), k, m);
    }

    /// `is`: classes belong to the host, and without one nothing is an instance.
    pub(super) fn is_class_of(&mut self, r: Reg, ty: &TypeRef, pos: Pos) -> C<Val> {
        let Type::Class(class) = **ty else { return fail(pos, "class expected") };
        let name = format!("{HOST_CLASS_PREFIX}{}", self.rt.env.classes[class as usize].name);
        let (d, class) = (self.alloc(), self.alloc());
        self.at(pos);
        self.b().constant(d, Const::Bool(false));
        super::emit::named(self.b(), class, &name);
        let none = self.b().label();
        self.b().emit(Op::BranchNil { test: class, when: true, empty: false, to: none });
        self.b().emit(Op::InstanceOf { dst: d, src: r, class });
        self.b().bind(none);
        Ok(Val { ty: boolean(), loc: Loc::Reg(d) })
    }

    /// `as` (and a cast to a class): the value, which must be NIL or an instance.
    pub(super) fn as_class(&mut self, r: Reg, ty: TypeRef, pos: Pos) -> C<Val> {
        let d = self.alloc();
        self.at(pos);
        self.b().copy(d, r);
        let ok = self.b().label();
        self.b().emit(Op::BranchNil { test: d, when: true, empty: true, to: ok });
        let is = self.is_class_of(d, &ty, pos)?;
        let is = self.reg(&is, pos)?;
        self.b().emit(Op::Branch { test: is, when: true, to: ok });
        self.raise(exc::INTERFACE_NOT_SUPPORTED, "");
        self.b().bind(ok);
        Ok(Val { ty, loc: Loc::Reg(d) })
    }

    pub(super) fn ty(&mut self, t: &TypeExpr, name: &str) -> C<TypeRef> {
        Ok(match &t.kind {
            TypeKind::Name(n) => match self.lookup(&n.to_ascii_lowercase()) {
                Some(Sym::Type(t)) => t,
                _ => return fail(t.pos, format!("Unknown type '{n}'")),
            },
            TypeKind::Enum(items) => {
                let mut next = 0;
                let mut values: Vec<(Rc<str>, i64)> = Vec::new();
                for (id, e) in items {
                    if let Some(e) = e {
                        next = self.const_ordinal(e)?.1;
                    }
                    values.push((id.name.clone(), next));
                    next += 1;
                }
                let ty = Rc::new(Type::Enum(Rc::new(EnumType { name: name.into(), values: values.clone() })));
                for ((id, _), (_, n)) in items.iter().zip(values) {
                    self.declare(id, Sym::Const(ty.clone(), Value::Int(n)))?;
                }
                ty
            }
            TypeKind::Set(e) => {
                let elem = self.ty(e, "")?;
                if !elem.ordinal_range().is_some_and(|(lo, hi)| lo == 0 && (hi < 256 || matches!(*elem, Type::Char))) {
                    return fail(e.pos, "a set holds an enumeration, Boolean, Char or Byte");
                }
                Rc::new(Type::Set(elem))
            }
            TypeKind::StaticArray { lo, hi, elem } => {
                let (l, h) = (self.const_ordinal(lo)?.1, self.const_ordinal(hi)?.1);
                if h < l || h - l >= 1 << 24 {
                    return fail(lo.pos, "invalid array bounds");
                }
                Rc::new(Type::StaticArray { lo: l, hi: h, elem: self.ty(elem, "")? })
            }
            TypeKind::DynArray(e) => Rc::new(Type::Array(self.ty(e, "")?)),
            TypeKind::ConstArray => Rc::new(Type::ConstArray),
            TypeKind::Record(groups) => {
                let mut fields: Vec<(Rc<str>, TypeRef)> = Vec::new();
                for (ids, t) in groups {
                    let ty = self.ty(t, "")?;
                    for id in ids {
                        if fields.iter().any(|f| f.0.eq_ignore_ascii_case(&id.name)) {
                            return fail(id.pos, format!("Duplicate identifier '{}'", id.name));
                        }
                        fields.push((id.name.clone(), ty.clone()));
                    }
                }
                Rc::new(Type::Record(Rc::new(RecordType { name: name.into(), fields })))
            }
            TypeKind::Proc { sig, .. } => Rc::new(Type::Proc(Rc::new(self.sig(sig)?))),
            TypeKind::Pointer(_) => return fail(t.pos, "pointer types are not supported"),
        })
    }

    pub(super) fn sig(&mut self, s: &ast::Signature) -> C<Sig> {
        let mut params = Vec::with_capacity(s.params.len());
        for p in &s.params {
            let ty = match &p.ty {
                Some(t) => Some(self.ty(t, "")?),
                None => None,
            };
            params.push(SigParam { name: p.name.name.clone(), mode: p.mode, ty, optional: false });
        }
        let ret = match &s.ret {
            Some(t) => Some(self.ty(t, "")?),
            None => None,
        };
        Ok(Sig { params, ret })
    }

    /// Evaluates an expression that must be constant.
    pub(super) fn const_value(&mut self, e: &Expr, want: Option<&TypeRef>) -> C<(TypeRef, Value)> {
        // Compiled into a function that is thrown away: whatever folds is constant.
        self.funcs.push(Func::new("", 0));
        let r = self.value(e, want);
        self.funcs.pop();
        let v = r?;
        match v.loc {
            Loc::Const(x) => Ok((v.ty, x)),
            Loc::Reg(_) => fail(e.pos, "constant expression expected"),
        }
    }

    /// The type and ordinal of a constant.
    pub(super) fn const_ordinal(&mut self, e: &Expr) -> C<(TypeRef, i64)> {
        let (t, v) = self.const_value(e, None)?;
        match ordinal(&v) {
            Some(n) if t.is_ordinal() => Ok((t, n)),
            _ => fail(e.pos, "ordinal constant expected"),
        }
    }
}
