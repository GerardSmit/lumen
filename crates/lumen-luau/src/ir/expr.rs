//! Expressions: each one leaves its value in a register.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::ir::{Arith, Args, Capture, Compare, Const, Intrinsic, Label, Op, Operand, Reg, Results};

use super::function::{Func, Upvalues, R};
use super::stmt::Place;
use crate::ast::*;
use crate::compile::{import_path, table_sizes, udata_param};

/// Positional items stored per `SetRun`.
const LIST_BATCH: usize = 16;

/// The most registers of a function (upstream's `kMaxRegisterCount`), so also the most values that are in
/// some at once for one operation.
pub(super) const MAX_REGISTERS: usize = 254;

pub(crate) fn arith_op(op: BinOp) -> Option<Arith> {
    Some(match op {
        BinOp::Add => Arith::Add,
        BinOp::Sub => Arith::Sub,
        BinOp::Mul => Arith::Mul,
        BinOp::Div => Arith::Div,
        BinOp::IDiv => Arith::IDiv,
        BinOp::Mod => Arith::Mod,
        BinOp::Pow => Arith::Pow,
        _ => return None,
    })
}

fn compare_op(op: BinOp) -> Option<Compare> {
    Some(match op {
        BinOp::Eq => Compare::Eq,
        BinOp::Ne => Compare::Ne,
        BinOp::Lt => Compare::Lt,
        BinOp::Le => Compare::Le,
        BinOp::Gt => Compare::Gt,
        BinOp::Ge => Compare::Ge,
        _ => return None,
    })
}

/// The operands of a chain of `..`, left to right.
fn flatten<'e>(e: &'e Expr, out: &mut Vec<&'e Expr>) {
    match &e.kind {
        ExprKind::Bin(BinOp::Concat, l, r) => {
            flatten(l, out);
            flatten(r, out);
        }
        _ => out.push(e),
    }
}

/// The truth of a literal, if `e` is one.
fn literal_truth(e: &Expr) -> Option<bool> {
    match &e.kind {
        ExprKind::Nil | ExprKind::False => Some(false),
        ExprKind::True | ExprKind::Num(_) | ExprKind::Str(_) => Some(true),
        _ => None,
    }
}

impl<'a> Func<'a> {
    /// The value of `e`. The register may be the one of a local that no closure shares, which
    /// nothing in an expression can change.
    pub(crate) fn expr(&mut self, e: &Expr) -> R<Reg> {
        self.expr_in(e, false)
    }

    /// The value of `e` in a register that no variable shares, for values that outlive later stores.
    pub(crate) fn fresh(&mut self, e: &Expr) -> R<Reg> {
        let r = self.expr(e)?;
        if let ExprKind::Local(_) = unparen(e).kind {
            let t = self.b.reg();
            self.b.copy(t, r);
            return Ok(t);
        }
        Ok(r)
    }

    /// `e` as an operand of an operation that has others: compute it, or leave a variable to be read
    /// when the operation runs, since the operands behind it may call a function that assigns it.
    pub(crate) fn operand_of(&mut self, e: &Expr, guarded: bool) -> R<Place> {
        if let ExprKind::Local(id) = unparen(e).kind {
            let r = self.variable(id, e.line)?;
            return Ok(if self.cell[id as usize] { Place::Cell(r) } else { Place::Value(r) });
        }
        Ok(Place::Value(self.expr_in(e, guarded)?))
    }

    /// The value of an operand, now that the others are computed.
    pub(crate) fn read(&mut self, place: Place) -> Reg {
        match place {
            Place::Value(r) => r,
            Place::Cell(cell) => {
                let dst = self.b.reg();
                self.b.emit(Op::GetCell { dst, cell, unset: false });
                dst
            }
        }
    }

