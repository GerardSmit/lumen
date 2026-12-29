//! Statements.

use std::rc::Rc;

use lumen_vm::ir::{Const, Label, Operand, Op, Private, Reg, Results};

use super::expr::{arith_op, unparen, MAX_REGISTERS};
use super::function::{Func, R, SHOWN};
use crate::ast::*;

/// Where an operand of an operation is until that runs.
#[derive(Clone, Copy)]
pub(crate) enum Place {
    /// Computed, in this register.
    Value(Reg),
    /// In the cell of a variable, which is read when the operation runs.
    Cell(Reg),
}

/// An assignment target, with where its object and key are.
pub(crate) enum Lv {
    Local(Reg),
    Cell(Reg),
    Upval(usize),
    Global(Vec<u8>),
    Field(Place, Vec<u8>),
    Index(Place, Place),
    /// A private member: object, class, member.
    Private(Place, Place, Private),
}

impl<'a> Func<'a> {
    /// A statement. Declarations keep their registers past the statement; other temporaries are
    /// released after it.
    pub(crate) fn stat(&mut self, s: &Stat) -> R<()> {
        self.check_stack(crate::compile::stat_line(s).unwrap_or(0))?;
        if self.unit.options.coverage_level >= 1 {
            if let Some(line) = crate::compile::stat_line(s) {
                self.line(line);
                self.b.emit(Op::Reached);
            }
        }
        match s {
            Stat::Local { ids, exprs, line } => self.local_stat(ids, exprs, *line),
            Stat::LocalFunction { id, func } => self.local_function(*id, func),
            Stat::Class(c) => self.class(c),
            Stat::Expr(_)
            | Stat::Assign { .. }
            | Stat::Compound { .. }
            | Stat::Do(_)
            | Stat::While { .. }
            | Stat::Repeat { .. }
            | Stat::If { .. }
            | Stat::NumFor { .. }
            | Stat::GenFor { .. }
            | Stat::Function { .. }
            | Stat::Return { .. }
            | Stat::Break(_)
            | Stat::Continue(_)
            | Stat::Goto(..)
            | Stat::Label(..) => {
                let mark = self.b.mark();
                self.plain(s)?;
                self.b.release(mark);
                Ok(())
            }
        }
    }

