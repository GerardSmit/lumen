//! Expressions.

use std::rc::Rc;

use lumen_vm::bytecode::{op::RegType, ArithOp, Op, CAPTURE_REG, CAPTURE_UPVAL};
use lumen_vm::heap::Gc;

use super::{CResult, Compiler, ConstState, Line, Local};
use crate::ast::{self, BinOp, Expr, ExprKind, Lit, UnOp};
use crate::class::class_ref;
use crate::lang::ext;
use crate::obj::Obj;
use crate::ops;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

/// What a name refers to.
pub(super) enum Name {
    Local(u8, TypeSpec),
    Upval(u8, TypeSpec),
    Field(Rc<str>, TypeSpec),
    /// A static variable of class `obj`.
    Static(Gc<Obj>, TypeSpec),
    Const(Value, TypeSpec),
    Method,
    Signal,
    Global(Rc<str>),
    NativeMember,
}

impl Compiler<'_> {
    /// Evaluate `e` into some register: a local's own register, or a new temporary.
    pub(super) fn expr(&mut self, e: &Expr) -> CResult<(u8, TypeSpec)> {
        match &e.kind {
            ExprKind::Ident(n) => {
                if let Some((r, t)) = self.local_reg(n) {
                    return Ok((r, t));
                }
            }
            ExprKind::SelfRef if !self.f().is_static => {
                let t = self.self_type();
                return Ok((0, t));
            }
            _ => {}
        }
        let r = self.alloc();
        let t = self.expr_to(e, r)?;
        Ok((r, t))
    }

    pub(super) fn self_type(&mut self) -> TypeSpec {
        let c = self.f().class;
        TypeSpec::Object(self.classes[c].obj.clone())
    }

    /// The register and type of a local of the current function.
    fn local_reg(&mut self, n: &str) -> Option<(u8, TypeSpec)> {
        let f = self.f();
        let l = f.locals.iter_mut().rev().find(|l| &*l.name == n && !l.pending)?;
        l.used = true;
        if l.constant.is_some() {
            return None;
        }
        Some((l.reg, l.ty.clone()))
    }

    /// Evaluate `e` into register `dst`.
    pub(super) fn expr_to(&mut self, e: &Expr, dst: u8) -> CResult<TypeSpec> {
        let mark = self.f().top.max(dst + 1);
        self.f().top = mark;
        self.f().b.line(e.line);
        let t = self.expr_inner(e, dst);
        self.f().top = mark;
        t
    }

    fn expr_inner(&mut self, e: &Expr, dst: u8) -> CResult<TypeSpec> {
        match &e.kind {
            ExprKind::Lit(l) => Ok(self.lit(l, dst)),
            ExprKind::Ident(n) => self.ident_to(n, e.line, dst),
            ExprKind::SelfRef => {
                if self.f().is_static {
                    self.error(e.line, "Cannot use \"self\" inside a static function.");
                    return Err(());
                }
                self.f().b.abc(Op::Move, dst, 0, 0);
                Ok(self.self_type())
            }
            ExprKind::Array(items) => {
                let first = self.f().top;
                let regs: Vec<u8> = items.iter().map(|_| self.alloc()).collect();
                self.operands_to(&items.iter().collect::<Vec<_>>(), &regs)?;
                self.f().b.ext(ext::NEWARRAY, dst, first, 0);
                self.f().b.aux(items.len() as u32);
                Ok(TypeSpec::Builtin(vt::ARRAY))
            }
            ExprKind::Dict(items) => {
                let mut seen: Vec<(Value, Line)> = Vec::new();
                let first = self.f().top;
                for (k, _) in items {
                    if let Some(kv) = self.const_eval(k, false) {
                        if let Some((_, l)) = seen.iter().find(|(x, _)| ops::key_eq(x, &kv)) {
                            let s = ops::stringify(self.rt, &kv);
                            self.error(k.line, format!("Key \"{s}\" was already used in this dictionary (at line {l})."));
                        } else {
                            seen.push((kv, k.line));
                        }
                    }
                }
                let flat: Vec<&Expr> = items.iter().flat_map(|(k, v)| [k, v]).collect();
                let regs: Vec<u8> = flat.iter().map(|_| self.alloc()).collect();
                self.operands_to(&flat, &regs)?;
                self.f().b.ext(ext::NEWDICT, dst, first, 0);
                self.f().b.aux(items.len() as u32);
                Ok(TypeSpec::Builtin(vt::DICTIONARY))
            }
            ExprKind::Unary(op, a) => {
                if let Some(v) = self.const_eval(e, false) {
                    self.warn_folded_int_div(a);
                    return Ok(self.load_value(v, dst));
                }
                let (ra, ta) = self.expr(a)?;
                match op {
                    UnOp::Neg => {
                        self.f().b.abc(Op::Neg, dst, ra, 0);
                        Ok(if ta.is_numeric() { if ta.is_int() { types::INT } else { types::FLOAT } } else { TypeSpec::Variant })
                    }
                    UnOp::Not => {
                        self.f().b.abc(Op::Not, dst, ra, 0);
                        Ok(types::BOOL)
                    }
                    UnOp::Pos => {
                        self.f().b.ext(ext::UNOP, dst, ra, 0);
                        Ok(ta)
                    }
                    UnOp::BitNot => {
                        self.f().b.ext(ext::UNOP, dst, ra, 1);
                        Ok(types::INT)
                    }
                }
            }
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b, dst, e.line, e),
            ExprKind::Ternary { cond, then, other } => {
                let l_else = self.jump_if_false(cond)?;
                let t1 = self.expr_to(then, dst)?;
                let l_end = self.f().b.jump(Op::Jump, 0);
                self.f().b.here(l_else).map_err(|_| ())?;
                let t2 = self.expr_to(other, dst)?;
                self.f().b.here(l_end).map_err(|_| ())?;
                if t1 == t2 {
                    Ok(t1)
                } else {
                    if !t1.is_variant() && !t2.is_variant() && !matches!(t1, TypeSpec::Nil) && !matches!(t2, TypeSpec::Nil) && !(t1.is_numeric() && t2.is_numeric()) {
                        self.warn(e.line, "INCOMPATIBLE_TERNARY", "Values of the ternary operator are not mutually compatible.".into());
                    }
                    Ok(TypeSpec::Variant)
                }
            }
            ExprKind::Is { e: x, ty, negated } => {
                let (rx, _) = self.expr(x)?;
                let Some(t) = self.resolve_type(ty, self.cur) else { return Err(()) };
                let k = self.type_k(&t);
                self.f().b.ext(ext::IS, dst, rx, *negated as u8);
                self.f().b.aux(k);
                Ok(types::BOOL)
            }
            ExprKind::As { e: x, ty } => {
                let (rx, tx) = self.expr(x)?;
                let Some(t) = self.resolve_type(ty, self.cur) else { return Err(()) };
                if let (Some(a), Some(b)) = (tx.builtin_id(), t.builtin_id()) {
                    if !tx.is_variant() && a != b && a != vt::OBJECT && b != vt::OBJECT && !ops::can_convert_strict(a, b) && !(a == vt::INT && matches!(t, TypeSpec::Enum(_))) {
                        self.error(e.line, format!("Invalid cast. Cannot convert from \"{}\" to \"{}\".", tx.name(), t.name()));
                    }
                }
                if tx.is_variant() {
                    self.warn(e.line, "UNSAFE_CAST", format!("Casting \"Variant\" to \"{}\" is unsafe.", t.name()));
                }
                let k = self.type_k(&t);
                self.f().b.ext(ext::AS, dst, rx, 0);
                self.f().b.aux(k);
                Ok(t)
            }
            ExprKind::Call { callee, args } => self.call(callee, args, dst, e.line),
            ExprKind::Attr { e: obj, name } => self.attr(obj, name, dst, e.line),
            ExprKind::Index { e: obj, idx } => {
                if let Some(v) = self.const_eval(e, false) {
                    return Ok(self.load_value(v, dst));
                }
                let (ro, to) = self.expr(obj)?;
                let (ri, ti) = self.expr(idx)?;
                if matches!(to, TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Array(_)) && matches!(ti, TypeSpec::Builtin(vt::BOOL) | TypeSpec::Builtin(vt::STRING)) {
                    self.error(idx.line, format!("Invalid index type \"{}\" for a base of type \"{}\".", ti.name(), to.name()));
                }
                self.f().b.abc(Op::GetIndex, dst, ro, ri);
                Ok(match &to {
                    TypeSpec::Array(t) => (**t).clone(),
                    TypeSpec::Dict(_, v) => (**v).clone(),
                    TypeSpec::Builtin(vt::STRING) => types::STRING,
                    TypeSpec::Builtin(id) if crate::obj::PackedKind::ALL.iter().any(|k| k.type_id() == *id) => match *id {
                        29..=31 => types::INT,
                        32 | 33 => types::FLOAT,
                        34 => types::STRING,
                        _ => TypeSpec::Variant,
                    },
                    _ => TypeSpec::Variant,
                })
            }
            ExprKind::Super { name, args } => self.super_call(name.as_deref(), args.as_deref(), dst, e.line),
            ExprKind::Await(x) => {
                let (rx, tx) = self.expr(x)?;
                if !self.f().coroutine {
                    // Lambdas with `await` are coroutines too; only reached through nesting.
                }
                let is_coroutine_call = self.is_coroutine_call(x);
                if !is_coroutine_call && !matches!(tx, TypeSpec::Builtin(vt::SIGNAL) | TypeSpec::Variant) {
                    self.warn(e.line, "REDUNDANT_AWAIT", "\"await\" keyword is unnecessary because the expression isn't a coroutine nor a signal.".into());
                }
                self.f().b.ext(ext::AWAIT, dst, rx, 0);
                Ok(TypeSpec::Variant)
            }
            ExprKind::Preload(p) => {
                let ExprKind::Lit(Lit::Str(path)) = &p.kind else {
                    self.error(e.line, "Preloaded path must be a constant string.");
                    return Err(());
                };
                let full = self.resolve_rel_path(path);
                match self.load_dependency(&full, e.line) {
                    Some(v) => Ok(self.load_value(v, dst)),
                    None => Err(()),
                }
            }
            ExprKind::GetNode { path, unique } => {
                if self.f().is_static {
                    let what = if *unique { "%" } else { "$" };
                    self.error(e.line, format!("Cannot use shorthand \"get_node()\" notation (\"{what}\") in a static function."));
                    return Err(());
                }
                let k = self.str_k(path);
                self.f().b.ext(ext::GETNODE, dst, 0, *unique as u8);
                self.f().b.aux(k);
                Ok(TypeSpec::Variant)
            }
            ExprKind::Lambda(f) => self.lambda(f, dst),
            ExprKind::Assign { .. } => {
                self.error(e.line, "Assignment is not allowed inside an expression.");
                Err(())
            }
        }
    }

    fn is_coroutine_call(&mut self, x: &Expr) -> bool {
        match &x.kind {
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Ident(n) => {
                    let c = self.f().class;
                    // SAFETY: classes are not mutably borrowed while compiling.
                    unsafe { class_ref(&self.classes[c].obj) }.methods.get(n.as_ref()).is_some_and(|m| m.is_coroutine)
                }
                _ => true,
            },
            _ => false,
        }
    }

    pub(super) fn lit(&mut self, l: &Lit, dst: u8) -> TypeSpec {
        match l {
            Lit::Null => {
                self.f().b.abc(Op::LoadNil, dst, 0, 0);
                TypeSpec::Nil
            }
            Lit::Bool(b) => {
                self.f().b.abc(Op::LoadBool, dst, *b as u8, 0);
                types::BOOL
            }
            Lit::Int(i) => {
                if self.f().b.load_int(dst, *i).is_none() {
                    let k = self.konst(Value::Int(*i));
                    self.f().b.load_k(dst, k);
                }
                types::INT
            }
            Lit::Float(x) => {
                let k = self.konst(Value::Float(*x));
                self.f().b.load_k(dst, k);
                types::FLOAT
            }
            Lit::Str(s) => {
                let k = self.str_k(s);
                self.f().b.load_k(dst, k);
                types::STRING
            }
            Lit::StrName(s) => {
                let k = self.konst(Value::name(s));
                self.f().b.load_k(dst, k);
                TypeSpec::Builtin(vt::STRING_NAME)
            }
            Lit::NodePath(s) => {
                let k = self.konst(Value::NodePath(s.as_ref().into()));
                self.f().b.load_k(dst, k);
                TypeSpec::Builtin(vt::NODE_PATH)
            }
        }
    }

    /// Load a constant value.
    pub(super) fn load_value(&mut self, v: Value, dst: u8) -> TypeSpec {
        let t = self.static_type_of_value(&v);
        match v {
            Value::Nil => {
                self.f().b.abc(Op::LoadNil, dst, 0, 0);
            }
            Value::Bool(b) => {
                self.f().b.abc(Op::LoadBool, dst, b as u8, 0);
            }
            Value::Int(i) if self.f().b.load_int(dst, i).is_some() => {}
            v => {
                let k = self.konst(v);
                self.f().b.load_k(dst, k);
            }
        }
        t
    }

    // ---- names -----------------------------------------------------------------------------------

    /// Resolve an identifier (without emitting code, except upvalue captures).
    pub(super) fn resolve_name(&mut self, n: &str, line: Line) -> Option<Name> {
        // Locals of the current function.
        {
            let f = self.f();
            if let Some(l) = f.locals.iter_mut().rev().find(|l| &*l.name == n && !l.pending) {
                l.used = true;
                if let Some(v) = &l.constant {
                    return Some(Name::Const(v.clone(), l.ty.clone()));
                }
                return Some(Name::Local(l.reg, l.ty.clone()));
            }
        }
        // Locals of enclosing functions (lambda captures by value).
        if let Some(u) = self.capture(n, self.funcs.len() - 1) {
            return Some(u);
        }
        let cid = self.f().class;
        self.member_name(cid, n, line)
    }

    /// Capture `n` from the functions enclosing function `fi` (recursively).
    fn capture(&mut self, n: &str, fi: usize) -> Option<Name> {
        if let Some(i) = self.funcs[fi].upvals.iter().position(|u| &*u.0 == n) {
            let t = self.funcs[fi].upvals[i].3.clone();
            return Some(Name::Upval(i as u8, t));
        }
        if fi == 0 || !self.funcs[fi].is_lambda {
            return None;
        }
        let parent = fi - 1;
        let found = self.funcs[parent].locals.iter_mut().rev().find(|l| &*l.name == n && !l.pending).map(|l| {
            l.used = true;
            (l.reg, l.ty.clone(), l.constant.clone())
        });
        let (kind, idx, ty) = match found {
            Some((_, t, Some(v))) => return Some(Name::Const(v, t)),
            Some((reg, t, None)) => (CAPTURE_REG, reg, t),
            None => match self.capture(n, parent)? {
                Name::Upval(i, t) => (CAPTURE_UPVAL, i, t),
                other => return Some(other),
            },
        };
        let f = &mut self.funcs[fi];
        f.upvals.push((n.into(), kind, idx, ty.clone()));
        Some(Name::Upval((f.upvals.len() - 1) as u8, ty))
    }

    /// A member visible from class `cid`: own and inherited members, then the outer classes'
    /// constants and statics, then globals.
    pub(super) fn member_name(&mut self, cid: usize, n: &str, line: Line) -> Option<Name> {
        let obj = self.classes[cid].obj.clone();
        if self.classes[cid].consts.contains_key(n) {
            let v = self.class_const(cid, n)?;
            let t = self.class_const_type(cid, n);
            return Some(Name::Const(v, t));
        }
        // SAFETY: classes are not mutably borrowed while compiling.
        let k = unsafe { class_ref(&obj) };
        if let Some(&i) = k.field_map.get(n) {
            return Some(Name::Field(n.into(), k.fields[i as usize].ty.clone()));
        }
        if let Some((c, i)) = crate::class::ClassObj::static_slot(&obj, n) {
            let t = unsafe { class_ref(&c) }.statics[i].ty.clone();
            return Some(Name::Static(c, t));
        }
        if k.methods.contains_key(n) {
            return Some(Name::Method);
        }
        if k.signals.contains_key(n) {
            return Some(Name::Signal);
        }
        if let Some(v) = k.constant(n) {
            let t = self.static_type_of_value(&v);
            return Some(Name::Const(v, t));
        }
        if k.natives.contains_key(n) {
            return Some(Name::NativeMember);
        }
        if crate::builtins::native_property(&k.native, n).is_some() {
            return Some(Name::NativeMember);
        }
        let mut outer = self.classes[cid].outer;
        while let Some(o) = outer {
            if self.classes[o].consts.contains_key(n) {
                let v = self.class_const(o, n)?;
                let t = self.class_const_type(o, n);
                return Some(Name::Const(v, t));
            }
            let oobj = self.classes[o].obj.clone();
            if let Some((c, i)) = crate::class::ClassObj::static_slot(&oobj, n) {
                let t = unsafe { class_ref(&c) }.statics[i].ty.clone();
                return Some(Name::Static(c, t));
            }
            if let Some(v) = unsafe { class_ref(&oobj) }.constant(n) {
                let t = self.static_type_of_value(&v);
                return Some(Name::Const(v, t));
            }
            outer = self.classes[o].outer;
        }
        if let Some(v) = crate::builtins::global_constant(n) {
            let t = self.static_type_of_value(&v);
            return Some(Name::Const(v, t));
        }
        if let Some(v) = self.global_class(n) {
            let t = self.static_type_of_value(&v);
            return Some(Name::Const(v, t));
        }
        if self.rt.global_map.contains_key(n) {
            return Some(Name::Global(n.into()));
        }
        let _ = line;
        None
    }

    fn ident_to(&mut self, n: &str, line: Line, dst: u8) -> CResult<TypeSpec> {
        let Some(name) = self.resolve_name(n, line) else {
            self.error(line, format!("Identifier \"{n}\" not declared in the current scope."));
            return Err(());
        };
        self.load_name(name, n, line, dst)
    }

    pub(super) fn load_name(&mut self, name: Name, n: &str, line: Line, dst: u8) -> CResult<TypeSpec> {
        match name {
            Name::Local(r, t) => {
                if r != dst {
                    self.f().b.abc(Op::Move, dst, r, 0);
                }
                Ok(t)
            }
            Name::Upval(i, t) => {
                self.f().b.abc(Op::GetUpval, dst, i, 0);
                Ok(t)
            }
            Name::Const(v, t) => {
                self.load_value(v, dst);
                Ok(t)
            }
            Name::Field(fname, t) => {
                if self.f().is_static {
                    self.error(line, format!("Cannot access non-static member \"{n}\" from a static function."));
                    return Err(());
                }
                if self.f().static_init {
                    self.error(line, format!("Cannot access non-static member \"{n}\" from a static variable initializer."));
                    return Err(());
                }
                if self.f().accessor_of.as_deref() == Some(&*fname) {
                    let c = self.f().class;
                    let idx = self.field_index(c, &fname);
                    self.emit_ext_k(ext::GETRAW, dst, 0, idx);
                } else {
                    let k = self.str_k(&fname);
                    self.f().b.keyed(Op::GetField, dst, 0, k);
                }
                Ok(t)
            }
            Name::Static(c, t) => {
                let raw = self.f().accessor_of.as_deref() == Some(n);
                let cls = self.alloc();
                self.load_class(&c, cls);
                let k = self.str_k(n);
                if raw {
                    self.emit_ext_k(ext::GETRAW_STATIC, dst, cls, k);
                } else {
                    self.f().b.keyed(Op::GetField, dst, cls, k);
                }
                Ok(t)
            }
            Name::Method | Name::Signal | Name::NativeMember => {
                let base = if self.f().is_static { self.class_reg() } else { 0 };
                let k = self.str_k(n);
                self.f().b.keyed(Op::GetField, dst, base, k);
                Ok(TypeSpec::Variant)
            }
            Name::Global(g) => {
                let k = self.str_k(&g);
                self.f().b.keyed(Op::GetGlobal, dst, 0, k);
                self.f().b.ext(ext::MKCALLABLE, dst, dst, 0);
                self.f().b.aux(k);
                Ok(TypeSpec::Builtin(vt::CALLABLE))
            }
        }
    }

    /// Load the class of the running function into a new register.
    pub(super) fn class_reg(&mut self) -> u8 {
        let r = self.alloc();
        self.f().b.abc(Op::GetUpval, r, 0, 0);
        r
    }

    /// Load class `c` (the function's own class through upvalue 0, others as constants).
    pub(super) fn load_class(&mut self, c: &Gc<Obj>, dst: u8) {
        let own = self.f().class;
        if Gc::ptr_eq(&self.classes[own].obj, c) {
            self.f().b.abc(Op::GetUpval, dst, 0, 0);
        } else {
            let k = self.konst(Value::Class(c.clone()));
            self.f().b.load_k(dst, k);
        }
    }

    // ---- operators -------------------------------------------------------------------------------

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, dst: u8, line: Line, whole: &Expr) -> CResult<TypeSpec> {
        let fuse = std::mem::take(&mut self.fuse_cmp);
        if matches!(op, BinOp::And | BinOp::Or) {
            let (ra, _) = self.expr(a)?;
            let jop = if op == BinOp::And { Op::JumpIfNot } else { Op::JumpIf };
            let l1 = self.f().b.jump(jop, ra);
            let (rb, _) = self.expr(b)?;
            let l2 = self.f().b.jump(jop, rb);
            self.f().b.abc(Op::LoadBool, dst, (op == BinOp::And) as u8, 1);
            self.f().b.here(l1).map_err(|_| ())?;
            self.f().b.here(l2).map_err(|_| ())?;
            self.f().b.abc(Op::LoadBool, dst, (op == BinOp::Or) as u8, 0);
            return Ok(types::BOOL);
        }
        let ta0 = self.peek_type(a);
        let tb0 = self.peek_type(b);
        if op == BinOp::Div && ta0.is_int() && tb0.is_int() && !self.assign_op {
            self.warn(line, "INTEGER_DIVISION", "Integer division. Decimal part will be discarded.".into());
        }
        if let Some(v) = self.const_eval(whole, false) {
            self.warn_folded_int_div(a);
            self.warn_folded_int_div(b);
            return Ok(self.load_value(v, dst));
        }
        let scalar = |v: Option<Value>| v.is_some_and(|v| !matches!(v, Value::Array(_) | Value::Dict(_)));
        let constant = scalar(self.const_eval(a, false)) && scalar(self.const_eval(b, false));
        let assign = std::mem::take(&mut self.assign_op);
        // A bare member on the left is read after the right operand (see `operands_to`).
        let late_a = self.member_operand(a) && !self.member_operand(b);
        let (ra, mut ta) = if late_a { (self.alloc(), ta0.clone()) } else { self.expr(a)? };
        let kop = match op {
            BinOp::Add => Some(Op::AddK),
            BinOp::Sub => Some(Op::SubK),
            BinOp::Mul => Some(Op::MulK),
            BinOp::Div => Some(Op::DivK),
            BinOp::Mod => Some(Op::ModK),
            BinOp::Pow => Some(Op::PowK),
            _ => None,
        };
        let kb = match kop {
            Some(_) if !matches!(ta, TypeSpec::Builtin(vt::STRING) | TypeSpec::Builtin(vt::STRING_NAME)) => {
                self.const_eval(b, false).filter(|v| matches!(v, Value::Int(_) | Value::Float(_)))
            }
            _ => None,
        };
        let kb = kb.and_then(|v| {
            let t = self.static_type_of_value(&v);
            let k = self.konst(v);
            u8::try_from(k).ok().map(|k| (k, t))
        });
        let (rb, tb) = match &kb {
            Some((_, t)) => (0, t.clone()),
            None => self.expr(b)?,
        };
        if late_a {
            ta = self.expr_to(a, ra)?;
        }
        self.check_operands(op, &ta, &tb, line, constant, assign);
        if let (Some(kop), Some((k, _))) = (kop, &kb) {
            self.f().b.abc(kop, dst, ra, *k);
            return Ok(binop_type(op, &ta, &tb));
        }
        let core = match op {
            BinOp::Add => Some(Op::Add),
            BinOp::Sub => Some(Op::Sub),
            BinOp::Mul => Some(Op::Mul),
            BinOp::Div => Some(Op::Div),
            BinOp::Mod => Some(Op::Mod),
            BinOp::Pow => Some(Op::Pow),
            BinOp::Eq => Some(Op::Eq),
            BinOp::Ne => Some(Op::Ne),
            BinOp::Lt => Some(Op::Lt),
            BinOp::Le => Some(Op::Le),
            BinOp::Gt => Some(Op::Gt),
            BinOp::Ge => Some(Op::Ge),
            _ => None,
        };
        if op == BinOp::Mod && matches!(ta, TypeSpec::Builtin(vt::STRING) | TypeSpec::Builtin(vt::STRING_NAME)) {
            self.f().b.ext(ext::BIN, dst, ra, rb);
            self.f().b.aux(ops::Op::Mod as u32);
            return Ok(types::STRING);
        }
        let jop = match core {
            Some(Op::Eq) => Some(Op::JumpIfEq),
            Some(Op::Ne) => Some(Op::JumpIfNe),
            Some(Op::Lt) => Some(Op::JumpIfLt),
            Some(Op::Le) => Some(Op::JumpIfLe),
            Some(Op::Gt) => Some(Op::JumpIfGt),
            Some(Op::Ge) => Some(Op::JumpIfGe),
            _ => None,
        };
        if let (true, Some(j)) = (fuse, jop) {
            let l = self.f().b.cmp_jump(j, ra, rb, true);
            self.fused = Some(l);
            return Ok(types::BOOL);
        }
        match core {
            Some(o) => {
                let reg = |ty: &TypeSpec| match ty {
                    TypeSpec::Builtin(vt::INT) => Some(RegType::I64),
                    TypeSpec::Builtin(vt::FLOAT) => Some(RegType::F64),
                    _ => None,
                };
                let typed = ArithOp::of(o).and_then(|op| reg(&ta)?.binary(op, reg(&tb)?));
                self.f().b.abc(typed.unwrap_or(o), dst, ra, rb);
            }
            None => {
                let xop = match op {
                    BinOp::Shl => ops::Op::Shl,
                    BinOp::Shr => ops::Op::Shr,
                    BinOp::BitAnd => ops::Op::BitAnd,
                    BinOp::BitOr => ops::Op::BitOr,
                    BinOp::BitXor => ops::Op::BitXor,
                    BinOp::In | BinOp::NotIn => ops::Op::In,
                    _ => unreachable!(),
                };
                self.f().b.ext(ext::BIN, dst, ra, rb);
                self.f().b.aux(xop as u32);
                if op == BinOp::NotIn {
                    self.f().b.abc(Op::Not, dst, dst, 0);
                }
            }
        }
        Ok(binop_type(op, &ta, &tb))
    }

    fn check_operands(&mut self, op: BinOp, ta: &TypeSpec, tb: &TypeSpec, line: Line, constant: bool, assign: bool) {
        let (Some(a), Some(b)) = (simple_builtin(ta), simple_builtin(tb)) else { return };
        let host = |t: i64| (vt::VECTOR2..vt::STRING_NAME).contains(&t) && t != vt::STRING;
        if host(a) || host(b) {
            return;
        }
        let bad = match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Pow => {
                let num = |t: i64| t == vt::INT || t == vt::FLOAT;
                let s = |t: i64| t == vt::STRING || t == vt::STRING_NAME;
                !(num(a) && num(b) || (op == BinOp::Add && s(a) && s(b)) || (op == BinOp::Add && a == vt::ARRAY && b == vt::ARRAY))
            }
            BinOp::Shl | BinOp::Shr | BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor => !(a == vt::INT && b == vt::INT),
            _ => false,
        };
        if bad {
            let msg = if assign {
                format!("Invalid operands \"{}\" and \"{}\" for assignment operator.", ta.name(), tb.name())
            } else if constant {
                format!("Invalid operands to operator {}, {} and {}.", op.text(), ta.name(), tb.name())
            } else {
                format!("Invalid operands \"{}\" and \"{}\" for \"{}\" operator.", ta.name(), tb.name(), op.text())
            };
            self.error(line, msg);
        }
    }

    // ---- calls -----------------------------------------------------------------------------------

    /// Arguments into consecutive registers from `first`; returns their static types.
    fn args_to(&mut self, args: &[Expr]) -> CResult<Vec<TypeSpec>> {
        let regs: Vec<u8> = args.iter().map(|_| self.alloc()).collect();
        self.operands_to(&args.iter().collect::<Vec<_>>(), &regs)
    }

    /// Evaluate `items` into `regs` as Godot does: a bare member variable of `self` (without a
    /// getter) is an address the operation reads when it runs, so it is read after the other
    /// operands, seeing what their calls assigned to it.
    fn operands_to(&mut self, items: &[&Expr], regs: &[u8]) -> CResult<Vec<TypeSpec>> {
        let late: Vec<bool> = items.iter().map(|e| self.member_operand(e)).collect();
        let mut ts = vec![TypeSpec::Variant; items.len()];
        for pass in [false, true] {
            for (i, e) in items.iter().enumerate() {
                if late[i] == pass {
                    ts[i] = self.expr_to(e, regs[i])?;
                }
            }
        }
        Ok(ts)
    }

    /// Whether `e` names a member variable of `self` that has no getter (see `operands_to`).
    fn member_operand(&mut self, e: &Expr) -> bool {
        let ExprKind::Ident(n) = &e.kind else { return false };
        let f = self.f();
        if f.is_static || f.static_init || f.is_lambda || f.locals.iter().any(|l| &*l.name == n.as_ref() && !l.pending) {
            return false;
        }
        let cid = self.f().class;
        let obj = self.classes[cid].obj.clone();
        // SAFETY: classes are not mutably borrowed while compiling.
        let k = unsafe { class_ref(&obj) };
        k.field_map.get(n.as_ref()).and_then(|&i| k.fields.get(i as usize)).is_some_and(|fi| fi.getter.is_none())
    }

    fn call(&mut self, callee: &Expr, args: &[Expr], dst: u8, line: Line) -> CResult<TypeSpec> {
        match &callee.kind {
            ExprKind::Ident(n) => self.call_name(n, args, dst, line),
            ExprKind::Attr { e: obj, name } => self.call_attr(obj, name, args, dst, line),
            _ => {
                self.error(line, "Cannot call an expression; use \".call()\".".to_string());
                Err(())
            }
        }
    }

    fn call_name(&mut self, n: &str, args: &[Expr], dst: u8, line: Line) -> CResult<TypeSpec> {
        if n == "@enum" {
            let t = self.expr_to(&args[0], dst)?;
            return Ok(t);
        }
        let cid = self.f().class;
        let obj = self.classes[cid].obj.clone();
        // SAFETY: classes are not mutably borrowed while compiling.
        let k = unsafe { class_ref(&obj) };
        let method = k.methods.get(n).cloned();
        let native = k.natives.contains_key(n);
        if let Some(m) = &method {
            if !m.is_static && (self.f().is_static || self.f().static_init) {
                let fname = self.f().name.clone();
                let msg = if self.f().static_init {
                    format!("Cannot call non-static function \"{n}()\" from a static variable initializer.")
                } else {
                    format!("Cannot call non-static function \"{n}()\" from the static function \"{}()\".", fname.rsplit('.').next().unwrap_or(&fname))
                };
                self.error(line, msg);
                return Err(());
            }
            self.check_arg_count(n, m.required as usize, m.params.len(), m.rest, args.len(), line);
        }
        if method.is_some() || native {
            let base = self.alloc();
            let selfr = self.alloc();
            let is_static = self.f().is_static || self.f().static_init;
            if is_static {
                self.f().b.abc(Op::GetUpval, selfr, 0, 0);
            } else {
                self.f().b.abc(Op::Move, selfr, 0, 0);
            }
            let kk = self.str_k(n);
            self.f().b.keyed(Op::Method, base, selfr, kk);
            let ts = self.args_to(args)?;
            if let Some(m) = &method {
                self.check_arg_types(&m.params, &ts, args);
            }
            self.f().b.abc(Op::Call, base, (args.len() + 2) as u8, 2);
            if base != dst {
                self.f().b.abc(Op::Move, dst, base, 0);
            }
            return Ok(method.map_or(TypeSpec::Variant, |m| match &m.ret {
                TypeSpec::Void => TypeSpec::Void,
                t => t.clone(),
            }));
        }
        // Outer classes' static functions.
        let mut outer = self.classes[cid].outer;
        while let Some(o) = outer {
            let oobj = self.classes[o].obj.clone();
            if let Some(m) = unsafe { class_ref(&oobj) }.methods.get(n).cloned() {
                if m.is_static {
                    let base = self.alloc();
                    let selfr = self.alloc();
                    self.load_class(&oobj, selfr);
                    let kk = self.str_k(n);
                    self.f().b.keyed(Op::Method, base, selfr, kk);
                    self.args_to(args)?;
                    self.f().b.abc(Op::Call, base, (args.len() + 2) as u8, 2);
                    if base != dst {
                        self.f().b.abc(Op::Move, dst, base, 0);
                    }
                    return Ok(m.ret.clone());
                }
            }
            outer = self.classes[o].outer;
        }
        // Constructors of builtin and host types, utility functions.
        if n == "Object" {
            self.error(line, "Invalid constructor \"Object()\", use \"Object.new()\" instead.");
            return Err(());
        }
        if let Some(v) = self.const_call(n, args, false).filter(ops::is_plain) {
            for a in args {
                self.warn_folded_int_div(a);
            }
            self.load_value(v, dst);
            if let Some(i) = vt::by_name(n) {
                return Ok(TypeSpec::Builtin(i));
            }
            let ts: Vec<TypeSpec> = args.iter().map(|a| self.peek_type(a)).collect();
            let ret = crate::builtins::utility_info(n).map_or(TypeSpec::Variant, |i| i.2);
            return Ok(self.utility_ret(n, &ts).unwrap_or(ret));
        }
        if matches!(n, "float" | "int") && args.len() == 1 && self.global_class(n).is_some() {
            let r = self.alloc();
            let t = self.expr_to(&args[0], r)?;
            let int = n == "int";
            if (int && t == types::INT) || (!int && t == types::FLOAT) {
                self.f().b.abc(Op::Move, dst, r, 0);
            } else {
                self.f().b.ext(ext::CONV, dst, r, int as u8);
            }
            return Ok(if int { types::INT } else { types::FLOAT });
        }
        if self.rt.global_map.contains_key(n) {
            let info = crate::builtins::utility_info(n);
            if let Some((min, max, _)) = info {
                if args.len() < min {
                    self.error(line, format!("Too few arguments for \"{n}()\" call. Expected at least {min} but received {}.", args.len()));
                    return Err(());
                }
                if let Some(max) = max {
                    if args.len() > max {
                        self.error(line, format!("Too many arguments for \"{n}()\" call. Expected at most {max} but received {}.", args.len()));
                        return Err(());
                    }
                }
            }
            if n == "range" {
                // Static analysis of range arguments.
                for a in args {
                    let t = self.peek_type(a);
                    if !t.is_variant() && !t.is_numeric() && !matches!(t, TypeSpec::Builtin(vt::BOOL)) {
                        self.error(a.line, format!("Invalid argument for \"range()\" call. Argument {} should be int or float but \"{}\" was given.", 1, t.name()));
                    }
                }
            }
            let base = self.alloc();
            let kk = self.str_k(n);
            self.f().b.keyed(Op::GetGlobal, base, 0, kk);
            let ts = self.args_to(args)?;
            self.check_utility_args(n, &ts, args, line);
            self.f().b.abc(Op::Call, base, (args.len() + 1) as u8, 2);
            if base != dst {
                self.f().b.abc(Op::Move, dst, base, 0);
            }
            let ret = info.map_or(TypeSpec::Variant, |i| i.2.clone());
            if matches!(ret, TypeSpec::Void) {
                return Ok(TypeSpec::Void);
            }
            return Ok(self.utility_ret(n, &ts).unwrap_or(ret));
        }
        if let Some(v) = self.global_class(n) {
            let base = self.alloc();
            self.load_value(v.clone(), base);
            let ts = self.args_to(args)?;
            self.f().b.abc(Op::Call, base, (args.len() + 1) as u8, 2);
            if base != dst {
                self.f().b.abc(Op::Move, dst, base, 0);
            }
            let _ = ts;
            return Ok(match vt::by_name(n) {
                Some(i) if i != vt::OBJECT => TypeSpec::Builtin(i),
                _ => match n {
                    "Array" => TypeSpec::Builtin(vt::ARRAY),
                    "Dictionary" => TypeSpec::Builtin(vt::DICTIONARY),
                    _ => TypeSpec::Variant,
                },
            });
        }
        // A local or member holding a callable is not callable with `()`.
        let what = if self.f().is_static { "static function".to_string() } else { "base self".to_string() };
        let _ = what;
        self.error(line, format!("Function \"{n}()\" not found in base self."));
        Err(())
    }

    fn check_arg_count(&mut self, n: &str, required: usize, total: usize, rest: bool, got: usize, line: Line) {
        if got < required {
            self.error(line, format!("Too few arguments for \"{n}()\" call. Expected at least {required} but received {got}."));
        } else if got > total && !rest {
            self.error(line, format!("Too many arguments for \"{n}()\" call. Expected at most {total} but received {got}."));
        }
    }

    fn check_arg_types(&mut self, params: &[TypeSpec], ts: &[TypeSpec], args: &[Expr]) {
        for (i, (p, t)) in params.iter().zip(ts).enumerate() {
            if p.is_variant() {
                continue;
            }
            if t.is_variant() {
                self.warn(
                    args[i].line,
                    "UNSAFE_CALL_ARGUMENT",
                    format!("The argument {} of the function \"{}()\" requires the subtype \"{}\" but the supertype \"Variant\" was provided.", i + 1, "?", p.name()),
                );
                self.warnings.pop();
                continue;
            }
            if let (Some(a), Some(b)) = (simple_builtin(t), simple_builtin(p)) {
                if a == vt::FLOAT && b == vt::INT && !matches!(t, TypeSpec::Enum(_)) {
                    self.warn(args[i].line, "NARROWING_CONVERSION", "Narrowing conversion (float is converted to int and loses precision).".into());
                }
                if a != b && !ops::can_convert_strict(a, b) && !(t.is_int() && p.is_int()) {
                    self.error(
                        args[i].line,
                        format!("Invalid argument for \"{}()\" function: argument {} should be \"{}\" but is \"{}\".", "?", i + 1, p.name(), t.name()),
                    );
                    self.errors.pop();
                }
            }
        }
    }

    fn check_utility_args(&mut self, _n: &str, _ts: &[TypeSpec], _args: &[Expr], _line: Line) {}

    fn utility_ret(&mut self, n: &str, ts: &[TypeSpec]) -> Option<TypeSpec> {
        match n {
            "abs" | "sign" | "clamp" | "snapped" | "max" | "min" => {
                if ts.iter().all(|t| t.is_int()) && !ts.is_empty() {
                    Some(types::INT)
                } else if ts.iter().all(|t| t.is_numeric()) && !ts.is_empty() {
                    Some(types::FLOAT)
                } else {
                    Some(TypeSpec::Variant)
                }
            }
            _ => None,
        }
    }

    fn call_attr(&mut self, obj: &Expr, name: &str, args: &[Expr], dst: u8, line: Line) -> CResult<TypeSpec> {
        // `Class.method(...)` and `Class.new(...)`.
        let cls = self.static_class(obj);
        if let Some(c) = &cls {
            // SAFETY: as above.
            let k = unsafe { class_ref(c) };
            if name == "new" {
                if k.is_abstract {
                    let cname = if k.is_script { class_display_q(c) } else { k.name.to_string() };
                    self.error(line, format!("Cannot construct abstract class {cname}."));
                    return Err(());
                }
                if !k.instantiable {
                    self.error(line, format!("Cannot construct native class \"{}\" because it is an engine singleton.", k.name));
                    return Err(());
                }
            } else if let Some(m) = k.methods.get(name) {
                if !m.is_static && k.is_script {
                    let within = self.is_own_or_base(c);
                    if !within {
                        self.error(line, format!("Cannot call non-static function \"{name}()\" on the class \"{}\" directly. Make an instance instead.", k.name));
                        return Err(());
                    }
                }
                self.check_arg_count(name, m.required as usize, m.params.len(), m.rest, args.len(), line);
            } else if k.is_script && !k.natives.contains_key(name) && !crate::builtins::class_static_exists(self.rt, c, name) {
                self.error(line, format!("Static function \"{name}()\" not found in base \"{}\".", class_display_bare(c)));
                return Err(());
            }
        }
        let base = self.alloc();
        let objr = self.alloc();
        let to = self.expr_to(obj, objr)?;
        let kk = self.str_k(name);
        self.f().b.keyed(Op::Method, base, objr, kk);
        let ts = self.args_to(args)?;
        let _ = ts;
        self.f().b.abc(Op::Call, base, (args.len() + 2) as u8, 2);
        if base != dst {
            self.f().b.abc(Op::Move, dst, base, 0);
        }
        if name == "new" {
            if let Some(c) = cls {
                return Ok(TypeSpec::Object(c));
            }
        }
        Ok(self.method_ret(&to, name, cls.as_ref()))
    }

    fn is_own_or_base(&mut self, c: &Gc<Obj>) -> bool {
        let own = self.f().class;
        let o = self.classes[own].obj.clone();
        types::class_inherits(&o, c) && !self.f().is_static
    }

    /// The return type of method `name` called on a value of type `t`.
    fn method_ret(&mut self, t: &TypeSpec, name: &str, cls: Option<&Gc<Obj>>) -> TypeSpec {
        let c = match (t, cls) {
            (_, Some(c)) => Some(c.clone()),
            (TypeSpec::Object(c), _) => Some(c.clone()),
            _ => None,
        };
        if let Some(c) = c {
            // SAFETY: as above.
            if let Some(m) = unsafe { class_ref(&c) }.methods.get(name) {
                return m.ret.clone();
            }
        }
        crate::builtins::builtin_method_ret(t, name).unwrap_or(TypeSpec::Variant)
    }

    /// The class an expression statically denotes (a class constant, global class or preload).
    pub(super) fn static_class(&mut self, e: &Expr) -> Option<Gc<Obj>> {
        match &e.kind {
            ExprKind::Ident(n) => {
                if self.funcs.last().is_some_and(|f| f.locals.iter().any(|l| &*l.name == n.as_ref() && l.constant.is_none())) {
                    return None;
                }
                let cid = self.cur_class();
                match self.member_name(cid, n, e.line)? {
                    Name::Const(Value::Class(c), _) => Some(c),
                    _ => None,
                }
            }
            ExprKind::Attr { .. } | ExprKind::Preload(_) => match self.const_eval(e, false)? {
                Value::Class(c) => Some(c),
                _ => None,
            },
            _ => None,
        }
    }

    fn super_call(&mut self, name: Option<&str>, args: Option<&[Expr]>, dst: u8, line: Line) -> CResult<TypeSpec> {
        let cur = self.short_name();
        let mname = name.unwrap_or(&cur).to_string();
        let mname = mname.as_str();
        let cid = self.f().class;
        let base = unsafe { class_ref(&self.classes[cid].obj) }.base.clone();
        let exists = base.as_ref().is_some_and(|b| {
            // SAFETY: as above.
            let k = unsafe { class_ref(b) };
            k.methods.contains_key(mname) || k.natives.contains_key(mname)
        });
        if !exists {
            if mname == "_init" {
                self.error(line, "Cannot call the parent class' virtual function \"_init()\" because it hasn't been defined.");
            } else {
                self.error(line, format!("Function \"{mname}()\" not found in base {}.", base.as_ref().map_or("?".into(), class_display_bare)));
            }
            return Err(());
        }
        let k = self.str_k(mname);
        match args {
            Some(args) => {
                let r = self.alloc();
                let s = self.alloc();
                self.emit_ext_k(ext::SUPER, r, 0, k);
                if self.f().is_static {
                    self.f().b.abc(Op::GetUpval, s, 0, 0);
                } else {
                    self.f().b.abc(Op::Move, s, 0, 0);
                }
                self.args_to(args)?;
                self.f().b.abc(Op::Call, r, (args.len() + 2) as u8, 2);
                self.f().b.abc(Op::Move, dst, r, 0);
                let ret = base.and_then(|b| unsafe { class_ref(&b) }.methods.get(mname).map(|m| m.ret.clone()));
                Ok(ret.unwrap_or(TypeSpec::Variant))
            }
            None => {
                self.emit_ext_k(ext::SUPER, dst, 0, k);
                let nk = self.str_k(mname);
                self.f().b.ext(ext::LAMBDA, dst, 0, 0);
                self.f().b.aux(nk);
                Ok(TypeSpec::Builtin(vt::CALLABLE))
            }
        }
    }

    // ---- members ---------------------------------------------------------------------------------

    fn attr(&mut self, obj: &Expr, name: &str, dst: u8, line: Line) -> CResult<TypeSpec> {
        if let Some(v) = self.const_eval(&Expr::new(ExprKind::Attr { e: Box::new(obj.clone()), name: name.into() }, line, 0), false) {
            self.warn_folded_int_div(obj);
            let q = if matches!(v, Value::Int(_)) { self.enum_of(obj) } else { None };
            let t = self.load_value(v, dst);
            return Ok(q.map_or(t, TypeSpec::Enum));
        }
        if let Some(c) = self.static_class(obj) {
            // SAFETY: as above.
            let k = unsafe { class_ref(&c) };
            let known = k.constant(name).is_some()
                || crate::class::ClassObj::static_slot(&c, name).is_some()
                || k.methods.contains_key(name)
                || k.natives.contains_key(name)
                || k.signals.contains_key(name)
                || crate::builtins::class_static_exists(self.rt, &c, name);
            if !known && k.is_script {
                self.error(line, format!("Cannot find member \"{name}\" in base \"{}\".", class_display_bare(&c)));
                return Err(());
            }
            if let Some((sc, i)) = crate::class::ClassObj::static_slot(&c, name) {
                let t = unsafe { class_ref(&sc) }.statics[i].ty.clone();
                let r = self.alloc();
                self.load_class(&c, r);
                let kk = self.str_k(name);
                self.f().b.keyed(Op::GetField, dst, r, kk);
                return Ok(t);
            }
        }
        let (ro, to) = self.expr(obj)?;
        let kk = self.str_k(name);
        self.f().b.keyed(Op::GetField, dst, ro, kk);
        Ok(self.member_type_of(&to, name))
    }

    /// The static type of member `name` of a value of type `t`.
    pub(super) fn member_type_of(&mut self, t: &TypeSpec, name: &str) -> TypeSpec {
        if let TypeSpec::Object(c) = t {
            // SAFETY: as above.
            let k = unsafe { class_ref(c) };
            if let Some(&i) = k.field_map.get(name) {
                return k.fields[i as usize].ty.clone();
            }
            if let Some((sc, i)) = crate::class::ClassObj::static_slot(c, name) {
                return unsafe { class_ref(&sc) }.statics[i].ty.clone();
            }
            if k.signals.contains_key(name) {
                return TypeSpec::Builtin(vt::SIGNAL);
            }
            if k.methods.contains_key(name) {
                return TypeSpec::Builtin(vt::CALLABLE);
            }
        }
        crate::builtins::builtin_member_type(t, name).unwrap_or(TypeSpec::Variant)
    }

    // ---- lambdas ---------------------------------------------------------------------------------

    fn lambda(&mut self, f: &Rc<ast::Func>, dst: u8) -> CResult<TypeSpec> {
        let id = self.f().class;
        let is_static = self.f().is_static;
        let params: Vec<TypeSpec> = f.params.iter().map(|p| p.ty.as_ref().and_then(|t| self.resolve_type(t, id)).unwrap_or(TypeSpec::Variant)).collect();
        let ret = if f.ret_void {
            TypeSpec::Void
        } else {
            f.ret.as_ref().and_then(|t| self.resolve_type(t, id)).unwrap_or(TypeSpec::Variant)
        };
        let lname: Rc<str> = f.name.clone().unwrap_or_else(|| "<anonymous lambda>".into());
        let mut fs = Rc::new((**f).clone());
        Rc::make_mut(&mut fs).is_static = is_static;
        if self.begin_body(id, &fs, params, ret, None, lname.clone(), true).is_err() {
            self.funcs.pop();
            return Err(());
        }
        // A named lambda sees itself: bind its name as a local in the enclosing function first.
        let st = self.funcs.pop().expect("lambda state");
        let caps: Vec<(u8, u8)> = st.upvals.iter().map(|u| (u.1, u.2)).collect();
        let proto = self.build_proto(st, Some(f)).ok_or(())?;
        let child = self.f().b.child(Rc::new(proto));
        self.f().b.closure(dst, child, &caps);
        let k = self.str_k(f.name.as_deref().unwrap_or(""));
        self.f().b.ext(ext::LAMBDA, dst, 0, 1);
        self.f().b.aux(k);
        Ok(TypeSpec::Builtin(vt::CALLABLE))
    }

    // ---- assignment helpers ----------------------------------------------------------------------

    /// Analyzer checks for assigning a value of static type `from` to `to`.
    pub(super) fn check_assign(&mut self, line: Line, from: &TypeSpec, to: &TypeSpec, e: Option<&Expr>) {
        if to.is_variant() || from.is_variant() {
            return;
        }
        if matches!(from, TypeSpec::Void) {
            if let Some(Expr { kind: ExprKind::Call { callee, .. }, .. }) = e {
                let n = match &callee.kind {
                    ExprKind::Ident(n) => n.to_string(),
                    ExprKind::Attr { name, .. } => name.to_string(),
                    _ => "?".into(),
                };
                self.error(line, format!("Cannot get return value of call to \"{n}()\" because it returns \"void\"."));
            }
            return;
        }
        if let (Some(a), Some(b)) = (simple_builtin(from), simple_builtin(to)) {
            if a != b && !ops::can_convert_strict(a, b) {
                self.error(line, format!("Value of type \"{}\" cannot be assigned to a variable of type \"{}\".", from.name(), to.name()));
            } else if a == vt::FLOAT && b == vt::INT {
                self.warn(line, "NARROWING_CONVERSION", "Narrowing conversion (float is converted to int and loses precision).".into());
            }
            return;
        }
        if let (TypeSpec::Object(a), TypeSpec::Object(b)) = (from, to) {
            if !types::class_inherits(a, b) && !types::class_inherits(b, a) {
                self.error(line, format!("Value of type \"{}\" cannot be assigned to a variable of type \"{}\".", from.name(), to.name()));
            }
        }
        if let (TypeSpec::Enum(a), TypeSpec::Enum(b)) = (from, to) {
            if a != b {
                self.error(line, format!("Cannot assign a value of type \"{a}\" as \"{b}\"."));
            }
        }
        if let (TypeSpec::Builtin(vt::INT), TypeSpec::Enum(b)) = (from, to) {
            if e.is_some_and(|e| !matches!(e.kind, ExprKind::Lit(_))) {
                self.warn(line, "INT_AS_ENUM_WITHOUT_CAST", "Integer used when an enum value is expected. If this is intended, cast the integer to the enum type using the \"as\" keyword.".to_string());
            }
            let _ = b;
        }
    }

    /// Make register `r` hold a value of type `to` (converting when needed); returns the
    /// register holding the result.
    pub(super) fn coerce_reg(&mut self, r: u8, from: &TypeSpec, to: &TypeSpec, e: Option<&Expr>) -> u8 {
        if to.is_variant() || from == to {
            return r;
        }
        if types::assignable(from, to) && !matches!(to, TypeSpec::Array(_) | TypeSpec::Dict(..)) {
            return r;
        }
        let literal = matches!(e.map(|e| &e.kind), Some(ExprKind::Array(_) | ExprKind::Dict(_)));
        let t = if self.is_local_reg(r) {
            let t = self.alloc();
            self.f().b.abc(Op::Move, t, r, 0);
            t
        } else {
            r
        };
        self.emit_coerce(t, to, literal);
        t
    }

    fn is_local_reg(&mut self, r: u8) -> bool {
        r == 0 || self.f().locals.iter().any(|l| l.reg == r) || {
            let f = self.f();
            let nparams = f.b.pc();
            let _ = nparams;
            false
        }
    }

    pub(super) fn new_local(&mut self, name: Rc<str>, reg: u8, ty: TypeSpec, line: Line) {
        let f = self.f();
        f.locals.push(Local { name: name.clone(), reg, ty, constant: None, is_const: false, line, used: false, assigned: false, pending: false });
        f.debug_locals.push((reg, name));
    }
}

