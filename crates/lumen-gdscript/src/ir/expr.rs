//! Expressions: each one writes its value into a register.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Capture, Compare, Const, Narrow, Op, Operand, Reg, Results};

use super::plan::{Base, Ty};
use super::{literal, Lower};
use crate::ast::{BinOp, Expr, ExprKind, Lit, TypeRef, UnOp};
use crate::value::{vt, Value};

/// What a name refers to.
#[derive(Clone, Debug)]
pub enum Name {
    Reg(Reg, Ty),
    /// A variable of an enclosing function, by value, at this index of the lambda's captures.
    Capture(usize, Ty),
    /// A member of `self`.
    Field(Rc<str>, Ty),
    /// A static variable or a constant of class `class`.
    Member(usize, Rc<str>, Ty),
    /// A script class, by its index in the plan.
    Class(usize),
    /// A method of class `class`, called on `self` or on the class.
    Method(usize),
    Signal,
    Global(Rc<str>),
}

/// The code `TypeCode` returns for a container or object kind.
pub fn kind_code(kind: u8) -> i64 {
    16 + i64::from(kind)
}

impl Lower<'_> {
    pub fn at(&mut self, line: u32, col: u32) {
        self.b().at(line, col as u16);
    }

    /// Evaluate `e` into some register. A local's own register may be returned.
    pub fn expr(&mut self, e: &Expr) -> Result<(Reg, Ty), String> {
        if let ExprKind::Ident(n) = &e.kind {
            if let Some(Name::Reg(r, t)) = self.resolve(n, e.line)? {
                return Ok((r, t));
            }
        }
        let r = self.b().reg();
        let t = self.expr_to(e, r)?;
        Ok((r, t))
    }

    /// Evaluate `e` into register `dst`.
    pub fn expr_to(&mut self, e: &Expr, dst: Reg) -> Result<Ty, String> {
        self.at(e.line, e.col);
        if matches!(e.kind, ExprKind::Unary(..) | ExprKind::Binary(..) | ExprKind::Ternary { .. } | ExprKind::Call { .. } | ExprKind::Attr { .. } | ExprKind::Ident(_)) {
            if let Some((c, t)) = self.constant(e) {
                self.b().constant(dst, c);
                return Ok(t);
            }
        }
        let mark = self.b().mark();
        let t = self.expr_inner(e, dst);
        self.b().release(mark.max(dst + 1));
        t
    }

    fn expr_inner(&mut self, e: &Expr, dst: Reg) -> Result<Ty, String> {
        match &e.kind {
            ExprKind::Lit(l) => self.lit(l, e.line, dst),
            ExprKind::Ident(n) => self.load_name(n, e.line, dst),
            ExprKind::SelfRef => {
                if self.body().is_static {
                    return Err(Self::error(e.line, "Cannot use \"self\" inside a static function."));
                }
                let me = self.self_reg();
                self.b().copy(dst, me);
                Ok(Ty::Class(self.body().class))
            }
            ExprKind::Array(items) => {
                let regs = self.operands(&items.iter().collect::<Vec<_>>())?;
                self.b().emit(Op::New { dst, kind: abi::LIST, items: regs });
                Ok(Ty::Builtin(vt::ARRAY))
            }
            ExprKind::Dict(items) => {
                let flat: Vec<&Expr> = items.iter().flat_map(|(k, v)| [k, v]).collect();
                let regs = self.operands(&flat)?;
                self.b().emit(Op::New { dst, kind: abi::MAP, items: regs });
                Ok(Ty::Builtin(vt::DICTIONARY))
            }
            ExprKind::Unary(op, a) => {
                let (ra, ta) = self.expr(a)?;
                match op {
                    UnOp::Neg => {
                        self.b().emit(Op::Negate { dst, src: ra });
                        Ok(match ta {
                            Ty::Builtin(vt::INT) => Ty::Builtin(vt::INT),
                            Ty::Builtin(vt::FLOAT) => Ty::Builtin(vt::FLOAT),
                            _ => Ty::Any,
                        })
                    }
                    UnOp::Not => {
                        self.b().emit(Op::Truth { dst, src: ra, negate: true });
                        Ok(Ty::Builtin(vt::BOOL))
                    }
                    UnOp::Pos => {
                        self.b().copy(dst, ra);
                        Ok(ta)
                    }
                    UnOp::BitNot => {
                        self.b().emit(Op::Invert { dst, src: ra });
                        Ok(Ty::Builtin(vt::INT))
                    }
                }
            }
            ExprKind::Binary(op, a, b) => self.binary(*op, a, b, dst),
            ExprKind::Ternary { cond, then, other } => {
                let (rc, _) = self.expr(cond)?;
                let (else_, end) = (self.b().label(), self.b().label());
                self.b().branch(rc, false, else_);
                let t1 = self.expr_to(then, dst)?;
                self.b().jump(end);
                self.b().bind(else_);
                let t2 = self.expr_to(other, dst)?;
                self.b().bind(end);
                Ok(if t1 == t2 { t1 } else { Ty::Any })
            }
            ExprKind::Is { e: x, ty, negated } => {
                let (rx, _) = self.expr(x)?;
                let t = self.resolve_type(ty, e.line)?;
                self.type_test(&t, rx, dst, e.line)?;
                if *negated {
                    self.b().emit(Op::Truth { dst, src: dst, negate: true });
                }
                Ok(Ty::Builtin(vt::BOOL))
            }
            ExprKind::As { e: x, ty } => {
                let (rx, _) = self.expr(x)?;
                let t = self.resolve_type(ty, e.line)?;
                match t {
                    Ty::Builtin(vt::INT) | Ty::Enum => self.b().library(dst, Intrinsic::ToInteger, [rx]),
                    Ty::Builtin(vt::FLOAT) => {
                        self.b().library(dst, Intrinsic::ToNumber, [rx]);
                        self.b().convert(dst, dst, abi::NUM, Narrow::Wrap);
                    }
                    Ty::Builtin(vt::BOOL) => self.b().library(dst, Intrinsic::ToBool, [rx]),
                    Ty::Builtin(vt::STRING) => self.b().library(dst, Intrinsic::ToText, [rx]),
                    Ty::Class(_) | Ty::Native(_) => {
                        let ok = self.b().reg();
                        self.type_test(&t, rx, ok, e.line)?;
                        let end = self.b().label();
                        self.b().copy(dst, rx);
                        self.b().branch(ok, true, end);
                        self.b().constant(dst, Const::Nil);
                        self.b().bind(end);
                    }
                    // A typed collection is a labelled copy.
                    Ty::Array(_) | Ty::Dict(..) => {
                        let end = self.b().label();
                        self.b().copy(dst, rx);
                        self.b().branch_nil(rx, true, end);
                        self.call_method(rx, "duplicate", &[], dst)?;
                        self.bind_label_elements(dst, &t);
                        self.b().bind(end);
                    }
                    _ => self.b().copy(dst, rx),
                }
                Ok(t)
            }
            ExprKind::Call { callee, args } => self.call(callee, args, dst, e.line),
            ExprKind::Attr { e: obj, name } => self.attr(obj, name, dst, e.line),
            ExprKind::Index { e: obj, idx } => {
                let (ro, _) = self.expr(obj)?;
                let (ri, _) = self.expr(idx)?;
                self.b().emit(Op::GetIndex { dst, on: ro, key: ri });
                Ok(Ty::Any)
            }
            ExprKind::Super { name, args } => self.super_call(name.as_deref(), args.as_deref(), dst, e.line),
            ExprKind::Await(x) => {
                let (rx, _) = self.expr(x)?;
                self.b().emit(Op::Await { dst, src: rx });
                Ok(Ty::Any)
            }
            ExprKind::Preload(p) => {
                let ExprKind::Lit(Lit::Str(path)) = &p.kind else {
                    return Err(Self::error(e.line, "Preloaded path must be a constant string."));
                };
                let class = self.body().class;
                let rel = self.plan.rel_path(class, path);
                let class = self.plan.load(&mut self.rt, &rel).map_err(|m| Self::error(e.line, m))?;
                self.load_class(class, dst);
                Ok(Ty::Class(class))
            }
            ExprKind::GetNode { .. } => Err(Self::error(e.line, "GDScript node paths ($ and %) need the scene tree, which the dynamic tier does not have")),
            ExprKind::Lambda(f) => self.lambda(f, dst),
            ExprKind::Assign { .. } => Err(Self::error(e.line, "Assignment is not allowed inside an expression.")),
        }
    }

    fn lit(&mut self, l: &Lit, line: u32, dst: Reg) -> Result<Ty, String> {
        match l {
            Lit::StrName(s) => {
                self.b().constant(dst, Const::text(s));
                self.b().library(dst, Intrinsic::ToSymbol, [dst]);
                Ok(Ty::Builtin(vt::STRING_NAME))
            }
            Lit::NodePath(s) => {
                self.b().constant(dst, Const::text(s));
                Ok(Ty::Builtin(vt::NODE_PATH))
            }
            other => {
                let c = literal(other).ok_or_else(|| Self::error(line, "a literal the dynamic tier cannot build"))?;
                self.b().constant(dst, c);
                Ok(match other {
                    Lit::Null => Ty::Nil,
                    Lit::Bool(_) => Ty::Builtin(vt::BOOL),
                    Lit::Int(_) => Ty::Builtin(vt::INT),
                    Lit::Float(_) => Ty::Builtin(vt::FLOAT),
                    _ => Ty::Builtin(vt::STRING),
                })
            }
        }
    }

    /// Evaluate `items` into fresh consecutive registers, returned in order. A bare member of `self`
    /// is read after the other items, as Godot does (it is an address that the operation reads).
    pub fn operands(&mut self, items: &[&Expr]) -> Result<Vec<Reg>, String> {
        let regs: Vec<Reg> = (0..items.len()).map(|_| self.b().reg()).collect();
        let late: Vec<bool> = items.iter().map(|e| self.is_member_operand(e)).collect();
        for pass in [false, true] {
            for (i, e) in items.iter().enumerate() {
                if late[i] == pass {
                    self.expr_to(e, regs[i])?;
                }
            }
        }
        Ok(regs)
    }

    fn is_member_operand(&mut self, e: &Expr) -> bool {
        let ExprKind::Ident(n) = &e.kind else { return false };
        let body = self.body();
        if body.is_static || body.local(n).is_some() {
            return false;
        }
        let class = body.class;
        self.plan.classes[class].fields.iter().any(|f| *f.name == **n && !f.has_accessor())
    }

    /// Convert `reg` to declared type `ty` as the language does: numbers convert, a null collection
    /// becomes an empty one and gets its element labels, objects are checked.
    pub fn convert(&mut self, reg: Reg, ty: &Ty) {
        match ty {
            Ty::Builtin(vt::INT) | Ty::Enum => self.b().convert(reg, reg, abi::INT, Narrow::Wrap),
            Ty::Builtin(vt::FLOAT) => self.b().convert(reg, reg, abi::NUM, Narrow::Wrap),
            Ty::Builtin(vt::BOOL) => self.b().convert(reg, reg, abi::BOOL, Narrow::Wrap),
            Ty::Builtin(vt::STRING | vt::STRING_NAME | vt::NODE_PATH) if !self.packed_values => {
                self.b().typed(reg, lumen_vm::ir::Type::Text, false)
            }
            Ty::Builtin(vt::ARRAY) | Ty::Array(_) | Ty::Builtin(vt::DICTIONARY) | Ty::Dict(..) => {
                let (made, end) = (self.b().label(), self.b().label());
                let kind = if matches!(ty, Ty::Builtin(vt::ARRAY) | Ty::Array(_)) { abi::LIST } else { abi::MAP };
                self.b().branch_nil(reg, true, made);
                self.bind_label_elements(reg, ty);
                self.b().jump(end);
                self.b().bind(made);
                self.b().emit(Op::New { dst: reg, kind, items: vec![] });
                self.bind_label_elements(reg, ty);
                self.b().bind(end);
            }
            Ty::Builtin(id) if self.packed_values && !matches!(*id, vt::NIL | vt::OBJECT) => {
                self.b().convert(reg, reg, super::TYPED_CONVERSION | *id as u32, Narrow::Wrap)
            }
            Ty::Class(c) => {
                if let Some(&layout) = self.layout_of.get(*c) {
                    self.b().typed(reg, lumen_vm::ir::Type::Object(layout), false);
                }
            }
            Ty::Native(n) if !is_value_name(n) => {
                self.native_global(n);
                if let Some(at) = self.natives.iter().position(|x| **x == **n) {
                    self.b().convert(reg, reg, super::CLASS_CONVERSION | at as u32, Narrow::Wrap);
                }
            }
            _ => {}
        }
    }

    /// Register `reg` as holding a value of declared type `ty`: converted, and then guaranteed.
    pub fn guarantee(&mut self, reg: Reg, ty: &Ty) {
        if ty.is_any() || matches!(ty, Ty::Void | Ty::Nil) {
            return;
        }
        self.convert(reg, ty);
        let ir = self.ir_type(ty);
        if !matches!(ir, lumen_vm::ir::Type::Any) {
            self.b().typed(reg, ir, true);
        }
    }

    fn binary(&mut self, op: BinOp, a: &Expr, b: &Expr, dst: Reg) -> Result<Ty, String> {
        match op {
            BinOp::And | BinOp::Or => {
                let (ra, _) = self.expr(a)?;
                self.b().emit(Op::Truth { dst, src: ra, negate: false });
                let end = self.b().label();
                self.b().branch(dst, op == BinOp::Or, end);
                let (rb, _) = self.expr(b)?;
                self.b().emit(Op::Truth { dst, src: rb, negate: false });
                self.b().bind(end);
                return Ok(Ty::Builtin(vt::BOOL));
            }
            _ => {}
        }
        let late_a = self.is_member_operand(a) && !self.is_member_operand(b);
        let (ra, ta) = if late_a {
            let r = self.b().reg();
            (r, Ty::Any)
        } else {
            self.expr(a)?
        };
        let (rb, tb) = self.expr(b)?;
        if late_a {
            self.expr_to(a, ra)?;
        }
        let cmp = match op {
            BinOp::Eq => Some(Compare::Eq),
            BinOp::Ne => Some(Compare::Ne),
            BinOp::Lt => Some(Compare::Lt),
            BinOp::Le => Some(Compare::Le),
            BinOp::Gt => Some(Compare::Gt),
            BinOp::Ge => Some(Compare::Ge),
            _ => None,
        };
        if let Some(c) = cmp {
            self.b().compare(dst, c, ra, rb);
            return Ok(Ty::Builtin(vt::BOOL));
        }
        let arith = match op {
            BinOp::Add => Arith::Add,
            BinOp::Sub => Arith::Sub,
            BinOp::Mul => Arith::Mul,
            BinOp::Div => Arith::Div,
            BinOp::Mod => Arith::Mod,
            BinOp::Pow => Arith::Pow,
            BinOp::Shl => Arith::Shl,
            BinOp::Shr => Arith::Shr,
            BinOp::BitAnd => Arith::And,
            BinOp::BitOr => Arith::Or,
            BinOp::BitXor => Arith::Xor,
            BinOp::In | BinOp::NotIn => {
                self.b().emit(Op::Contains { dst, item: ra, on: rb });
                if op == BinOp::NotIn {
                    self.b().emit(Op::Truth { dst, src: dst, negate: true });
                }
                return Ok(Ty::Builtin(vt::BOOL));
            }
            _ => return Err(Self::error(a.line, "an operator the dynamic tier cannot build")),
        };
        self.b().binary(dst, arith, ra, Operand::Reg(rb));
        Ok(match (ta, tb) {
            (Ty::Builtin(vt::INT), Ty::Builtin(vt::INT)) if !matches!(arith, Arith::Pow) => Ty::Builtin(vt::INT),
            _ => Ty::Any,
        })
    }

    /// A test of `x` against type `t`, written into `dst`.
    pub fn type_test(&mut self, t: &Ty, x: Reg, dst: Reg, line: u32) -> Result<(), String> {
        match t {
            Ty::Any => self.b().constant(dst, Const::Bool(true)),
            Ty::Builtin(id) => {
                let code = match *id {
                    vt::NIL => 0,
                    vt::BOOL => 3,
                    vt::INT => 4,
                    vt::FLOAT => 5,
                    vt::STRING | vt::NODE_PATH => kind_code(abi::ON_TEXT),
                    vt::STRING_NAME => abi::SYMBOL_CODE as i64,
                    vt::ARRAY => kind_code(abi::ON_LIST),
                    vt::DICTIONARY => kind_code(abi::ON_MAP),
                    vt::CALLABLE => kind_code(abi::ON_FUNCTION),
                    vt::OBJECT => {
                        let global = self.native_global("Object");
                        return self.instance_test(&global, x, dst, line);
                    }
                    _ => return self.instance_test(&format!("@v.{}", vt::NAMES.get(*id as usize).copied().unwrap_or("")), x, dst, line),
                };
                self.code_test(x, dst, code);
            }
            Ty::Array(el) => {
                self.code_test(x, dst, kind_code(abi::ON_LIST));
                self.label_test(x, dst, &[("get_typed_builtin", el)])?;
            }
            Ty::Dict(k, v) => {
                self.code_test(x, dst, kind_code(abi::ON_MAP));
                self.label_test(x, dst, &[("get_typed_key_builtin", k), ("get_typed_value_builtin", v)])?;
            }
            Ty::Enum => self.code_test(x, dst, 4),
            Ty::Void | Ty::Nil => self.b().constant(dst, Const::Bool(false)),
            Ty::Class(c) => {
                let r = self.b().reg();
                self.load_class(*c, r);
                self.b().emit(Op::InstanceOf { dst, src: x, class: r });
            }
            Ty::Native(name) => {
                let global = self.native_global(name);
                self.instance_test(&global, x, dst, line)?
            }
        }
        Ok(())
    }

    /// When `dst` is true, whether the collection in `x` is labelled with exactly the element
    /// types `labels` name: each read with its method, and the class of object elements.
    fn label_test(&mut self, x: Reg, dst: Reg, labels: &[(&str, &Ty)]) -> Result<(), String> {
        let end = self.b().label();
        let t = self.b().regs(2);
        for &(read, el) in labels {
            self.b().branch(dst, false, end);
            self.call_method(x, read, &[], t)?;
            self.b().constant(t + 1, Const::Int(super::value::builtin_code(el)));
            self.b().compare(dst, Compare::Eq, t, t + 1);
            let (script, class_name) = match read {
                "get_typed_key_builtin" => ("get_typed_key_script", "get_typed_key_class_name"),
                "get_typed_value_builtin" => ("get_typed_value_script", "get_typed_value_class_name"),
                _ => ("get_typed_script", "get_typed_class_name"),
            };
            match el {
                Ty::Class(c) => {
                    self.b().branch(dst, false, end);
                    self.call_method(x, script, &[], t)?;
                    self.load_class(*c, t + 1);
                    self.b().compare(dst, Compare::Eq, t, t + 1);
                }
                Ty::Native(n) => {
                    self.b().branch(dst, false, end);
                    self.call_method(x, class_name, &[], t)?;
                    self.b().constant(t + 1, Const::text(n));
                    self.b().compare(dst, Compare::Eq, t, t + 1);
                }
                _ => {}
            }
        }
        self.b().bind(end);
        Ok(())
    }

    fn instance_test(&mut self, global: &str, x: Reg, dst: Reg, _line: u32) -> Result<(), String> {
        let r = self.b().reg();
        self.b().get_global(r, global);
        self.b().emit(Op::InstanceOf { dst, src: x, class: r });
        Ok(())
    }

    pub fn code_test(&mut self, x: Reg, dst: Reg, code: i64) {
        let t = self.b().regs(2);
        self.b().library(t, Intrinsic::TypeCode, [x]);
        self.b().constant(t + 1, Const::Int(code));
        self.b().compare(dst, Compare::Eq, t, t + 1);
    }

    /// The class `c` of this plan, loaded into `dst`.
    pub fn load_class(&mut self, c: usize, dst: Reg) {
        let global = self.class_global(c);
        self.b().get_global(dst, global);
    }

    /// Resolve a name in the current function, its enclosing lambdas and its classes: locals, then
    /// captures, then the members of the class and its bases, then the outer classes, then globals.
    pub fn resolve(&mut self, n: &str, line: u32) -> Result<Option<Name>, String> {
        let depth = self.bodies.len() - 1;
        if let Some(l) = self.bodies[depth].local(n) {
            return Ok(Some(Name::Reg(l.reg, l.ty.clone())));
        }
        if let Some((index, ty)) = self.capture(depth, n) {
            return Ok(Some(Name::Capture(index, ty)));
        }
        let _ = line;
        let known = crate::ir::library::is_global(n) || vt::by_name(n).is_some() || crate::builtins::is_global_name(self.rt, n) || self.native_module(n).is_some();
        let class = self.bodies[depth].class;
        let instance = !self.bodies[depth].is_static;
        let mut cur = Some(class);
        let mut own_instance = instance;
        while let Some(c) = cur {
            if let Some(found) = self.member_in(c, n, own_instance) {
                return Ok(Some(found));
            }
            let mut base = self.plan.classes[c].base.clone();
            while let Some(Base::Script(b)) = base {
                if let Some(found) = self.member_in(b, n, own_instance) {
                    return Ok(Some(found));
                }
                base = self.plan.classes[b].base.clone();
            }
            if own_instance && self.has_native_base(c) && !known && self.plan.resolve_class(&mut self.rt, class, n).is_none() {
                return Ok(Some(Name::Field(n.into(), Ty::Any)));
            }
            own_instance = false;
            cur = self.plan.classes[c].outer;
        }
        match self.plan.resolve_class(&mut self.rt, class, n) {
            Some(Ty::Class(c)) => Ok(Some(Name::Class(c))),
            Some(Ty::Native(name)) if !is_value_name(&name) => Ok(Some(Name::Global(self.native_global(&name).into()))),
            _ => Ok(Some(Name::Global(n.into()))),
        }
    }

    fn has_native_base(&self, c: usize) -> bool {
        let mut cur = c;
        loop {
            match &self.plan.classes[cur].base {
                Some(Base::Script(b)) => cur = *b,
                Some(Base::Native(n)) => return &**n != "RefCounted",
                None => return false,
            }
        }
    }

    /// A member of class `c` named `n`. Instance fields only when `instance` is set.
    fn member_in(&self, c: usize, n: &str, instance: bool) -> Option<Name> {
        let k = &self.plan.classes[c];
        if instance {
            if let Some(f) = k.fields.iter().find(|f| &*f.name == n) {
                return Some(Name::Field(n.into(), f.ty.clone()));
            }
        }
        if let Some(f) = k.statics.iter().find(|f| &*f.name == n) {
            return Some(Name::Member(c, f.name.clone(), f.ty.clone()));
        }
        if k.consts.iter().any(|x| &*x.name == n) || k.enums.iter().any(|e| &**e == n) {
            return Some(Name::Member(c, n.into(), Ty::Any));
        }
        if k.methods.iter().any(|m| m.name.as_deref() == Some(n)) {
            return Some(Name::Method(c));
        }
        if k.signals.iter().any(|s| &**s == n) {
            return Some(Name::Signal);
        }
        None
    }

    /// The key a field or static of class `c` named `name` is stored under: `@raw.<name>` when it has
    /// accessors. Reads and writes from outside go through the accessors, under the plain name.
    pub fn raw_key(&self, c: usize, name: &str) -> Rc<str> {
        let has = self.plan.classes[c].fields.iter().chain(self.plan.classes[c].statics.iter()).any(|f| &*f.name == name && f.has_accessor());
        if has { format!("@raw.{name}").into() } else { name.into() }
    }

    /// The key a member is read or written under from the running function: the raw key inside the
    /// accessor of the same property, the plain name everywhere else.
    fn access_key(&mut self, name: &str) -> Rc<str> {
        if self.body().accessor.as_deref() == Some(name) { format!("@raw.{name}").into() } else { name.into() }
    }

    /// Capture `n` into the lambda at `depth` from the functions enclosing it.
    fn capture(&mut self, depth: usize, n: &str) -> Option<(usize, Ty)> {
        if let Some(i) = self.bodies[depth].captures.iter().position(|c| &*c.0 == n) {
            return Some((i, self.capture_ty(depth, i)));
        }
        if depth == 0 || !self.bodies[depth].lambda {
            return None;
        }
        let parent = depth - 1;
        let (source, ty) = match self.bodies[parent].local(n) {
            Some(l) => (Capture::Reg(l.reg), l.ty.clone()),
            None => {
                let (k, ty) = self.capture(parent, n)?;
                (Capture::Outer(k), ty)
            }
        };
        self.bodies[depth].captures.push((n.into(), source));
        let index = self.bodies[depth].captures.len() - 1;
        Some((index, ty))
    }

    fn capture_ty(&self, depth: usize, index: usize) -> Ty {
        let parent = depth - 1;
        match &self.bodies[depth].captures[index].1 {
            Capture::Reg(r) => self.bodies[parent].locals.iter().rev().find(|l| l.reg == *r).map_or(Ty::Any, |l| l.ty.clone()),
            Capture::Outer(_) => Ty::Any,
        }
    }

    /// Load the value of name `n` into `dst`.
    pub fn load_name(&mut self, n: &str, line: u32, dst: Reg) -> Result<Ty, String> {
        let Some(name) = self.resolve(n, line)? else {
            return Err(Self::error(line, format!("Identifier \"{n}\" not declared in the current scope.")));
        };
        self.load_resolved(name, n, line, dst)
    }

    pub fn load_resolved(&mut self, name: Name, n: &str, line: u32, dst: Reg) -> Result<Ty, String> {
        match name {
            Name::Reg(r, t) => {
                self.b().copy(dst, r);
                Ok(t)
            }
            Name::Capture(i, t) => {
                self.b().emit(Op::GetCapture { dst, index: i });
                Ok(t)
            }
            Name::Field(name, t) => {
                if self.body().is_static {
                    return Err(Self::error(line, format!("Cannot access non-static member \"{n}\" from a static function.")));
                }
                let key = self.access_key(&name);
                let me = self.self_reg();
                self.b().get_field(dst, me, Const::text(&key));
                self.guarantee_read(dst, &t);
                Ok(t)
            }
            Name::Member(c, name, t) => {
                let class = self.b().reg();
                self.load_class(c, class);
                let key = self.access_key(&name);
                self.b().get_field(dst, class, Const::text(&key));
                self.static_read(dst, &t);
                Ok(t)
            }
            Name::Class(c) => {
                self.load_class(c, dst);
                Ok(Ty::Any)
            }
            Name::Method(c) => {
                let class = self.b().reg();
                self.load_class(c, class);
                let receiver = if self.body().is_static { class } else { self.self_reg() };
                self.b().get_field(dst, receiver, Const::text(n));
                Ok(Ty::Builtin(vt::CALLABLE))
            }
            Name::Signal => {
                let receiver = if self.body().is_static { self.class_reg_here() } else { self.self_reg() };
                self.b().get_field(dst, receiver, Const::text(n));
                Ok(Ty::Builtin(vt::SIGNAL))
            }
            Name::Global(g) => {
                if let Some(value) = crate::builtins::global_constant(&g) {
                    return match value {
                        Value::Int(n) => { self.b().constant(dst, Const::Int(n)); Ok(Ty::Builtin(vt::INT)) }
                        Value::Float(n) => { self.b().constant(dst, Const::Num(n)); Ok(Ty::Builtin(vt::FLOAT)) }
                        _ => Err(Self::error(line, format!("the constant \"{g}\" has no form the compiler can store"))),
                    };
                }
                if self.native_module(&g).is_some() {
                    self.use_module(&g);
                    self.b().get_global(dst, Const::text(&g));
                    return Ok(Ty::Any);
                }
                self.b().get_global(dst, Const::text(&constructor(&g)));
                if self.named_callables {
                    self.b().library(dst, Intrinsic::Bind, [dst]);
                }
                Ok(Ty::Any)
            }
        }
    }

    /// A field whose type is declared is guaranteed to hold that type.
    fn guarantee_read(&mut self, reg: Reg, t: &Ty) {
        if t.is_any() || matches!(t, Ty::Void | Ty::Nil) {
            return;
        }
        let ir = self.ir_type(t);
        if !matches!(ir, lumen_vm::ir::Type::Any) {
            self.b().typed(reg, ir, true);
        }
    }

    /// A static member holds its declared type where every store converts. Elsewhere the read converts.
    fn static_read(&mut self, reg: Reg, t: &Ty) {
        if self.converts_statics {
            self.guarantee_read(reg, t);
        } else if !matches!(self.ir_type(t), lumen_vm::ir::Type::Any) {
            self.guarantee(reg, t);
        }
    }

    /// The class of the running function, loaded into a new register.
    pub fn class_reg_here(&mut self) -> Reg {
        let c = self.body().class;
        let r = self.b().reg();
        self.load_class(c, r);
        r
    }

    /// The class an expression statically denotes: a class name, a nested class, or a preload.
    pub fn static_class(&mut self, e: &Expr) -> Result<Option<usize>, String> {
        match &e.kind {
            ExprKind::Ident(n) => {
                if self.bodies.last().is_some_and(|b| b.local(n).is_some()) {
                    return Ok(None);
                }
                let class = self.body().class;
                Ok(match self.plan.resolve_class(&mut self.rt, class, n) {
                    Some(Ty::Class(c)) => Some(c),
                    _ => None,
                })
            }
            ExprKind::Attr { e: obj, name } => match self.static_class(obj)? {
                Some(c) => Ok(self.plan.classes[c].inner.iter().find(|(n, _)| n == name).map(|(_, i)| *i)),
                None => Ok(None),
            },
            ExprKind::Preload(_) => {
                let r = self.b().reg();
                let t = self.expr_to(e, r)?;
                Ok(match t {
                    Ty::Class(c) => Some(c),
                    _ => None,
                })
            }
            _ => Ok(None),
        }
    }

    /// Evaluate `e` as a type annotation.
    pub fn resolve_type(&mut self, t: &TypeRef, line: u32) -> Result<Ty, String> {
        let class = self.body().class;
        self.plan.resolve_type(&mut self.rt, class, t).map_err(|m| Self::error(line, m))
    }

    fn attr(&mut self, obj: &Expr, name: &str, dst: Reg, line: u32) -> Result<Ty, String> {
        if let Some(c) = self.static_class(obj)? {
            if let Some(i) = self.plan.classes[c].inner.iter().find(|(n, _)| &**n == name).map(|(_, i)| *i) {
                self.load_class(i, dst);
                return Ok(Ty::Class(i));
            }
            let class = self.b().reg();
            self.load_class(c, class);
            let key = self.access_key(name);
            self.b().get_field(dst, class, Const::text(&key));
            let t = self.static_member_ty(c, name);
            self.static_read(dst, &t);
            return Ok(t);
        }
        let (ro, to) = self.expr(obj)?;
        self.b().get_field(dst, ro, Const::text(name));
        let _ = line;
        Ok(self.member_ty(&to, name))
    }

    pub(super) fn static_member_ty(&self, c: usize, name: &str) -> Ty {
        self.plan.classes[c].statics.iter().find(|f| &*f.name == name).map_or(Ty::Any, |f| f.ty.clone())
    }

    /// The static type of member `name` of a value of type `t`.
    pub fn member_ty(&self, t: &Ty, name: &str) -> Ty {
        if let Ty::Class(c) = t {
            if let Some(f) = self.plan.classes[*c].fields.iter().find(|f| &*f.name == name) {
                return f.ty.clone();
            }
        }
        Ty::Any
    }

    fn super_call(&mut self, name: Option<&str>, args: Option<&[Expr]>, dst: Reg, line: u32) -> Result<Ty, String> {
        let class = self.body().class;
        let method = name.map(str::to_owned).unwrap_or_else(|| self.body().name.rsplit('.').next().unwrap_or("").to_owned());
        let Some(Base::Script(_)) = self.plan.classes[class].base.clone() else {
            return Err(Self::error(line, format!("Function \"{method}()\" not found in base class.")));
        };
        let receiver = if self.body().is_static { self.class_reg_here() } else { self.self_reg() };
        let callee = self.b().reg();
        let after = self.b().reg();
        self.load_class(class, after);
        self.b().emit(Op::GetParent { dst: callee, receiver, after, name: Const::text(&method) });
        match args {
            Some(args) => {
                let mut all = vec![receiver];
                all.extend(self.operands(&args.iter().collect::<Vec<_>>())?);
                self.b().emit(Op::Call { callee, receiver: None, args: lumen_vm::ir::Args::from(all), results: Results::one(dst) });
                Ok(Ty::Any)
            }
            None => {
                self.b().library(dst, Intrinsic::Bind, [callee, receiver]);
                Ok(Ty::Builtin(vt::CALLABLE))
            }
        }
    }

    fn lambda(&mut self, f: &Rc<crate::ast::Func>, dst: Reg) -> Result<Ty, String> {
        let class = self.body().class;
        let is_static = self.body().is_static;
        let name = f.name.as_deref().unwrap_or("<anonymous lambda>").to_owned();
        let (id, captures) = self.compile_function(&name, class, is_static, f, true, None)?;
        self.b().emit(Op::Closure { dst, function: id, captures });
        let me = self.self_reg();
        self.b().library(dst, Intrinsic::Bind, [dst, me]);
        Ok(Ty::Builtin(vt::CALLABLE))
    }
}

/// Whether `name` is a type of values, which no native class of the module stands for.
fn is_value_name(name: &str) -> bool {
    vt::by_name(name).is_some_and(|id| id != vt::OBJECT)
}

/// The global that holds the constructor and the statics of type `name`, or `name` itself.
pub fn constructor(name: &str) -> String {
    if name == "String" || super::value::value_type_named(name).is_some() { format!("@t.{name}") } else { name.to_owned() }
}