    fn plain(&mut self, s: &Stat) -> R<()> {
        match s {
            Stat::Expr(e) => {
                self.line(e.line);
                self.call(e, Results::NONE)
            }
            Stat::Assign { targets, exprs, line } => {
                self.line(*line);
                self.assign(targets, exprs)
            }
            Stat::Compound { target, op, expr, line } => {
                self.line(*line);
                self.compound(target, *op, expr)
            }
            Stat::Do(b) => self.block(&b.stats),
            Stat::While { bind, cond, body } => self.while_loop(*bind, cond, &body.stats),
            Stat::Repeat { body, cond } => self.repeat_loop(&body.stats, cond),
            Stat::If { conds, else_ } => self.if_stat(conds, else_.as_ref()),
            Stat::NumFor { var, start, limit, step, body, line } => {
                self.num_for(*var, start, limit, step.as_ref(), &body.stats, *line)
            }
            Stat::GenFor { vars, exprs, body, line } => self.gen_for(vars, exprs, &body.stats, *line),
            Stat::Function { target, func, line } => {
                self.line(*line);
                let lv = self.lvalue(target, false)?;
                let t = self.b.reg();
                self.closure(func, &func.name, t, *line, None)?;
                self.store(&lv, t);
                Ok(())
            }
            Stat::Return { exprs, line } => {
                self.line(*line);
                if exprs.len() > MAX_REGISTERS {
                    return self.fail(*line, "Exceeded return count limit; simplify the code to compile");
                }
                if let ([e], true, true) = (&exprs[..], self.unit.options.tail_calls, self.b.returns_plainly()) {
                    if matches!(e.kind, ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..)) {
                        return self.tail_call(e);
                    }
                }
                let values = self.values(exprs, true)?;
                self.b.exit_return(values);
                Ok(())
            }
            Stat::Break(line) => {
                self.line(*line);
                match self.loops.last() {
                    Some(&(brk, _)) => {
                        self.b.exit(brk);
                        Ok(())
                    }
                    None => self.fail(*line, "break statement must be inside a loop"),
                }
            }
            Stat::Continue(line) => {
                self.line(*line);
                match self.loops.last() {
                    Some(&(_, cont)) => {
                        self.b.exit(cont);
                        Ok(())
                    }
                    None => self.fail(*line, "continue statement must be inside a loop"),
                }
            }
            Stat::Goto(name, line) => {
                self.line(*line);
                let at = self.label(name, *line)?;
                self.b.exit(at);
                Ok(())
            }
            Stat::Label(name, line) => {
                let at = self.label(name, *line)?;
                self.b.bind(at);
                Ok(())
            }
            Stat::Local { .. } | Stat::LocalFunction { .. } | Stat::Class(_) => self.stat(s),
        }
    }

    pub(crate) fn block(&mut self, stats: &[Stat]) -> R<()> {
        let (mark, scope) = (self.b.mark(), self.scope.len());
        self.stats(stats)?;
        self.end_scope(scope);
        self.b.release(mark);
        Ok(())
    }

    /// The statements of a block, whose labels all of them see.
    pub(crate) fn stats(&mut self, stats: &[Stat]) -> R<()> {
        let names = || stats.iter().filter_map(|s| match s { Stat::Label(name, _) => Some(name), _ => None });
        let mut own: Vec<Label> = Vec::new();
        for name in names() {
            let at = self.b.label();
            self.labels.entry(name.clone()).or_default().push(at);
            own.push(at);
        }
        if !own.is_empty() {
            self.b.open_targets(&own);
        }
        for s in stats {
            self.stat(s)?;
        }
        if !own.is_empty() {
            self.b.close_targets();
        }
        for name in names() {
            self.labels.get_mut(name).and_then(Vec::pop);
        }
        Ok(())
    }

    /// The innermost label `name`.
    fn label(&self, name: &str, line: u32) -> R<Label> {
        match self.labels.get(name).and_then(|places| places.last()) {
            Some(&at) => Ok(at),
            None => self.fail(line, format!("internal compiler error: no label '{name}'")),
        }
    }

    fn local_stat(&mut self, ids: &[LocalId], exprs: &[Expr], line: u32) -> R<()> {
        self.line(line);
        let first = self.b.regs(ids.len());
        let mark = self.b.mark();
        let body = self.body;
        if let ([id], [Expr { kind: ExprKind::Function(f), line: fl }]) = (ids, exprs) {
            let name = body.locals[*id as usize].name.clone();
            if self.cell[*id as usize] {
                let t = self.b.reg();
                self.closure(f, &name, t, *fl, None)?;
                self.b.emit(Op::NewCell { dst: first, src: t });
                self.activate(*id, first);
            } else {
                self.closure(f, &name, first, *fl, None)?;
                self.activate(*id, first);
            }
            self.begins_as(*id, f);
            self.b.release(mark);
            return Ok(());
        }
        let values = self.adjust(exprs, ids.len())?;
        for (i, &id) in ids.iter().enumerate() {
            self.init(id, first + i, values[i]);
            if let Some(Expr { kind: ExprKind::Function(f), .. }) = exprs.get(i) {
                self.begins_as(id, f);
            }
            if body.locals.len() > SHOWN && !body.locals[id as usize].assigned {
                self.constant[id as usize] = match exprs.get(i) {
                    Some(e) => self.constant_of(e),
                    None => exprs.last().is_none_or(|e| !e.is_multi()).then_some(Const::Nil),
                };
            }
        }
        self.b.release(mark);
        Ok(())
    }

    /// The value of a constant or of a local that is one, unless each use would copy a long text.
    fn constant_of(&self, e: &Expr) -> Option<Const> {
        Some(match &unparen(e).kind {
            ExprKind::Nil => Const::Nil,
            ExprKind::True => Const::Bool(true),
            ExprKind::False => Const::Bool(false),
            ExprKind::Num(n) => Const::Num(*n),
            ExprKind::Str(s) if s.len() <= 64 => Const::Text(s.to_vec()),
            ExprKind::Local(id) => return self.constant[*id as usize].clone(),
            _ => return None,
        })
    }

    fn local_function(&mut self, id: LocalId, func: &Rc<FuncBody>) -> R<()> {
        self.line(func.line);
        let r = self.b.reg();
        let name = self.body.locals[id as usize].name.clone();
        if self.cell[id as usize] {
            self.b.constant(r, Const::Nil);
            self.b.emit(Op::NewCell { dst: r, src: r });
            self.activate(id, r);
            let t = self.b.reg();
            self.closure(func, &name, t, func.line, Some(id))?;
            self.b.emit(Op::SetCell { cell: r, src: t });
        } else {
            self.activate(id, r);
            self.closure(func, &name, r, func.line, Some(id))?;
        }
        self.begins_as(id, func);
        Ok(())
    }

    fn assign(&mut self, targets: &[Expr], exprs: &[Expr]) -> R<()> {
        if let ([t], [e]) = (targets, exprs) {
            let lv = self.lvalue(t, false)?;
            let v = self.expr(e)?;
            self.store(&lv, v);
            return Ok(());
        }
        let mut lvs = Vec::with_capacity(targets.len());
        for t in targets {
            lvs.push(self.lvalue(t, true)?);
        }
        let values = self.adjust(exprs, targets.len())?;
        // All variables the targets go through are read before the first of them is assigned.
        for lv in &mut lvs {
            match lv {
                Lv::Local(_) | Lv::Cell(_) | Lv::Upval(_) | Lv::Global(_) => {}
                Lv::Field(on, _) => *on = Place::Value(self.read(*on)),
                Lv::Index(on, with) | Lv::Private(on, with, _) => {
                    (*on, *with) = (Place::Value(self.read(*on)), Place::Value(self.read(*with)));
                }
            }
        }
        let mut stores: Vec<_> = lvs.iter().zip(values).collect();
        if self.unit.options.lua_syntax {
            // Lua assigns the last target first, Luau the first one.
            stores.reverse();
        }
        for (lv, v) in stores {
            self.store(lv, v);
        }
        Ok(())
    }

    fn compound(&mut self, target: &Expr, op: BinOp, rhs: &Expr) -> R<()> {
        let lv = self.lvalue(target, false)?;
        let cur = match &lv {
            Lv::Cell(cell) if op != BinOp::Concat => Place::Cell(*cell),
            lv => Place::Value(self.load(lv)),
        };
        let dst = match &lv {
            Lv::Local(r) => *r,
            _ => self.b.reg(),
        };
        if op == BinOp::Concat {
            let cur = self.read(cur);
            let parts = self.concat_parts(rhs, Some(cur), rhs.line)?;
            self.b.emit(Op::Concat { dst, parts });
        } else {
            let arith = arith_op(op).ok_or_else(|| format!("internal compiler error: {op:?} is not arithmetic"))?;
            let rhs = match rhs.kind {
                ExprKind::Num(n) => Operand::Const(Const::Num(n)),
                _ => Operand::Reg(self.expr(rhs)?),
            };
            let lhs = self.read(cur);
            self.b.emit(Op::Binary { dst, op: arith, lhs, rhs, in_place: false });
        }
        if !matches!(lv, Lv::Local(_)) {
            self.store(&lv, dst);
        }
        Ok(())
    }

    /// The object or key of an assignment target. `fresh`: a register of its own, since an assignment
    /// to several targets may assign the variable before it gets to this one.
    fn target(&mut self, e: &Expr, fresh: bool) -> R<Place> {
        match self.operand_of(e, false)? {
            Place::Value(_) if fresh && matches!(unparen(e).kind, ExprKind::Local(_)) => Ok(Place::Value(self.fresh(e)?)),
            place => Ok(place),
        }
    }

    pub(crate) fn lvalue(&mut self, e: &Expr, fresh: bool) -> R<Lv> {
        Ok(match &e.kind {
            ExprKind::Local(id) => {
                let r = self.local(*id, e.line)?;
                if self.cell[*id as usize] {
                    Lv::Cell(r)
                } else {
                    Lv::Local(r)
                }
            }
            ExprKind::Upval(i) => {
                if !self.up.cell[*i as usize] {
                    return self.fail(e.line, "internal compiler error: assignment to an upvalue without a cell");
                }
                Lv::Upval(self.up.place(*i))
            }
            ExprKind::Global(n) => Lv::Global(n.as_bytes().to_vec()),
            ExprKind::Environment => return self.fail(e.line, "internal compiler error: assignment to `_ENV` without a variable"),
            ExprKind::Index(o, k) => {
                let on = self.target(o, fresh)?;
                match &k.kind {
                    ExprKind::Str(s) => Lv::Field(on, s.to_vec()),
                    _ => {
                        let key = self.target(k, fresh)?;
                        Lv::Index(on, key)
                    }
                }
            }
            ExprKind::Private(o, r) => {
                let (cls, member) = self.private_target(r, e.line)?;
                let on = self.target(o, fresh)?;
                let c = self.target(cls, fresh)?;
                Lv::Private(on, c, member)
            }
            _ => return self.fail(e.line, "Assigned expression must be a variable or a field"),
        })
    }

    /// The current value of an assignment target.
    fn load(&mut self, lv: &Lv) -> Reg {
        match lv {
            Lv::Local(r) => *r,
            Lv::Cell(r) => {
                let t = self.b.reg();
                self.b.emit(Op::GetCell { dst: t, cell: *r, unset: false });
                t
            }
            Lv::Upval(i) => {
                let t = self.b.reg();
                self.b.emit(Op::GetCapturedCell { dst: t, index: *i });
                t
            }
            Lv::Global(n) => {
                let t = self.b.reg();
                self.b.emit(Op::GetGlobal { dst: t, name: Const::Text(n.clone()), optional: false });
                t
            }
            Lv::Field(o, n) => {
                let (on, t) = (self.read(*o), self.b.reg());
                self.b.emit(Op::GetField { dst: t, on, name: Const::Text(n.clone()), called: false });
                t
            }
            Lv::Index(o, k) => {
                let (on, key, t) = (self.read(*o), self.read(*k), self.b.reg());
                self.b.emit(Op::GetIndex { dst: t, on, key });
                t
            }
            Lv::Private(o, c, member) => {
                let (on, class, t) = (self.read(*o), self.read(*c), self.b.reg());
                self.b.emit(Op::GetPrivate { dst: t, on, class, member: *member });
                t
            }
        }
    }

    pub(crate) fn store(&mut self, lv: &Lv, v: Reg) {
        match lv {
            Lv::Local(r) => self.b.copy(*r, v),
            Lv::Cell(r) => self.b.emit(Op::SetCell { cell: *r, src: v }),
            Lv::Upval(i) => self.b.emit(Op::SetCapturedCell { index: *i, src: v }),
            Lv::Global(n) => self.b.emit(Op::SetGlobal { name: Const::Text(n.clone()), src: v }),
            Lv::Field(o, n) => {
                let on = self.read(*o);
                self.b.emit(Op::SetField { on, name: Const::Text(n.clone()), src: v });
            }
            Lv::Index(o, k) => {
                let (on, key) = (self.read(*o), self.read(*k));
                self.b.emit(Op::SetIndex { on, key, src: v });
            }
            Lv::Private(o, c, member) => {
                let (on, class) = (self.read(*o), self.read(*c));
                self.b.emit(Op::SetPrivate { on, class, member: *member, src: v });
            }
        }
    }

    fn enter_loop(&mut self, brk: Label, cont: Label) {
        self.b.open_targets(&[brk, cont]);
        self.loops.push((brk, cont));
    }

    fn leave_loop(&mut self) {
        self.loops.pop();
        self.b.close_targets();
    }

    fn while_loop(&mut self, bind: Option<LocalId>, cond: &Expr, body: &[Stat]) -> R<()> {
        let (brk, cont) = (self.b.label(), self.b.label());
        let scope = self.scope.len();
        let top = self.b.here();
        self.line(cond.line);
        let exits = self.cond_bind(bind, cond)?;
        self.enter_loop(brk, cont);
        self.block(body)?;
        self.leave_loop();
        self.b.bind(cont);
        self.b.jump(top);
        for l in exits {
            self.b.bind(l);
        }
        self.end_scope(scope);
        self.b.bind(brk);
        Ok(())
    }

    fn repeat_loop(&mut self, body: &[Stat], cond: &Expr) -> R<()> {
        self.check_continue_until(body, cond)?;
        let (brk, cont) = (self.b.label(), self.b.label());
        let (mark, scope) = (self.b.mark(), self.scope.len());
        let top = self.b.here();
        self.enter_loop(brk, cont);
        self.stats(body)?;
        self.leave_loop();
        self.b.bind(cont);
        self.line(cond.line);
        let exits = self.cond_jump(cond, true)?;
        self.b.jump(top);
        for l in exits {
            self.b.bind(l);
        }
        self.end_scope(scope);
        self.b.release(mark);
        self.b.bind(brk);
        Ok(())
    }

    fn if_stat(&mut self, conds: &[IfArm], else_: Option<&Block>) -> R<()> {
        let end = self.b.label();
        for arm in conds {
            self.b.at(arm.cond.line, 0);
            let (mark, scope) = (self.b.mark(), self.scope.len());
            let next = self.cond_bind(arm.bind, &arm.cond)?;
            self.block(&arm.block.stats)?;
            self.end_scope(scope);
            self.b.release(mark);
            if !terminates(&arm.block) {
                self.b.jump(end);
            }
            for l in next {
                self.b.bind(l);
            }
        }
        if let Some(b) = else_ {
            self.block(&b.stats)?;
        }
        self.b.bind(end);
        Ok(())
    }

    fn num_for(&mut self, var: LocalId, from: &Expr, limit: &Expr, step: Option<&Expr>, body: &[Stat], line: u32) -> R<()> {
        self.line(line);
        let at = self.b.regs(3);
        let start = self.expr(from)?;
        let lim = self.expr(limit)?;
        let st = match step {
            Some(s) => self.expr(s)?,
            None => self.literal(Const::Num(1.0)),
        };
        self.b.copy(at + 2, start);
        self.b.copy(at, lim);
        self.b.copy(at + 1, st);
        let (exit, brk, cont) = (self.b.label(), self.b.label(), self.b.label());
        self.b.emit(Op::ForPrep { at, exit });
        let top = self.b.here();
        let scope = self.scope.len();
        if self.body.locals[var as usize].assigned {
            let r = self.b.reg();
            self.init(var, r, at + 2);
        } else {
            self.activate(var, at + 2);
        }
        self.enter_loop(brk, cont);
        self.block(body)?;
        self.leave_loop();
        self.b.bind(cont);
        self.end_scope(scope);
        self.b.at(line, 0);
        self.b.emit(Op::ForLoop { at, body: top });
        self.b.bind(exit);
        self.b.bind(brk);
        Ok(())
    }

    fn gen_for(&mut self, vars: &[LocalId], exprs: &[Expr], body: &[Stat], line: u32) -> R<()> {
        self.line(line);
        let at = self.b.regs(3);
        let first = self.b.regs(vars.len().max(1));
        let values = self.adjust(exprs, 3)?;
        for (i, v) in values.into_iter().enumerate() {
            self.b.copy(at + i, v);
        }
        let (next, brk, cont) = (self.b.label(), self.b.label(), self.b.label());
        self.b.emit(Op::ForInPrep { at, to: next });
        let top = self.b.here();
        let scope = self.scope.len();
        for (i, &v) in vars.iter().enumerate() {
            let r = first + i;
            if self.cell[v as usize] {
                self.b.emit(Op::NewCell { dst: r, src: r });
            }
            self.activate(v, r);
        }
        self.enter_loop(brk, cont);
        self.block(body)?;
        self.leave_loop();
        self.b.bind(cont);
        self.end_scope(scope);
        self.b.bind(next);
        self.b.at(line, 0);
        self.b.emit(Op::ForInNext { at, count: vars.len().max(1) });
        self.b.emit(Op::ForInLoop { at, body: top });
        self.b.bind(brk);
        Ok(())
    }

    /// Luau rejects `continue` in `repeat ... until cond` when `cond` uses a local the `continue`
    /// jumps over.
    fn check_continue_until(&self, body: &[Stat], cond: &Expr) -> R<()> {
        let Some((i, line)) = body.iter().enumerate().find_map(|(i, s)| continue_line(s).map(|l| (i, l))) else {
            return Ok(());
        };
        let mut later = Vec::new();
        for s in &body[i + 1..] {
            match s {
                Stat::Local { ids, .. } => later.extend(ids.iter().copied()),
                Stat::LocalFunction { id, .. } => later.push(*id),
                Stat::Class(c) => {
                    if let ClassTarget::Local(id) = c.target {
                        later.push(id);
                    }
                }
                _ => {}
            }
        }
        let mut used = Vec::new();
        expr_locals(cond, &mut used);
        match used.into_iter().find(|id| later.contains(id)) {
            Some(id) => self.fail(
                cond.line,
                format!(
                    "Local {} used in the repeat..until condition is undefined because continue statement on line {line} jumps over it",
                    self.body.locals[id as usize].name
                ),
            ),
            None => Ok(()),
        }
    }
}