    /// `guarded`: `e` is only tested, so a missing library name reads as nil instead of failing.
    pub(crate) fn expr_in(&mut self, e: &Expr, guarded: bool) -> R<Reg> {
        self.check_stack(e.line)?;
        Ok(match &e.kind {
            ExprKind::Nil => self.literal(Const::Nil),
            ExprKind::True => self.literal(Const::Bool(true)),
            ExprKind::False => self.literal(Const::Bool(false)),
            ExprKind::Num(n) => self.literal(Const::Num(*n)),
            ExprKind::Str(s) => self.literal(Const::Text(s.to_vec())),
            ExprKind::Vararg => {
                let r = self.b.reg();
                self.b.emit(Op::Varargs { results: Results::one(r) });
                r
            }
            ExprKind::Interp(parts, exprs) => self.interp(parts, exprs, e.line)?,
            ExprKind::Function(f) => {
                let r = self.b.reg();
                self.closure(f, &f.name, r, e.line, None)?;
                r
            }
            ExprKind::Table(fields) => self.table(e, fields)?,
            ExprKind::Bin(op @ (BinOp::And | BinOp::Or), l, r) => self.and_or(*op == BinOp::And, l, r)?,
            ExprKind::Bin(BinOp::Concat, ..) => {
                let parts = self.concat_parts(e, None, e.line)?;
                if let [text] = parts[..] {
                    return Ok(text);
                }
                let dst = self.b.reg();
                self.b.emit(Op::Concat { dst, parts });
                dst
            }
            ExprKind::Bin(op, l, r) if compare_op(*op).is_some() => {
                let a = self.operand_of(l, false)?;
                let b = self.expr(r)?;
                let a = self.read(a);
                let dst = self.b.reg();
                let op = compare_op(*op).unwrap_or(Compare::Eq);
                self.b.emit(Op::Compare { dst, op, lhs: a, rhs: b });
                dst
            }
            ExprKind::Bin(op, l, r) => {
                let a = self.operand_of(l, false)?;
                let rhs = self.operand(r)?;
                let a = self.read(a);
                let dst = self.b.reg();
                let op = arith_op(*op).ok_or_else(|| format!("internal compiler error: {op:?} is not arithmetic"))?;
                self.b.emit(Op::Binary { dst, op, lhs: a, rhs, in_place: false });
                dst
            }
            ExprKind::Un(op, x) => {
                let a = self.expr_in(x, *op == UnOp::Not)?;
                let dst = self.b.reg();
                match op {
                    UnOp::Neg => self.b.emit(Op::Negate { dst, src: a }),
                    UnOp::Not => self.b.emit(Op::Truth { dst, src: a, negate: true }),
                    UnOp::Len => self.b.emit(Op::Length { dst, src: a }),
                }
                dst
            }
            ExprKind::Local(id) => self.read_local(*id, e.line)?,
            ExprKind::Upval(i) => {
                let dst = self.b.reg();
                let index = self.up.place(*i);
                if self.up.itself == Some(*i as usize) {
                    self.b.emit(Op::Running { dst });
                } else if self.up.cell[*i as usize] {
                    self.b.emit(Op::GetCapturedCell { dst, index });
                } else {
                    self.b.emit(Op::GetCapture { dst, index });
                }
                dst
            }
            ExprKind::Global(_) | ExprKind::Index(..) if let Some(names) = self.path(e) => {
                let dst = self.b.reg();
                self.line(e.line);
                self.b.emit(Op::GetPath { dst, names });
                dst
            }
            ExprKind::Global(n) => self.global(n, guarded),
            ExprKind::Environment => {
                let dst = self.b.reg();
                self.b.library(dst, Intrinsic::Globals, Args::none());
                dst
            }
            ExprKind::Index(o, k) => {
                let host = match o.kind {
                    ExprKind::Local(id) => udata_param(self.body, &self.unit.options, id),
                    _ => None,
                };
                let on = self.operand_of(o, false)?;
                let key = match k.kind {
                    ExprKind::Str(_) => None,
                    _ => Some(self.expr(k)?),
                };
                let on = self.read(on);
                let dst = self.b.reg();
                match (&k.kind, host) {
                    (ExprKind::Str(s), Some(class)) => {
                        self.b.emit(Op::GetHostField { dst, on, name: Const::Text(s.to_vec()), class: u32::from(class) });
                    }
                    (ExprKind::Str(s), None) => {
                        self.b.emit(Op::GetField { dst, on, name: Const::Text(s.to_vec()), called: false });
                    }
                    _ => {
                        let key = key.ok_or("internal compiler error: an index without a key")?;
                        self.b.emit(Op::GetIndex { dst, on, key });
                    }
                }
                dst
            }
            ExprKind::Call(..) | ExprKind::Method(..) | ExprKind::PrivateMethod(..) => {
                let dst = self.b.reg();
                self.call(e, Results::one(dst))?;
                dst
            }
            ExprKind::Paren(x) => self.expr_in(x, guarded)?,
            ExprKind::IfElse(arms, els) => self.if_expr(arms, els)?,
            ExprKind::Private(o, r) => {
                let (cls, member) = self.private_target(r, e.line)?;
                let on = self.expr(o)?;
                let c = self.expr(cls)?;
                let dst = self.b.reg();
                self.b.emit(Op::GetPrivate { dst, on, class: c, member });
                dst
            }
        })
    }

