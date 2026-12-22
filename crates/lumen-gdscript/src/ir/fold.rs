//! Constant expressions: values the compiler computes with the same operations the program runs,
//! so that constant conditions drop their dead side and pure calls of constants leave no work.

use lumen_vm::ir::{Const, Instance};

use super::expr::Name;
use super::plan::Ty;
use super::value::{value_type_of_id, VALUE_TYPES};
use super::Lower;
use crate::ast::{BinOp, Expr, ExprKind, Lit, UnOp};
use crate::ops;
use crate::value::{vt, Value};

const DEPTH: u32 = 16;

/// The constant a scalar value is, with its type.
pub fn scalar(v: &Value) -> Option<(Const, Ty)> {
    Some(match v {
        Value::Nil => (Const::Nil, Ty::Nil),
        Value::Bool(b) => (Const::Bool(*b), Ty::Builtin(vt::BOOL)),
        Value::Int(i) => (Const::Int(*i), Ty::Builtin(vt::INT)),
        Value::Float(f) => (Const::Num(*f), Ty::Builtin(vt::FLOAT)),
        Value::Str(s) => (Const::text(s.as_str()), Ty::Builtin(vt::STRING)),
        _ => return None,
    })
}

impl Lower<'_> {
    /// The constant `e` is, with its type.
    pub fn constant(&mut self, e: &Expr) -> Option<(Const, Ty)> {
        let v = self.fold(e, 0)?;
        self.constant_of(&v)
    }

    fn constant_of(&mut self, v: &Value) -> Option<(Const, Ty)> {
        let Value::Host(_) = v else { return scalar(v) };
        let id = v.type_id();
        let ty = &VALUE_TYPES[value_type_of_id(id)?];
        let mut fields = Vec::with_capacity(ty.fields.len());
        for name in ty.fields {
            let field = crate::lang::get_member(self.rt, v, name).ok()?;
            fields.push(((*name).to_owned(), self.constant_of(&field)?.0));
        }
        Some((Const::Value(Box::new(Instance { prototype: format!("@v.{}", ty.name), fields })), Ty::Builtin(id)))
    }

    /// The value of `e` when it is a constant expression.
    pub fn fold(&mut self, e: &Expr, depth: u32) -> Option<Value> {
        if depth > DEPTH {
            return None;
        }
        match &e.kind {
            ExprKind::Lit(l) => Some(match l {
                Lit::Null => Value::Nil,
                Lit::Bool(b) => Value::Bool(*b),
                Lit::Int(i) => Value::Int(*i),
                Lit::Float(f) => Value::Float(*f),
                Lit::Str(s) => Value::str(s),
                Lit::StrName(_) | Lit::NodePath(_) => return None,
            }),
            ExprKind::Ident(n) => match self.resolve(n, e.line).ok()?? {
                Name::Member(c, name, _) if c == self.body().class => {
                    let k = self.plan.classes[c].consts.iter().find(|k| *k.name == *name)?.clone();
                    if k.decl_ty.is_some() {
                        return None;
                    }
                    self.fold(&k.value, depth + 1)
                }
                Name::Global(g) => crate::builtins::global_constant(&g),
                _ => None,
            },
            ExprKind::Unary(op, a) => {
                let v = self.fold(a, depth + 1)?;
                match op {
                    UnOp::Neg => ops::neg(&v).ok(),
                    UnOp::Pos => ops::pos(&v).ok(),
                    UnOp::Not => Some(Value::Bool(!ops::truthy(&v))),
                    UnOp::BitNot => ops::bit_not(&v).ok(),
                }
            }
            ExprKind::Binary(op, a, b) => {
                let x = self.fold(a, depth + 1)?;
                match (op, ops::truthy(&x)) {
                    (BinOp::And, false) => return Some(Value::Bool(false)),
                    (BinOp::Or, true) => return Some(Value::Bool(true)),
                    _ => {}
                }
                let y = self.fold(b, depth + 1)?;
                let o = match ops::op_of(*op) {
                    Some(o) => o,
                    None => match op {
                        BinOp::And | BinOp::Or => return Some(Value::Bool(ops::truthy(&y))),
                        _ => return ops::contains(self.rt, &y, &x).ok().map(|b| Value::Bool(!b)),
                    },
                };
                if matches!(o, ops::Op::Div | ops::Op::Mod) && matches!(y, Value::Int(0)) {
                    return None;
                }
                ops::binop(self.rt, o, &x, &y).ok()
            }
            ExprKind::Ternary { cond, then, other } => {
                let c = self.fold(cond, depth + 1)?;
                self.fold(if ops::truthy(&c) { then } else { other }, depth + 1)
            }
            ExprKind::Call { callee, args } => {
                let ExprKind::Ident(n) = &callee.kind else { return None };
                let constructor = crate::builtins::is_const_constructor(n);
                if !constructor && !self.const_utility(n, args.len(), e.line) {
                    return None;
                }
                let mut values = Vec::with_capacity(args.len());
                for a in args {
                    values.push(self.fold(a, depth + 1)?);
                }
                let f = if constructor { Value::Class(self.rt.class(n)?) } else { self.rt.get_global(n)? };
                self.rt.call_fn_quiet(&f, &values)
            }
            ExprKind::Attr { e: obj, name } => {
                if let ExprKind::Ident(n) = &obj.kind {
                    if self.body().local(n).is_none() {
                        if let Some(v) = crate::builtins::type_constant(self.rt, n, name) {
                            return Some(v);
                        }
                    }
                }
                let base = self.fold(obj, depth + 1)?;
                match base {
                    Value::Host(_) => crate::lang::get_member(self.rt, &base, name).ok(),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether `n(..)` with `argc` arguments calls a pure utility function and no method of the same name.
    fn const_utility(&mut self, n: &str, argc: usize, line: u32) -> bool {
        if !crate::builtins::is_const_utility(n) {
            return false;
        }
        if crate::builtins::utility_info(n).is_some_and(|(min, max, _)| argc < min || max.is_some_and(|m| argc > m)) {
            return false;
        }
        matches!(self.resolve(n, line), Ok(Some(Name::Global(_)))) && !self.native_method(n)
    }
}
