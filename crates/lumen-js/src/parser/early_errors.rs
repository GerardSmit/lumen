//! Early errors for class elements, methods and top-level super calls.

use crate::ast::*;

/// A class field initializer (or computed field name) may not contain `arguments` or a `super(...)`
/// call — both are early errors. The walk is transparent through arrow functions (which inherit the
/// field's `arguments`/super context) but stops at ordinary functions and classes. Returns the error
/// message on the first violation.
pub(super) fn field_init_error(e: &Expr) -> Option<&'static str> {
    fi_expr(e, true)
}

/// A computed field name is evaluated in the enclosing context, so only a `super(...)` call is
/// an early error there (`arguments` is the enclosing function's).
pub(super) fn computed_key_error(e: &Expr) -> Option<&'static str> {
    fi_expr(e, false)
}

/// A `static { … }` block may not contain `arguments` or a `super(...)` call (the scan stops at
/// nested ordinary functions and classes).
pub(super) fn static_block_error(func: &crate::ast::Function) -> Option<&'static str> {
    fi_stmts(&func.parsed_body()?, true)
}

/// A non-constructor method body may not contain a `super(...)` call (only a derived constructor
/// can). Descends into arrow functions (which inherit the method's super context).
/// A non-constructor method may not contain a `super(...)` call in its parameter list *or* its body.
/// Script/global code may not contain a `super(...)` call anywhere outside a class.
pub(super) fn top_level_super_call_error(body: &[Stmt]) -> Option<&'static str> {
    fi_stmts(body, false)
}

pub(super) fn method_super_call_error_full(func: &crate::ast::Function) -> Option<&'static str> {
    for p in &func.params {
        if let Some(d) = &p.default {
            if let Some(msg) = fi_expr(d, false) {
                return Some(msg);
            }
        }
    }
    fi_stmts(&func.parsed_body()?, false)
}

/// `args` also flags `arguments` (a field-initializer rule); methods omit it since they may use it.
fn fi_expr(e: &Expr, args: bool) -> Option<&'static str> {
    match e {
        Expr::Ident(n) if args && n.as_ref() == "arguments" => {
            Some("'arguments' is not allowed in a class field initializer")
        }
        Expr::Call {
            callee, args: a, ..
        } => {
            if matches!(**callee, Expr::Super) {
                return Some("a super call is not allowed here");
            }
            fi_expr(callee, args).or_else(|| fi_arr(a, args))
        }
        Expr::New {
            callee, args: a, ..
        } => fi_expr(callee, args).or_else(|| fi_arr(a, args)),
        Expr::Unary { arg, .. }
        | Expr::Update { arg, .. }
        | Expr::Paren(arg)
        | Expr::ToStr(arg)
        | Expr::Await(arg) => fi_expr(arg, args),
        Expr::Binary { left, right, .. } | Expr::Logical { left, right, .. } => {
            fi_expr(left, args).or_else(|| fi_expr(right, args))
        }
        Expr::Assign { target, value, .. } => {
            fi_expr(target, args).or_else(|| fi_expr(value, args))
        }
        Expr::Cond { test, cons, alt } => fi_expr(test, args)
            .or_else(|| fi_expr(cons, args))
            .or_else(|| fi_expr(alt, args)),
        Expr::Member { obj, .. } | Expr::OptionalChain(obj) => fi_expr(obj, args),
        Expr::Index { obj, index, .. } => fi_expr(obj, args).or_else(|| fi_expr(index, args)),
        Expr::Seq(v) => v.iter().find_map(|e| fi_expr(e, args)),
        Expr::Array(elems) => fi_arr(elems, args),
        Expr::Yield { arg, .. } => arg.as_deref().and_then(|e| fi_expr(e, args)),
        Expr::ImportCall { spec, options, .. } => fi_expr(spec, args)
            .or_else(|| options.as_deref().and_then(|e| fi_expr(e, args))),
        Expr::PrivateIn { obj, .. } => fi_expr(obj, args),
        Expr::TaggedTemplate { tag, subs, .. } => {
            fi_expr(tag, args).or_else(|| subs.iter().find_map(|e| fi_expr(e, args)))
        }
        Expr::Object(props) => props.iter().find_map(|p| match p {
            PropDef::KeyValue { key, value } | PropDef::Cover { key, value } => {
                fi_key(key, args).or_else(|| fi_expr(value, args))
            }
            PropDef::Spread(e) | PropDef::Proto(e) => fi_expr(e, args),
            // Methods/getters/setters open their own context (only their computed key inherits).
            PropDef::Method { key, .. }
            | PropDef::Getter { key, .. }
            | PropDef::Setter { key, .. } => fi_key(key, args),
        }),
        // Arrow functions inherit the surrounding context: descend into params and body.
        Expr::Func(f) if f.is_arrow => {
            fi_params(&f.params, args).or_else(|| fi_stmts(&f.parsed_body()?, args))
        }
        // Ordinary functions / classes establish their own context.
        _ => None,
    }
}