    /// The names on the way to `e`, when the runtime may look it up ahead.
    fn path(&self, e: &Expr) -> Option<Vec<Const>> {
        if self.unit.options.live_globals { return None; }
        let path = import_path(&self.unit.shapes, e)?;
        let special = |name: &&str| path[0][..] == *name.as_bytes();
        if super::GLOBALS.iter().any(|n| special(&n)) || self.unit.absent.iter().any(|n| special(&n)) { return None; }
        Some(path.iter().map(|name| Const::Text(name.to_vec())).collect())
    }

    /// A global read. The names that need a compiler raise an error when read, unless only tested.
    fn global(&mut self, name: &str, guarded: bool) -> Reg {
        let dst = self.b.reg();
        let written = self.unit.shapes.written.contains(name);
        if let (false, Some(table)) = (written, super::GLOBALS.into_iter().find(|&n| n == name)) {
            self.unit.tables.insert(table);
        }
        if !written && !guarded && self.unit.absent.contains(&name) {
            let message = format!("`{name}` needs a compiler or function environments at run time, which the standalone tier does not have");
            self.b.constant(dst, Const::Text(message.into_bytes()));
            self.b.library(dst, Intrinsic::Throw, [dst]);
        } else {
            self.b.get_global(dst, name);
        }
        dst
    }

    /// A right-hand operand of arithmetic: a number literal stays a constant.
    fn operand(&mut self, e: &Expr) -> R<Operand> {
        if let ExprKind::Num(n) = e.kind {
            return Ok(Operand::Const(Const::Num(n)));
        }
        Ok(Operand::Reg(self.expr(e)?))
    }

    /// What a concatenation joins, behind `first`. The strings it ends with are joined here: nothing else can
    /// get to see them one by one, as operations run from the right.
    pub(crate) fn concat_parts(&mut self, e: &Expr, first: Option<Reg>, line: u32) -> R<Vec<Reg>> {
        let mut ops = Vec::new();
        flatten(e, &mut ops);
        let texts = ops.iter().rev().take_while(|x| matches!(x.kind, ExprKind::Str(_))).count();
        let ends = if texts > 1 { ops.split_off(ops.len() - texts) } else { vec![] };
        self.fits(usize::from(first.is_some()) + ops.len() + usize::from(texts > 1), line)?;
        let mut parts: Vec<Reg> = first.into_iter().collect();
        for x in ops {
            parts.push(self.expr(x)?);
        }
        if !ends.is_empty() {
            let text = ends.iter().flat_map(|x| match &x.kind { ExprKind::Str(s) => &s[..], _ => &[] }).copied().collect();
            parts.push(self.literal(Const::Text(text)));
        }
        Ok(parts)
    }

    /// Refuse an operation at `line` on more than [`MAX_REGISTERS`] values.
    fn fits(&self, values: usize, line: u32) -> R<()> {
        if values > MAX_REGISTERS {
            return self.fail(line, format!("Out of registers when trying to allocate {values} registers: exceeded limit 255"));
        }
        Ok(())
    }

    /// Refuse a call with more arguments than fit, `before` being the registers ahead of them.
    fn fits_call(&self, args: &[Expr], before: usize, line: u32) -> R<()> {
        let registers = args.len() + before;
        if registers > MAX_REGISTERS + 1 {
            return self.fail(line, format!("Out of registers when trying to allocate {registers} registers: exceeded limit 255"));
        }
        Ok(())
    }

