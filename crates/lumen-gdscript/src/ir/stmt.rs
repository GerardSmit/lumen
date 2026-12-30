//! Statements: blocks, variables, assignments, control flow, loops and `match`.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Args, Compare, Const, Label, Op, Operand, Reg};

use super::expr::Name;
use super::function::LoopLabels;
use super::plan::Ty;
use super::Lower;
use crate::ast::{self, BinOp, Expr, ExprKind, Pattern, Stmt, StmtKind, VarDecl};
use crate::value::vt;

pub fn arith_of(op: BinOp) -> Option<Arith> {
    Some(match op {
        BinOp::Add => Arith::Add,
        BinOp::Sub => Arith::Sub,
        BinOp::Mul => Arith::Mul,
        BinOp::Div => Arith::Div,
        BinOp::Mod => Arith::Mod,
        BinOp::Pow => Arith::Pow,
        BinOp::Shl => Arith::Shl,
        BinOp::Shr => Arith::Shr,
        BinOp::BitAnd => Arith::And,
        BinOp::BitOr => Arith::Or,
        BinOp::BitXor => Arith::Xor,
        _ => return None,
    })
}

impl Lower<'_> {
    pub fn block(&mut self, body: &[Stmt]) -> Result<(), String> {
        self.body().open_scope();
        for s in body {
            self.stmt(s)?;
        }
        self.body().close_scope();
        Ok(())
    }

    fn stmt(&mut self, s: &Stmt) -> Result<(), String> {
        self.at(s.line, 0);
        match &s.kind {
            StmtKind::Pass | StmtKind::Breakpoint => Ok(()),
            StmtKind::Expr(Expr { kind: ExprKind::Assign { target, op, value }, .. }) => self.assign(target, *op, value, s.line),
            StmtKind::Expr(e) => {
                let r = self.b().reg();
                self.expr_to(e, r)?;
                Ok(())
            }
            StmtKind::Var(v) => self.var_stmt(v, s.line),
            StmtKind::Const(c) => {
                let r = self.b().reg();
                let t = self.expr_to(&c.value, r)?;
                let ty = match &c.ty {
                    Some(t) => self.resolve_type(t, c.line)?,
                    None => t,
                };
                self.guarantee(r, &ty);
                self.body().declare(c.name.clone(), r, ty);
                Ok(())
            }
            StmtKind::Assign { target, op, value } => self.assign(target, *op, value, s.line),
            StmtKind::If { cond, then, elifs, other } => {
                let end = self.b().label();
                let mut next = self.b().label();
                self.cond_false(cond, next)?;
                self.block(then)?;
                self.b().jump(end);
                for (c, body) in elifs {
                    self.b().bind(next);
                    next = self.b().label();
                    self.cond_false(c, next)?;
                    self.block(body)?;
                    self.b().jump(end);
                }
                self.b().bind(next);
                if let Some(o) = other {
                    self.block(o)?;
                }
                self.b().bind(end);
                Ok(())
            }
            StmtKind::While { cond, body } => {
                let (cont, brk) = (self.b().label(), self.b().label());
                self.b().bind(cont);
                self.cond_false(cond, brk)?;
                self.b().open_targets(&[brk, cont]);
                self.body().loops.push(LoopLabels { brk, cont });
                let r = self.block(body);
                self.body().loops.pop();
                self.b().close_targets();
                r?;
                self.b().jump(cont);
                self.b().bind(brk);
                Ok(())
            }
            StmtKind::For { var, ty, iter, body } => self.for_stmt(var, ty.as_ref(), iter, body, s.line),
            StmtKind::Match { subject, branches } => self.match_stmt(subject, branches),
            StmtKind::Return(e) => {
                let ret = self.body().ret.clone();
                let r = match e {
                    None => {
                        let r = self.b().reg();
                        self.b().constant(r, Const::Nil);
                        r
                    }
                    Some(e) => {
                        let (r, t) = self.expr(e)?;
                        let x = self.b().reg();
                        self.b().copy(x, r);
                        if matches!(ret, Ty::Void) {
                            self.b().constant(x, Const::Nil);
                        } else if !ret.is_any() && !matches!(ret, Ty::Nil) && !t_assignable(&t, &ret) {
                            self.convert(x, &ret);
                        }
                        x
                    }
                };
                self.b().exit_return(Args::one(r));
                Ok(())
            }
            StmtKind::Break => match self.body().loops.last().copied() {
                Some(l) => {
                    self.b().exit(l.brk);
                    Ok(())
                }
                None => Err(Self::error(s.line, "Cannot use \"break\" outside of a loop.")),
            },
            StmtKind::Continue => match self.body().loops.last().copied() {
                Some(l) => {
                    self.b().exit(l.cont);
                    Ok(())
                }
                None => Err(Self::error(s.line, "Cannot use \"continue\" outside of a loop.")),
            },
            StmtKind::Assert { cond, msg } => {
                let (rc, _) = self.expr(cond)?;
                let rm = self.b().reg();
                match msg {
                    Some(m) => {
                        self.expr_to(m, rm)?;
                    }
                    None => self.b().constant(rm, Const::Nil),
                }
                let t = self.b().regs(2);
                self.b().copy(t, rc);
                self.b().copy(t + 1, rm);
                self.b().library(t, Intrinsic::Assert, [t, t + 1]);
                Ok(())
            }
        }
    }

    /// Evaluate `cond` and continue when it is true, or jump to `to` when it is false.
    fn cond_false(&mut self, cond: &Expr, to: Label) -> Result<(), String> {
        if let Some(v) = self.fold(cond, 0) {
            if !crate::ops::truthy(&v) {
                self.b().jump(to);
            }
            return Ok(());
        }
        let (r, _) = self.expr(cond)?;
        self.b().branch(r, false, to);
        Ok(())
    }

    fn var_stmt(&mut self, v: &VarDecl, line: u32) -> Result<(), String> {
        let declared = match &v.ty {
            Some(t) => Some(self.resolve_type(t, line)?),
            None => None,
        };
        let reg = self.b().reg();
        let mut ty = declared.clone().unwrap_or(Ty::Any);
        match &v.value {
            Some(e) => {
                let t = self.expr_to(e, reg)?;
                if v.infer {
                    ty = t;
                } else if let Some(d) = &declared {
                    if !t_assignable(&t, d) || matches!(d, Ty::Array(_) | Ty::Dict(..)) {
                        self.convert(reg, d);
                    }
                    self.guarantee(reg, d);
                }
            }
            None => self.default_into(reg, &ty),
        }
        self.body().declare(v.name.clone(), reg, ty);
        Ok(())
    }

    /// Give `reg` the value a variable of type `ty` holds before it is assigned.
    pub fn default_into(&mut self, reg: Reg, ty: &Ty) {
        match ty {
            Ty::Builtin(vt::BOOL) => self.b().constant(reg, Const::Bool(false)),
            Ty::Builtin(vt::INT) | Ty::Enum => self.b().constant(reg, Const::Int(0)),
            Ty::Builtin(vt::FLOAT) => self.b().constant(reg, Const::Num(0.0)),
            Ty::Builtin(vt::STRING) | Ty::Builtin(vt::STRING_NAME) | Ty::Builtin(vt::NODE_PATH) => self.b().constant(reg, Const::text("")),
            Ty::Builtin(vt::ARRAY) | Ty::Array(_) => self.b().emit(Op::New { dst: reg, kind: abi::LIST, items: vec![] }),
            Ty::Builtin(vt::DICTIONARY) | Ty::Dict(..) => self.b().emit(Op::New { dst: reg, kind: abi::MAP, items: vec![] }),
            Ty::Builtin(id) => {
                if !self.zero_value(reg, *id) {
                    self.b().constant(reg, Const::Nil);
                }
            }
            _ => self.b().constant(reg, Const::Nil),
        }
    }

    /// The assignment `target op= value`.
    pub fn assign(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, line: u32) -> Result<(), String> {
        let mark = self.b().mark();
        let r = self.assign_inner(target, op, value, line);
        self.b().release(mark);
        r
    }

    /// The value to store: `value`, or `target op value` computed from the target's current value in `cur`.
    fn new_value(&mut self, op: Option<BinOp>, value: &Expr, cur: Option<Reg>) -> Result<(Reg, Ty), String> {
        let (rv, tv) = self.expr(value)?;
        match (op, cur) {
            (None, _) => Ok((rv, tv)),
            (Some(o), Some(c)) => {
                let dst = self.b().reg();
                self.binary_regs(o, c, rv, dst)?;
                Ok((dst, Ty::Any))
            }
            (Some(_), None) => Err(Self::error(value.line, "a compound assignment the dynamic tier cannot build")),
        }
    }

    /// Like `new_value` for a member: its current value is read after `value` ran, which may change it.
    fn new_value_late(&mut self, op: Option<BinOp>, value: &Expr, cur: Reg, on: Reg, key: &str) -> Result<(Reg, Ty), String> {
        let (rv, tv) = self.expr(value)?;
        let Some(o) = op else { return Ok((rv, tv)) };
        self.b().get_field(cur, on, Const::text(key));
        let dst = self.b().reg();
        self.binary_regs(o, cur, rv, dst)?;
        Ok((dst, Ty::Any))
    }

    pub fn binary_regs(&mut self, op: BinOp, a: Reg, b: Reg, dst: Reg) -> Result<(), String> {
        if let Some(arith) = arith_of(op) {
            self.b().binary(dst, arith, a, Operand::Reg(b));
            return Ok(());
        }
        Err(Self::error(0, format!("the operator {} cannot be used in an assignment", op.text())))
    }

    fn assign_inner(&mut self, target: &Expr, op: Option<BinOp>, value: &Expr, line: u32) -> Result<(), String> {
        match &target.kind {
            ExprKind::Ident(n) => {
                let Some(name) = self.resolve(n, line)? else {
                    return Err(Self::error(line, format!("Identifier \"{n}\" not declared in the current scope.")));
                };
                match name {
                    Name::Reg(r, ty) => {
                        let cur = op.map(|_| r);
                        let (v, t) = self.new_value(op, value, cur)?;
                        self.b().copy(r, v);
                        if op.is_none() && !t_assignable(&t, &ty) {
                            self.convert(r, &ty);
                        }
                        self.guarantee(r, &ty);
                        Ok(())
                    }
                    Name::Capture(..) => {
                        self.new_value(op, value, None).map(|_| ())
                    }
                    Name::Field(field, ty) => {
                        let key = self.access_key_of(&field);
                        let me = self.self_reg();
                        let cur = self.b().reg();
                        let (v, t) = self.new_value_late(op, value, cur, me, &key)?;
                        let v = self.coerced(v, &t, &ty);
                        self.b().set_field(me, Const::text(&key), v);
                        Ok(())
                    }
                    Name::Member(c, member, ty) => {
                        let class = self.b().reg();
                        self.load_class(c, class);
                        let key = self.access_key_of(&member);
                        let cur = self.b().reg();
                        let (v, t) = self.new_value_late(op, value, cur, class, &key)?;
                        let v = self.coerced(v, &t, &ty);
                        self.b().set_field(class, Const::text(&key), v);
                        Ok(())
                    }
                    Name::Class(_) | Name::Method(_) | Name::Signal | Name::Global(_) => {
                        Err(Self::error(line, "Cannot assign a new value to a constant."))
                    }
                }
            }
            ExprKind::SelfRef => Err(Self::error(line, "Cannot assign a new value to a constant.")),
            ExprKind::Attr { e: obj, name } => {
                if let Some(c) = self.static_class(obj)? {
                    let class = self.b().reg();
                    self.load_class(c, class);
                    let cur = self.b().reg();
                    let key = self.access_key_of(name);
                    let (v, t) = self.new_value_late(op, value, cur, class, &key)?;
                    let ty = self.static_member_ty(c, name);
                    let v = self.coerced(v, &t, &ty);
                    self.b().set_field(class, Const::text(&key), v);
                    return Ok(());
                }
                let base = self.b().reg();
                let ty = self.expr_to(obj, base)?;
                let cur = self.b().reg();
                if op.is_some() {
                    self.b().get_field(cur, base, Const::text(name));
                }
                let (v, _) = self.new_value(op, value, op.map(|_| cur))?;
                // An object is shared, not copied: nothing to write back, and a setter may have
                // replaced what `obj` names.
                if matches!(ty, Ty::Class(_) | Ty::Native(_)) {
                    self.b().set_field(base, Const::text(name), v);
                    return Ok(());
                }
                self.store_member(obj, base, name, v)
            }
            ExprKind::Index { e: obj, idx } => {
                let base = self.b().reg();
                self.expr_to(obj, base)?;
                let key = self.b().reg();
                self.expr_to(idx, key)?;
                let cur = self.b().reg();
                if op.is_some() {
                    self.b().emit(Op::GetIndex { dst: cur, on: base, key });
                }
                let (v, _) = self.new_value(op, value, op.map(|_| cur))?;
                self.b().emit(Op::CopyValue { dst: base, src: base });
                self.b().emit(Op::SetIndex { on: base, key, src: v });
                self.write_back(obj, base, line)
            }
            ExprKind::Call { .. } => Err(Self::error(line, "Cannot assign to a function call.")),
            _ => Err(Self::error(line, "Assignment is not allowed inside an expression.")),
        }
    }

    /// Store `v` into member `name` of the value in `base`, which is a copy when it is a value type,
    /// and write the copy back to the place `obj` names.
    fn store_member(&mut self, obj: &Expr, base: Reg, name: &str, v: Reg) -> Result<(), String> {
        self.b().emit(Op::CopyValue { dst: base, src: base });
        self.b().set_field(base, Const::text(name), v);
        self.write_back(obj, base, obj.line)
    }

    /// Store `reg` (a changed copy of the value `e` names) back into `e`, when `e` is assignable.
    fn write_back(&mut self, e: &Expr, reg: Reg, line: u32) -> Result<(), String> {
        match &e.kind {
            ExprKind::Ident(n) => match self.resolve(n, line)? {
                Some(Name::Reg(r, _)) => {
                    self.b().copy(r, reg);
                    Ok(())
                }
                Some(Name::Field(f, _)) => {
                    let key = self.access_key_of(&f);
                    let me = self.self_reg();
                    self.b().set_field(me, Const::text(&key), reg);
                    Ok(())
                }
                Some(Name::Member(c, m, _)) => {
                    let class = self.b().reg();
                    self.load_class(c, class);
                    let key = self.access_key_of(&m);
                    self.b().set_field(class, Const::text(&key), reg);
                    Ok(())
                }
                _ => Ok(()),
            },
            ExprKind::Attr { e: obj, name } => {
                let base = self.b().reg();
                self.expr_to(obj, base)?;
                self.store_member(obj, base, name, reg)
            }
            ExprKind::Index { e: obj, idx } => {
                let base = self.b().reg();
                self.expr_to(obj, base)?;
                let key = self.b().reg();
                self.expr_to(idx, key)?;
                self.b().emit(Op::CopyValue { dst: base, src: base });
                self.b().emit(Op::SetIndex { on: base, key, src: reg });
                self.write_back(obj, base, line)
            }
            _ => Ok(()),
        }
    }

    /// The raw key inside the own setter of a property, the plain name elsewhere.
    fn access_key_of(&self, name: &str) -> Rc<str> {
        if self.bodies.last().is_some_and(|b| b.direct_writes.iter().any(|p| &**p == name)) {
            format!("@raw.{name}").into()
        } else {
            name.into()
        }
    }

    /// `v` converted to declared type `ty` when it is not already one.
    fn coerced(&mut self, v: Reg, t: &Ty, ty: &Ty) -> Reg {
        if !t_assignable(t, ty) && !ty.is_any() {
            let x = self.b().reg();
            self.b().copy(x, v);
            self.convert(x, ty);
            return x;
        }
        v
    }

    fn for_stmt(&mut self, var: &Rc<str>, ty: Option<&ast::TypeRef>, iter: &Expr, body: &[Stmt], line: u32) -> Result<(), String> {
        let vty = match ty {
            Some(t) => self.resolve_type(t, line)?,
            None => Ty::Any,
        };
        if let ExprKind::Call { callee, args } = &iter.kind {
            if matches!(&callee.kind, ExprKind::Ident(n) if &**n == "range") && (1..=3).contains(&args.len()) && matches!(self.resolve("range", line)?, Some(Name::Global(_))) {
                return self.for_range(var, &vty, args, body, line);
            }
        }
        self.body().open_scope();
        let it = self.b().reg();
        let src = self.b().reg();
        self.expr_to(iter, src)?;
        self.b().emit(Op::Iterate { dst: it, src, over: lumen_vm::ir::Over::Default });
        let (head, brk, cont) = (self.b().label(), self.b().label(), self.b().label());
        let elem = self.b().reg();
        let has = self.b().reg();
        self.b().bind(head);
        self.b().emit(Op::Next { dst: elem, iterator: it, has });
        self.b().branch(has, false, brk);
        self.b().open_targets(&[brk, cont]);
        self.body().open_scope();
        self.body().declare(var.clone(), elem, if vty.is_any() { Ty::Any } else { vty.clone() });
        self.guarantee(elem, &vty);
        self.body().loops.push(LoopLabels { brk, cont });
        let r = self.block(body);
        self.body().loops.pop();
        self.body().close_scope();
        self.b().close_targets();
        self.b().bind(cont);
        self.b().jump(head);
        self.b().bind(brk);
        self.body().close_scope();
        r
    }

    /// `for i in range(...)`: a counting loop over a limit, a step and an index.
    fn for_range(&mut self, var: &Rc<str>, vty: &Ty, args: &[Expr], body: &[Stmt], line: u32) -> Result<(), String> {
        self.body().open_scope();
        let at = self.b().regs(3);
        let (start, end, step) = match args {
            [end] => (None, end, None),
            [start, end] => (Some(start), end, None),
            [start, end, step] => (Some(start), end, Some(step)),
            _ => return Err(Self::error(line, "range takes one to three arguments")),
        };
        self.expr_to(end, at)?;
        match step {
            Some(s) => {
                self.expr_to(s, at + 1)?;
            }
            None => self.b().constant(at + 1, Const::Int(1)),
        }
        match start {
            Some(s) => {
                self.expr_to(s, at + 2)?;
            }
            None => self.b().constant(at + 2, Const::Int(0)),
        }
        for part in 0..3 {
            self.b().library(at + part, Intrinsic::ToInteger, [at + part]);
        }
        // The end of a range is not part of it, and the last index of a counting loop is.
        let one = self.b().reg();
        match step {
            Some(_) => self.b().library(one, Intrinsic::Sign, [at + 1]),
            None => self.b().constant(one, Const::Int(1)),
        }
        self.b().binary(at, Arith::Sub, at, Operand::Reg(one));
        let (brk, cont, head) = (self.b().label(), self.b().label(), self.b().label());
        if step.is_some() {
            let zero = self.b().reg();
            self.b().constant(zero, Const::Int(0));
            self.b().emit(Op::BranchCompare { op: Compare::Eq, lhs: at + 1, rhs: zero, when: true, to: brk });
        }
        self.b().emit(Op::ForPrep { at, exit: brk });
        self.b().bind(head);
        self.b().open_targets(&[brk, cont]);
        self.body().open_scope();
        let v = self.b().reg();
        self.b().copy(v, at + 2);
        self.body().declare(var.clone(), v, if vty.is_any() { Ty::Builtin(vt::INT) } else { vty.clone() });
        self.guarantee(v, vty);
        self.body().loops.push(LoopLabels { brk, cont });
        let r = self.block(body);
        self.body().loops.pop();
        self.body().close_scope();
        self.b().close_targets();
        self.b().bind(cont);
        self.b().emit(Op::ForLoop { at, body: head });
        self.b().bind(brk);
        self.body().close_scope();
        r
    }

    fn match_stmt(&mut self, subject: &Expr, branches: &[ast::MatchBranch]) -> Result<(), String> {
        let subj = self.b().reg();
        self.expr_to(subject, subj)?;
        let end = self.b().label();
        for br in branches {
            self.body().open_scope();
            let mut binds = Vec::new();
            for p in &br.patterns {
                collect_binds(p, &mut binds);
            }
            let regs: Vec<(Rc<str>, Reg)> = binds.into_iter().map(|n| (n, self.b().reg())).collect();
            for (n, r) in &regs {
                self.body().declare(n.clone(), *r, Ty::Any);
            }
            let (matched, next) = (self.b().label(), self.b().label());
            for p in &br.patterns {
                let miss = self.b().label();
                self.pattern(p, subj, miss)?;
                self.b().jump(matched);
                self.b().bind(miss);
            }
            self.b().jump(next);
            self.b().bind(matched);
            if let Some(g) = &br.guard {
                self.cond_false(g, next)?;
            }
            self.block(&br.body)?;
            self.b().jump(end);
            self.b().bind(next);
            self.body().close_scope();
        }
        self.b().bind(end);
        Ok(())
    }

    /// Test `value` against pattern `p`. Falls through on a match, jumps to `miss` otherwise.
    /// Variables of the pattern are the registers declared for the branch.
    fn pattern(&mut self, p: &Pattern, value: Reg, miss: Label) -> Result<(), String> {
        match p {
            Pattern::Wildcard => Ok(()),
            Pattern::Bind(name, _) => {
                let r = self.body().local(name).map(|l| l.reg).ok_or_else(|| Self::error(0, format!("unbound pattern variable {name}")))?;
                self.b().copy(r, value);
                Ok(())
            }
            Pattern::Lit(e) | Pattern::Expr(e) => {
                let (r, _) = self.expr(e)?;
                let t = self.b().reg();
                self.b().compare(t, Compare::Strict, value, r);
                self.b().branch(t, false, miss);
                Ok(())
            }
            Pattern::Array(items, open) => {
                let t = self.b().reg();
                self.type_test_reg(&Ty::Builtin(vt::ARRAY), value, t);
                self.b().branch(t, false, miss);
                self.length_test(value, items.len(), *open, miss);
                for (i, it) in items.iter().enumerate() {
                    if matches!(it, Pattern::Wildcard) {
                        continue;
                    }
                    let elem = self.b().reg();
                    let key = self.b().reg();
                    self.b().constant(key, Const::Int(i as i64));
                    self.b().emit(Op::GetIndex { dst: elem, on: value, key });
                    self.pattern(it, elem, miss)?;
                }
                Ok(())
            }
            Pattern::Dict(items, open) => {
                let t = self.b().reg();
                self.type_test_reg(&Ty::Builtin(vt::DICTIONARY), value, t);
                self.b().branch(t, false, miss);
                self.length_test(value, items.len(), *open, miss);
                for (k, vp) in items {
                    let (key, _) = self.expr(k)?;
                    let has = self.b().reg();
                    self.b().emit(Op::Contains { dst: has, item: key, on: value });
                    self.b().branch(has, false, miss);
                    if let Some(vp) = vp {
                        if !matches!(vp, Pattern::Wildcard) {
                            let elem = self.b().reg();
                            self.b().emit(Op::GetIndex { dst: elem, on: value, key });
                            self.pattern(vp, elem, miss)?;
                        }
                    }
                }
                Ok(())
            }
        }
    }

    fn type_test_reg(&mut self, t: &Ty, value: Reg, dst: Reg) {
        let _ = self.type_test(t, value, dst, 0);
    }

    /// The length of a collection: exactly `n`, or at least `n` when `open`.
    fn length_test(&mut self, value: Reg, n: usize, open: bool, miss: Label) {
        let (len, want, ok) = (self.b().reg(), self.b().reg(), self.b().reg());
        self.b().emit(Op::Length { dst: len, src: value });
        self.b().constant(want, Const::Int(n as i64));
        self.b().compare(ok, if open { Compare::Ge } else { Compare::Eq }, len, want);
        self.b().branch(ok, false, miss);
    }
}

fn t_assignable(from: &Ty, to: &Ty) -> bool {
    match (from, to) {
        (_, Ty::Any) => true,
        (Ty::Builtin(a), Ty::Builtin(b)) => a == b,
        (Ty::Array(_), Ty::Builtin(vt::ARRAY)) | (Ty::Dict(..), Ty::Builtin(vt::DICTIONARY)) => true,
        (Ty::Class(a), Ty::Class(b)) => a == b,
        (Ty::Enum, Ty::Enum) => true,
        (Ty::Builtin(vt::INT), Ty::Enum) | (Ty::Enum, Ty::Builtin(vt::INT)) => true,
        _ => from == to,
    }
}

fn collect_binds(p: &Pattern, out: &mut Vec<Rc<str>>) {
    match p {
        Pattern::Bind(n, _) => {
            if !out.iter().any(|m| m == n) {
                out.push(n.clone());
            }
        }
        Pattern::Array(items, _) => items.iter().for_each(|i| collect_binds(i, out)),
        Pattern::Dict(items, _) => items.iter().filter_map(|(_, p)| p.as_ref()).for_each(|i| collect_binds(i, out)),
        _ => {}
    }
}
