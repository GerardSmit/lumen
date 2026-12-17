//! Statements.

use std::rc::Rc;

use lumen_vm::bytecode::{Label, Op};

use super::expr::{simple_builtin, Name};
use super::{CResult, Compiler, Line, Local, LoopCtx};
use crate::ast::{self, BinOp, Expr, ExprKind, Lit, Pattern, Stmt, StmtKind};
use crate::lang::ext;
use crate::ops;
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

impl Compiler<'_> {
    pub(super) fn block(&mut self, body: &[Stmt]) -> CResult<()> {
        self.open_scope();
        let base = self.f().top;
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
            if self.stmt(s).is_err() {
                ok = false;
            }
            let live = self.live_top().max(base);
            self.f().top = live;
            if matches!(s.kind, StmtKind::Return(_)) {
                returned = true;
            }
        }
        self.close_scope();
        if ok {
            Ok(())
        } else {
            Err(())
        }
    }

    pub(super) fn short_name(&mut self) -> String {
        let n = self.f().name.clone();
        n.rsplit('.').next().unwrap_or(&n).to_string()
    }

    /// The first register above every live local.
    fn live_top(&mut self) -> u8 {
        let f = self.f();
        let base = f.locals.iter().map(|l| l.reg + 1).max().unwrap_or(0);
        base.max(f.nparams).max(f.pinned)
    }

    pub(super) fn open_scope(&mut self) {
        let n = self.f().locals.len();
        self.f().scopes.push(n);
    }

    pub(super) fn close_scope(&mut self) {
        let f = self.f();
        let n = f.scopes.pop().unwrap_or(0);
        let gone: Vec<Local> = f.locals.drain(n..).collect();
        for l in gone {
            if l.used || l.name.starts_with('_') || l.line == 0 || self.f().is_lambda {
                continue;
            }
            if l.is_const || l.constant.is_some() {
                self.warn(l.line, "UNUSED_LOCAL_CONSTANT", format!("The local constant \"{}\" is declared but never used in the block. If this is intended, prefix it with an underscore: \"_{}\".", l.name, l.name));
            } else if l.reg != 0 {
                self.warn(l.line, "UNUSED_VARIABLE", format!("The local variable \"{}\" is declared but never used in the block. If this is intended, prefix it with an underscore: \"_{}\".", l.name, l.name));
            }
        }
        let top = self.live_top();
        self.f().top = top;
    }

    fn stmt(&mut self, s: &Stmt) -> CResult<()> {
        self.f().b.line(s.line);
        match &s.kind {
            StmtKind::Pass => Ok(()),
            StmtKind::Breakpoint => Ok(()),
            StmtKind::Expr(e) => self.expr_stmt(e, s.line),
            StmtKind::Var(v) => self.var_stmt(v),
            StmtKind::Const(c) => {
                let v = self.const_eval(&c.value, true);
                let Some(mut v) = v else {
                    self.error(c.line, format!("Assigned value for constant \"{}\" isn't a constant expression.", c.name));
                    return Err(());
                };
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
                self.check_shadow(&c.name, c.line, "constant");
                let f = self.f();
                f.locals.push(Local {
                    name: c.name.clone(),
                    reg: 0,
                    ty,
                    constant: Some(v),
                    is_const: true,
                    line: c.line,
                    used: false,
                    assigned: false,
                    pending: false,
                });
                Ok(())
            }
            StmtKind::Assign { target, op, value } => self.assign(target, *op, value, s.line),
            StmtKind::If { cond, then, elifs, other } => {
                let mut ends: Vec<Label> = Vec::new();
                let mark = self.f().top;
                let mut next = self.jump_if_false(cond)?;
                self.f().top = mark;
                let r = self.block(then);
                let mut res = r;
                for (c, b) in elifs {
                    ends.push(self.f().b.jump(Op::Jump, 0));
                    self.f().b.here(next).map_err(|_| ())?;
                    next = self.jump_if_false(c)?;
                    self.f().top = mark;
                    if self.block(b).is_err() {
                        res = Err(());
                    }
                }
                if let Some(o) = other {
                    ends.push(self.f().b.jump(Op::Jump, 0));
                    self.f().b.here(next).map_err(|_| ())?;
                    if self.block(o).is_err() {
                        res = Err(());
                    }
                } else {
                    self.f().b.here(next).map_err(|_| ())?;
                }
                for l in ends {
                    self.f().b.here(l).map_err(|_| ())?;
                }
                res
            }
            StmtKind::While { cond, body } => {
                let start = self.f().b.pc();
                let mark = self.f().top;
                let exit = self.jump_if_false(cond)?;
                self.f().top = mark;
                self.f().loops.push(LoopCtx { breaks: vec![], continues: vec![], cont: Some(start) });
                let r = self.block(body);
                self.f().b.jump_to(Op::JumpBack, 0, None, start).map_err(|_| ())?;
                self.f().b.here(exit).map_err(|_| ())?;
                self.end_loop(start)?;
                r
            }
            StmtKind::For { var, ty, iter, body } => self.for_stmt(var, ty.as_ref(), iter, body, s.line),
            StmtKind::Match { subject, branches } => self.match_stmt(subject, branches, s.line),
            StmtKind::Return(e) => {
                let ret = self.f().ret.clone();
                let void = matches!(ret, TypeSpec::Void);
                match e {
                    None => {
                        if !void && !ret.is_variant() && !self.f().is_lambda {
                            self.error(s.line, "Not all code paths return a value.");
                        }
                        let r = self.alloc();
                        self.f().b.abc(Op::LoadNil, r, 0, 0);
                        self.f().b.abc(Op::Return, r, 2, 0);
                    }
                    Some(e) => {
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
                                        self.warn(s.line, "UNSAFE_VOID_RETURN", format!("The method \"{me}()\" returns \"void\" but it's trying to return a call to \"{c}()\" that can't be ensured to also be \"void\"."));
                                        let mark = self.f().top;
                                        self.expr(e)?;
                                        self.f().top = mark;
                                        let r = self.alloc();
                                        self.f().b.abc(Op::LoadNil, r, 0, 0);
                                        self.f().b.abc(Op::Return, r, 2, 0);
                                        return Ok(());
                                    }
                                    _ => {
                                        self.error(s.line, "A void function cannot return a value.");
                                        return Err(());
                                    }
                                }
                            }
                        }
                        let (r, t) = self.expr(e)?;
                        if !ret.is_variant() && !void {
                            if let (Some(a), Some(b)) = (simple_builtin(&t), simple_builtin(&ret)) {
                                if a != b && !ops::can_convert_strict(a, b) {
                                    self.error(s.line, format!("Cannot return value of type \"{}\" because the function return type is \"{}\".", t.name(), ret.name()));
                                    return Err(());
                                }
                            }
                        }
                        let r = if !ret.is_variant() && !void && !types::assignable(&t, &ret) {
                            let x = self.alloc();
                            self.f().b.abc(Op::Move, x, r, 0);
                            let k = self.type_k(&ret);
                            self.f().b.ext(ext::COERCE, x, 2, crate::lang::coerce_hint(&ret));
                            self.f().b.aux(k);
                            x
                        } else {
                            r
                        };
                        self.f().b.abc(Op::Return, r, 2, 0);
                    }
                }
                Ok(())
            }
            StmtKind::Break => {
                if self.f().loops.is_empty() {
                    self.error(s.line, "Cannot use \"break\" outside of a loop.");
                    return Err(());
                }
                let l = self.f().b.jump(Op::Jump, 0);
                self.f().loops.last_mut().unwrap().breaks.push(l);
                Ok(())
            }
            StmtKind::Continue => {
                if self.f().loops.is_empty() {
                    self.error(s.line, "Cannot use \"continue\" outside of a loop.");
                    return Err(());
                }
                let target = self.f().loops.last().unwrap().cont;
                match target {
                    Some(t) => self.f().b.jump_to(Op::JumpBack, 0, None, t).map_err(|_| ())?,
                    None => {
                        let l = self.f().b.jump(Op::Jump, 0);
                        self.f().loops.last_mut().unwrap().continues.push(l);
                    }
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
                let (rc, _) = self.expr(cond)?;
                let rm = match msg {
                    Some(m) => self.expr(m)?.0,
                    None => {
                        let r = self.alloc();
                        self.f().b.abc(Op::LoadNil, r, 0, 0);
                        r
                    }
                };
                self.f().b.ext(ext::ASSERT, rc, rm, 0);
                Ok(())
            }
        }
    }

    /// Evaluate condition `cond` and branch to the returned label when it is false (a
    /// comparison as one compare-and-jump).
    pub(super) fn jump_if_false(&mut self, cond: &Expr) -> CResult<Label> {
        if matches!(cond.kind, ExprKind::Binary(BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, ..)) {
            self.fuse_cmp = true;
            let r = self.expr(cond);
            self.fuse_cmp = false;
            let (rc, _) = r?;
            if let Some(l) = self.fused.take() {
                return Ok(l);
            }
            return Ok(self.f().b.jump(Op::JumpIfNot, rc));
        }
        let (rc, _) = self.expr(cond)?;
        Ok(self.f().b.jump(Op::JumpIfNot, rc))
    }

    fn end_loop(&mut self, cont: usize) -> CResult<()> {
        let lp = self.f().loops.pop().expect("loop");
        for l in lp.continues {
            self.f().b.patch(l, cont).map_err(|_| ())?;
        }
        for l in lp.breaks {
            self.f().b.here(l).map_err(|_| ())?;
        }
        Ok(())
    }

    fn expr_stmt(&mut self, e: &Expr, line: Line) -> CResult<()> {
        match &e.kind {
            ExprKind::Call { .. } | ExprKind::Await(_) | ExprKind::Super { args: Some(_), .. } => {
                let r = self.alloc();
                let t = self.expr_to(e, r)?;
                if let ExprKind::Call { callee, .. } = &e.kind {
                    if !t.is_variant() && !matches!(t, TypeSpec::Void) {
                        if let ExprKind::Ident(n) | ExprKind::Attr { name: n, .. } = &callee.kind {
                            let own = self.f().class;
                            // SAFETY: classes are not mutably borrowed while compiling.
                            let script = unsafe { crate::class::class_ref(&self.classes[own].obj) }.methods.get(n.as_ref()).is_some_and(|m| m.script);
                            if script && matches!(callee.kind, ExprKind::Ident(_)) {
                                self.warn(line, "RETURN_VALUE_DISCARDED", format!("The function \"{n}()\" returns a value that will be discarded if not used."));
                            }
                        }
                    }
                }
                Ok(())
            }
            ExprKind::Assign { target, op, value } => self.assign(target, *op, value, line),
            ExprKind::Lambda(f) if f.name.is_some() => {
                self.warn(line, "STANDALONE_EXPRESSION", "Standalone expression (the line may have no effect).".into());
                let r = self.alloc();
                self.expr_to(e, r)?;
                Ok(())
            }
            ExprKind::Ternary { .. } => {
                self.warn(line, "STANDALONE_TERNARY", "Standalone ternary operator (the return value is being discarded).".into());
                let r = self.alloc();
                self.expr_to(e, r)?;
                Ok(())
            }
            _ => {
                if !matches!(e.kind, ExprKind::GetNode { .. } | ExprKind::Lambda(_)) {
                    self.warn(line, "STANDALONE_EXPRESSION", "Standalone expression (the line may have no effect).".into());
                }
                let r = self.alloc();
                self.expr_to(e, r)?;
                Ok(())
            }
        }
    }

    fn var_stmt(&mut self, v: &ast::VarDecl) -> CResult<()> {
        let declared = match &v.ty {
            Some(t) => Some(self.resolve_type(t, self.cur).ok_or(())?),
            None => None,
        };
        self.check_shadow(&v.name, v.line, "variable");
        let reg = self.alloc();
        // The new local is not visible in its own initializer.
        self.f().locals.push(Local {
            name: v.name.clone(),
            reg,
            ty: TypeSpec::Variant,
            constant: None,
            is_const: false,
            line: v.line,
            used: false,
            assigned: false,
            pending: true,
        });
        let mut ty = declared.clone().unwrap_or(TypeSpec::Variant);
        match &v.value {
            Some(e) => {
                let t = self.expr_to(e, reg)?;
                if v.infer {
                    if matches!(t, TypeSpec::Nil) || (t.is_variant() && self.is_untyped_expr(e)) {
                        self.error(v.line, format!("Cannot infer the type of \"{}\" variable because the value doesn't have a set type.", v.name));
                        return Err(());
                    }
                    if matches!(t, TypeSpec::Void) {
                        self.check_assign(v.line, &t, &types::INT, Some(e));
                        return Err(());
                    }
                    ty = t.clone();
                } else if let Some(d) = &declared {
                    self.check_assign(v.line, &t, d, Some(e));
                    if !d.is_variant() && (!types::assignable(&t, d) || matches!(d, TypeSpec::Array(_) | TypeSpec::Dict(..))) && &t != d {
                        let literal = matches!(e.kind, ExprKind::Array(_) | ExprKind::Dict(_));
                        self.emit_coerce(reg, d, literal);
                    }
                } else if matches!(t, TypeSpec::Void) {
                    self.check_assign(v.line, &t, &types::INT, Some(e));
                    return Err(());
                }
            }
            None => {
                let d = types::default_value(&ty);
                if matches!(ty, TypeSpec::Array(_) | TypeSpec::Dict(..)) || matches!(ty, TypeSpec::Builtin(vt::ARRAY | vt::DICTIONARY)) {
                    self.f().b.abc(Op::LoadNil, reg, 0, 0);
                    self.emit_coerce(reg, &ty, true);
                } else if (vt::VECTOR2..vt::STRING_NAME).contains(&ty.builtin_id().unwrap_or(0)) || (29..39).contains(&ty.builtin_id().unwrap_or(0)) {
                    self.f().b.abc(Op::LoadNil, reg, 0, 0);
                    self.emit_coerce(reg, &ty, true);
                } else {
                    self.load_value(d, reg);
                }
            }
        }
        let start = self.f().b.pc();
        let f = self.f();
        let l = f.locals.iter_mut().rev().find(|l| l.reg == reg && l.pending).expect("pending local");
        l.pending = false;
        l.ty = ty;
        f.debug_locals.push((reg, v.name.clone()));
        let _ = start;
        Ok(())
    }

    fn is_untyped_expr(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Ident(n) => match self.resolve_name(n, e.line) {
                Some(Name::Local(_, t)) | Some(Name::Field(_, t)) | Some(Name::Static(_, t)) => t.is_variant(),
                _ => false,
            },
            ExprKind::Call { callee, .. } => match &callee.kind {
                ExprKind::Ident(n) => {
                    let own = self.f().class;
                    // SAFETY: as above.
                    unsafe { crate::class::class_ref(&self.classes[own].obj) }.methods.get(n.as_ref()).is_some_and(|m| m.ret.is_variant() && m.script)
                }
                _ => false,
            },
            _ => false,
        }
    }

    // ---- assignment ------------------------------------------------------------------------------

    pub(super) fn assign(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, line: Line) -> CResult<()> {
        let mark = self.f().top;
        let r = self.assign_inner(target, op, value, line);
        self.f().top = mark;
        r
    }

    /// The new value for `target op= value` (or `value`) in a register.
    fn rhs(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, cur: Option<u8>, line: Line) -> CResult<(u8, TypeSpec)> {
        match op {
            None => self.expr(value),
            Some(op) => {
                let combined = Expr::new(ExprKind::Binary(op, Box::new(target.clone()), Box::new(value.clone())), line, 0);
                match cur {
                    Some(c) => {
                        // The target's current value is already in `c`.
                        let (rb, tb) = self.expr(value)?;
                        let dst = self.alloc();
                        let t = self.binop_regs(op, c, rb, dst, &TypeSpec::Variant, &tb);
                        Ok((dst, t))
                    }
                    None => {
                        self.assign_op = true;
                        let r = self.expr(&combined);
                        self.assign_op = false;
                        r
                    }
                }
            }
        }
    }

    fn binop_regs(&mut self, op: BinOp, ra: u8, rb: u8, dst: u8, _ta: &TypeSpec, _tb: &TypeSpec) -> TypeSpec {
        let core = match op {
            BinOp::Add => Some(Op::Add),
            BinOp::Sub => Some(Op::Sub),
            BinOp::Mul => Some(Op::Mul),
            BinOp::Div => Some(Op::Div),
            BinOp::Mod => Some(Op::Mod),
            BinOp::Pow => Some(Op::Pow),
            _ => None,
        };
        match core {
            Some(o) => {
                self.f().b.abc(o, dst, ra, rb);
            }
            None => {
                let x = match op {
                    BinOp::Shl => ops::Op::Shl,
                    BinOp::Shr => ops::Op::Shr,
                    BinOp::BitAnd => ops::Op::BitAnd,
                    BinOp::BitOr => ops::Op::BitOr,
                    _ => ops::Op::BitXor,
                };
                self.f().b.ext(ext::BIN, dst, ra, rb);
                self.f().b.aux(x as u32);
            }
        }
        TypeSpec::Variant
    }

    fn assign_inner(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, line: Line) -> CResult<()> {
        match &target.kind {
            ExprKind::Ident(n) => {
                let Some(name) = self.resolve_name(n, line) else {
                    self.error(line, format!("Identifier \"{n}\" not declared in the current scope."));
                    return Err(());
                };
                match name {
                    Name::Local(reg, ty) => {
                        // Straight into the local: every expression writes its destination last.
                        let t = match op {
                            None => self.expr_to(value, reg)?,
                            Some(o) => {
                                let combined = Expr::new(ExprKind::Binary(o, Box::new(target.clone()), Box::new(value.clone())), line, 0);
                                self.assign_op = true;
                                let t = self.expr_to(&combined, reg);
                                self.assign_op = false;
                                t?
                            }
                        };
                        if op.is_none() {
                            self.check_assign(line, &t, &ty, Some(value));
                        }
                        if !ty.is_variant() && (!types::assignable(&t, &ty) || matches!(ty, TypeSpec::Array(_) | TypeSpec::Dict(..))) && t != ty {
                            let literal = matches!(value.kind, ExprKind::Array(_) | ExprKind::Dict(_)) && op.is_none();
                            self.emit_coerce(reg, &ty, literal);
                        }
                        if let Some(l) = self.f().locals.iter_mut().rev().find(|l| l.reg == reg) {
                            l.assigned = true;
                        }
                        Ok(())
                    }
                    Name::Upval(_, _) => {
                        // Captured locals are copies: assigning one changes the lambda's copy
                        // only, which Godot reports.
                        self.warn(line, "CONFUSABLE_CAPTURE_REASSIGNMENT", format!("Reassigning lambda capture does not modify the outer local variable \"{n}\"."));
                        let (r, _) = self.rhs(target, op, value, None, line)?;
                        let _ = r;
                        Ok(())
                    }
                    Name::Const(..) => {
                        self.error(line, "Cannot assign a new value to a constant.");
                        Err(())
                    }
                    Name::Field(fname, ty) => {
                        if self.f().is_static {
                            self.error(line, format!("Cannot access non-static member \"{n}\" from a static function."));
                            return Err(());
                        }
                        let (r, t) = self.rhs(target, op, value, None, line)?;
                        if op.is_none() {
                            self.check_assign(line, &t, &ty, Some(value));
                        }
                        let c = self.f().class;
                        if self.f().accessor_of.as_deref() == Some(&*fname) {
                            let r = self.coerce_reg(r, &t, &ty, Some(value));
                            let idx = self.field_index(c, &fname);
                            self.emit_ext_k(ext::SETRAW, r, 0, idx);
                        } else {
                            let k = self.str_k(&fname);
                            self.f().b.keyed(Op::SetField, r, 0, k);
                        }
                        Ok(())
                    }
                    Name::Static(cls, ty) => {
                        let (r, t) = self.rhs(target, op, value, None, line)?;
                        if op.is_none() {
                            self.check_assign(line, &t, &ty, Some(value));
                        }
                        let cr = self.alloc();
                        self.load_class(&cls, cr);
                        let k = self.str_k(n);
                        if self.f().accessor_of.as_deref() == Some(n.as_ref()) {
                            let r = self.coerce_reg(r, &t, &ty, Some(value));
                            self.emit_ext_k(ext::SETRAW_STATIC, r, cr, k);
                        } else {
                            self.f().b.keyed(Op::SetField, r, cr, k);
                        }
                        Ok(())
                    }
                    Name::Method | Name::Signal => {
                        self.error(line, "Cannot assign a new value to a constant.");
                        Err(())
                    }
                    Name::NativeMember => {
                        let (r, _) = self.rhs(target, op, value, None, line)?;
                        let k = self.str_k(n);
                        self.f().b.keyed(Op::SetField, r, 0, k);
                        Ok(())
                    }
                    Name::Global(_) => {
                        self.error(line, "Cannot assign a new value to a constant.");
                        Err(())
                    }
                }
            }
            ExprKind::SelfRef => {
                self.error(line, "Cannot assign a new value to a constant.");
                Err(())
            }
            ExprKind::Attr { e: obj, name } => {
                if let Some(c) = self.static_class(obj) {
                    // SAFETY: as above.
                    let k = unsafe { crate::class::class_ref(&c) };
                    if k.constant(name).is_some() {
                        self.error(line, "Cannot assign a new value to a constant.");
                        return Err(());
                    }
                }
                if self.const_eval(obj, false).is_some_and(|v| matches!(v, Value::Dict(_) | Value::Array(_))) {
                    self.error(line, "Cannot assign a new value to a constant.");
                    return Err(());
                }
                // Read the base (a temporary, or the variable itself for locals), set the member
                // with copy-on-write for value types, then write the base back to its place.
                let base = self.alloc();
                let tb = self.expr_to(obj, base)?;
                let cur = if op.is_some() {
                    let c = self.alloc();
                    let k = self.str_k(name);
                    self.f().b.keyed(Op::GetField, c, base, k);
                    Some(c)
                } else {
                    None
                };
                let (r, t) = self.rhs(target, op, value, cur, line)?;
                let mt = self.member_type_of(&tb, name);
                if op.is_none() {
                    self.check_assign(line, &t, &mt, Some(value));
                }
                let k = self.str_k(name);
                if self.is_reference_type(&tb) {
                    self.f().b.keyed(Op::SetField, r, base, k);
                } else {
                    self.emit_ext_k(ext::SETF, base, r, k);
                    self.write_back_value(obj, base, line)?;
                }
                Ok(())
            }
            ExprKind::Index { e: obj, idx } => {
                if self.const_eval(obj, false).is_some_and(|v| matches!(v, Value::Dict(_) | Value::Array(_))) && self.is_const_name(obj) {
                    self.error(line, "Cannot assign a new value to a constant.");
                    return Err(());
                }
                let base = self.alloc();
                let tb = self.expr_to(obj, base)?;
                let ri = self.alloc();
                self.expr_to(idx, ri)?;
                let cur = if op.is_some() {
                    let c = self.alloc();
                    self.f().b.abc(Op::GetIndex, c, base, ri);
                    Some(c)
                } else {
                    None
                };
                let (r, _t) = self.rhs(target, op, value, cur, line)?;
                if self.is_reference_type(&tb) {
                    self.f().b.abc(Op::SetIndex, r, base, ri);
                } else {
                    self.f().b.ext(ext::SETI, base, ri, r);
                    self.write_back_value(obj, base, line)?;
                }
                Ok(())
            }
            ExprKind::Call { .. } => {
                self.error(line, "Cannot assign to a function call.".to_string());
                Err(())
            }
            _ => {
                self.error(line, "Assignment is not allowed inside an expression.");
                Err(())
            }
        }
    }

    fn is_const_name(&mut self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Ident(n) => matches!(self.resolve_name(n, e.line), Some(Name::Const(..))),
            ExprKind::Attr { .. } => true,
            _ => false,
        }
    }

    /// Whether values of static type `t` are references (assigning a member of one changes
    /// it in place, no write-back needed).
    fn is_reference_type(&self, t: &TypeSpec) -> bool {
        match t {
            TypeSpec::Object(_) | TypeSpec::Meta(_) | TypeSpec::Array(_) | TypeSpec::Dict(..) => true,
            TypeSpec::Builtin(i) => matches!(*i, vt::ARRAY | vt::DICTIONARY | vt::OBJECT),
            _ => false,
        }
    }

    /// [`Self::write_back`] unless the member was set on a reference, which changed in place.
    fn write_back_value(&mut self, e: &Expr, reg: u8, line: Line) -> CResult<()> {
        let mark = self.f().top;
        let t = self.alloc();
        self.f().b.ext(ext::ISREF, t, reg, 0);
        let skip = self.f().b.jump(Op::JumpIf, t);
        self.f().top = mark;
        self.write_back(e, reg, line)?;
        self.f().b.here(skip).map_err(|_| ())
    }

    /// Store `reg` (a modified copy of `e`'s value) back into `e` when `e` is assignable.
    fn write_back(&mut self, e: &Expr, reg: u8, line: Line) -> CResult<()> {
        match &e.kind {
            ExprKind::Ident(n) => match self.resolve_name(n, line) {
                Some(Name::Local(r, _)) => {
                    if r != reg {
                        self.f().b.abc(Op::Move, r, reg, 0);
                    }
                    Ok(())
                }
                Some(Name::Field(f, _)) => {
                    if self.f().accessor_of.as_deref() == Some(&*f) {
                        let c = self.f().class;
                        let idx = self.field_index(c, &f);
                        self.emit_ext_k(ext::SETRAW, reg, 0, idx);
                    } else {
                        let k = self.str_k(&f);
                        self.f().b.keyed(Op::SetField, reg, 0, k);
                    }
                    Ok(())
                }
                Some(Name::Static(c, _)) => {
                    let cr = self.alloc();
                    self.load_class(&c, cr);
                    let k = self.str_k(n);
                    self.f().b.keyed(Op::SetField, reg, cr, k);
                    Ok(())
                }
                Some(Name::NativeMember) => {
                    let k = self.str_k(n);
                    self.f().b.keyed(Op::SetField, reg, 0, k);
                    Ok(())
                }
                _ => Ok(()),
            },
            ExprKind::Attr { e: obj, name } => {
                let base = self.alloc();
                let tb = self.expr_to(obj, base)?;
                let k = self.str_k(name);
                if self.is_reference_type(&tb) {
                    self.f().b.keyed(Op::SetField, reg, base, k);
                    Ok(())
                } else {
                    self.emit_ext_k(ext::SETF, base, reg, k);
                    self.write_back_value(obj, base, line)
                }
            }
            ExprKind::Index { e: obj, idx } => {
                let base = self.alloc();
                let tb = self.expr_to(obj, base)?;
                let ri = self.alloc();
                self.expr_to(idx, ri)?;
                if self.is_reference_type(&tb) {
                    self.f().b.abc(Op::SetIndex, reg, base, ri);
                    Ok(())
                } else {
                    self.f().b.ext(ext::SETI, base, ri, reg);
                    self.write_back_value(obj, base, line)
                }
            }
            _ => Ok(()),
        }
    }

    // ---- for -------------------------------------------------------------------------------------

    fn for_stmt(&mut self, var: &Rc<str>, ty: Option<&ast::TypeRef>, iter: &Expr, body: &[Stmt], line: Line) -> CResult<()> {
        let vty = match ty {
            Some(t) => self.resolve_type(t, self.cur).ok_or(())?,
            None => TypeSpec::Variant,
        };
        // `for i in range(...)` with a global `range`: a numeric loop.
        if let ExprKind::Call { callee, args } = &iter.kind {
            if matches!(&callee.kind, ExprKind::Ident(n) if &**n == "range") && (1..=3).contains(&args.len()) && self.resolve_is_global("range") {
                return self.for_range(var, &vty, args, body, line);
            }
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
        // R(a) iterable, R(a+1) state, R(a+2) control, R(a+3) step marker, R(a+4) element.
        self.open_scope();
        let a = self.alloc();
        for _ in 0..4 {
            self.alloc();
        }
        self.expr_to(iter, a)?;
        let elem_t = match &it_t {
            TypeSpec::Array(e) => (**e).clone(),
            TypeSpec::Builtin(vt::STRING) => types::STRING,
            TypeSpec::Builtin(vt::INT) => types::INT,
            _ => TypeSpec::Variant,
        };
        let var_t = if vty.is_variant() { elem_t.clone() } else { vty.clone() };
        self.check_shadow(var, line, "variable");
        self.new_local(var.clone(), a + 4, var_t, line);
        self.f().locals.last_mut().unwrap().used = true;
        let prep = self.f().b.jump(Op::ForGenPrep, a);
        let body_start = self.f().b.pc();
        if !vty.is_variant() && !types::assignable(&elem_t, &vty) {
            self.emit_coerce(a + 4, &vty, false);
        }
        self.f().loops.push(LoopCtx { breaks: vec![], continues: vec![], cont: None });
        let r = self.block(body);
        self.f().b.here(prep).map_err(|_| ())?;
        let cont = self.f().b.pc();
        self.f().b.abc(Op::ForGenCall, a, 0, 2);
        self.f().b.jump_to(Op::ForGenLoop, a, None, body_start).map_err(|_| ())?;
        self.end_loop(cont)?;
        self.close_scope();
        r
    }

    fn resolve_is_global(&mut self, n: &str) -> bool {
        let c = self.f().class;
        // SAFETY: as above.
        let k = unsafe { crate::class::class_ref(&self.classes[c].obj) };
        !k.methods.contains_key(n) && self.f().locals.iter().all(|l| &*l.name != n)
    }

    fn for_range(&mut self, var: &Rc<str>, vty: &TypeSpec, args: &[Expr], body: &[Stmt], line: Line) -> CResult<()> {
        self.open_scope();
        // R(a) limit, R(a+1) step, R(a+2) index, R(a+3) the loop variable; arguments above.
        let a = self.alloc();
        for _ in 0..3 {
            self.alloc();
        }
        let first = self.f().top;
        let mut all_int = true;
        for x in args {
            let r = self.alloc();
            let t = self.expr_to(x, r)?;
            if !t.is_variant() && !t.is_numeric() && !matches!(t, TypeSpec::Builtin(vt::BOOL)) {
                self.error(x.line, format!("Invalid argument for \"range()\" call. Argument should be int or float but \"{}\" was given.", t.name()));
            }
            all_int &= t.is_int();
        }
        let step = match args.len() {
            3 => self.const_eval(&args[2], false).and_then(|v| match v {
                Value::Int(s) if s != 0 => Some(s),
                _ => None,
            }),
            _ => Some(1),
        };
        let one = if all_int { u8::try_from(self.konst(Value::Int(1))).ok() } else { None };
        match (step, one) {
            // Integer bounds and a known step: the loop registers straight from them.
            (Some(step), Some(k)) => {
                let end = first + (args.len() > 1) as u8;
                let op = if step > 0 { Op::SubK } else { Op::AddK };
                self.f().b.abc(op, a, end, k);
                if self.f().b.load_int(a + 1, step).is_none() {
                    let k = self.konst(Value::Int(step));
                    self.f().b.load_k(a + 1, k);
                }
                if args.len() > 1 {
                    self.f().b.abc(Op::Move, a + 2, first, 0);
                } else {
                    self.f().b.load_int(a + 2, 0);
                }
            }
            _ => {
                self.f().b.ext(ext::RANGE, a, first, args.len() as u8);
            }
        }
        self.f().top = a + 4;
        let var_t = if vty.is_variant() { types::INT } else { vty.clone() };
        if !vty.is_variant() && !vty.is_numeric() {
            self.error(line, format!("Unable to iterate on value of type \"int\" with variable of type \"{}\".", vty.name()));
        }
        self.check_shadow(var, line, "variable");
        self.new_local(var.clone(), a + 3, var_t.clone(), line);
        self.f().locals.last_mut().unwrap().used = true;
        let prep = self.f().b.jump(Op::ForNPrep, a);
        let body_start = self.f().b.pc();
        self.f().b.abc(Op::Move, a + 3, a + 2, 0);
        if var_t.is_float() {
            self.emit_coerce(a + 3, &var_t, false);
        }
        self.f().loops.push(LoopCtx { breaks: vec![], continues: vec![], cont: None });
        let r = self.block(body);
        let cont = self.f().b.pc();
        self.f().b.jump_to(Op::ForNLoop, a, None, body_start).map_err(|_| ())?;
        self.f().b.here(prep).map_err(|_| ())?;
        self.end_loop(cont)?;
        self.close_scope();
        r
    }

    // ---- match -----------------------------------------------------------------------------------

    fn match_stmt(&mut self, subject: &Expr, branches: &[ast::MatchBranch], line: Line) -> CResult<()> {
        let _ = line;
        let subj = self.alloc();
        self.expr_to(subject, subj)?;
        let pinned = std::mem::replace(&mut self.f().pinned, subj + 1);
        let mut ends = Vec::new();
        let mut res = Ok(());
        let mut wildcard_seen = false;
        for br in branches {
            if wildcard_seen {
                self.warn(br.line, "UNREACHABLE_PATTERN", "Unreachable pattern (pattern after wildcard or bind).".into());
            }
            self.open_scope();
            let mut to_body: Vec<Label> = Vec::new();
            // Bind patterns declare their variable before the test.
            let mut binds = Vec::new();
            for p in &br.patterns {
                collect_binds(p, &mut binds);
            }
            for (name, l) in &binds {
                let r = self.alloc();
                self.new_local(name.clone(), r, TypeSpec::Variant, *l);
            }
            for p in &br.patterns {
                if matches!(p, Pattern::Wildcard | Pattern::Bind(..)) && br.guard.is_none() {
                    wildcard_seen = true;
                }
                let mark = self.f().top;
                let ok = self.alloc();
                if self.pattern(p, subj, ok).is_err() {
                    res = Err(());
                }
                to_body.push(self.f().b.jump(Op::JumpIf, ok));
                self.f().top = mark;
            }
            let next = self.f().b.jump(Op::Jump, 0);
            for l in to_body {
                self.f().b.here(l).map_err(|_| ())?;
            }
            let mut guard_fail = None;
            if let Some(g) = &br.guard {
                let mark = self.f().top;
                let (rg, _) = self.expr(g)?;
                guard_fail = Some(self.f().b.jump(Op::JumpIfNot, rg));
                self.f().top = mark;
            }
            if self.block(&br.body).is_err() {
                res = Err(());
            }
            ends.push(self.f().b.jump(Op::Jump, 0));
            self.f().b.here(next).map_err(|_| ())?;
            if let Some(gf) = guard_fail {
                self.f().b.here(gf).map_err(|_| ())?;
            }
            self.close_scope();
        }
        for l in ends {
            self.f().b.here(l).map_err(|_| ())?;
        }
        self.f().pinned = pinned;
        res
    }

    /// Test pattern `p` against register `v`; `ok` receives the result (binds assigned).
    fn pattern(&mut self, p: &Pattern, v: u8, ok: u8) -> CResult<()> {
        match p {
            Pattern::Wildcard => {
                self.f().b.abc(Op::LoadBool, ok, 1, 0);
            }
            Pattern::Bind(name, _) => {
                let reg = self.f().locals.iter().rev().find(|l| &l.name == name).map(|l| l.reg).ok_or(())?;
                self.f().b.abc(Op::Move, reg, v, 0);
                self.f().b.abc(Op::LoadBool, ok, 1, 0);
            }
            Pattern::Lit(e) | Pattern::Expr(e) => {
                if let Pattern::Expr(x) = p {
                    if !matches!(x.kind, ExprKind::Ident(_) | ExprKind::Attr { .. }) && self.const_eval(x, false).is_none() {
                        self.error(x.line, "Expression in match pattern must be a constant expression, an identifier, or an attribute access (\"A.B\").");
                        return Err(());
                    }
                }
                let (r, _) = self.expr(e)?;
                self.f().b.ext(ext::MATCH, ok, v, r);
            }
            Pattern::Array(items, open) => {
                let n = items.len() as u32;
                self.f().b.ext(ext::MATCH_ARR, ok, v, *open as u8);
                self.f().b.aux(n);
                let fail = self.f().b.jump(Op::JumpIfNot, ok);
                let mut fails = vec![fail];
                for (i, it) in items.iter().enumerate() {
                    if matches!(it, Pattern::Wildcard) {
                        continue;
                    }
                    let mark = self.f().top;
                    let elem = self.alloc();
                    let idx = self.alloc();
                    self.f().b.load_int(idx, i as i64);
                    self.f().b.abc(Op::GetIndex, elem, v, idx);
                    self.pattern(it, elem, ok)?;
                    fails.push(self.f().b.jump(Op::JumpIfNot, ok));
                    self.f().top = mark;
                }
                for f in fails {
                    self.f().b.here(f).map_err(|_| ())?;
                }
            }
            Pattern::Dict(items, open) => {
                let n = items.len() as u32;
                self.f().b.ext(ext::MATCH_DICT, ok, v, *open as u8);
                self.f().b.aux(n);
                let mut fails = vec![self.f().b.jump(Op::JumpIfNot, ok)];
                for (k, vp) in items {
                    let mark = self.f().top;
                    let (rk, _) = self.expr(k)?;
                    self.f().b.ext(ext::BIN, ok, rk, v);
                    self.f().b.aux(ops::Op::In as u32);
                    fails.push(self.f().b.jump(Op::JumpIfNot, ok));
                    if let Some(vp) = vp {
                        if !matches!(vp, Pattern::Wildcard) {
                            let elem = self.alloc();
                            self.f().b.abc(Op::GetIndex, elem, v, rk);
                            self.pattern(vp, elem, ok)?;
                            fails.push(self.f().b.jump(Op::JumpIfNot, ok));
                        }
                    }
                    self.f().top = mark;
                }
                for f in fails {
                    self.f().b.here(f).map_err(|_| ())?;
                }
            }
        }
        Ok(())
    }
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
