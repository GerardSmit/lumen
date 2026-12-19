//! What the compiler front end shares: the values of literals, docstrings, and the syntax
//! warnings CPython reports while it prepares the tree.

use crate::ast::*;
use crate::dict::{Lookup, PyDict};
use crate::num::{hash_float, hash_int};
use crate::object::*;
use crate::pyint::{BigInt, PyInt};
use std::rc::Rc;

/// A `SyntaxWarning` found while compiling, in the order CPython reports it.
#[derive(Debug, Clone)]
pub struct CompileWarning {
    pub msg: String,
    pub line: u32,
    pub col: u32,
}

/// The syntax warnings that CPython reports while it prepares the tree of a module, before compiling.
pub fn tree_warnings(m: &Module) -> Vec<CompileWarning> {
    let mut warnings = Vec::new();
    finally_flow::check(&m.body, &mut warnings);
    warnings
}

pub(crate) fn const_value(c: &Constant) -> Value {
    match c {
        Constant::None => Value::None,
        Constant::True => Value::Bool(true),
        Constant::False => Value::Bool(false),
        Constant::Ellipsis => Value::Ellipsis,
        Constant::Int(s) => match s.parse::<i64>() {
            Ok(i) => Value::Int(i),
            Err(_) => Value::big(BigInt::parse_signed(s, 10).unwrap_or_else(BigInt::zero)),
        },
        Constant::Float(f) => Value::Float(*f),
        Constant::Complex(f) => Value::Obj(Object::new(Kind::Complex(0.0, *f))),
        Constant::Str(s) => Value::str(s),
        Constant::Bytes(b) => Value::bytes(b.to_vec()),
    }
}

/// The value of a number literal with a minus sign before it.
fn negated(c: &Constant) -> Option<Value> {
    match c {
        Constant::Int(s) => {
            let s = format!("-{s}");
            Some(match s.parse::<i64>() {
                Ok(i) => Value::Int(i),
                Err(_) => Value::big(BigInt::parse_signed(&s, 10).unwrap_or_else(BigInt::zero)),
            })
        }
        Constant::Float(f) => Some(Value::Float(-*f)),
        _ => None,
    }
}

/// The value of a literal, or of a tuple display of such values.
pub(crate) fn literal(e: &Expr) -> Option<Value> {
    match &e.kind {
        ExprKind::Constant(c) => Some(const_value(c)),
        ExprKind::Name { id, ctx: Ctx::Load } if &**id == "__debug__" => Some(Value::Bool(true)),
        ExprKind::UnaryOp { op: UnaryOp::USub, operand } => match &operand.kind {
            ExprKind::Constant(c) => negated(c),
            _ => None,
        },
        ExprKind::Tuple { elts, .. } => literals(elts).map(Value::tuple),
        _ => None,
    }
}

pub(crate) fn literals(elts: &[Expr]) -> Option<Vec<Value>> {
    elts.iter().map(literal).collect()
}

/// The frozenset of `items` when they hash and compare without running code.
pub(crate) fn frozenset(items: Vec<Value>) -> Option<Value> {
    let mut set = PyDict::new_set();
    for v in items {
        let hash = match &v {
            Value::Int(i) => hash_int(*i),
            Value::Bool(b) => *b as i64,
            Value::Float(f) => hash_float(*f),
            Value::Obj(o) => match &o.kind {
                Kind::Str(s) => s.hash(),
                _ => return None,
            },
            _ => return None,
        };
        match set.lookup(hash, &v) {
            Lookup::Found(_) => {}
            Lookup::Missing => {
                set.insert_new(hash, v, Value::None);
            }
            Lookup::Slow(_) => return None,
        }
    }
    Some(Value::Obj(Object::new(Kind::FrozenSet(std::cell::RefCell::new(set)))))
}

pub(crate) fn docstring(body: &[Stmt]) -> Option<Rc<str>> {
    match body.first() {
        Some(Stmt {
            kind:
                StmtKind::Expr(Expr {
                    kind: ExprKind::Constant(Constant::Str(s)),
                    ..
                }),
            ..
        }) => Some(clean_doc(s).into()),
        _ => None,
    }
}