/// The builtin type id of a static type that names exactly one builtin (not objects, enums).
pub(super) fn simple_builtin(t: &TypeSpec) -> Option<i64> {
    match t {
        TypeSpec::Builtin(i) => Some(*i),
        TypeSpec::Array(_) => Some(vt::ARRAY),
        TypeSpec::Dict(..) => Some(vt::DICTIONARY),
        _ => None,
    }
}

fn binop_type(op: BinOp, a: &TypeSpec, b: &TypeSpec) -> TypeSpec {
    use BinOp::*;
    match op {
        Eq | Ne | Lt | Le | Gt | Ge | In | NotIn | And | Or => types::BOOL,
        Shl | Shr | BitAnd | BitOr | BitXor => {
            if a.is_int() && b.is_int() {
                types::INT
            } else {
                TypeSpec::Variant
            }
        }
        Add | Sub | Mul | Div | Mod | Pow => {
            if a.is_int() && b.is_int() {
                types::INT
            } else if a.is_numeric() && b.is_numeric() {
                types::FLOAT
            } else if op == Add && matches!(a, TypeSpec::Builtin(vt::STRING)) && matches!(b, TypeSpec::Builtin(vt::STRING)) {
                types::STRING
            } else if op == Add && matches!((a, b), (TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Array(_), TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Array(_))) {
                if a == b {
                    a.clone()
                } else {
                    TypeSpec::Builtin(vt::ARRAY)
                }
            } else if let (TypeSpec::Builtin(x), TypeSpec::Builtin(y)) = (a, b) {
                if x == y && *x >= vt::VECTOR2 && *x < vt::STRING_NAME {
                    a.clone()
                } else if *x >= vt::VECTOR2 && *x < vt::STRING_NAME && (*y == vt::INT || *y == vt::FLOAT) && matches!(op, Mul | Div) {
                    a.clone()
                } else {
                    TypeSpec::Variant
                }
            } else {
                TypeSpec::Variant
            }
        }
    }
}