    fn interp(&mut self, parts: &[Rc<[u8]>], exprs: &[Expr], line: u32) -> R<Reg> {
        self.fits(parts.iter().filter(|p| !p.is_empty()).count() + exprs.len(), line)?;
        let mut regs = Vec::new();
        for (i, p) in parts.iter().enumerate() {
            if !p.is_empty() {
                regs.push(self.literal(Const::Text(p.to_vec())));
            }
            if let Some(x) = exprs.get(i) {
                let v = self.expr(x)?;
                if let ExprKind::Str(_) = x.kind {
                    regs.push(v);
                } else {
                    self.line(line);
                    let t = self.b.reg();
                    self.b.library(t, Intrinsic::ToText, [v]);
                    regs.push(t);
                }
            }
        }
        let dst = self.b.reg();
        match regs.len() {
            0 => self.b.constant(dst, Const::Text(Vec::new())),
            1 => self.b.copy(dst, regs[0]),
            _ => self.b.emit(Op::Concat { dst, parts: regs }),
        }
        Ok(dst)
    }

    fn and_or(&mut self, and: bool, l: &Expr, r: &Expr) -> R<Reg> {
        let dst = self.b.reg();
        let lv = self.expr_in(l, true)?;
        self.b.copy(dst, lv);
        let skip = self.b.label();
        self.b.branch(dst, !and, skip);
        let rv = self.expr(r)?;
        self.b.copy(dst, rv);
        self.b.bind(skip);
        Ok(dst)
    }

    fn table(&mut self, e: &Expr, fields: &[TableField]) -> R<Reg> {
        let dst = self.b.reg();
        let (items, keys) = table_sizes(&self.unit.shapes, e, fields, &|k| match unparen(k).kind {
            ExprKind::Num(n) => Some(n),
            _ => None,
        });
        if let Some(names) = named_fields(fields).filter(|names| items == 0 && keys == names.len()) {
            // Every field is a fixed name and the table gets no other, so it is made with all of them.
            let at = self.b.regs(2 * names.len());
            for (n, (name, f)) in names.iter().zip(fields).enumerate() {
                let TableField::Pair(_, v) = f else { unreachable!() };
                self.b.constant(at + 2 * n, Const::Text(name.to_vec()));
                let value = self.expr(v)?;
                self.b.copy(at + 2 * n + 1, value);
            }
            self.b.emit(Op::New { dst, kind: abi::MAP, items: (at..at + 2 * names.len()).collect() });
            return Ok(dst);
        }
        self.b.emit(Op::NewSized { dst, kind: abi::MAP, items: items as u32, keys: keys as u32 });
        let mut index = 1usize;
        let mut pending: Vec<Reg> = Vec::new();
        for (i, f) in fields.iter().enumerate() {
            match f {
                TableField::Item(x) if i + 1 == fields.len() && x.is_multi() => {
                    self.multi(x, Results::Open)?;
                    let items = Args { regs: std::mem::take(&mut pending), open: true };
                    self.b.emit(Op::SetRun { on: dst, at: index as u32, items });
                }
                TableField::Item(x) => {
                    pending.push(self.expr(x)?);
                    if pending.len() == LIST_BATCH {
                        self.flush(dst, &mut index, &mut pending);
                    }
                }
                TableField::Pair(k, v) => match &k.kind {
                    ExprKind::Str(s) => {
                        let val = self.expr(v)?;
                        self.b.emit(Op::SetField { on: dst, name: Const::Text(s.to_vec()), src: val });
                    }
                    _ => {
                        let key = self.operand_of(k, false)?;
                        let val = self.expr(v)?;
                        let key = self.read(key);
                        self.b.emit(Op::SetIndex { on: dst, key, src: val });
                    }
                },
            }
        }
        if !pending.is_empty() {
            self.flush(dst, &mut index, &mut pending);
        }
        Ok(dst)
    }

    fn flush(&mut self, on: Reg, index: &mut usize, pending: &mut Vec<Reg>) {
        let at = *index;
        *index += pending.len();
        let items = Args::from(std::mem::take(pending));
        self.b.emit(Op::SetRun { on, at: at as u32, items });
    }

    fn if_expr(&mut self, arms: &[(Option<LocalId>, Expr, Expr)], els: &Expr) -> R<Reg> {
        let dst = self.b.reg();
        let end = self.b.label();
        for (bind, cond, val) in arms {
            let (mark, scope) = (self.b.mark(), self.scope.len());
            let next = self.cond_bind(*bind, cond)?;
            let v = self.expr(val)?;
            self.b.copy(dst, v);
            self.end_scope(scope);
            self.b.release(mark);
            self.b.jump(end);
            for l in next {
                self.b.bind(l);
            }
        }
        let v = self.expr(els)?;
        self.b.copy(dst, v);
        self.b.bind(end);
        Ok(dst)
    }

