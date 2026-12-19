//! Finds the variables of a procedure that must live in a cell: those its nested procedures
//! name, and those passed directly to a parameter that may be `var`.

use std::collections::HashSet;

use crate::ast::{Decl, Expr, ExprKind, ParamMode, ProcBody, Stmt, StmtKind, TryPart};

use super::function::Sym;
use super::Ir;

/// The lower-case names; they may include names that are no variable of the procedure.
pub(super) fn boxes(c: &mut Ir<'_>, decls: &[Decl], body: &[Stmt]) -> HashSet<String> {
    let mut out = HashSet::new();
    nested(decls, &mut out);
    walk(body, &mut |e| {
        if let ExprKind::Call(callee, args) = &e.kind {
            for (i, a) in args.iter().enumerate() {
                if let ExprKind::Name(n) = &a.kind {
                    if may_write(c, decls, callee, i) {
                        out.insert(n.to_ascii_lowercase());
                    }
                }
            }
        }
    });
    out
}

/// Every name the procedures among `decls` use.
fn nested(decls: &[Decl], out: &mut HashSet<String>) {
    for d in decls {
        if let Decl::Proc(p) = d {
            if let ProcBody::Block { decls, body, .. } = &p.body {
                nested(decls, out);
                walk(body, &mut |e| {
                    if let ExprKind::Name(n) = &e.kind {
                        out.insert(n.to_ascii_lowercase());
                    }
                });
            }
        }
    }
}

/// Whether argument `i` of a call may be a variable the callee writes.
fn may_write(c: &mut Ir<'_>, decls: &[Decl], callee: &Expr, i: usize) -> bool {
    let ExprKind::Name(n) = &callee.kind else { return true };
    for d in decls {
        match d {
            Decl::Proc(p) if p.name.name.eq_ignore_ascii_case(n) => {
                return p.sig.params.get(i).is_none_or(|q| matches!(q.mode, ParamMode::Var | ParamMode::Out));
            }
            Decl::Var { names, .. } if names.iter().any(|v| v.name.eq_ignore_ascii_case(n)) => return true,
            _ => {}
        }
    }
    let by_ref = |s: &crate::types::Sig| s.params.get(i).is_some_and(|p| p.by_ref());
    let key = n.to_ascii_lowercase();
    match c.lookup(&key) {
        Some(Sym::Proc(s, _)) => by_ref(&s),
        Some(Sym::Host(h)) => by_ref(&h.sig),
        Some(Sym::Type(t)) => c.rt.env.constructor(&key, &t).is_some_and(|h| by_ref(&h.sig)),
        Some(Sym::Builtin(_) | Sym::Const(..)) => false,
        // The procedure itself is not declared inside itself yet when it is nested.
        Some(Sym::Var(..)) | None => true,
    }
}

fn walk(body: &[Stmt], f: &mut dyn FnMut(&Expr)) {
    for s in body {
        stmt(s, f);
    }
}

fn stmt(s: &Stmt, f: &mut dyn FnMut(&Expr)) {
    match &s.kind {
        StmtKind::Empty | StmtKind::Goto(_) | StmtKind::Label(_) | StmtKind::Exit(None) => {}
        StmtKind::Block(b) => walk(b, f),
        StmtKind::Expr(e) | StmtKind::Exit(Some(e)) => expr(e, f),
        StmtKind::Assign { target, value } => {
            expr(target, f);
            expr(value, f);
        }
        StmtKind::If { cond, then, other } => {
            expr(cond, f);
            stmt(then, f);
            if let Some(o) = other {
                stmt(o, f);
            }
        }
        StmtKind::While { cond, body } => {
            expr(cond, f);
            stmt(body, f);
        }
        StmtKind::Repeat { body, until } => {
            walk(body, f);
            expr(until, f);
        }
        StmtKind::For { var, from, to, body, .. } => {
            expr(var, f);
            expr(from, f);
            expr(to, f);
            stmt(body, f);
        }
        StmtKind::Case { value, arms, other } => {
            expr(value, f);
            for a in arms {
                for (lo, hi) in &a.labels {
                    expr(lo, f);
                    if let Some(h) = hi {
                        expr(h, f);
                    }
                }
                stmt(&a.body, f);
            }
            if let Some(o) = other {
                walk(o, f);
            }
        }
        StmtKind::With { values, body } => {
            values.iter().for_each(|v| expr(v, f));
            stmt(body, f);
        }
        StmtKind::Try { body, parts } => {
            walk(body, f);
            for p in parts {
                match p {
                    TryPart::Except(b) | TryPart::Finally(b) => walk(b, f),
                }
            }
        }
    }
}

fn expr(e: &Expr, f: &mut dyn FnMut(&Expr)) {
    f(e);
    match &e.kind {
        ExprKind::Field(x, _) | ExprKind::Deref(x) | ExprKind::AddrOf(x) | ExprKind::Unary(_, x) => expr(x, f),
        ExprKind::Index(x, a) | ExprKind::Call(x, a) => {
            expr(x, f);
            a.iter().for_each(|y| expr(y, f));
        }
        ExprKind::Binary(_, a, b) => {
            expr(a, f);
            expr(b, f);
        }
        ExprKind::List(items) => {
            for (a, b) in items {
                expr(a, f);
                if let Some(b) = b {
                    expr(b, f);
                }
            }
        }
        ExprKind::Int(_) | ExprKind::Real(_) | ExprKind::Str(_) | ExprKind::Char(_) | ExprKind::Nil | ExprKind::Name(_) => {}
    }
}