fn fi_key(key: &PropKey, args: bool) -> Option<&'static str> {
    match key {
        PropKey::Computed(e) => fi_expr(e, args),
        _ => None,
    }
}

fn fi_arr(elems: &[ArrayElem], args: bool) -> Option<&'static str> {
    elems.iter().find_map(|el| match el {
        ArrayElem::Item(e) | ArrayElem::Spread(e) => fi_expr(e, args),
        ArrayElem::Hole => None,
    })
}

fn fi_params(params: &[Param], args: bool) -> Option<&'static str> {
    params
        .iter()
        .find_map(|p| p.default.as_ref().and_then(|e| fi_expr(e, args)))
}

fn fi_stmts(stmts: &[Stmt], args: bool) -> Option<&'static str> {
    stmts.iter().find_map(|s| fi_stmt(s, args))
}

fn fi_stmt(s: &Stmt, args: bool) -> Option<&'static str> {
    match s {
        Stmt::Expr(e) | Stmt::Throw(e) => fi_expr(e, args),
        Stmt::Return(e) => e.as_ref().and_then(|e| fi_expr(e, args)),
        Stmt::VarDecl { decls, .. } => decls
            .iter()
            .find_map(|(_, i)| i.as_ref().and_then(|e| fi_expr(e, args))),
        Stmt::If { test, cons, alt } => fi_expr(test, args)
            .or_else(|| fi_stmt(cons, args))
            .or_else(|| alt.as_deref().and_then(|s| fi_stmt(s, args))),
        Stmt::Block(b) => fi_stmts(b, args),
        Stmt::While { test, body } | Stmt::DoWhile { body, test } => {
            fi_expr(test, args).or_else(|| fi_stmt(body, args))
        }
        Stmt::For {
            init,
            test,
            update,
            body,
        } => init
            .as_deref()
            .and_then(|i| match i {
                ForInit::Expr(e) => fi_expr(e, args),
                ForInit::VarDecl { decls, .. } => decls
                    .iter()
                    .find_map(|(_, x)| x.as_ref().and_then(|e| fi_expr(e, args))),
            })
            .or_else(|| test.as_ref().and_then(|e| fi_expr(e, args)))
            .or_else(|| update.as_ref().and_then(|e| fi_expr(e, args)))
            .or_else(|| fi_stmt(body, args)),
        Stmt::ForInOf { right, body, .. } => fi_expr(right, args).or_else(|| fi_stmt(body, args)),
        Stmt::Try {
            block,
            handler,
            finalizer,
        } => fi_stmts(block, args)
            .or_else(|| handler.as_deref().and_then(|(_, b)| fi_stmts(b, args)))
            .or_else(|| finalizer.as_ref().and_then(|b| fi_stmts(b, args))),
        Stmt::Switch { disc, cases } => fi_expr(disc, args).or_else(|| {
            cases.iter().find_map(|c| {
                c.test
                    .as_ref()
                    .and_then(|e| fi_expr(e, args))
                    .or_else(|| fi_stmts(&c.body, args))
            })
        }),
        Stmt::Labeled { body, .. } | Stmt::With { body, .. } => fi_stmt(body, args),
        _ => None,
    }
}
