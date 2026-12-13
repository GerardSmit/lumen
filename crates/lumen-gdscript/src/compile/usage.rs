//! Which member names a class's own code mentions, for the `UNUSED_PRIVATE_CLASS_VARIABLE` and
//! `UNUSED_SIGNAL` warnings.

use std::collections::HashSet;
use std::rc::Rc;

use crate::ast::{Accessor, Class, Expr, ExprKind, Member, Pattern, Stmt, StmtKind};

/// Identifiers, attribute names and signal names passed as string literals to the signal
/// functions (`emit_signal("s")`, `Signal(self, "s")`, ...) in `class`'s members (not its inner
/// classes).
pub(super) fn names_used(class: &Class) -> HashSet<Rc<str>> {
    let mut out = HashSet::new();
    for m in &class.members {
        match m {
            Member::Var(v) => {
                if let Some(e) = &v.value {
                    expr(e, &mut out);
                }
                for a in [&v.setter, &v.getter].into_iter().flatten() {
                    match a {
                        Accessor::Inline { body, .. } => block(body, &mut out),
                        Accessor::Named(n, _) => {
                            out.insert(n.clone());
                        }
                    }
                }
            }
            Member::Const(c) => expr(&c.value, &mut out),
            Member::Func(f) => block(&f.body, &mut out),
            Member::Signal(_) | Member::Enum(_) | Member::Class(_) => {}
        }
    }
    out
}

fn block(body: &[Stmt], out: &mut HashSet<Rc<str>>) {
    for s in body {
        stmt(s, out);
    }
}

fn stmt(s: &Stmt, out: &mut HashSet<Rc<str>>) {
    match &s.kind {
        StmtKind::Var(v) => {
            if let Some(e) = &v.value {
                expr(e, out);
            }
        }
        StmtKind::Const(c) => expr(&c.value, out),
        StmtKind::Expr(e) | StmtKind::Return(Some(e)) => expr(e, out),
        StmtKind::Assign { target, value, .. } => {
            expr(target, out);
            expr(value, out);
        }
        StmtKind::If { cond, then, elifs, other } => {
            expr(cond, out);
            block(then, out);
            for (c, b) in elifs {
                expr(c, out);
                block(b, out);
            }
            if let Some(o) = other {
                block(o, out);
            }
        }
        StmtKind::While { cond, body } => {
            expr(cond, out);
            block(body, out);
        }
        StmtKind::For { iter, body, .. } => {
            expr(iter, out);
            block(body, out);
        }
        StmtKind::Match { subject, branches } => {
            expr(subject, out);
            for b in branches {
                for p in &b.patterns {
                    pattern(p, out);
                }
                if let Some(g) = &b.guard {
                    expr(g, out);
                }
                block(&b.body, out);
            }
        }
        StmtKind::Assert { cond, msg } => {
            expr(cond, out);
            if let Some(m) = msg {
                expr(m, out);
            }
        }
        _ => {}
    }
}

fn pattern(p: &Pattern, out: &mut HashSet<Rc<str>>) {
    match p {
        Pattern::Lit(e) | Pattern::Expr(e) => expr(e, out),
        Pattern::Array(items, _) => items.iter().for_each(|i| pattern(i, out)),
        Pattern::Dict(items, _) => {
            for (k, v) in items {
                expr(k, out);
                if let Some(v) = v {
                    pattern(v, out);
                }
            }
        }
        Pattern::Bind(..) | Pattern::Wildcard => {}
    }
}

fn expr(e: &Expr, out: &mut HashSet<Rc<str>>) {
    use ExprKind::*;
    match &e.kind {
        Ident(n) => {
            out.insert(n.clone());
        }
        Attr { e: a, name } => {
            out.insert(name.clone());
            expr(a, out);
        }
        Lambda(f) => block(&f.body, out),
        Array(xs) => xs.iter().for_each(|x| expr(x, out)),
        Dict(xs) => {
            for (k, v) in xs {
                expr(k, out);
                expr(v, out);
            }
        }
        Unary(_, a) | Is { e: a, .. } | As { e: a, .. } | Preload(a) | Await(a) => expr(a, out),
        Binary(_, a, b) | Index { e: a, idx: b } => {
            expr(a, out);
            expr(b, out);
        }
        Ternary { cond, then, other } => {
            expr(cond, out);
            expr(then, out);
            expr(other, out);
        }
        Call { callee, args } => {
            let fname = match &callee.kind {
                Ident(n) => Some(n.clone()),
                Attr { name, .. } => Some(name.clone()),
                _ => None,
            };
            let signal_arg = match fname.as_deref() {
                Some("emit_signal" | "connect" | "disconnect" | "is_connected" | "has_signal") => Some(0),
                Some("Signal") => Some(1),
                _ => None,
            };
            if let Some(i) = signal_arg {
                if let Some(ExprKind::Lit(crate::ast::Lit::Str(s) | crate::ast::Lit::StrName(s))) = args.get(i).map(|a| &a.kind) {
                    out.insert(s.clone());
                }
            }
            expr(callee, out);
            args.iter().for_each(|a| expr(a, out));
        }
        Super { args, .. } => args.iter().flatten().for_each(|a| expr(a, out)),
        Assign { target, value, .. } => {
            expr(target, out);
            expr(value, out);
        }
        _ => {}
    }
}
