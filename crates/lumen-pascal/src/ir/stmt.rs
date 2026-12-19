//! Statements: control flow, loops, `case`, `try`, `goto`, and assignment.

use lumen_vm::ir::{Args, Compare, Label, Op};

use crate::ast::{CaseArm, Expr, ExprKind, Pos, Stmt, StmtKind, TryPart};
use crate::extops::Conv;
use crate::types::{IntTy, RealTy, Type, TypeRef};

use super::emit::convert_to;
use super::function::Slot;
use super::place::{Loc, Place, Val};
use super::types::int_type;
use super::{fail, Ir, C, EXCEPTION};

impl Ir<'_> {
    pub(super) fn stmts(&mut self, body: &[Stmt]) -> C<()> {
        for s in body {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> C<()> {
        self.check_stack(s.pos)?;
        let mark = self.mark();
        self.at(s.pos);
        match &s.kind {
            StmtKind::Empty => {}
            StmtKind::Block(b) => self.stmts(b)?,
            StmtKind::Expr(e) => {
                if !matches!(e.kind, ExprKind::Name(_) | ExprKind::Field(..) | ExprKind::Call(..)) {
                    return fail(e.pos, "statement expected");
                }
                let found = self.designator(e, true)?;
                if let (Some((Place::Slot(_) | Place::Value(Loc::Const(_)), _)), ExprKind::Name(_)) = (&found, &e.kind) {
                    return fail(e.pos, "':=' expected");
                }
            }
            StmtKind::Assign { target, value } => self.assign(target, value, s.pos)?,
            StmtKind::If { cond, then, other } => {
                let else_l = self.b().label();
                self.branch_if(cond, false, else_l)?;
                self.stmt(then)?;
                match other {
                    Some(o) => {
                        let end = self.b().label();
                        self.b().jump(end);
                        self.b().bind(else_l);
                        self.stmt(o)?;
                        self.b().bind(end);
                    }
                    None => self.b().bind(else_l),
                }
            }
            StmtKind::While { cond, body } => {
                let top = self.b().here();
                let (brk, cont) = (self.b().label(), self.b().label());
                self.branch_if(cond, false, brk)?;
                self.loop_body(brk, cont, |c| c.stmt(body))?;
                self.b().bind(cont);
                self.b().jump(top);
                self.b().bind(brk);
            }
            StmtKind::Repeat { body, until } => {
                let top = self.b().here();
                let (brk, cont) = (self.b().label(), self.b().label());
                self.loop_body(brk, cont, |c| c.stmts(body))?;
                self.b().bind(cont);
                self.at(until.pos);
                self.branch_if(until, true, brk)?;
                self.b().jump(top);
                self.b().bind(brk);
            }
            StmtKind::For { var, from, to, down, body } => self.for_loop(var, from, to, *down, body, s.pos)?,
            StmtKind::Case { value, arms, other } => self.case(value, arms, other.as_deref(), s.pos)?,
            StmtKind::With { values, body } => {
                let n = self.f().withs.len();
                for v in values {
                    let (p, t) = self.place(v)?;
                    if !matches!(*t, Type::Record(_) | Type::Class(_)) {
                        return fail(v.pos, "record or object expected");
                    }
                    let loc = self.load(&p, v.pos)?;
                    let r = self.reg(&Val { ty: t.clone(), loc }, v.pos)?;
                    self.f().withs.push((r, t));
                }
                self.stmt(body)?;
                self.f().withs.truncate(n);
            }
            StmtKind::Try { body, parts } => self.try_parts(body, parts, s.pos)?,
            StmtKind::Exit(v) => self.exit_stmt(v.as_ref(), s.pos)?,
            StmtKind::Goto(id) => {
                let key = id.key();
                let depth = self.f().tries;
                let Some(label) = self.f().labels.get(&key) else {
                    return fail(id.pos, format!("Unknown label '{}'", id.name));
                };
                let (at, placed) = (label.at, label.placed);
                match placed {
                    Some(p) if depth < p => return fail(id.pos, "'goto' cannot enter a 'try' statement"),
                    Some(_) => {}
                    None => {
                        if let Some(l) = self.f().labels.get_mut(&key) {
                            l.pending.push((depth, id.pos));
                        }
                    }
                }
                self.b().exit(at);
            }
            StmtKind::Label(id) => {
                let key = id.key();
                let depth = self.f().tries;
                let Some(label) = self.f().labels.get_mut(&key) else {
                    return fail(id.pos, format!("Label '{}' is not declared", id.name));
                };
                if label.placed.is_some() {
                    return fail(id.pos, format!("Duplicate label '{}'", id.name));
                }
                label.placed = Some(depth);
                let (at, pending) = (label.at, std::mem::take(&mut label.pending));
                for (d, pos) in pending {
                    if d < depth {
                        return fail(pos, "'goto' cannot enter a 'try' statement");
                    }
                }
                self.b().bind(at);
            }
        }
        self.release(mark);
        Ok(())
    }

    /// The body of a loop, where `break` and `continue` go to `brk` and `cont`.
    fn loop_body(&mut self, brk: Label, cont: Label, body: impl FnOnce(&mut Self) -> C<()>) -> C<()> {
        self.f().loops.push((brk, cont));
        self.b().open_targets(&[brk, cont]);
        let r = body(self);
        self.b().close_targets();
        self.f().loops.pop();
        r
    }

    pub(super) fn leave_loop(&mut self, brk: bool, pos: Pos) -> C<()> {
        let Some((b, c)) = self.f().loops.last().copied() else {
            return fail(pos, if brk { "'Break' outside a loop" } else { "'Continue' outside a loop" });
        };
        self.b().exit(if brk { b } else { c });
        Ok(())
    }

    fn exit_stmt(&mut self, value: Option<&Expr>, pos: Pos) -> C<()> {
        let result = self.f().result.clone();
        match (value, result) {
            (Some(e), Some((t, slot))) => {
                self.assign_to(&Place::Slot(slot), &t, e, pos)?;
                let r = self.alloc();
                self.load_into(&Place::Slot(slot), r, pos)?;
                self.b().exit_return(Args::one(r));
            }
            (Some(e), None) => return fail(e.pos, "a procedure has no result"),
            (None, Some((_, slot))) => {
                let r = self.alloc();
                self.load_into(&Place::Slot(slot), r, pos)?;
                self.b().exit_return(Args::one(r));
            }
            (None, None) => self.b().exit_return(Args::none()),
        }
        Ok(())
    }

    /// `body` inside the first of `parts`, that inside the second, and so on.
    fn try_parts(&mut self, body: &[Stmt], parts: &[TryPart], pos: Pos) -> C<()> {
        let Some((last, inner)) = parts.split_last() else { return self.stmts(body) };
        match last {
            TryPart::Except(caught) => {
                let exc = self.alloc();
                let (handler, end) = (self.b().label(), self.b().label());
                self.at(pos);
                self.b().open_try(handler, exc);
                self.f().tries += 1;
                let r = self.try_parts(body, inner, pos);
                self.f().tries -= 1;
                r?;
                self.b().close_try();
                self.b().jump(end);
                self.b().bind(handler);
                self.b().set_global(EXCEPTION, exc);
                self.stmts(caught)?;
                self.b().bind(end);
            }
            TryPart::Finally(always) => {
                self.at(pos);
                self.b().open_finally();
                self.f().tries += 1;
                let r = self.try_parts(body, inner, pos);
                self.f().tries -= 1;
                r?;
                self.b().begin_last();
                self.stmts(always)?;
                self.b().end_last();
            }
        }
        Ok(())
    }

    fn assign(&mut self, target: &Expr, value: &Expr, pos: Pos) -> C<()> {
        if let ExprKind::Name(n) = &target.kind {
            if let Some((t, slot)) = self.function_result(&n.to_ascii_lowercase()) {
                return self.assign_to(&Place::Slot(slot), &t, value, pos);
            }
        }
        let (p, t) = self.place(target)?;
        if matches!(p, Place::Value(_)) {
            return fail(target.pos, "variable expected");
        }
        let t = self.store_type(&p, &t);
        self.assign_to(&p, &t, value, pos)
    }

    /// The result variable when `key` is the name of a function around this code.
    fn function_result(&mut self, key: &str) -> Option<(TypeRef, Slot)> {
        for d in (0..self.funcs.len()).rev() {
            if matches!(self.funcs[d].syms.get(key), Some(super::function::Sym::Var(..))) {
                return None;
            }
            if self.funcs[d].key == key {
                let (t, slot) = self.funcs[d].result.clone()?;
                return Some((t, self.reach(d, slot, "result")));
            }
        }
        None
    }

    pub(super) fn assign_to(&mut self, p: &Place, t: &TypeRef, value: &Expr, pos: Pos) -> C<()> {
        if let Place::Slot(Slot::Plain(r)) = p {
            return self.value_into(value, t, *r, true);
        }
        let v = self.value(value, Some(t))?;
        let v = self.convert(v, t, value.pos)?;
        let mut r = self.reg(&v, pos)?;
        if t.is_copied() {
            let d = self.alloc();
            self.at(pos);
            self.b().emit(Op::CopyValue { dst: d, src: r });
            r = d;
        }
        self.store(p, r, pos)
    }

    fn for_loop(&mut self, var: &Expr, from: &Expr, to: &Expr, down: bool, body: &Stmt, pos: Pos) -> C<()> {
        let (p, t) = self.place(var)?;
        if !t.is_ordinal() || !matches!(p, Place::Slot(_)) {
            return fail(var.pos, "ordinal variable expected");
        }
        // The variable itself counts, so a body that changes it changes the loop. Characters and
        // booleans count in a register of their own.
        let plain = matches!(*t, Type::Int(_) | Type::Enum(_));
        self.assign_to(&p, &t, from, pos)?;
        let limit = self.alloc();
        self.value_into(to, &t, limit, false)?;
        let i = match p {
            Place::Slot(Slot::Plain(r)) if plain => r,
            _ => self.alloc(),
        };
        let ord = if matches!(*t, Type::Bool) { Conv::OrdBool } else { Conv::OrdChar };
        if !plain {
            convert_to(self.b(), limit, limit, ord);
        }
        let top = self.b().here();
        let mark = self.mark();
        let (brk, cont, done) = (self.b().label(), self.b().label(), self.b().label());
        let past = if down { Compare::Lt } else { Compare::Gt };
        self.at(pos);
        self.load_into(&p, i, pos)?;
        if !plain {
            convert_to(self.b(), i, i, ord);
        }
        self.b().emit(Op::BranchCompare { op: past, lhs: i, rhs: limit, when: true, to: done });
        self.loop_body(brk, cont, |c| c.stmt(body))?;
        self.b().bind(cont);
        self.at(pos);
        self.load_into(&p, i, pos)?;
        if !plain {
            convert_to(self.b(), i, i, ord);
        }
        self.b().emit(Op::Increment { dst: i, src: i, by: if down { -1 } else { 1 } });
        if plain {
            // One past the end does not have to fit the type; the value is cut after the loop.
            self.store(&p, i, pos)?;
            self.b().jump(top);
        } else {
            let end = self.b().label();
            self.b().emit(Op::BranchCompare { op: past, lhs: i, rhs: limit, when: true, to: end });
            let v = self.alloc();
            let c = if matches!(*t, Type::Char) { Conv::Char } else { Conv::Bool };
            convert_to(self.b(), v, i, c);
            self.store(&p, v, pos)?;
            self.b().jump(top);
            self.b().bind(end);
        }
        self.release(mark);
        self.b().bind(done);
        if let Type::Int(k) = &*t {
            if !matches!(k, IntTy::I64 | IntTy::U64) {
                self.load_into(&p, i, pos)?;
                convert_to(self.b(), i, i, k.conv());
                self.store(&p, i, pos)?;
            }
        }
        self.b().bind(brk);
        Ok(())
    }

    fn case(&mut self, value: &Expr, arms: &[CaseArm], other: Option<&[Stmt]>, pos: Pos) -> C<()> {
        let v = self.value(value, None)?;
        if !v.ty.is_ordinal() && !matches!(*v.ty, Type::Str | Type::Variant | Type::Real(RealTy::Double)) {
            return fail(value.pos, "ordinal or string expected");
        }
        let ty = v.ty.clone();
        // A variable's register may change in an arm, which runs after every comparison.
        let r = self.reg(&v, pos)?;
        let arm_labels: Vec<Label> = arms.iter().map(|_| self.b().label()).collect();
        let (other_l, end) = (self.b().label(), self.b().label());
        for (arm, al) in arms.iter().zip(&arm_labels) {
            for (lo, hi) in &arm.labels {
                let mark = self.mark();
                self.at(lo.pos);
                let x = self.label_value(lo, &ty)?;
                let k = self.reg(&x, lo.pos)?;
                match hi {
                    None => self.b().emit(Op::BranchCompare { op: Compare::Eq, lhs: r, rhs: k, when: true, to: *al }),
                    Some(h) => {
                        let y = self.label_value(h, &ty)?;
                        if let (Loc::Const(a), Loc::Const(b)) = (&x.loc, &y.loc) {
                            if super::types::ordinal(a).zip(super::types::ordinal(b)).is_some_and(|(a, b)| a > b) {
                                return fail(h.pos, "the range is empty");
                            }
                        }
                        let m = self.reg(&y, h.pos)?;
                        let skip = self.b().label();
                        self.b().emit(Op::BranchCompare { op: Compare::Lt, lhs: r, rhs: k, when: true, to: skip });
                        self.b().emit(Op::BranchCompare { op: Compare::Le, lhs: r, rhs: m, when: true, to: *al });
                        self.b().bind(skip);
                    }
                }
                self.release(mark);
            }
        }
        self.b().jump(other_l);
        for (arm, al) in arms.iter().zip(&arm_labels) {
            self.b().bind(*al);
            self.stmt(&arm.body)?;
            self.b().jump(end);
        }
        self.b().bind(other_l);
        if let Some(o) = other {
            self.stmts(o)?;
        }
        self.b().bind(end);
        Ok(())
    }

    fn label_value(&mut self, e: &Expr, ty: &TypeRef) -> C<Val> {
        let (t, v) = self.const_value(e, Some(ty))?;
        let same_kind = matches!((&*t, &**ty), (Type::Int(_), Type::Int(_)));
        // A label outside the type's range matches nothing: it is compared as it is.
        if same_kind {
            return Ok(Val { ty: int_type(IntTy::I64), loc: Loc::Const(v) });
        }
        self.convert(Val { ty: t, loc: Loc::Const(v) }, ty, e.pos)
    }
}