fn class_display_bare(c: &Gc<Obj>) -> String {
    // SAFETY: classes are not mutably borrowed while compiling.
    let k = unsafe { class_ref(c) };
    match &k.global_name {
        Some(n) => n.to_string(),
        None => k.name.to_string(),
    }
}

fn class_display_q(c: &Gc<Obj>) -> String {
    format!("\"{}\"", class_display_bare(c))
}

impl Compiler<'_> {
    /// The constant value of `e` when it is a constant expression (`report`: an error for
    /// sub-expressions that are not).
    pub(super) fn const_eval(&mut self, e: &Expr, report: bool) -> Option<Value> {
        match &e.kind {
            ExprKind::Lit(l) => Some(match l {
                Lit::Null => Value::Nil,
                Lit::Bool(b) => Value::Bool(*b),
                Lit::Int(i) => Value::Int(*i),
                Lit::Float(f) => Value::Float(*f),
                Lit::Str(s) => Value::str(s),
                Lit::StrName(s) => Value::name(s),
                Lit::NodePath(s) => Value::NodePath(s.as_ref().into()),
            }),
            ExprKind::Ident(n) => {
                if !self.funcs.is_empty() {
                    let f = self.funcs.last_mut().unwrap();
                    if let Some(l) = f.locals.iter_mut().rev().find(|l| &*l.name == n.as_ref() && !l.pending) {
                        l.used |= l.constant.is_some();
                        return l.constant.clone();
                    }
                    if f.is_lambda {
                        // Captured locals of enclosing functions are not constant here unless
                        // they are local constants.
                        for g in self.funcs.iter_mut().rev().skip(1) {
                            if let Some(l) = g.locals.iter_mut().rev().find(|l| &*l.name == n.as_ref()) {
                                l.used |= l.constant.is_some();
                                return l.constant.clone();
                            }
                        }
                    }
                }
                let cid = if self.funcs.is_empty() { self.cur } else { self.f().class };
                match self.member_name(cid, n, e.line)? {
                    Name::Const(v, _) => Some(v),
                    Name::Global(g) => {
                        let f = self.rt.get_global(&g)?;
                        Some(crate::builtins::utility_callable(&g, f))
                    }
                    _ => None,
                }
            }
            ExprKind::Unary(op, a) => {
                let v = self.const_eval(a, report)?;
                match op {
                    UnOp::Neg => ops::neg(&v).ok(),
                    UnOp::Pos => ops::pos(&v).ok(),
                    UnOp::Not => Some(Value::Bool(!ops::truthy(&v))),
                    UnOp::BitNot => ops::bit_not(&v).ok(),
                }
            }
            ExprKind::Binary(op, a, b) => {
                let x = self.const_eval(a, report)?;
                let y = self.const_eval(b, report)?;
                let o = match op {
                    BinOp::Add => ops::Op::Add,
                    BinOp::Sub => ops::Op::Sub,
                    BinOp::Mul => ops::Op::Mul,
                    BinOp::Div => ops::Op::Div,
                    BinOp::Mod => ops::Op::Mod,
                    BinOp::Pow => ops::Op::Pow,
                    BinOp::Shl => ops::Op::Shl,
                    BinOp::Shr => ops::Op::Shr,
                    BinOp::BitAnd => ops::Op::BitAnd,
                    BinOp::BitOr => ops::Op::BitOr,
                    BinOp::BitXor => ops::Op::BitXor,
                    BinOp::Eq => ops::Op::Eq,
                    BinOp::Ne => ops::Op::Ne,
                    BinOp::Lt => ops::Op::Lt,
                    BinOp::Le => ops::Op::Le,
                    BinOp::Gt => ops::Op::Gt,
                    BinOp::Ge => ops::Op::Ge,
                    BinOp::In => ops::Op::In,
                    BinOp::And => return Some(Value::Bool(ops::truthy(&x) && ops::truthy(&y))),
                    BinOp::Or => return Some(Value::Bool(ops::truthy(&x) || ops::truthy(&y))),
                    BinOp::NotIn => return ops::contains(self.rt, &y, &x).ok().map(|b| Value::Bool(!b)),
                };
                if matches!(o, ops::Op::Div | ops::Op::Mod) && matches!(y, Value::Int(0)) {
                    return None;
                }
                ops::binop(self.rt, o, &x, &y).ok()
            }
            ExprKind::Ternary { cond, then, other } => {
                let c = self.const_eval(cond, report)?;
                if ops::truthy(&c) {
                    self.const_eval(then, report)
                } else {
                    self.const_eval(other, report)
                }
            }
            ExprKind::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for it in items {
                    out.push(self.const_eval(it, report)?);
                }
                Some(ops::new_array(out, None))
            }
            ExprKind::Dict(items) => {
                let d = ops::new_dict(None, None);
                let Value::Dict(g) = &d else { unreachable!() };
                for (k, v) in items {
                    let k = self.const_eval(k, report)?;
                    let v = self.const_eval(v, report)?;
                    ops::dict_set(g, k, v);
                }
                Some(d)
            }
            ExprKind::Attr { e: obj, name } => {
                if let ExprKind::Ident(n) = &obj.kind {
                    // Builtin type constants (`Vector2.ZERO`, `Color.RED`).
                    if self.funcs.iter().all(|f| f.locals.iter().all(|l| &*l.name != n.as_ref())) {
                        if let Some(v) = crate::builtins::type_constant(self.rt, n, name) {
                            return Some(v);
                        }
                    }
                }
                let base = self.const_eval(obj, report)?;
                match &base {
                    Value::Class(c) => {
                        if let Some(cid) = self.classes.iter().position(|k| Gc::ptr_eq(&k.obj, c)) {
                            if self.classes[cid].consts.contains_key(name.as_ref()) {
                                return self.class_const(cid, name);
                            }
                        }
                        // SAFETY: as above.
                        unsafe { class_ref(c) }.constant(name)
                    }
                    Value::Dict(g) => ops::dict_get(g, &Value::str(name)),
                    Value::Host(_) => crate::bind::host_get_const(self.rt, &base, name),
                    _ => None,
                }
            }
            ExprKind::Call { callee, args } => {
                let ExprKind::Ident(n) = &callee.kind else { return None };
                if &**n == "@enum" {
                    return self.const_eval(&args[0], report);
                }
                self.const_call(n, args, report)
            }
            ExprKind::Preload(p) => {
                let ExprKind::Lit(Lit::Str(path)) = &p.kind else { return None };
                let full = self.resolve_rel_path(path);
                self.load_dependency(&full, e.line)
            }
            ExprKind::Index { e: obj, idx } => {
                let o = self.const_eval(obj, report)?;
                let i = self.const_eval(idx, report)?;
                match (&o, &i) {
                    (Value::Array(g), Value::Int(k)) => ops::with_array(g, |a| a.items.get(*k as usize).cloned()),
                    (Value::Dict(g), _) => ops::dict_get(g, &i),
                    _ => None,
                }
            }
            ExprKind::As { e: x, ty } => {
                let v = self.const_eval(x, report)?;
                let t = self.resolve_type_quiet(ty, self.cur)?;
                match &t {
                    TypeSpec::Enum(_) if matches!(v, Value::Int(_)) => Some(v),
                    TypeSpec::Builtin(id) if v.type_id() == *id => Some(v),
                    TypeSpec::Builtin(id) if ops::can_convert_strict(v.type_id(), *id) => ops::convert_to(self.rt, &v, *id).ok(),
                    TypeSpec::Array(_) | TypeSpec::Dict(..) => ops::coerce(self.rt, v, &t, ops::Coerce::Literal).ok(),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The value of a call of the builtin constructor or pure utility function `n` with constant
    /// arguments.
    fn const_call(&mut self, n: &str, args: &[Expr], report: bool) -> Option<Value> {
        let constructor = crate::builtins::is_const_constructor(n);
        if !constructor && !self.is_const_utility(n, args.len()) {
            return None;
        }
        let mut vals = Vec::with_capacity(args.len());
        for a in args {
            vals.push(self.const_eval(a, report)?);
        }
        let f = if constructor { self.global_class(n)? } else { self.rt.get_global(n)? };
        self.rt.call_fn_quiet(&f, &vals)
    }

    /// Whether `n(..)` with `argc` arguments calls a pure utility function, and no method of the
    /// same name.
    fn is_const_utility(&self, n: &str, argc: usize) -> bool {
        if !crate::builtins::is_const_utility(n) {
            return false;
        }
        if crate::builtins::utility_info(n).is_some_and(|(min, max, _)| argc < min || max.is_some_and(|m| argc > m)) {
            return false;
        }
        let mut at = Some(self.cur_class());
        while let Some(id) = at {
            let c = &self.classes[id];
            // SAFETY: classes are not mutably borrowed while compiling.
            let k = unsafe { class_ref(&c.obj) };
            let declared = c.ast.members.iter().any(|m| matches!(m, ast::Member::Func(f) if f.name.as_deref() == Some(n)));
            if declared || k.methods.contains_key(n) || k.natives.contains_key(n) {
                return false;
            }
            at = c.outer;
        }
        true
    }

    /// The static type of `e` without emitting code.
    pub(super) fn peek_type(&mut self, e: &Expr) -> TypeSpec {
        match &e.kind {
            ExprKind::Lit(l) => match l {
                Lit::Null => TypeSpec::Nil,
                Lit::Bool(_) => types::BOOL,
                Lit::Int(_) => types::INT,
                Lit::Float(_) => types::FLOAT,
                Lit::Str(_) => types::STRING,
                Lit::StrName(_) => TypeSpec::Builtin(vt::STRING_NAME),
                Lit::NodePath(_) => TypeSpec::Builtin(vt::NODE_PATH),
            },
            ExprKind::Ident(n) => {
                if !self.funcs.is_empty() {
                    if let Some(l) = self.f().locals.iter().rev().find(|l| &*l.name == n.as_ref() && !l.pending) {
                        return l.ty.clone();
                    }
                    for g in self.funcs.iter().rev().skip(1) {
                        if let Some(l) = g.locals.iter().rev().find(|l| &*l.name == n.as_ref()) {
                            return l.ty.clone();
                        }
                    }
                }
                let cid = if self.funcs.is_empty() { self.cur } else { self.f().class };
                match self.member_name(cid, n, e.line) {
                    Some(Name::Field(_, t)) | Some(Name::Static(_, t)) | Some(Name::Const(_, t)) => t,
                    _ => TypeSpec::Variant,
                }
            }
            ExprKind::SelfRef => {
                if self.funcs.is_empty() {
                    TypeSpec::Object(self.classes[self.cur].obj.clone())
                } else {
                    self.self_type()
                }
            }
            ExprKind::Array(_) => TypeSpec::Builtin(vt::ARRAY),
            ExprKind::Dict(_) => TypeSpec::Builtin(vt::DICTIONARY),
            ExprKind::Unary(op, a) => match op {
                UnOp::Not => types::BOOL,
                UnOp::BitNot => types::INT,
                _ => {
                    let t = self.peek_type(a);
                    if t.is_numeric() || simple_builtin(&t).is_some_and(|i| (vt::VECTOR2..vt::STRING_NAME).contains(&i)) {
                        if matches!(t, TypeSpec::Enum(_)) {
                            types::INT
                        } else {
                            t
                        }
                    } else {
                        TypeSpec::Variant
                    }
                }
            },
            ExprKind::Binary(op, a, b) => {
                let (ta, tb) = (self.peek_type(a), self.peek_type(b));
                binop_type(*op, &ta, &tb)
            }
            ExprKind::Ternary { then, other, .. } => {
                let (a, b) = (self.peek_type(then), self.peek_type(other));
                if a == b {
                    a
                } else {
                    TypeSpec::Variant
                }
            }
            ExprKind::Is { .. } => types::BOOL,
            ExprKind::As { ty, .. } => self.resolve_type_quiet(ty, self.cur).unwrap_or(TypeSpec::Variant),
            ExprKind::Call { callee, args } => match &callee.kind {
                ExprKind::Ident(n) => {
                    if let Some(i) = vt::by_name(n) {
                        if i != vt::OBJECT {
                            return TypeSpec::Builtin(i);
                        }
                    }
                    match &**n {
                        "Array" => return TypeSpec::Builtin(vt::ARRAY),
                        "Dictionary" => return TypeSpec::Builtin(vt::DICTIONARY),
                        _ => {}
                    }
                    let cid = if self.funcs.is_empty() { self.cur } else { self.f().class };
                    // SAFETY: as above.
                    if let Some(m) = unsafe { class_ref(&self.classes[cid].obj) }.methods.get(n.as_ref()) {
                        return m.ret.clone();
                    }
                    if let Some((_, _, r)) = crate::builtins::utility_info(n) {
                        if r.is_variant() {
                            let ts: Vec<TypeSpec> = args.iter().map(|a| self.peek_type(a)).collect();
                            if let Some(t) = self.utility_ret(n, &ts) {
                                return t;
                            }
                        }
                        return r;
                    }
                    TypeSpec::Variant
                }
                ExprKind::Attr { e: obj, name } => {
                    if let Some(c) = self.static_class(obj) {
                        if &**name == "new" {
                            return TypeSpec::Object(c);
                        }
                        return self.method_ret(&TypeSpec::Meta(c.clone()), name, Some(&c));
                    }
                    let t = self.peek_type(obj);
                    self.method_ret(&t, name, None)
                }
                _ => TypeSpec::Variant,
            },
            ExprKind::Attr { e: obj, name } => {
                if let Some(v) = self.const_eval(e, false) {
                    if let (Value::Int(_), Some(q)) = (&v, self.enum_of(obj)) {
                        return TypeSpec::Enum(q);
                    }
                    return self.static_type_of_value(&v);
                }
                let t = self.peek_type(obj);
                self.member_type_of(&t, name)
            }
            ExprKind::Index { e: obj, .. } => match self.peek_type(obj) {
                TypeSpec::Array(t) => (*t).clone(),
                TypeSpec::Dict(_, v) => (*v).clone(),
                TypeSpec::Builtin(vt::STRING) => types::STRING,
                _ => TypeSpec::Variant,
            },
            ExprKind::Preload(_) => match self.const_eval(e, false) {
                Some(v) => self.static_type_of_value(&v),
                None => TypeSpec::Variant,
            },
            ExprKind::Lambda(_) => TypeSpec::Builtin(vt::CALLABLE),
            _ => TypeSpec::Variant,
        }
    }

    /// Mark the class constant `name` of `cid` as known (for const locals referring to it).
    #[allow(dead_code)]
    fn const_known(&self, cid: usize, name: &str) -> bool {
        matches!(self.classes[cid].consts.get(name), Some(ConstState::Done(..)))
    }
}

impl Compiler<'_> {
    /// The qualified name of the named enum an expression denotes (`MyEnum`, `Inner.MyEnum`).
    pub(super) fn enum_of(&mut self, e: &Expr) -> Option<Rc<str>> {
        let mut path = Vec::new();
        let mut cur = e;
        loop {
            match &cur.kind {
                ExprKind::Ident(n) => {
                    path.push(n.clone());
                    break;
                }
                ExprKind::Attr { e: o, name } => {
                    path.push(name.clone());
                    cur = o;
                }
                _ => return None,
            }
        }
        path.reverse();
        if self.funcs.last().is_some_and(|f| f.locals.iter().any(|l| l.name == path[0] && !l.is_const)) {
            return None;
        }
        let cid = self.cur_class();
        let mut t = self.lookup_type_root(&path[0], cid)?;
        for n in &path[1..] {
            t = match &t {
                TypeSpec::Meta(c) => {
                    let id = self.classes.iter().position(|k| Gc::ptr_eq(&k.obj, c))?;
                    if let Some(q) = self.classes[id].enums.get(n.as_ref()).cloned() {
                        TypeSpec::Enum(q)
                    } else {
                        match self.class_const(id, n) {
                            Some(Value::Class(k)) => TypeSpec::Meta(k),
                            _ => return None,
                        }
                    }
                }
                _ => return None,
            };
        }
        match t {
            TypeSpec::Enum(q) => Some(q),
            _ => None,
        }
    }
}

impl Compiler<'_> {
    /// The `INTEGER_DIVISION` warnings of the operations inside a folded constant expression.
    fn warn_folded_int_div(&mut self, e: &Expr) {
        match &e.kind {
            ExprKind::Binary(op, a, b) => {
                if *op == BinOp::Div && self.peek_type(a).is_int() && self.peek_type(b).is_int() {
                    self.warn(e.line, "INTEGER_DIVISION", "Integer division. Decimal part will be discarded.".into());
                }
                self.warn_folded_int_div(a);
                self.warn_folded_int_div(b);
            }
            ExprKind::Unary(_, a) | ExprKind::Attr { e: a, .. } => self.warn_folded_int_div(a),
            ExprKind::Call { args, .. } => {
                for a in args {
                    self.warn_folded_int_div(a);
                }
            }
            _ => {}
        }
    }
}