/// The block ends in a jump (no fallthrough).
fn terminates(b: &Block) -> bool {
    matches!(b.stats.last(), Some(Stat::Return { .. } | Stat::Break(_) | Stat::Continue(_) | Stat::Goto(..)))
}

/// The line of a `continue` in `s` that belongs to the enclosing loop.
fn continue_line(s: &Stat) -> Option<u32> {
    let in_block = |b: &Block| b.stats.iter().find_map(continue_line);
    match s {
        Stat::Continue(l) => Some(*l),
        Stat::Do(b) => in_block(b),
        Stat::If { conds, else_ } => conds
            .iter()
            .find_map(|a| in_block(&a.block))
            .or_else(|| else_.as_ref().and_then(in_block)),
        _ => None,
    }
}

/// The locals an expression reads (not through nested functions).
fn expr_locals(e: &Expr, out: &mut Vec<LocalId>) {
    match &e.kind {
        ExprKind::Local(id) => out.push(*id),
        ExprKind::Interp(_, es) => es.iter().for_each(|x| expr_locals(x, out)),
        ExprKind::Table(fields) => {
            for f in fields {
                match f {
                    TableField::Item(v) => expr_locals(v, out),
                    TableField::Pair(k, v) => {
                        expr_locals(k, out);
                        expr_locals(v, out);
                    }
                }
            }
        }
        ExprKind::Bin(_, l, r) | ExprKind::Index(l, r) => {
            expr_locals(l, out);
            expr_locals(r, out);
        }
        ExprKind::Un(_, x) | ExprKind::Paren(x) => expr_locals(x, out),
        ExprKind::Call(f, args) | ExprKind::Method(f, _, args) => {
            expr_locals(f, out);
            args.iter().for_each(|x| expr_locals(x, out));
        }
        ExprKind::Private(o, r) => {
            expr_locals(o, out);
            r.classes.iter().for_each(|x| expr_locals(x, out));
        }
        ExprKind::PrivateMethod(o, r, args) => {
            expr_locals(o, out);
            r.classes.iter().for_each(|x| expr_locals(x, out));
            args.iter().for_each(|x| expr_locals(x, out));
        }
        ExprKind::IfElse(arms, els) => {
            for (_, c, v) in arms {
                expr_locals(c, out);
                expr_locals(v, out);
            }
            expr_locals(els, out);
        }
        _ => {}
    }
}
