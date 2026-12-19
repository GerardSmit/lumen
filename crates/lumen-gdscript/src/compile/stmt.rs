//! Statement-level helpers of the analyzer: scopes, locals and the types of loop variables.

use std::rc::Rc;

use super::{Compiler, Line, Local};
use crate::ast::{self, BinOp, Expr, ExprKind, Pattern};
use crate::ops;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

impl Compiler<'_> {
    pub(super) fn short_name(&mut self) -> String {
        let n = self.f().name.clone();
        n.rsplit('.').next().unwrap_or(&n).to_string()
    }

    pub(super) fn open_scope(&mut self) {
        let n = self.f().locals.len();
        self.f().scopes.push(n);
    }

    /// End the innermost scope: its locals, which this returns, go out of view.
    pub(super) fn end_scope(&mut self) -> Vec<Local> {
        let f = self.f();
        let n = f.scopes.pop().unwrap_or(0);
        f.locals.drain(n..).collect()
    }

    /// Declare local `name` in register `reg`, not visible yet: its initializer still sees what
    /// the name meant before.
    pub(super) fn declare_local(&mut self, name: &Rc<str>, reg: u8, line: Line) {
        self.f().locals.push(Local {
            name: name.clone(),
            reg,
            ty: TypeSpec::Variant,
            constant: None,
            is_const: false,
            line,
            used: false,
            pending: true,
        });
    }

    /// Make the local declared last visible, with type `ty`.
    pub(super) fn define_local(&mut self, ty: TypeSpec) {
        if let Some(l) = self.f().locals.iter_mut().rev().find(|l| l.pending) {
            l.pending = false;
            l.ty = ty;
        }
    }

    /// The value and type of local constant `c`, or `None` when its value is not a constant
    /// expression. The value is read-only.
    pub(super) fn local_constant(&mut self, c: &ast::ConstDecl) -> Option<(Value, TypeSpec)> {
        let mut v = self.const_eval(&c.value, true)?;
        let mut ty = self.static_type_of_value(&v);
        if let Some(t) = &c.ty {
            if let Some(t) = self.resolve_type(t, self.cur) {
                if matches!(t, TypeSpec::Array(_) | TypeSpec::Dict(..)) {
                    if let Ok(c) = ops::coerce(self.rt, v.clone(), &t, ops::Coerce::Literal) {
                        v = c;
                    }
                }
                if let TypeSpec::Builtin(id) = t {
                    if v.type_id() != id && ops::can_convert_strict(v.type_id(), id) {
                        v = ops::convert_to(self.rt, &v, id).unwrap_or(v);
                    }
                }
                ty = t;
            }
        }
        crate::builtins::make_read_only(&v);
        Some((v, ty))
    }

    pub(super) fn push_constant(&mut self, c: &ast::ConstDecl, v: Value, ty: TypeSpec) {
        self.f().locals.push(Local {
            name: c.name.clone(),
            reg: 0,
            ty,
            constant: Some(v),
            is_const: true,
            line: c.line,
            used: false,
            pending: false,
        });
    }

    /// Whether values of static type `t` are references (assigning a member of one changes
    /// it in place, no write-back needed).
    pub(super) fn is_reference_type(&self, t: &TypeSpec) -> bool {
        match t {
            TypeSpec::Object(_) | TypeSpec::Meta(_) | TypeSpec::Array(_) | TypeSpec::Dict(..) => true,
            TypeSpec::Builtin(i) => matches!(*i, vt::ARRAY | vt::DICTIONARY | vt::OBJECT),
            _ => false,
        }
    }

    /// The arguments of `iter` when it calls the global `range` with one to three of them, which
    /// makes a `for` loop numeric.
    pub(super) fn range_loop<'e>(&mut self, iter: &'e Expr) -> Option<&'e [Expr]> {
        let ExprKind::Call { callee, args } = &iter.kind else { return None };
        let range = matches!(&callee.kind, ExprKind::Ident(n) if &**n == "range") && (1..=3).contains(&args.len()) && self.resolve_is_global("range");
        range.then_some(args.as_slice())
    }

    fn resolve_is_global(&mut self, n: &str) -> bool {
        let c = self.f().class;
        // SAFETY: classes are not mutably borrowed while compiling.
        let k = unsafe { crate::class::class_ref(&self.classes[c].obj) };
        !k.methods.contains_key(n) && self.f().locals.iter().all(|l| &*l.name != n)
    }
}

/// `target op value`, the value a compound assignment stores.
pub(super) fn compound(target: &Expr, op: BinOp, value: &Expr, line: Line) -> Expr {
    Expr::new(ExprKind::Binary(op, Box::new(target.clone()), Box::new(value.clone())), line, 0)
}

/// The type of local variable `v`: inferred from its value with `:=`, else the declared one.
pub(super) fn local_var_type(v: &ast::VarDecl, declared: Option<TypeSpec>, value: Option<TypeSpec>) -> TypeSpec {
    match value {
        Some(t) if v.infer => t,
        _ => declared.unwrap_or(TypeSpec::Variant),
    }
}

/// The type of the values a `for` loop takes from a value of type `t`.
pub(super) fn iter_elem_type(t: &TypeSpec) -> TypeSpec {
    match t {
        TypeSpec::Array(e) => (**e).clone(),
        TypeSpec::Builtin(vt::STRING) => types::STRING,
        TypeSpec::Builtin(vt::INT) => types::INT,
        _ => TypeSpec::Variant,
    }
}

/// The type of a loop variable declared with type `declared` that takes values of type `elem`.
pub(super) fn loop_var_type(declared: &TypeSpec, elem: TypeSpec) -> TypeSpec {
    if declared.is_variant() {
        elem
    } else {
        declared.clone()
    }
}

/// The variables the patterns of `br` bind, each once, in order.
pub(super) fn branch_binds(br: &ast::MatchBranch) -> Vec<(Rc<str>, Line)> {
    let mut binds = Vec::new();
    for p in &br.patterns {
        collect_binds(p, &mut binds);
    }
    binds
}

fn collect_binds(p: &Pattern, out: &mut Vec<(Rc<str>, Line)>) {
    match p {
        Pattern::Bind(n, l) => {
            if !out.iter().any(|(m, _)| m == n) {
                out.push((n.clone(), *l));
            }
        }
        Pattern::Array(items, _) => items.iter().for_each(|i| collect_binds(i, out)),
        Pattern::Dict(items, _) => items.iter().filter_map(|(_, p)| p.as_ref()).for_each(|i| collect_binds(i, out)),
        _ => {}
    }
}
