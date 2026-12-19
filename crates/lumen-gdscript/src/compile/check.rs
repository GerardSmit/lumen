//! The analyzer: Godot's errors and warnings for the code of a script's classes. It runs once the
//! classes are declared and resolved, before any code is generated, and walks every initializer,
//! method, accessor and lambda in the order the code runs. Names and static types come from the
//! same resolution and inference as the rest of the compiler (`expr.rs`, `stmt.rs`).

use std::rc::Rc;

use lumen_vm::heap::Gc;

use super::expr::{
    binary_type, class_display_bare, class_display_q, index_type, lit_type, name_type, simple_builtin, static_var_type, super_type, ternary_type, unary_type, CallTarget, Name,
};
use super::stmt::{branch_binds, compound, iter_elem_type, local_var_type, loop_var_type};
use super::{always_returns, class_display, initializer, inline_accessors, usage, vars, CResult, Compiler, Line, LoopCtx};
use crate::ast::{self, BinOp, Expr, ExprKind, Func, Lit, Member, Pattern, Stmt, StmtKind};
use crate::class::class_ref;
use crate::obj::Obj;
use crate::ops;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

/// The register of every variable the analysis declares. Variables hold no value here; register 0
/// is what tells a constant apart.
const VAR: u8 = 1;

impl Compiler<'_> {
    /// Report the errors and warnings of the code of class `id` and its inner classes, then (when
    /// the code has no errors) the members no code uses.
    pub(super) fn analyze(&mut self, id: usize) {
        self.check_class(id);
        if self.errors.is_empty() {
            self.warn_unused_members();
        }
    }

    fn check_class(&mut self, id: usize) {
        let ast = self.classes[id].ast.clone();
        self.cur = id;
        let fields = vars(&ast, false);
        if !fields.is_empty() {
            self.check_field_init(id, &fields, false);
        }
        let statics = vars(&ast, true);
        let static_init = self.has_static_init(id);
        for m in &ast.members {
            match m {
                Member::Func(f) => self.check_method(id, f),
                Member::Var(v) => self.check_accessors(id, v),
                _ => {}
            }
        }
        if !statics.is_empty() || static_init {
            self.check_field_init(id, &statics, static_init);
        }
        for i in self.inner_classes(id) {
            self.check_class(i);
            self.cur = id;
        }
    }

    fn check_field_init(&mut self, id: usize, vars: &[&ast::VarDecl], static_init: bool) {
        let f = self.init_fn(id, vars, static_init);
        self.funcs.push(f);
        for v in vars {
            let Some(init) = initializer(v) else { continue };
            let ty = self.member_type(id, &v.name, v.is_static);
            if let Ok(t) = self.check_expr(init) {
                self.check_assign(v.line, &t, &ty, Some(init));
            }
        }
        self.funcs.pop();
    }

    fn check_method(&mut self, id: usize, f: &Rc<Func>) {
        if f.bodyless {
            return;
        }
        let name = f.name.clone().unwrap_or_else(|| "?".into());
        let (params, ret) = self.method_types(id, &name);
        let display = self.function_display(id, &name);
        let _ = self.check_body(id, f, params, ret, display, false);
    }

    fn check_accessors(&mut self, id: usize, v: &ast::VarDecl) {
        for (is_set, func) in inline_accessors(v) {
            let info = self.accessor_info(id, v, is_set);
            let display = self.accessor_display(id, v, is_set);
            let _ = self.check_body(id, &func, info.params, info.ret, display, false);
        }
    }

    /// Check the parameters and the body of a method, accessor or lambda.
    #[allow(clippy::too_many_arguments)]
    fn check_body(&mut self, id: usize, f: &Rc<Func>, params: Vec<TypeSpec>, ret: TypeSpec, display: Rc<str>, lambda: bool) -> CResult<()> {
        let st = self.body_fn(id, f, &ret, &display, lambda);
        self.funcs.push(st);
        let r = self.check_function(f, &params, &ret, lambda);
        self.funcs.pop();
        r
    }

    fn check_function(&mut self, f: &Func, params: &[TypeSpec], ret: &TypeSpec, lambda: bool) -> CResult<()> {
        for p in &f.params {
            self.check_shadow(&p.name, p.line, "parameter");
        }
        self.declare_params(f, params);
        for (i, p) in f.params.iter().enumerate() {
            let Some(d) = &p.default else { continue };
            let ty = params.get(i).cloned().unwrap_or(TypeSpec::Variant);
            let t = self.check_expr(d)?;
            self.check_assign(p.line, &t, &ty, Some(d));
        }
        self.check_block(&f.body)?;
        if !ret.is_variant() && !matches!(ret, TypeSpec::Void) && !lambda && !always_returns(&f.body) && !f.bodyless {
            self.error(f.line, "Not all code paths return a value.");
        }
        self.warn_unused_params(f, lambda);
        Ok(())
    }

    fn check_lambda(&mut self, f: &Rc<Func>) -> CResult<TypeSpec> {
        let id = self.f().class;
        let (fs, params, ret, name) = self.lambda_signature(f);
        self.check_body(id, &fs, params, ret, name, true)?;
        Ok(TypeSpec::Builtin(vt::CALLABLE))
    }

    // ---- statements ------------------------------------------------------------------------------

    fn check_block(&mut self, body: &[Stmt]) -> CResult<()> {
        self.open_scope();
        let mut ok = true;
        let mut returned = false;
        for s in body {
            if returned {
                if !matches!(s.kind, StmtKind::Pass) {
                    let n = self.short_name();
                    self.warn(s.line, "UNREACHABLE_CODE", format!("Unreachable code (statement after return) in function \"{n}()\"."));
                }
                returned = false;
            }
            if self.check_stmt(s).is_err() {
                ok = false;
            }
            if matches!(s.kind, StmtKind::Return(_)) {
                returned = true;
            }
        }
        self.check_scope_end();
        if ok {
            Ok(())
        } else {
            Err(())
        }
    }

    /// End the innermost scope, reporting its locals that nothing used.
    fn check_scope_end(&mut self) {
        for l in self.end_scope() {
            if l.used || l.name.starts_with('_') || l.line == 0 || self.f().is_lambda {
                continue;
            }
            if l.is_const || l.constant.is_some() {
                self.warn(l.line, "UNUSED_LOCAL_CONSTANT", format!("The local constant \"{}\" is declared but never used in the block. If this is intended, prefix it with an underscore: \"_{}\".", l.name, l.name));
            } else if l.reg != 0 {
                self.warn(l.line, "UNUSED_VARIABLE", format!("The local variable \"{}\" is declared but never used in the block. If this is intended, prefix it with an underscore: \"_{}\".", l.name, l.name));
            }
        }
    }

    fn check_stmt(&mut self, s: &Stmt) -> CResult<()> {
        match &s.kind {
            StmtKind::Pass | StmtKind::Breakpoint => Ok(()),
            StmtKind::Expr(e) => self.check_expr_stmt(e, s.line),
            StmtKind::Var(v) => self.check_var(v),
            StmtKind::Const(c) => {
                let Some((v, ty)) = self.local_constant(c) else {
                    self.error(c.line, format!("Assigned value for constant \"{}\" isn't a constant expression.", c.name));
                    return Err(());
                };
                self.check_shadow(&c.name, c.line, "constant");
                self.push_constant(c, v, ty);
                Ok(())
            }
            StmtKind::Assign { target, op, value } => self.check_assignment(target, *op, value, s.line),
            StmtKind::If { cond, then, elifs, other } => {
                self.check_expr(cond)?;
                let mut res = self.check_block(then);
                for (c, b) in elifs {
                    self.check_expr(c)?;
                    if self.check_block(b).is_err() {
                        res = Err(());
                    }
                }
                if let Some(o) = other {
                    if self.check_block(o).is_err() {
                        res = Err(());
                    }
                }
                res
            }
            StmtKind::While { cond, body } => {
                self.check_expr(cond)?;
                self.f().loops.push(LoopCtx::default());
                let r = self.check_block(body);
                self.f().loops.pop();
                r
            }
            StmtKind::For { var, ty, iter, body } => self.check_for(var, ty.as_ref(), iter, body, s.line),
            StmtKind::Match { subject, branches } => self.check_match(subject, branches),
            StmtKind::Return(e) => self.check_return(e.as_ref(), s.line),
            StmtKind::Break | StmtKind::Continue => {
                if self.f().loops.is_empty() {
                    let what = if matches!(s.kind, StmtKind::Break) { "break" } else { "continue" };
                    self.error(s.line, format!("Cannot use \"{what}\" outside of a loop."));
                    return Err(());
                }
                Ok(())
            }
            StmtKind::Assert { cond, msg } => {
                if let Some(v) = self.const_eval(cond, false) {
                    if ops::truthy(&v) {
                        self.warn(s.line, "ASSERT_ALWAYS_TRUE", "Assert statement is redundant because the expression is always true.".into());
                    } else if !matches!(cond.kind, ExprKind::Lit(Lit::Bool(_))) {
                        self.warn(s.line, "ASSERT_ALWAYS_FALSE", "Assert statement will raise an error because the expression is always false.".into());
                    }
                }
                self.check_expr(cond)?;
                if let Some(m) = msg {
                    self.check_expr(m)?;
                }
                Ok(())
            }
        }
    }

    fn check_return(&mut self, e: Option<&Expr>, line: Line) -> CResult<()> {
        let ret = self.f().ret.clone();
        let void = matches!(ret, TypeSpec::Void);
        let Some(e) = e else {
            if !void && !ret.is_variant() && !self.f().is_lambda {
                self.error(line, "Not all code paths return a value.");
            }
            return Ok(());
        };
        if void {
            let t = self.peek_type(e);
            if !matches!(t, TypeSpec::Void) {
                let callee = match &e.kind {
                    ExprKind::Call { callee, .. } => match &callee.kind {
                        ExprKind::Ident(n) => Some(n.clone()),
                        ExprKind::Attr { name, .. } => Some(name.clone()),
                        _ => None,
                    },
                    _ => None,
                };
                match callee {
                    Some(c) if t.is_variant() => {
                        let me = self.short_name();
                        self.warn(line, "UNSAFE_VOID_RETURN", format!("The method \"{me}()\" returns \"void\" but it's trying to return a call to \"{c}()\" that can't be ensured to also be \"void\"."));
                        self.check_expr(e)?;
                        return Ok(());
                    }
                    _ => {
                        self.error(line, "A void function cannot return a value.");
                        return Err(());
                    }
                }
            }
        }
        let t = self.check_expr(e)?;
        if !ret.is_variant() && !void {
            if let (Some(a), Some(b)) = (simple_builtin(&t), simple_builtin(&ret)) {
                if a != b && !ops::can_convert_strict(a, b) {
                    self.error(line, format!("Cannot return value of type \"{}\" because the function return type is \"{}\".", t.name(), ret.name()));
                    return Err(());
                }
            }
        }
        Ok(())
    }

    fn check_expr_stmt(&mut self, e: &Expr, line: Line) -> CResult<()> {
        match &e.kind {
            ExprKind::Call { .. } | ExprKind::Await(_) | ExprKind::Super { args: Some(_), .. } => {
                let t = self.check_expr(e)?;
                if let ExprKind::Call { callee, .. } = &e.kind {
                    if let ExprKind::Ident(n) = &callee.kind {
                        let own = self.f().class;
                        // SAFETY: classes are not mutably borrowed while compiling.
                        let script = unsafe { class_ref(&self.classes[own].obj) }.methods.get(n.as_ref()).is_some_and(|m| m.script);
                        if script && !t.is_variant() && !matches!(t, TypeSpec::Void) {
                            self.warn(line, "RETURN_VALUE_DISCARDED", format!("The function \"{n}()\" returns a value that will be discarded if not used."));
                        }
                    }
                }
                Ok(())
            }
            ExprKind::Assign { target, op, value } => self.check_assignment(target, *op, value, line),
            ExprKind::Lambda(f) if f.name.is_some() => {
                self.warn(line, "STANDALONE_EXPRESSION", "Standalone expression (the line may have no effect).".into());
                self.check_expr(e)?;
                Ok(())
            }
            ExprKind::Ternary { .. } => {
                self.warn(line, "STANDALONE_TERNARY", "Standalone ternary operator (the return value is being discarded).".into());
                self.check_expr(e)?;
                Ok(())
            }
            _ => {
                if !matches!(e.kind, ExprKind::GetNode { .. } | ExprKind::Lambda(_)) {
                    self.warn(line, "STANDALONE_EXPRESSION", "Standalone expression (the line may have no effect).".into());
                }
                self.check_expr(e)?;
                Ok(())
            }
        }
    }

    fn check_var(&mut self, v: &ast::VarDecl) -> CResult<()> {
        let declared = match &v.ty {
            Some(t) => Some(self.resolve_type(t, self.cur).ok_or(())?),
            None => None,
        };
        self.check_shadow(&v.name, v.line, "variable");
        self.declare_local(&v.name, VAR, v.line);
        let mut value = None;
        if let Some(e) = &v.value {
            let t = self.check_expr(e)?;
            if v.infer {
                if matches!(t, TypeSpec::Nil) || (t.is_variant() && self.is_untyped_expr(e)) {
                    self.error(v.line, format!("Cannot infer the type of \"{}\" variable because the value doesn't have a set type.", v.name));
                    return Err(());
                }
                if matches!(t, TypeSpec::Void) {
                    self.check_assign(v.line, &t, &types::INT, Some(e));
                    return Err(());
                }
            } else if let Some(d) = &declared {
                self.check_assign(v.line, &t, d, Some(e));
            } else if matches!(t, TypeSpec::Void) {
                self.check_assign(v.line, &t, &types::INT, Some(e));
                return Err(());
            }
            value = Some(t);
        }
        self.define_local(local_var_type(v, declared, value));
        Ok(())
    }

    /// Whether an initializer has no static type because it reads an untyped variable or calls a
    /// method of the class without a declared result.
    fn is_untyped_expr(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Ident(n) => match self.resolve_name(n, e.line) {
                Some(Name::Local(t)) | Some(Name::Field(t)) | Some(Name::Static(t)) => t.is_variant(),
                _ => false,
            },
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Ident(n) => {
                    let own = self.f().class;
                    // SAFETY: as above.
                    unsafe { class_ref(&self.classes[own].obj) }.methods.get(n.as_ref()).is_some_and(|m| m.ret.is_variant() && m.script)
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn check_assignment(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, line: Line) -> CResult<()> {
        const CONSTANT: &str = "Cannot assign a new value to a constant.";
        match &target.kind {
            ExprKind::Ident(n) => {
                let Some(name) = self.resolve_name(n, line) else {
                    self.error(line, format!("Identifier \"{n}\" not declared in the current scope."));
                    return Err(());
                };
                match name {
                    Name::Local(ty) | Name::Static(ty) => {
                        let t = self.check_rhs(target, op, value, false, line)?;
                        if op.is_none() {
                            self.check_assign(line, &t, &ty, Some(value));
                        }
                        Ok(())
                    }
                    Name::Field(ty) => {
                        if self.f().is_static {
                            self.error(line, format!("Cannot access non-static member \"{n}\" from a static function."));
                            return Err(());
                        }
                        let t = self.check_rhs(target, op, value, false, line)?;
                        if op.is_none() {
                            self.check_assign(line, &t, &ty, Some(value));
                        }
                        Ok(())
                    }
                    Name::Upval(..) => {
                        self.warn(line, "CONFUSABLE_CAPTURE_REASSIGNMENT", format!("Reassigning lambda capture does not modify the outer local variable \"{n}\"."));
                        self.check_rhs(target, op, value, false, line)?;
                        Ok(())
                    }
                    Name::NativeMember => {
                        self.check_rhs(target, op, value, false, line)?;
                        Ok(())
                    }
                    Name::Const(..) | Name::Method | Name::Signal | Name::Global(_) => {
                        self.error(line, CONSTANT);
                        Err(())
                    }
                }
            }
            ExprKind::SelfRef => {
                self.error(line, CONSTANT);
                Err(())
            }
            ExprKind::Attr { e: obj, name } => {
                if let Some(c) = self.static_class(obj) {
                    // SAFETY: as above.
                    if unsafe { class_ref(&c) }.constant(name).is_some() {
                        self.error(line, CONSTANT);
                        return Err(());
                    }
                }
                if self.const_eval(obj, false).is_some_and(|v| matches!(v, Value::Dict(_) | Value::Array(_))) {
                    self.error(line, CONSTANT);
                    return Err(());
                }
                let tb = self.check_expr(obj)?;
                let t = self.check_rhs(target, op, value, op.is_some(), line)?;
                let mt = self.member_type_of(&tb, name);
                if op.is_none() {
                    self.check_assign(line, &t, &mt, Some(value));
                }
                if !self.is_reference_type(&tb) {
                    self.check_write_back(obj, line)?;
                }
                Ok(())
            }
            ExprKind::Index { e: obj, idx } => {
                if self.const_eval(obj, false).is_some_and(|v| matches!(v, Value::Dict(_) | Value::Array(_))) && self.is_const_name(obj) {
                    self.error(line, CONSTANT);
                    return Err(());
                }
                let tb = self.check_expr(obj)?;
                self.check_expr(idx)?;
                self.check_rhs(target, op, value, op.is_some(), line)?;
                if !self.is_reference_type(&tb) {
                    self.check_write_back(obj, line)?;
                }
                Ok(())
            }
            ExprKind::Call { .. } => {
                self.error(line, "Cannot assign to a function call.");
                Err(())
            }
            _ => {
                self.error(line, "Assignment is not allowed inside an expression.");
                Err(())
            }
        }
    }

    /// The new value of `target op= value` (or `value`). `read`: the target's current value was
    /// read before (a member of another value), and only `value` is an expression of its own.
    fn check_rhs(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, read: bool, line: Line) -> CResult<TypeSpec> {
        match op {
            None => self.check_expr(value),
            Some(_) if read => {
                self.check_expr(value)?;
                Ok(TypeSpec::Variant)
            }
            Some(op) => {
                let combined = compound(target, op, value, line);
                self.assign_op = true;
                let r = self.check_expr(&combined);
                self.assign_op = false;
                r
            }
        }
    }

    /// The expressions a changed copy of a value is stored back through (see `write_back`).
    fn check_write_back(&mut self, e: &Expr, line: Line) -> CResult<()> {
        match &e.kind {
            ExprKind::Ident(n) => {
                self.resolve_name(n, line);
                Ok(())
            }
            ExprKind::Attr { e: obj, .. } => {
                let tb = self.check_expr(obj)?;
                if self.is_reference_type(&tb) {
                    Ok(())
                } else {
                    self.check_write_back(obj, line)
                }
            }
            ExprKind::Index { e: obj, idx } => {
                let tb = self.check_expr(obj)?;
                self.check_expr(idx)?;
                if self.is_reference_type(&tb) {
                    Ok(())
                } else {
                    self.check_write_back(obj, line)
                }
            }
            _ => Ok(()),
        }
    }

    fn is_const_name(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Ident(n) => matches!(self.resolve_name(n, e.line), Some(Name::Const(..))),
            ExprKind::Attr { .. } => true,
            _ => false,
        }
    }

    fn check_for(&mut self, var: &Rc<str>, ty: Option<&ast::TypeRef>, iter: &Expr, body: &[Stmt], line: Line) -> CResult<()> {
        let vty = match ty {
            Some(t) => self.resolve_type(t, self.cur).ok_or(())?,
            None => TypeSpec::Variant,
        };
        if let Some(args) = self.range_loop(iter) {
            return self.check_for_range(var, &vty, args, body, line);
        }
        let it_t = self.peek_type(iter);
        if matches!(it_t, TypeSpec::Builtin(vt::BOOL) | TypeSpec::Nil) {
            self.error(iter.line, format!("Unable to iterate on value of type \"{}\".", it_t.name()));
            return Err(());
        }
        if let (TypeSpec::Array(e), false) = (&it_t, vty.is_variant()) {
            if !types::assignable(e, &vty) && !types::assignable(&vty, e) {
                self.error(line, format!("Unable to iterate on value of type \"{}\" with variable of type \"{}\".", it_t.name(), vty.name()));
                return Err(());
            }
        }
        if let (ExprKind::Array(items), false) = (&iter.kind, vty.is_variant()) {
            for it in items {
                let t = self.peek_type(it);
                if let (Some(a), Some(b)) = (simple_builtin(&t), simple_builtin(&vty)) {
                    if a != b && !ops::can_convert_strict(a, b) {
                        self.error(it.line, format!("Cannot include a value of type \"{}\" as \"{}\".", t.name(), vty.name()));
                        return Err(());
                    }
                }
            }
        }
        self.open_scope();
        self.check_expr(iter)?;
        let var_t = loop_var_type(&vty, iter_elem_type(&it_t));
        self.check_loop(var, var_t, body, line)
    }

    fn check_for_range(&mut self, var: &Rc<str>, vty: &TypeSpec, args: &[Expr], body: &[Stmt], line: Line) -> CResult<()> {
        self.open_scope();
        for x in args {
            let t = self.check_expr(x)?;
            if !t.is_variant() && !t.is_numeric() && !matches!(t, TypeSpec::Builtin(vt::BOOL)) {
                self.error(x.line, format!("Invalid argument for \"range()\" call. Argument should be int or float but \"{}\" was given.", t.name()));
            }
        }
        if !vty.is_variant() && !vty.is_numeric() {
            self.error(line, format!("Unable to iterate on value of type \"int\" with variable of type \"{}\".", vty.name()));
        }
        self.check_loop(var, loop_var_type(vty, types::INT), body, line)
    }

    /// The loop variable and the body of a `for` loop, in the scope the loop opened.
    fn check_loop(&mut self, var: &Rc<str>, ty: TypeSpec, body: &[Stmt], line: Line) -> CResult<()> {
        self.check_shadow(var, line, "variable");
        self.new_local(var.clone(), VAR, ty, line);
        if let Some(l) = self.f().locals.last_mut() {
            l.used = true;
        }
        self.f().loops.push(LoopCtx::default());
        let r = self.check_block(body);
        self.f().loops.pop();
        self.check_scope_end();
        r
    }

    fn check_match(&mut self, subject: &Expr, branches: &[ast::MatchBranch]) -> CResult<()> {
        self.check_expr(subject)?;
        let mut res = Ok(());
        let mut wildcard_seen = false;
        for br in branches {
            if wildcard_seen {
                self.warn(br.line, "UNREACHABLE_PATTERN", "Unreachable pattern (pattern after wildcard or bind).".into());
            }
            self.open_scope();
            for (name, l) in branch_binds(br) {
                self.new_local(name, VAR, TypeSpec::Variant, l);
            }
            for p in &br.patterns {
                if matches!(p, Pattern::Wildcard | Pattern::Bind(..)) && br.guard.is_none() {
                    wildcard_seen = true;
                }
                if self.check_pattern(p).is_err() {
                    res = Err(());
                }
            }
            if let Some(g) = &br.guard {
                self.check_expr(g)?;
            }
            if self.check_block(&br.body).is_err() {
                res = Err(());
            }
            self.check_scope_end();
        }
        res
    }

    fn check_pattern(&mut self, p: &Pattern) -> CResult<()> {
        match p {
            Pattern::Wildcard | Pattern::Bind(..) => Ok(()),
            Pattern::Lit(e) | Pattern::Expr(e) => {
                if let Pattern::Expr(x) = p {
                    if !matches!(x.kind, ExprKind::Ident(_) | ExprKind::Attr { .. }) && self.const_eval(x, false).is_none() {
                        self.error(x.line, "Expression in match pattern must be a constant expression, an identifier, or an attribute access (\"A.B\").");
                        return Err(());
                    }
                }
                self.check_expr(e)?;
                Ok(())
            }
            Pattern::Array(items, _) => {
                for it in items.iter().filter(|it| !matches!(it, Pattern::Wildcard)) {
                    self.check_pattern(it)?;
                }
                Ok(())
            }
            Pattern::Dict(items, _) => {
                for (k, vp) in items {
                    self.check_expr(k)?;
                    if let Some(vp) = vp.as_ref().filter(|vp| !matches!(vp, Pattern::Wildcard)) {
                        self.check_pattern(vp)?;
                    }
                }
                Ok(())
            }
        }
    }

    // ---- expressions -----------------------------------------------------------------------------

    /// Check `e` and return its static type.
    fn check_expr(&mut self, e: &Expr) -> CResult<TypeSpec> {
        match &e.kind {
            ExprKind::Lit(l) => Ok(lit_type(l)),
            ExprKind::Ident(n) => self.check_ident(n, e.line),
            ExprKind::SelfRef => {
                if self.f().is_static {
                    self.error(e.line, "Cannot use \"self\" inside a static function.");
                    return Err(());
                }
                Ok(self.self_type())
            }
            ExprKind::Array(items) => {
                self.check_values(&items.iter().collect::<Vec<_>>())?;
                Ok(TypeSpec::Builtin(vt::ARRAY))
            }
            ExprKind::Dict(items) => {
                let mut seen: Vec<(Value, Line)> = Vec::new();
                for (k, _) in items {
                    let Some(kv) = self.const_eval(k, false) else { continue };
                    if let Some((_, l)) = seen.iter().find(|(x, _)| ops::key_eq(x, &kv)) {
                        let s = ops::stringify(self.rt, &kv);
                        self.error(k.line, format!("Key \"{s}\" was already used in this dictionary (at line {l})."));
                    } else {
                        seen.push((kv, k.line));
                    }
                }
                self.check_values(&items.iter().flat_map(|(k, v)| [k, v]).collect::<Vec<_>>())?;
                Ok(TypeSpec::Builtin(vt::DICTIONARY))
            }
            ExprKind::Unary(op, a) => {
                if let Some(v) = self.const_eval(e, false) {
                    self.warn_folded_int_div(a);
                    return Ok(self.static_type_of_value(&v));
                }
                let t = self.check_expr(a)?;
                Ok(unary_type(*op, &t))
            }
            ExprKind::Binary(op, a, b) => self.check_binary(*op, a, b, e),
            ExprKind::Ternary { cond, then, other } => {
                self.check_expr(cond)?;
                let t1 = self.check_expr(then)?;
                let t2 = self.check_expr(other)?;
                if t1 != t2 && !t1.is_variant() && !t2.is_variant() && !matches!(t1, TypeSpec::Nil) && !matches!(t2, TypeSpec::Nil) && !(t1.is_numeric() && t2.is_numeric()) {
                    self.warn(e.line, "INCOMPATIBLE_TERNARY", "Values of the ternary operator are not mutually compatible.".into());
                }
                Ok(ternary_type(t1, t2))
            }
            ExprKind::Is { e: x, ty, .. } => {
                self.check_expr(x)?;
                self.resolve_type(ty, self.cur).ok_or(())?;
                Ok(types::BOOL)
            }
            ExprKind::As { e: x, ty } => {
                let tx = self.check_expr(x)?;
                let t = self.resolve_type(ty, self.cur).ok_or(())?;
                if let (Some(a), Some(b)) = (tx.builtin_id(), t.builtin_id()) {
                    if !tx.is_variant() && a != b && a != vt::OBJECT && b != vt::OBJECT && !ops::can_convert_strict(a, b) && !(a == vt::INT && matches!(t, TypeSpec::Enum(_))) {
                        self.error(e.line, format!("Invalid cast. Cannot convert from \"{}\" to \"{}\".", tx.name(), t.name()));
                    }
                }
                if tx.is_variant() {
                    self.warn(e.line, "UNSAFE_CAST", format!("Casting \"Variant\" to \"{}\" is unsafe.", t.name()));
                }
                Ok(t)
            }
            ExprKind::Call { callee, args } => match &callee.kind {
                ExprKind::Ident(n) => self.check_call_name(n, args, e.line),
                ExprKind::Attr { e: obj, name } => self.check_call_attr(obj, name, args, e.line),
                _ => {
                    self.error(e.line, "Cannot call an expression; use \".call()\".");
                    Err(())
                }
            },
            ExprKind::Attr { e: obj, name } => self.check_attr(e, obj, name),
            ExprKind::Index { e: obj, idx } => {
                if let Some(v) = self.const_eval(e, false) {
                    return Ok(self.static_type_of_value(&v));
                }
                let to = self.check_expr(obj)?;
                let ti = self.check_expr(idx)?;
                if matches!(to, TypeSpec::Builtin(vt::ARRAY) | TypeSpec::Array(_)) && matches!(ti, TypeSpec::Builtin(vt::BOOL) | TypeSpec::Builtin(vt::STRING)) {
                    self.error(idx.line, format!("Invalid index type \"{}\" for a base of type \"{}\".", ti.name(), to.name()));
                }
                Ok(index_type(&to))
            }
            ExprKind::Super { name, args } => self.check_super(name.as_deref(), args.as_deref(), e.line),
            ExprKind::Await(x) => {
                let t = self.check_expr(x)?;
                if !self.is_coroutine_call(x) && !matches!(t, TypeSpec::Builtin(vt::SIGNAL) | TypeSpec::Variant) {
                    self.warn(e.line, "REDUNDANT_AWAIT", "\"await\" keyword is unnecessary because the expression isn't a coroutine nor a signal.".into());
                }
                Ok(TypeSpec::Variant)
            }
            ExprKind::Preload(p) => {
                let ExprKind::Lit(Lit::Str(path)) = &p.kind else {
                    self.error(e.line, "Preloaded path must be a constant string.");
                    return Err(());
                };
                let full = self.resolve_rel_path(path);
                let v = self.load_dependency(&full, e.line).ok_or(())?;
                Ok(self.static_type_of_value(&v))
            }
            ExprKind::GetNode { unique, .. } => {
                if self.f().is_static {
                    let what = if *unique { "%" } else { "$" };
                    self.error(e.line, format!("Cannot use shorthand \"get_node()\" notation (\"{what}\") in a static function."));
                    return Err(());
                }
                Ok(TypeSpec::Variant)
            }
            ExprKind::Lambda(f) => self.check_lambda(f),
            ExprKind::Assign { .. } => {
                self.error(e.line, "Assignment is not allowed inside an expression.");
                Err(())
            }
        }
    }

    /// Check the operands of one operation, in the order they are evaluated.
    fn check_values(&mut self, items: &[&Expr]) -> CResult<Vec<TypeSpec>> {
        let mut ts = vec![TypeSpec::Variant; items.len()];
        for i in self.operand_order(items) {
            ts[i] = self.check_expr(items[i])?;
        }
        Ok(ts)
    }

    fn check_args(&mut self, args: &[Expr]) -> CResult<Vec<TypeSpec>> {
        self.check_values(&args.iter().collect::<Vec<_>>())
    }

    fn check_ident(&mut self, n: &str, line: Line) -> CResult<TypeSpec> {
        let Some(name) = self.resolve_name(n, line) else {
            self.error(line, format!("Identifier \"{n}\" not declared in the current scope."));
            return Err(());
        };
        if matches!(name, Name::Field(..)) {
            if self.f().is_static {
                self.error(line, format!("Cannot access non-static member \"{n}\" from a static function."));
                return Err(());
            }
            if self.f().static_init {
                self.error(line, format!("Cannot access non-static member \"{n}\" from a static variable initializer."));
                return Err(());
            }
        }
        Ok(name_type(&name))
    }

    fn check_binary(&mut self, op: BinOp, a: &Expr, b: &Expr, whole: &Expr) -> CResult<TypeSpec> {
        let line = whole.line;
        if matches!(op, BinOp::And | BinOp::Or) {
            self.check_expr(a)?;
            self.check_expr(b)?;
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
            return Ok(self.static_type_of_value(&v));
        }
        let scalar = |v: Option<Value>| v.is_some_and(|v| !matches!(v, Value::Array(_) | Value::Dict(_)));
        let constant = scalar(self.const_eval(a, false)) && scalar(self.const_eval(b, false));
        let assign = std::mem::take(&mut self.assign_op);
        let late = self.late_left(a, b);
        let mut ta = if late { ta0 } else { self.check_expr(a)? };
        let tb = match self.constant_right(op, &ta, b) {
            Some(v) => self.static_type_of_value(&v),
            None => self.check_expr(b)?,
        };
        if late {
            ta = self.check_expr(a)?;
        }
        self.check_operands(op, &ta, &tb, line, constant, assign);
        Ok(binary_type(op, &ta, &tb))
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

    fn check_call_name(&mut self, n: &str, args: &[Expr], line: Line) -> CResult<TypeSpec> {
        let target = self.call_target(n, args);
        let ts = match &target {
            CallTarget::Enum => return self.check_expr(&args[0]),
            CallTarget::Own(method) => {
                if let Some(m) = method {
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
                let ts = self.check_args(args)?;
                if let Some(m) = method {
                    self.check_arg_types(&m.params, &ts, args);
                }
                ts
            }
            CallTarget::Outer(..) | CallTarget::Class => self.check_args(args)?,
            CallTarget::ObjectConstructor => {
                self.error(line, "Invalid constructor \"Object()\", use \"Object.new()\" instead.");
                return Err(());
            }
            CallTarget::Folded => {
                for a in args {
                    self.warn_folded_int_div(a);
                }
                Vec::new()
            }
            CallTarget::Convert(_) => {
                self.check_expr(&args[0])?;
                Vec::new()
            }
            CallTarget::Utility(info) => {
                if let Some((min, max, _)) = info {
                    if args.len() < *min {
                        self.error(line, format!("Too few arguments for \"{n}()\" call. Expected at least {min} but received {}.", args.len()));
                        return Err(());
                    }
                    if let Some(max) = max {
                        if args.len() > *max {
                            self.error(line, format!("Too many arguments for \"{n}()\" call. Expected at most {max} but received {}.", args.len()));
                            return Err(());
                        }
                    }
                }
                if n == "range" {
                    for a in args {
                        let t = self.peek_type(a);
                        if !t.is_variant() && !t.is_numeric() && !matches!(t, TypeSpec::Builtin(vt::BOOL)) {
                            self.error(a.line, format!("Invalid argument for \"range()\" call. Argument {} should be int or float but \"{}\" was given.", 1, t.name()));
                        }
                    }
                }
                self.check_args(args)?
            }
            CallTarget::Missing => {
                self.error(line, format!("Function \"{n}()\" not found in base self."));
                return Err(());
            }
        };
        Ok(self.call_type(n, &target, args, &ts))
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

    fn check_call_attr(&mut self, obj: &Expr, name: &str, args: &[Expr], line: Line) -> CResult<TypeSpec> {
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
                if !m.is_static && k.is_script && !self.is_own_or_base(c) {
                    self.error(line, format!("Cannot call non-static function \"{name}()\" on the class \"{}\" directly. Make an instance instead.", k.name));
                    return Err(());
                }
                self.check_arg_count(name, m.required as usize, m.params.len(), m.rest, args.len(), line);
            } else if k.is_script && !k.natives.contains_key(name) && !crate::builtins::class_static_exists(self.rt, c, name) {
                self.error(line, format!("Static function \"{name}()\" not found in base \"{}\".", class_display_bare(c)));
                return Err(());
            }
        }
        let to = self.check_expr(obj)?;
        self.check_args(args)?;
        Ok(self.call_attr_type(&to, name, cls))
    }

    /// Whether class `c` is the running function's class or one of its bases, in an instance method.
    fn is_own_or_base(&mut self, c: &Gc<Obj>) -> bool {
        let own = self.f().class;
        let o = self.classes[own].obj.clone();
        types::class_inherits(&o, c) && !self.f().is_static
    }

    fn is_coroutine_call(&mut self, x: &Expr) -> bool {
        match &x.kind {
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Ident(n) => {
                    let c = self.f().class;
                    // SAFETY: as above.
                    unsafe { class_ref(&self.classes[c].obj) }.methods.get(n.as_ref()).is_some_and(|m| m.is_coroutine)
                }
                _ => true,
            },
            _ => false,
        }
    }

    fn check_super(&mut self, name: Option<&str>, args: Option<&[Expr]>, line: Line) -> CResult<TypeSpec> {
        let (method, base) = self.super_method(name);
        let exists = base.as_ref().is_some_and(|b| {
            // SAFETY: as above.
            let k = unsafe { class_ref(b) };
            k.methods.contains_key(method.as_str()) || k.natives.contains_key(method.as_str())
        });
        if !exists {
            if method == "_init" {
                self.error(line, "Cannot call the parent class' virtual function \"_init()\" because it hasn't been defined.");
            } else {
                self.error(line, format!("Function \"{method}()\" not found in base {}.", base.as_ref().map_or("?".into(), class_display_bare)));
            }
            return Err(());
        }
        if let Some(args) = args {
            self.check_args(args)?;
        }
        Ok(super_type(base.as_ref(), &method, args.is_some()))
    }

    fn check_attr(&mut self, e: &Expr, obj: &Expr, name: &str) -> CResult<TypeSpec> {
        if let Some(v) = self.const_eval(e, false) {
            self.warn_folded_int_div(obj);
            return Ok(self.const_attr_type(obj, &v));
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
                self.error(e.line, format!("Cannot find member \"{name}\" in base \"{}\".", class_display_bare(&c)));
                return Err(());
            }
            if let Some(t) = static_var_type(&c, name) {
                return Ok(t);
            }
        }
        let t = self.check_expr(obj)?;
        Ok(self.member_type_of(&t, name))
    }

    // ---- shared checks ---------------------------------------------------------------------------

    /// Analyzer checks for assigning a value of static type `from` to `to`.
    fn check_assign(&mut self, line: Line, from: &TypeSpec, to: &TypeSpec, e: Option<&Expr>) {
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
        if let (TypeSpec::Builtin(vt::INT), TypeSpec::Enum(_)) = (from, to) {
            if e.is_some_and(|e| !matches!(e.kind, ExprKind::Lit(_))) {
                self.warn(line, "INT_AS_ENUM_WITHOUT_CAST", "Integer used when an enum value is expected. If this is intended, cast the integer to the enum type using the \"as\" keyword.".to_string());
            }
        }
    }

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

    /// Warn when a local named `name` hides a member of the class, of a base class, or a global.
    fn check_shadow(&mut self, name: &str, line: Line, what: &str) {
        let cur = self.cur;
        if self.classes[cur].declared.contains_key(name) && (what == "parameter" || !self.f().is_lambda) {
            let kind = self.member_kind(cur, name);
            let mline = self.classes[cur].declared[name];
            self.warn(
                line,
                "SHADOWED_VARIABLE",
                format!("The local {} \"{}\" is shadowing an already-declared {} at line {} in the current class.", what_word(what), name, kind, mline),
            );
            return;
        }
        // SAFETY: as above.
        let base = unsafe { class_ref(&self.classes[cur].obj) }.base.clone();
        if let Some(b) = base {
            // SAFETY: as above.
            let k = unsafe { class_ref(&b) };
            if k.is_script && (k.field_map.contains_key(name) || k.methods.get(name).is_some_and(|m| m.script)) {
                let kind = if k.field_map.contains_key(name) { "variable" } else { "method" };
                self.warn(
                    line,
                    "SHADOWED_VARIABLE_BASE_CLASS",
                    format!("The local {} \"{}\" is shadowing an already-declared {} in the base class \"{}\".", what_word(what), name, kind, class_display(&b)),
                );
            } else if (!k.is_script || k.native.as_ref() != "RefCounted") && k.natives.contains_key(name) {
                self.warn(
                    line,
                    "SHADOWED_VARIABLE_BASE_CLASS",
                    format!("The local {} \"{}\" is shadowing an already-declared method in the base class \"{}\".", what_word(what), name, k.native),
                );
            }
        }
        if crate::builtins::is_global_name(self.rt, name) {
            let kind = crate::builtins::global_kind(self.rt, name);
            self.warn(line, "SHADOWED_GLOBAL_IDENTIFIER", format!("The {} \"{}\" has the same name as a {}.", what_word(what), name, kind));
        }
    }

    fn member_kind(&self, id: usize, name: &str) -> &'static str {
        for m in &self.classes[id].ast.members {
            match m {
                Member::Var(v) if &*v.name == name => return "variable",
                Member::Const(c) if &*c.name == name => return "constant",
                Member::Func(f) if f.name.as_deref() == Some(name) => return "function",
                Member::Signal(s) if &*s.name == name => return "signal",
                Member::Enum(e) if e.name.as_deref() == Some(name) => return "enum",
                Member::Enum(e) if e.values.iter().any(|v| &*v.0 == name) => return "enum member",
                Member::Class(c) if c.name.as_deref() == Some(name) => return "class",
                _ => {}
            }
        }
        "variable"
    }

    fn warn_unused_params(&mut self, f: &Func, lambda: bool) {
        if f.bodyless {
            return;
        }
        let fname = if lambda { f.name.as_deref().unwrap_or("<anonymous lambda>") } else { f.name.as_deref().unwrap_or("") }.to_string();
        let unused: Vec<(Rc<str>, Line)> = f
            .params
            .iter()
            .filter(|p| !p.name.starts_with('_'))
            .filter(|p| self.f().locals.iter().any(|l| l.name == p.name && l.line == p.line && !l.used))
            .map(|p| (p.name.clone(), p.line))
            .collect();
        for (n, line) in unused {
            self.warn(line, "UNUSED_PARAMETER", format!("The parameter \"{n}\" is never used in the function \"{fname}()\". If this is intended, prefix it with an underscore: \"_{n}\"."));
        }
    }

    fn warn_unused_members(&mut self) {
        for i in 0..self.classes.len() {
            let ast = self.classes[i].ast.clone();
            let used = usage::names_used(&ast);
            for m in &ast.members {
                match m {
                    Member::Var(v) if v.name.starts_with('_') && !used.contains(&v.name) => {
                        self.warn(v.line, "UNUSED_PRIVATE_CLASS_VARIABLE", format!("The class variable \"{}\" is declared but never used in the class.", v.name));
                    }
                    Member::Signal(s) if !used.contains(&s.name) => {
                        self.warn(s.line, "UNUSED_SIGNAL", format!("The signal \"{}\" is declared but never explicitly used in the class.", s.name));
                    }
                    _ => {}
                }
            }
        }
    }
}

fn what_word(w: &str) -> &str {
    if w == "parameter" {
        "function parameter"
    } else {
        w
    }
}
