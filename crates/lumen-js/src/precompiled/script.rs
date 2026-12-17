//! Script entry points for closed programs that drive typed native APIs.
//! Every statement must be accepted. An omitted or dynamic operation is
//! a compilation failure even when its result would be unused.
use crate::ast::{ArrayElem, Expr, Function, Stmt};
use crate::bytecode::{self, shared, JsLang};
use lumen_vm::bytecode::jit::llvm::{Compiler, NumericOp, NumericTarget};
use std::collections::BTreeMap;

// The only allowed global definitions in this profile are the declared
// immutable imports. Reuse the installed constant tables instead of
// synthesizing independent values for the same property names.
fn constant(expr: &Expr, compiler: &Compiler) -> Option<f64> {
    match expr {
        Expr::Ident(id) if compiler.native_binding(id).is_none() => match id.as_str() {
            "NaN" => Some(f64::NAN),
            "Infinity" => Some(f64::INFINITY),
            _ => None,
        },
        Expr::Member { obj, prop, optional: false } => {
            let Expr::Ident(ns) = obj.as_ref() else { return None };
            if compiler.native_binding(ns).is_some() || compiler.native_binding(&format!("{ns}.{prop}")).is_some() {
                return None;
            }
            let table = match ns.as_str() {
                "Number" => crate::builtins::NUMBER_CONSTANTS,
                "Math" => crate::builtins::math::MATH_CONSTANTS,
                _ => return None,
            };
            table.iter().find_map(|&(key, n)| (key == prop.as_str()).then_some(n))
        }
        _ => None,
    }
}

fn numeric(expr: &mut Expr, compiler: &Compiler) -> bool {
    if let Some(value) = constant(expr, compiler) {
        *expr = Expr::Num(value);
        return true;
    }
    match expr {
        Expr::Num(_) => true,
        Expr::Paren(inner) | Expr::Unary { op: "+" | "-" | "~", arg: inner } => numeric(inner, compiler),
        Expr::Binary { op: "+" | "-" | "*" | "/" | "%" | "<<" | ">>" | ">>>" | "&" | "|" | "^",
                       left, right } => numeric(left, compiler) && numeric(right, compiler),
        #[cfg(feature = "aot-builtins")]
        Expr::Call { callee, args, optional: false, .. } => {
            let Expr::Member { obj, prop, optional: false } = callee.as_mut() else { return false };
            if !matches!(obj.as_ref(), Expr::Ident(ns) if ns == "Math")
                || compiler.native_binding("Math").is_some()
                || compiler.native_binding(&format!("Math.{prop}")).is_some()
                || crate::builtins::math::closed_name(prop).is_none() {
                return false;
            }
            // ToNumber on primitive literals cannot invoke a user hook.
            for arg in args.iter_mut() {
                let ArrayElem::Item(value) = arg else { return false };
                let n = match value {
                    Expr::Null => 0.0,
                    Expr::Undefined => f64::NAN,
                    Expr::Bool(b) => u8::from(*b) as f64,
                    Expr::Ident(id) if id == "undefined" && compiler.native_binding(id).is_none() => f64::NAN,
                    _ => continue,
                };
                *value = Expr::Num(n);
            }
            if prop == "hypot" {
                match args.len() {
                    0 => { *expr = Expr::Num(0.0); return true; }
                    1 => *prop = "abs".into(),
                    2 => {}
                    _ => return false,
                }
            }
            arguments(args, compiler)
        }
        _ => false,
    }
}

fn arguments(args: &mut [ArrayElem], compiler: &Compiler) -> bool {
    args.iter_mut().all(|arg| match arg {
        ArrayElem::Item(e) => numeric(e, compiler),
        _ => false,
    })
}

/// Compile an entire script into a zero-argument entry returning zero on
/// ordinary completion. Imports have no implicit receiver. A qualified
/// name refers to one immutable binding in the closed host namespace.
pub fn compile_script(
    src: &str, name: &str, strict: bool, compiler: &mut Compiler,
) -> Result<(), String> {
    let mut body = crate::parser::with_eager_bodies(|| crate::parser::parse_script(src, strict))
        .map_err(|e| format!("SyntaxError: {} (line {})", e.message, e.line))?;
    let mut calls = 0;
    let mut literals = BTreeMap::new();
    for stmt in &mut body {
        if matches!(stmt, Stmt::Empty) { continue; }
        let Stmt::Expr(Expr::Call { callee, args, optional: false, .. }) = stmt else {
            return Err("closed script requires unconditional native calls".into());
        };
        let binding = match callee.as_ref() {
            Expr::Ident(id) => id.clone(),
            Expr::Member { obj, prop, optional: false } => {
                let Expr::Ident(ns) = obj.as_ref() else { return Err("dynamic script namespace".into()) };
                format!("{ns}.{prop}")
            }
            _ => return Err("dynamic script target".into()),
        };
        let (arity, resolved) = match compiler.native_binding(&binding) {
            Some(NumericTarget::Native { arity, .. }) => (arity, binding.clone()),
            Some(NumericTarget::NativeBytes) => {
                let bytes = match args.last() {
                    Some(ArrayElem::Item(Expr::Str(s))) => Some(s.clone()),
                    _ => None,
                };
                if bytes.is_some() { args.pop(); }
                let span = bytes.as_deref().unwrap_or("").as_bytes();
                let target = compiler.literal_target(&binding, span)?;
                let NumericTarget::NativeLiteral { arity, .. } = target else {
                    return Err("invalid literal call target".into());
                };
                // A fresh non-source identifier binds this site to its
                // borrowed span, even across nested argument evaluation.
                let id = format!("\0literal{calls}");
                literals.insert(id.clone(), target);
                (arity, id)
            }
            _ => return Err(format!("unresolved numeric script import {binding}")),
        };
        if arity != args.len() || !arguments(args, compiler) {
            return Err(format!("expected {arity} closed numeric arguments to {binding}"));
        }
        **callee = Expr::Ident(resolved);
        calls += 1;
    }
    if calls == 0 { return Err("empty native script".into()); }
    body.push(Stmt::Return(Some(Expr::Num(0.0))));
    let function = Function::synthetic(Some(name.into()), body, strict, false);
    let chunk = bytecode::compile(&function).ok_or("script needs the JS interpreter")?;
    shared::source_lines(&chunk, 1, super::source_line(src, super::SourceKind::Script, true));
    let mut body = shared::numeric_body(&chunk, 0, true, &Default::default(), compiler)?;
    for op in body.ops.values_mut() {
        if let NumericOp::Bind { target, .. } = op {
            if let NumericTarget::Function(id) = target {
                if let Some(bound) = literals.remove(id) {
                    *target = bound;
                }
            }
        }
    }
    if !literals.is_empty() { return Err("unresolved literal call sites".into()); }
    let mut engine = crate::Engine::new();
    if !compiler.add_numeric(JsLang::of(&mut engine.interp), &[body])? {
        return Err("missing native script entry".into());
    }
    Ok(())
}