    /// A call or `...` whose values go to `results`.
    pub(crate) fn multi(&mut self, e: &Expr, results: Results) -> R<()> {
        if let ExprKind::Vararg = e.kind {
            self.b.emit(Op::Varargs { results });
            return Ok(());
        }
        self.call(e, results)
    }

    /// A call with its results going to `results`.
    pub(crate) fn call(&mut self, e: &Expr, results: Results) -> R<()> {
        let (callee, args) = self.callee(e)?;
        self.b.emit(Op::Call { callee, receiver: None, args, results });
        Ok(())
    }

    /// `return e`, where the called function takes the place of this one.
    pub(crate) fn tail_call(&mut self, e: &Expr) -> R<()> {
        let (callee, args) = self.callee(e)?;
        self.b.emit(Op::TailCall { callee, receiver: None, args });
        Ok(())
    }

    /// What the call `e` calls, and with what. A method's receiver is passed as the first argument.
    fn callee(&mut self, e: &Expr) -> R<(Reg, Args)> {
        self.check_stack(e.line)?;
        Ok(match &e.kind {
            ExprKind::Call(f, args) => {
                let callee = self.expr(f)?;
                self.fits_call(args, 1, e.line)?;
                let args = self.values(args, true)?;
                self.line(e.line);
                (callee, args)
            }
            ExprKind::Method(o, name, args) => {
                self.fits_call(args, 2, e.line)?;
                let d = self.b.regs(2);
                let on = self.expr(o)?;
                self.b.emit(Op::Method { dst: d, on, name: Const::Text(name.as_bytes().to_vec()) });
                let mut args = self.values(args, true)?;
                args.regs.insert(0, d + 1);
                self.line(e.line);
                (d, args)
            }
            ExprKind::PrivateMethod(o, r, args) => {
                self.fits_call(args, 2, e.line)?;
                let (cls, member) = self.private_target(r, e.line)?;
                let d = self.b.regs(2);
                let on = self.expr(o)?;
                let c = self.expr(cls)?;
                self.b.copy(d + 1, on);
                self.b.emit(Op::GetPrivate { dst: d, on, class: c, member });
                let mut args = self.values(args, true)?;
                args.regs.insert(0, d + 1);
                self.line(e.line);
                (d, args)
            }
            _ => return self.fail(e.line, "internal compiler error: not a call"),
        })
    }

    /// The values of an expression list. With `open`, a trailing call or `...` contributes all of
    /// its values; otherwise every expression gives one.
    pub(crate) fn values(&mut self, exprs: &[Expr], open: bool) -> R<Args> {
        self.fits(exprs.len(), exprs.first().map_or(0, |e| e.line))?;
        let mut regs = Vec::with_capacity(exprs.len());
        for (i, x) in exprs.iter().enumerate() {
            if open && i + 1 == exprs.len() && x.is_multi() {
                self.multi(x, Results::Open)?;
                return Ok(Args { regs, open: true });
            }
            regs.push(self.expr(x)?);
        }
        Ok(Args::from(regs))
    }

    /// Exactly `n` values of an expression list, in fresh registers; missing ones are nil.
    pub(crate) fn adjust(&mut self, exprs: &[Expr], n: usize) -> R<Vec<Reg>> {
        self.fits(n, exprs.first().map_or(0, |e| e.line))?;
        let mut regs = Vec::with_capacity(n);
        for (i, x) in exprs.iter().enumerate() {
            let last_multi = i + 1 == exprs.len() && x.is_multi();
            if last_multi && i < n {
                let first = self.b.regs(n - i);
                self.multi(x, Results::To { first, count: n - i })?;
                regs.extend(first..first + n - i);
            } else if last_multi {
                self.multi(x, Results::NONE)?;
            } else if i < n {
                regs.push(self.fresh(x)?);
            } else {
                self.expr(x)?;
            }
        }
        while regs.len() < n {
            regs.push(self.literal(Const::Nil));
        }
        Ok(regs)
    }

