//! Name resolution and static types of expressions.

use std::rc::Rc;

use lumen_vm::bytecode::{CAPTURE_REG, CAPTURE_UPVAL};
use lumen_vm::heap::Gc;

use super::{Compiler, Line, Local};
use crate::ast::{self, BinOp, Expr, ExprKind, Lit, UnOp};
use crate::class::{class_ref, ClassObj, MethodInfo};
use crate::obj::Obj;
use crate::ops;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

/// What a name refers to.
pub(super) enum Name {
    Local(TypeSpec),
    Upval(u8, TypeSpec),
    Field(TypeSpec),
    /// A static variable of a class.
    Static(TypeSpec),
    Const(Value, TypeSpec),
    Method,
    Signal,
    Global(Rc<str>),
    NativeMember,
}

/// What a call of a bare name (`f(...)`) calls.
pub(super) enum CallTarget {
    /// The values of a named enum (`@enum({...})`).
    Enum,
    /// A method of the running function's class (`None`: a native one).
    Own(Option<Rc<MethodInfo>>),
    /// A static method of an outer class.
    Outer(Rc<MethodInfo>),
    /// `Object()`, which is no constructor.
    ObjectConstructor,
    /// A builtin constructor or pure utility function with constant arguments: its value.
    Folded,
    /// `int(x)` (`true`) or `float(x)`.
    Convert(bool),
    /// A utility function, with its argument counts and result type when they are known.
    Utility(Option<(usize, Option<usize>, TypeSpec)>),
    /// A constructor of a global class.
    Class,
    Missing,
}