/// `_PyCompile_CleanDoc`: tabs expanded, leading spaces of the first line dropped and the
/// common indentation of the later non-blank lines removed from every later line.
fn clean_doc(doc: &str) -> String {
    let doc = lumen_common::text::expand_tabs(doc, 8, |_| Ok::<(), ()>(())).unwrap_or_default();
    let b = doc.as_bytes();
    let mut lines = doc.split_inclusive('\n');
    let first = lines.next().unwrap_or("");
    let margin = lines
        .filter_map(|l| {
            let n = l.bytes().take_while(|&c| c == b' ').count();
            (n < l.len() && l.as_bytes()[n] != b'\n').then_some(n)
        })
        .min()
        .unwrap_or(0);
    let lead = b.iter().take_while(|&&c| c == b' ').count();
    if lead == 0 && margin == 0 {
        return doc;
    }
    let mut out = String::with_capacity(doc.len());
    out.push_str(&first[lead.min(first.len())..]);
    for l in doc[first.len()..].split_inclusive('\n') {
        let n = l.bytes().take(margin).take_while(|&c| c == b' ').count();
        out.push_str(&l[n..]);
    }
    out
}

/// PEP 765: `return`, `break` and `continue` that leave a `finally` block are `SyntaxWarning`s
/// (CPython checks this while preprocessing the AST, before compiling).
mod finally_flow {
    use super::CompileWarning;
    use crate::ast::*;

    #[derive(Clone, Copy)]
    enum Ctx {
        Finally,
        Function,
        Loop,
    }

    pub fn check(body: &[Stmt], out: &mut Vec<CompileWarning>) {
        stmts(body, &mut Vec::new(), out);
    }

    fn stmts(body: &[Stmt], stack: &mut Vec<Ctx>, out: &mut Vec<CompileWarning>) {
        for s in body {
            stmt(s, stack, out);
        }
    }

    fn within(ctx: Ctx, body: &[Stmt], stack: &mut Vec<Ctx>, out: &mut Vec<CompileWarning>) {
        stack.push(ctx);
        stmts(body, stack, out);
        stack.pop();
    }

    fn warn(kw: &str, s: &Stmt, out: &mut Vec<CompileWarning>) {
        out.push(CompileWarning {
            msg: format!("'{kw}' in a 'finally' block"),
            line: s.pos.line,
            col: s.pos.col,
        });
    }

    fn stmt(s: &Stmt, stack: &mut Vec<Ctx>, out: &mut Vec<CompileWarning>) {
        let in_finally = matches!(stack.last(), Some(Ctx::Finally));
        match &s.kind {
            StmtKind::FunctionDef(f) => within(Ctx::Function, &f.body, stack, out),
            StmtKind::ClassDef(c) => stmts(&c.body, stack, out),
            StmtKind::Return(_) if in_finally => warn("return", s, out),
            StmtKind::Break if in_finally => warn("break", s, out),
            StmtKind::Continue if in_finally => warn("continue", s, out),
            StmtKind::For { body, orelse, .. } | StmtKind::While { body, orelse, .. } => {
                within(Ctx::Loop, body, stack, out);
                stmts(orelse, stack, out);
            }
            StmtKind::If { body, orelse, .. } => {
                stmts(body, stack, out);
                stmts(orelse, stack, out);
            }
            StmtKind::With { body, .. } => stmts(body, stack, out),
            StmtKind::Try {
                body,
                handlers,
                orelse,
                finalbody,
                ..
            } => {
                stmts(body, stack, out);
                for h in handlers {
                    stmts(&h.body, stack, out);
                }
                stmts(orelse, stack, out);
                within(Ctx::Finally, finalbody, stack, out);
            }
            StmtKind::Match { cases, .. } => {
                for c in cases {
                    stmts(&c.body, stack, out);
                }
            }
            _ => {}
        }
    }
}