    /// Jumps (returned, to bind) taken when the truth of `e` is `when`; falls through otherwise.
    pub(crate) fn cond_jump(&mut self, e: &Expr, when: bool) -> R<Vec<Label>> {
        self.check_stack(e.line)?;
        if let Some(truth) = literal_truth(e) {
            if truth != when {
                return Ok(Vec::new());
            }
            let l = self.b.label();
            self.b.jump(l);
            return Ok(vec![l]);
        }
        match &e.kind {
            ExprKind::Paren(x) => self.cond_jump(x, when),
            ExprKind::Un(UnOp::Not, x) => self.cond_jump(x, !when),
            ExprKind::Bin(op @ (BinOp::And | BinOp::Or), l, r) => {
                let short = (*op == BinOp::Or) == when;
                if short {
                    let mut v = self.cond_jump(l, when)?;
                    v.extend(self.cond_jump(r, when)?);
                    Ok(v)
                } else {
                    let skip = self.cond_jump(l, !when)?;
                    let v = self.cond_jump(r, when)?;
                    for s in skip {
                        self.b.bind(s);
                    }
                    Ok(v)
                }
            }
            ExprKind::Bin(op, l, r) if compare_op(*op).is_some() => {
                let guard = matches!(op, BinOp::Eq | BinOp::Ne);
                let a = self.operand_of(l, guard)?;
                let b = self.expr_in(r, guard)?;
                let a = self.read(a);
                let to = self.b.label();
                let op = compare_op(*op).unwrap_or(Compare::Eq);
                self.b.emit(Op::BranchCompare { op, lhs: a, rhs: b, when, to });
                Ok(vec![to])
            }
            _ => {
                let r = self.expr_in(e, true)?;
                Ok(vec![self.jump_if(r, when)])
            }
        }
    }

    /// The condition of an `if` arm or a `while`, optionally binding its value to a local: jumps out
    /// when it is false.
    pub(crate) fn cond_bind(&mut self, bind: Option<LocalId>, cond: &Expr) -> R<Vec<Label>> {
        match bind {
            None => self.cond_jump(cond, false),
            Some(id) => {
                let v = self.expr(cond)?;
                let r = self.b.reg();
                self.init(id, r, v);
                Ok(vec![self.jump_if(v, false)])
            }
        }
    }

    pub(crate) fn jump_if(&mut self, test: Reg, when: bool) -> Label {
        let l = self.b.label();
        self.b.branch(test, when, l);
        l
    }

    /// A function value into `dst`. Its captures are registers of this function, or its own upvalues.
    /// `own`: the local that it is the first value of.
    pub(crate) fn closure(&mut self, f: &Rc<FuncBody>, name: &str, dst: Reg, line: u32, own: Option<LocalId>) -> R<()> {
        let mut captures = Vec::with_capacity(f.upvals.len());
        let mut up = Upvalues::default();
        for (i, (_, src)) in f.upvals.iter().enumerate() {
            match *src {
                UpvalSource::Local(id) => {
                    if own == Some(id) && !self.cell[id as usize] {
                        up.itself = Some(i);
                    } else {
                        captures.push(Capture::Reg(self.variable(id, line)?));
                    }
                    up.cell.push(self.cell[id as usize]);
                    up.steady.push(self.steady[id as usize]);
                }
                UpvalSource::Upval(j) => {
                    if self.up.itself == Some(j as usize) {
                        let r = self.b.reg();
                        self.b.emit(Op::Running { dst: r });
                        captures.push(Capture::Reg(r));
                    } else {
                        captures.push(Capture::Outer(self.up.place(j)));
                    }
                    up.cell.push(self.up.cell[j as usize]);
                    up.steady.push(self.up.steady[j as usize]);
                }
            }
        }
        let sharing = self.sharing(f, own);
        let function = super::function::compile(self.unit, f, name, up, false, sharing)?;
        self.line(line);
        self.b.emit(Op::Closure { dst, function, captures });
        Ok(())
    }
}

pub(super) fn unparen(e: &Expr) -> &Expr {
    match &e.kind {
        ExprKind::Paren(x) => unparen(x),
        _ => e,
    }
}

/// The names of a table constructor whose fields are all `name = value`, each name once.
fn named_fields(fields: &[TableField]) -> Option<Vec<&[u8]>> {
    const MOST: usize = 16;
    if fields.is_empty() || fields.len() > MOST { return None; }
    let mut names: Vec<&[u8]> = Vec::with_capacity(fields.len());
    for f in fields {
        let TableField::Pair(k, _) = f else { return None };
        let ExprKind::Str(name) = &k.kind else { return None };
        if names.contains(&&name[..]) { return None; }
        names.push(name);
    }
    Some(names)
}