impl Compiler<'_> {
    pub(super) fn self_type(&mut self) -> TypeSpec {
        let c = self.f().class;
        TypeSpec::Object(self.classes[c].obj.clone())
    }

    /// Resolve an identifier.
    pub(super) fn resolve_name(&mut self, n: &str, line: Line) -> Option<Name> {
        // Locals of the current function.
        {
            let f = self.f();
            if let Some(l) = f.locals.iter_mut().rev().find(|l| &*l.name == n && !l.pending) {
                l.used = true;
                if let Some(v) = &l.constant {
                    return Some(Name::Const(v.clone(), l.ty.clone()));
                }
                return Some(Name::Local(l.ty.clone()));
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
            return Some(Name::Field(k.fields[i as usize].ty.clone()));
        }
        if let Some((c, i)) = crate::class::ClassObj::static_slot(&obj, n) {
            let t = unsafe { class_ref(&c) }.statics[i].ty.clone();
            return Some(Name::Static(t));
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
                return Some(Name::Static(t));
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

    /// Whether the left operand of a binary operation is read after the right one (see
    /// [`Self::operand_order`]).
    pub(super) fn late_left(&mut self, a: &Expr, b: &Expr) -> bool {
        self.member_operand(a) && !self.member_operand(b)
    }

    /// The right operand of an arithmetic operation that is taken from the constant table instead
    /// of being evaluated: a constant number, unless the left operand is a string (which `%`
    /// formats).
    pub(super) fn constant_right(&mut self, op: BinOp, ta: &TypeSpec, b: &Expr) -> Option<Value> {
        let arithmetic = matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul | BinOp::Div | BinOp::Mod | BinOp::Pow);
        if !arithmetic || matches!(ta, TypeSpec::Builtin(vt::STRING) | TypeSpec::Builtin(vt::STRING_NAME)) {
            return None;
        }
        self.const_eval(b, false).filter(|v| matches!(v, Value::Int(_) | Value::Float(_)))
    }

    /// The order the operands `items` of one operation are evaluated in, as Godot does: a bare
    /// member variable of `self` (without a getter) is an address the operation reads when it
    /// runs, so it is read after the other operands, seeing what their calls assigned to it.
    pub(super) fn operand_order(&mut self, items: &[&Expr]) -> Vec<usize> {
        let late: Vec<bool> = items.iter().map(|e| self.member_operand(e)).collect();
        (0..items.len()).filter(|&i| !late[i]).chain((0..items.len()).filter(|&i| late[i])).collect()
    }

    /// Whether `e` names a member variable of `self` that has no getter (see `operand_order`).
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

    /// What calling the bare name `n` with `args` calls: a method of the class, a static method
    /// of an outer class, a builtin constructor or utility function, or a global class.
    pub(super) fn call_target(&mut self, n: &str, args: &[Expr]) -> CallTarget {
        if n == "@enum" {
            return CallTarget::Enum;
        }
        let cid = self.f().class;
        let obj = self.classes[cid].obj.clone();
        // SAFETY: classes are not mutably borrowed while compiling.
        let k = unsafe { class_ref(&obj) };
        let method = k.methods.get(n).cloned();
        if method.is_some() || k.natives.contains_key(n) {
            return CallTarget::Own(method);
        }
        let mut outer = self.classes[cid].outer;
        while let Some(o) = outer {
            let oobj = self.classes[o].obj.clone();
            // SAFETY: as above.
            if let Some(m) = unsafe { class_ref(&oobj) }.methods.get(n).filter(|m| m.is_static) {
                return CallTarget::Outer(m.clone());
            }
            outer = self.classes[o].outer;
        }
        if n == "Object" {
            return CallTarget::ObjectConstructor;
        }
        if self.const_call(n, args, false).is_some_and(|v| ops::is_plain(&v)) {
            return CallTarget::Folded;
        }
        if matches!(n, "float" | "int") && args.len() == 1 && self.global_class(n).is_some() {
            return CallTarget::Convert(n == "int");
        }
        if self.rt.global_map.contains_key(n) {
            return CallTarget::Utility(crate::builtins::utility_info(n));
        }
        match self.global_class(n) {
            Some(_) => CallTarget::Class,
            None => CallTarget::Missing,
        }
    }

    /// The static type of a call of `n` that resolved to `target`, whose evaluated arguments have
    /// types `ts`.
    pub(super) fn call_type(&mut self, n: &str, target: &CallTarget, args: &[Expr], ts: &[TypeSpec]) -> TypeSpec {
        match target {
            CallTarget::Own(m) => m.as_ref().map_or(TypeSpec::Variant, |m| m.ret.clone()),
            CallTarget::Outer(m) => m.ret.clone(),
            CallTarget::Folded => {
                if let Some(i) = vt::by_name(n) {
                    return TypeSpec::Builtin(i);
                }
                let ts: Vec<TypeSpec> = args.iter().map(|a| self.peek_type(a)).collect();
                let ret = crate::builtins::utility_info(n).map_or(TypeSpec::Variant, |i| i.2);
                self.utility_ret(n, &ts).unwrap_or(ret)
            }
            CallTarget::Convert(int) => {
                if *int {
                    types::INT
                } else {
                    types::FLOAT
                }
            }
            CallTarget::Utility(info) => {
                let ret = info.as_ref().map_or(TypeSpec::Variant, |i| i.2.clone());
                if matches!(ret, TypeSpec::Void) {
                    return TypeSpec::Void;
                }
                self.utility_ret(n, ts).unwrap_or(ret)
            }
            CallTarget::Class => constructor_type(n),
            CallTarget::Enum | CallTarget::ObjectConstructor | CallTarget::Missing => TypeSpec::Variant,
        }
    }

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

    /// The static type of calling method `name` on a value of type `to`; `cls` is the class `to`
    /// names when it is one (`Class.new()`, `Class.f()`).
    pub(super) fn call_attr_type(&mut self, to: &TypeSpec, name: &str, cls: Option<Gc<Obj>>) -> TypeSpec {
        if name == "new" {
            if let Some(c) = cls {
                return TypeSpec::Object(c);
            }
        }
        self.method_ret(to, name, cls.as_ref())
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

    /// The method `super.name` refers to (the running function's own name when the call names
    /// none), and the base class it is looked up in.
    pub(super) fn super_method(&mut self, name: Option<&str>) -> (String, Option<Gc<Obj>>) {
        let method = match name {
            Some(n) => n.to_string(),
            None => self.short_name(),
        };
        let cid = self.f().class;
        // SAFETY: as above.
        (method, unsafe { class_ref(&self.classes[cid].obj) }.base.clone())
    }

    /// The static type of an attribute of `obj` whose value is the constant `v`: an integer of a
    /// named enum has the enum's type.
    pub(super) fn const_attr_type(&mut self, obj: &Expr, v: &Value) -> TypeSpec {
        let q = if matches!(v, Value::Int(_)) { self.enum_of(obj) } else { None };
        match q {
            Some(q) => TypeSpec::Enum(q),
            None => self.static_type_of_value(v),
        }
    }

    /// The static type of member `name` of a value of type `t`.
    pub(super) fn member_type_of(&mut self, t: &TypeSpec, name: &str) -> TypeSpec {
        if let TypeSpec::Object(c) = t {
            // SAFETY: as above.
            let k = unsafe { class_ref(c) };
            if let Some(&i) = k.field_map.get(name) {
                return k.fields[i as usize].ty.clone();
            }
            if let Some(t) = static_var_type(c, name) {
                return t;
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

    /// The function lambda `f` compiles to (static inside a static function), its parameter and
    /// result types, and its name.
    pub(super) fn lambda_signature(&mut self, f: &Rc<ast::Func>) -> (Rc<ast::Func>, Vec<TypeSpec>, TypeSpec, Rc<str>) {
        let id = self.f().class;
        let is_static = self.f().is_static;
        let params: Vec<TypeSpec> = f.params.iter().map(|p| p.ty.as_ref().and_then(|t| self.resolve_type(t, id)).unwrap_or(TypeSpec::Variant)).collect();
        let ret = if f.ret_void {
            TypeSpec::Void
        } else {
            f.ret.as_ref().and_then(|t| self.resolve_type(t, id)).unwrap_or(TypeSpec::Variant)
        };
        let name: Rc<str> = f.name.clone().unwrap_or_else(|| "<anonymous lambda>".into());
        let mut fs = Rc::new((**f).clone());
        Rc::make_mut(&mut fs).is_static = is_static;
        (fs, params, ret, name)
    }

    pub(super) fn new_local(&mut self, name: Rc<str>, reg: u8, ty: TypeSpec, line: Line) {
        let f = self.f();
        f.locals.push(Local { name, reg, ty, constant: None, is_const: false, line, used: false, pending: false });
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

/// The static type of `a op b`.
pub(super) fn binary_type(op: BinOp, a: &TypeSpec, b: &TypeSpec) -> TypeSpec {
    if op == BinOp::Mod && matches!(a, TypeSpec::Builtin(vt::STRING) | TypeSpec::Builtin(vt::STRING_NAME)) {
        return types::STRING;
    }
    binop_type(op, a, b)
}

/// The static type of `op a`.
pub(super) fn unary_type(op: UnOp, a: &TypeSpec) -> TypeSpec {
    match op {
        UnOp::Neg if a.is_int() => types::INT,
        UnOp::Neg if a.is_numeric() => types::FLOAT,
        UnOp::Neg => TypeSpec::Variant,
        UnOp::Not => types::BOOL,
        UnOp::Pos => a.clone(),
        UnOp::BitNot => types::INT,
    }
}

/// The static type of a ternary whose branches have types `a` and `b`.
pub(super) fn ternary_type(a: TypeSpec, b: TypeSpec) -> TypeSpec {
    if a == b {
        a
    } else {
        TypeSpec::Variant
    }
}

/// The static type of an element of a value of type `t`.
pub(super) fn index_type(t: &TypeSpec) -> TypeSpec {
    match t {
        TypeSpec::Array(e) => (**e).clone(),
        TypeSpec::Dict(_, v) => (**v).clone(),
        TypeSpec::Builtin(vt::STRING) => types::STRING,
        TypeSpec::Builtin(id) if crate::obj::PackedKind::ALL.iter().any(|k| k.type_id() == *id) => match *id {
            29..=31 => types::INT,
            32 | 33 => types::FLOAT,
            34 => types::STRING,
            _ => TypeSpec::Variant,
        },
        _ => TypeSpec::Variant,
    }
}

/// The static type of a literal.
pub(super) fn lit_type(l: &Lit) -> TypeSpec {
    match l {
        Lit::Null => TypeSpec::Nil,
        Lit::Bool(_) => types::BOOL,
        Lit::Int(_) => types::INT,
        Lit::Float(_) => types::FLOAT,
        Lit::Str(_) => types::STRING,
        Lit::StrName(_) => TypeSpec::Builtin(vt::STRING_NAME),
        Lit::NodePath(_) => TypeSpec::Builtin(vt::NODE_PATH),
    }
}

/// The static type of the value a resolved name holds.
pub(super) fn name_type(name: &Name) -> TypeSpec {
    match name {
        Name::Local(t) | Name::Upval(_, t) | Name::Const(_, t) | Name::Field(t) | Name::Static(t) => t.clone(),
        Name::Method | Name::Signal | Name::NativeMember => TypeSpec::Variant,
        Name::Global(_) => TypeSpec::Builtin(vt::CALLABLE),
    }
}

/// The static type of what the constructor of global class `n` makes, when it is a builtin type.
fn constructor_type(n: &str) -> TypeSpec {
    match vt::by_name(n) {
        Some(i) if i != vt::OBJECT => TypeSpec::Builtin(i),
        _ => match n {
            "Array" => TypeSpec::Builtin(vt::ARRAY),
            "Dictionary" => TypeSpec::Builtin(vt::DICTIONARY),
            _ => TypeSpec::Variant,
        },
    }
}

/// The static type of `super.name(...)` (`call`) or of the callable `super.name`.
pub(super) fn super_type(base: Option<&Gc<Obj>>, name: &str, call: bool) -> TypeSpec {
    if !call {
        return TypeSpec::Builtin(vt::CALLABLE);
    }
    // SAFETY: classes are not mutably borrowed while compiling.
    base.and_then(|b| unsafe { class_ref(b) }.methods.get(name).map(|m| m.ret.clone())).unwrap_or(TypeSpec::Variant)
}

/// The type of static variable `name` of class `c` or of a base class.
pub(super) fn static_var_type(c: &Gc<Obj>, name: &str) -> Option<TypeSpec> {
    let (sc, i) = ClassObj::static_slot(c, name)?;
    // SAFETY: as above.
    Some(unsafe { class_ref(&sc) }.statics[i].ty.clone())
}

pub(super) fn class_display_bare(c: &Gc<Obj>) -> String {
    // SAFETY: classes are not mutably borrowed while compiling.
    let k = unsafe { class_ref(c) };
    match &k.global_name {
        Some(n) => n.to_string(),
        None => k.name.to_string(),
    }
}

pub(super) fn class_display_q(c: &Gc<Obj>) -> String {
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
                let o = match ops::op_of(*op) {
                    Some(o) => o,
                    None => match op {
                        BinOp::And => return Some(Value::Bool(ops::truthy(&x) && ops::truthy(&y))),
                        BinOp::Or => return Some(Value::Bool(ops::truthy(&x) || ops::truthy(&y))),
                        _ => return ops::contains(self.rt, &y, &x).ok().map(|b| Value::Bool(!b)),
                    },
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
            ExprKind::Lit(l) => lit_type(l),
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
                    Some(Name::Field(t)) | Some(Name::Static(t)) | Some(Name::Const(_, t)) => t,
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
                ternary_type(a, b)
            }
            ExprKind::Is { .. } => types::BOOL,
            ExprKind::As { ty, .. } => self.resolve_type_quiet(ty, self.cur).unwrap_or(TypeSpec::Variant),
            ExprKind::Call { callee, args } => match &callee.kind {
                ExprKind::Ident(n) => {
                    let t = constructor_type(n);
                    if !t.is_variant() {
                        return t;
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
                    return self.const_attr_type(obj, &v);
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
