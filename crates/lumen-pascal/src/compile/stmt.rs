//! Statements.

use std::rc::Rc;

use lumen_vm::bytecode::{Label, Op};

use crate::ast::{CaseArm, Expr, ExprKind, Pos, Stmt, StmtKind, TryPart};
use crate::extops::{self, Conv};
use crate::types::{IntTy, RealTy, Type, TypeRef};
use crate::value::Value;

use super::expr::{Loc, Place, Val};
use super::{fail, ordinal, Compiler, GotoLabel, Loop, Slot, Sym, Try, C};

impl<'a> Compiler<'a, '_> {
    pub(super) fn stmts(&mut self, body: &'a [Stmt]) -> C<()> {
        for s in body {
            self.stmt(s)?;
        }
        Ok(())
    }

    fn stmt(&mut self, s: &'a Stmt) -> C<()> {
        self.check_stack(s.pos)?;
        let mark = self.f().top;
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
                let no = self.cond(cond, false)?;
                self.stmt(then)?;
                match other {
                    Some(o) => {
                        let end = self.f().b.jump_far();
                        self.land_all(no, s.pos)?;
                        self.stmt(o)?;
                        self.land(end, s.pos)?;
                    }
                    None => self.land_all(no, s.pos)?,
                }
            }
            StmtKind::While { cond, body } => {
                let start = self.f().b.pc();
                let no = self.cond(cond, false)?;
                self.enter_loop();
                self.stmt(body)?;
                let l = self.f().loops.pop().expect("in a loop");
                self.land_all(l.continues, s.pos)?;
                self.jump_back(start, s.pos)?;
                self.land_all(no, s.pos)?;
                self.land_all(l.breaks, s.pos)?;
            }
            StmtKind::Repeat { body, until } => {
                let start = self.f().b.pc();
                self.enter_loop();
                self.stmts(body)?;
                let l = self.f().loops.pop().expect("in a loop");
                self.land_all(l.continues, s.pos)?;
                self.at(until.pos);
                let done = self.cond(until, true)?;
                self.jump_back(start, s.pos)?;
                self.land_all(done, s.pos)?;
                self.land_all(l.breaks, s.pos)?;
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
            StmtKind::Exit(v) => {
                if let Some(e) = v {
                    let Some((t, slot)) = self.f().result.clone() else {
                        return fail(e.pos, "a procedure has no result");
                    };
                    self.assign_to(&Place::Slot(slot), &t, e, s.pos)?;
                }
                self.unwind(0)?;
                let l = self.f().b.jump_far();
                self.f().exits.push(l);
            }
            StmtKind::Goto(id) => {
                let depth = self.f().tries.len();
                let Some(l) = self.f().labels.get(&id.key()).map(|l| l.at) else {
                    return fail(id.pos, format!("Unknown label '{}'", id.name));
                };
                match l {
                    Some((pc, d)) => {
                        if d > depth {
                            return fail(id.pos, "'goto' cannot enter a 'try' statement");
                        }
                        self.unwind(d)?;
                        self.jump_back(pc, id.pos)?;
                    }
                    None => {
                        let j = self.f().b.jump_far();
                        let l = self.f().labels.get_mut(&id.key()).expect("declared label");
                        l.pending.push((j, depth, id.pos));
                    }
                }
            }
            StmtKind::Label(id) => {
                let (pc, depth) = (self.f().b.pc(), self.f().tries.len());
                let Some(l) = self.f().labels.get_mut(&id.key()) else {
                    return fail(id.pos, format!("Label '{}' is not declared", id.name));
                };
                if l.at.is_some() {
                    return fail(id.pos, format!("Duplicate label '{}'", id.name));
                }
                let pending = std::mem::replace(l, GotoLabel { at: Some((pc, depth)), pending: Vec::new() }).pending;
                for (j, d, pos) in pending {
                    if d != depth {
                        return fail(pos, "a 'goto' forward cannot leave or enter a 'try' statement");
                    }
                    self.land(j, pos)?;
                }
            }
        }
        self.f().top = mark;
        Ok(())
    }

    fn land_all(&mut self, labels: Vec<Label>, pos: Pos) -> C<()> {
        for l in labels {
            self.land(l, pos)?;
        }
        Ok(())
    }

    fn jump_back(&mut self, target: usize, pos: Pos) -> C<()> {
        let r = self.f().b.jump_to(Op::JumpBack, 0, None, target);
        self.check(r, pos)
    }

    fn enter_loop(&mut self) {
        let tries = self.f().tries.len();
        self.f().loops.push(Loop { tries, ..Loop::default() });
    }

    pub(super) fn leave_loop(&mut self, leave: bool, pos: Pos) -> C<()> {
        let Some(tries) = self.f().loops.last().map(|l| l.tries) else {
            return fail(pos, if leave { "'Break' outside a loop" } else { "'Continue' outside a loop" });
        };
        self.unwind(tries)?;
        let j = self.f().b.jump_far();
        let l = self.f().loops.last_mut().expect("in a loop");
        if leave {
            l.breaks.push(j);
        } else {
            l.continues.push(j);
        }
        Ok(())
    }

    /// Leaves the `try` statements entered since there were `depth`, running their `finally`
    /// parts, before a jump out of them.
    fn unwind(&mut self, depth: usize) -> C<()> {
        for i in (depth..self.f().tries.len()).rev() {
            self.f().b.abc(Op::PopHandler, 0, 0, 0);
            if let Try::Finally(body) = self.f().tries[i] {
                let inner = self.f().tries.split_off(i);
                // A loop around the statement is not around its `finally` part's own jumps.
                let loops = std::mem::take(&mut self.f().loops);
                self.stmts(body)?;
                self.f().loops = loops;
                self.f().tries.extend(inner);
            }
        }
        Ok(())
    }

    /// `body` inside the first of `parts`, that inside the second, and so on.
    fn try_parts(&mut self, body: &'a [Stmt], parts: &'a [TryPart], pos: Pos) -> C<()> {
        let Some((last, inner)) = parts.split_last() else { return self.stmts(body) };
        let exc = self.alloc(pos)?;
        let handler = self.f().b.jump(Op::PushHandler, exc);
        let depth = self.f().tries.len();
        match last {
            TryPart::Except(caught) => {
                self.f().tries.push(Try::Except);
                self.try_parts(body, inner, pos)?;
                self.f().tries.truncate(depth);
                self.f().b.abc(Op::PopHandler, 0, 0, 0);
                let end = self.f().b.jump_far();
                self.land(handler, pos)?;
                self.ext(extops::CATCH, exc, 0, 0);
                self.stmts(caught)?;
                self.land(end, pos)
            }
            TryPart::Finally(always) => {
                self.f().tries.push(Try::Finally(always));
                self.try_parts(body, inner, pos)?;
                self.f().tries.truncate(depth);
                self.f().b.abc(Op::PopHandler, 0, 0, 0);
                self.stmts(always)?;
                let end = self.f().b.jump_far();
                self.land(handler, pos)?;
                self.stmts(always)?;
                self.ext(extops::THROW, exc, 0, 0);
                self.land(end, pos)
            }
        }
    }

    // ---- assignment -----------------------------------------------------------------------------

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
            if matches!(self.funcs[d].syms.get(key), Some(Sym::Var(..))) {
                return None;
            }
            if self.funcs[d].key == key {
                let (t, slot) = self.funcs[d].result.clone()?;
                return Some((t, self.reach(d, slot, "result")));
            }
        }
        None
    }

    fn assign_to(&mut self, p: &Place, t: &TypeRef, value: &Expr, pos: Pos) -> C<()> {
        if let Place::Slot(Slot::Plain(r)) = p {
            return self.value_into(value, t, *r, true);
        }
        let v = self.value(value, Some(t))?;
        let v = self.convert(v, t, value.pos)?;
        let mut r = self.reg(&v, pos)?;
        if t.is_copied() {
            let d = self.alloc(pos)?;
            self.ext(extops::COPY, d, r, 0);
            r = d;
        }
        self.store(p, r, pos)
    }

    // ---- loops and case -------------------------------------------------------------------------

    fn for_loop(&mut self, var: &Expr, from: &Expr, to: &Expr, down: bool, body: &'a Stmt, pos: Pos) -> C<()> {
        let (p, t) = self.place(var)?;
        if !t.is_ordinal() || !matches!(p, Place::Slot(_)) {
            return fail(var.pos, "ordinal variable expected");
        }
        // The variable itself counts, so a body that changes it changes the loop. Characters and
        // booleans count in a register of their own.
        let plain = matches!(*t, Type::Int(_) | Type::Enum(_));
        self.assign_to(&p, &t, from, pos)?;
        let limit = self.alloc(pos)?;
        self.value_into(to, &t, limit, false)?;
        let one = self.alloc(pos)?;
        self.load_const(one, &Value::Int(1));
        let i = match p {
            Place::Slot(Slot::Plain(r)) if plain => r,
            _ => self.alloc(pos)?,
        };
        let ord = if matches!(*t, Type::Bool) { Conv::OrdBool } else { Conv::OrdChar };
        if !plain {
            self.ext(extops::CONV, limit, limit, ord as u8);
        }
        let start = self.f().b.pc();
        let mark = self.f().top;
        self.at(pos);
        self.load_into(&p, i, pos)?;
        if !plain {
            self.ext(extops::CONV, i, i, ord as u8);
        }
        let done = self.f().b.cmp_jump(if down { Op::JumpIfLt } else { Op::JumpIfGt }, i, limit, false);
        self.enter_loop();
        self.stmt(body)?;
        let l = self.f().loops.pop().expect("in a loop");
        self.land_all(l.continues, pos)?;
        self.at(pos);
        self.load_into(&p, i, pos)?;
        if !plain {
            self.ext(extops::CONV, i, i, ord as u8);
        }
        self.f().b.abc(if down { Op::SubI64 } else { Op::AddI64 }, i, i, one);
        let end = if plain {
            // One past the end does not have to fit the type; the value is cut after the loop.
            self.store(&p, i, pos)?;
            self.jump_back(start, pos)?;
            None
        } else {
            let end = self.f().b.cmp_jump(if down { Op::JumpIfLt } else { Op::JumpIfGt }, i, limit, false);
            let c = if matches!(*t, Type::Char) { Conv::Char } else { Conv::Bool };
            let v = self.alloc(pos)?;
            self.ext(extops::CONV, v, i, c as u8);
            self.store(&p, v, pos)?;
            self.jump_back(start, pos)?;
            Some(end)
        };
        self.f().top = mark;
        self.land(done, pos)?;
        if let Some(e) = end {
            self.land(e, pos)?;
        }
        if let Type::Int(k) = &*t {
            if !matches!(k, IntTy::I64 | IntTy::U64) {
                self.load_into(&p, i, pos)?;
                self.ext(extops::CONV, i, i, k.conv() as u8);
                self.store(&p, i, pos)?;
            }
        }
        self.land_all(l.breaks, pos)
    }

    fn case(&mut self, value: &Expr, arms: &'a [CaseArm], other: Option<&'a [Stmt]>, pos: Pos) -> C<()> {
        let v = self.value(value, None)?;
        if !v.ty.is_ordinal() && !matches!(*v.ty, Type::Str | Type::Variant | Type::Real(RealTy::Double)) {
            return fail(value.pos, "ordinal or string expected");
        }
        let ty = v.ty.clone();
        // A variable's register may change in an arm, which runs after every comparison.
        let r = self.reg(&v, pos)?;
        let mark = self.f().top;
        let mut ends = Vec::new();
        for a in arms {
            let mut hits = Vec::new();
            for (lo, hi) in &a.labels {
                self.at(lo.pos);
                let x = self.label_value(lo, &ty)?;
                let k = self.reg(&x, lo.pos)?;
                match hi {
                    None => hits.push(self.f().b.cmp_jump(Op::JumpIfEq, r, k, false)),
                    Some(h) => {
                        let y = self.label_value(h, &ty)?;
                        if let (Loc::Const(x), Loc::Const(y)) = (&x.loc, &y.loc) {
                            if ordinal(x).zip(ordinal(y)).is_some_and(|(x, y)| x > y) {
                                return fail(h.pos, "the range is empty");
                            }
                        }
                        let m = self.reg(&y, h.pos)?;
                        let below = self.f().b.cmp_jump(Op::JumpIfLt, r, k, false);
                        hits.push(self.f().b.cmp_jump(Op::JumpIfLe, r, m, false));
                        self.land(below, h.pos)?;
                    }
                }
                self.f().top = mark;
            }
            let next = self.f().b.jump_far();
            self.land_all(hits, pos)?;
            self.stmt(&a.body)?;
            ends.push(self.f().b.jump_far());
            self.land(next, pos)?;
        }
        if let Some(o) = other {
            self.stmts(o)?;
        }
        self.land_all(ends, pos)
    }

    fn label_value(&mut self, e: &Expr, ty: &TypeRef) -> C<Val> {
        let (t, v) = self.const_value(e, Some(ty))?;
        let same_kind = matches!((&*t, &**ty), (Type::Int(_), Type::Int(_)));
        // A label outside the type's range matches nothing: it is compared as it is.
        if same_kind {
            return Ok(Val { ty: Rc::new(Type::Int(IntTy::I64)), loc: Loc::Const(v) });
        }
        self.convert(Val { ty: t, loc: Loc::Const(v) }, ty, e.pos)
    }

    // ---- the end of a body ----------------------------------------------------------------------

    /// Where `exit` goes: returns the result.
    pub(super) fn finish_body(&mut self, end: Pos) -> C<()> {
        let exits = std::mem::take(&mut self.f().exits);
        self.land_all(exits, end)?;
        self.at(end);
        match self.f().result.clone() {
            Some((_, slot)) => {
                let r = self.alloc(end)?;
                self.load_into(&Place::Slot(slot), r, end)?;
                self.f().b.abc(Op::Return, r, 2, 0);
            }
            None => {
                self.f().b.abc(Op::Return, 0, 1, 0);
            }
        }
        Ok(())
    }
}
