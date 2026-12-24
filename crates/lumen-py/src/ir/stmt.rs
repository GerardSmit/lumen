//! Statements: assignments, loops, `with`, exceptions, imports, and the definitions of functions
//! and type aliases.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Arith, Compare, Const, Op, Operand, Over, Reg, Spread};

use super::function::{free_names, Body, Fx, Var};
use super::{def_key, fail, R};
use crate::ast::{Alias, BinOp, Constant, ExceptHandler, Expr, ExprKind, FunctionDef, Pos, Stmt, StmtKind, TypeParam, WithItem};
use crate::import::dynamic::{self as tier, chain, load_global, resolve, table_global};
use crate::symtable::{type_params_key, ScopeKind};

fn arith(op: BinOp) -> Option<Arith> {
    Some(match op {
        BinOp::Add => Arith::Add,
        BinOp::Sub => Arith::Sub,
        BinOp::Mult => Arith::Mul,
        BinOp::Div => Arith::Div,
        BinOp::FloorDiv => Arith::IDiv,
        BinOp::Mod => Arith::Mod,
        BinOp::Pow => Arith::Pow,
        BinOp::LShift => Arith::Shl,
        BinOp::RShift => Arith::Shr,
        BinOp::BitOr => Arith::Or,
        BinOp::BitXor => Arith::Xor,
        BinOp::BitAnd => Arith::And,
        BinOp::MatMult => return None,
    })
}

/// Whether a loop test is always true, so that the loop has no exit test.
fn always_true(test: &Expr) -> bool {
    match &test.kind {
        ExprKind::Constant(Constant::True) => true,
        ExprKind::Constant(Constant::Int(s)) => &**s != "0",
        _ => false,
    }
}

impl<'c, 'a> Fx<'c, 'a> {
    /// The statements of a body, each with the registers it used released.
    pub fn stmts(&mut self, body: &'a [Stmt]) -> R<()> {
        for s in body {
            let mark = self.b.mark();
            self.stmt(s)?;
            self.b.release(mark);
        }
        Ok(())
    }

    fn stmt(&mut self, s: &'a Stmt) -> R<()> {
        self.at(s.pos);
        match &s.kind {
            StmtKind::Expr(e) if self.cx.displays && self.kind() == ScopeKind::Module => {
                let v = self.expr(e)?;
                let shown = self.helper("__display", vec![v]);
                self.b.emit(Op::Release { src: shown });
            }
            StmtKind::Expr(e) => {
                if !matches!(e.kind, ExprKind::Constant(_)) {
                    let v = self.expr(e)?;
                    if !matches!(e.kind, ExprKind::Name { .. }) {
                        self.b.emit(Op::Release { src: v });
                    }
                }
            }
            StmtKind::Pass | StmtKind::Global(_) | StmtKind::Nonlocal(_) => {}
            StmtKind::Assign { targets, value } => {
                let v = self.expr(value)?;
                for t in targets {
                    self.store_target(t, v)?;
                }
            }
            StmtKind::AugAssign { target, op, value } => self.aug_assign(target, *op, value)?,
            StmtKind::AnnAssign { target, value, .. } => self.ann_assign(s, target, value.as_ref())?,
            StmtKind::Delete(ts) => {
                for t in ts {
                    self.del_target(t)?;
                }
            }
            StmtKind::Return(v) => {
                let r = match v {
                    Some(v) => self.expr(v)?,
                    None => {
                        let n = self.b.reg();
                        self.b.constant(n, Const::Nil);
                        n
                    }
                };
                self.b.exit_return(Args::one(r));
            }
            StmtKind::If { test, body, orelse } => {
                let c = self.cond(test)?;
                let els = self.b.label();
                let end = self.b.label();
                self.b.branch(c, false, els);
                self.stmts(body)?;
                self.b.jump(end);
                self.b.bind(els);
                self.stmts(orelse)?;
                self.b.bind(end);
            }
            StmtKind::While { test, body, orelse } => {
                let top = self.b.here();
                let brk = self.b.label();
                let els = self.b.label();
                self.b.open_targets(&[top, brk]);
                self.loops.push((top, brk));
                if !always_true(test) {
                    let c = self.cond(test)?;
                    self.b.branch(c, false, els);
                }
                self.stmts(body)?;
                self.b.jump(top);
                self.b.close_targets();
                self.loops.pop();
                self.b.bind(els);
                self.stmts(orelse)?;
                self.b.bind(brk);
            }
            StmtKind::For { target, iter, body, orelse, is_async } => self.for_stmt(target, iter, body, orelse, *is_async)?,
            StmtKind::Break => {
                let Some(&(_, brk)) = self.loops.last() else { return fail(s.pos.line, "'break' outside loop") };
                self.b.exit(brk);
            }
            StmtKind::Continue => {
                let Some(&(top, _)) = self.loops.last() else { return fail(s.pos.line, "'continue' not properly in loop") };
                self.b.exit(top);
            }
            StmtKind::Raise { exc, cause } => self.raise_stmt(exc.as_ref(), cause.as_ref())?,
            StmtKind::Assert { test, msg } => {
                let c = self.cond(test)?;
                let ok = self.b.label();
                self.b.branch(c, true, ok);
                let t = self.b.regs(2);
                self.b.get_global(t, "AssertionError");
                match msg {
                    Some(m) => {
                        let mv = self.expr(m)?;
                        self.b.call(t, t, [mv]);
                    }
                    None => self.b.call(t, t, Args::none()),
                }
                self.b.emit(Op::Throw { value: t, keeps_frames: false });
                self.b.bind(ok);
            }
            StmtKind::Import(names) => {
                for a in names {
                    self.import_alias(a)?;
                }
            }
            StmtKind::ImportFrom { module, names, level } => self.import_from(module.as_deref(), names, *level)?,
            StmtKind::FunctionDef(f) => self.function_def(f, s.pos.line)?,
            StmtKind::ClassDef(c) => self.class_def(c, s.pos.line)?,
            StmtKind::TypeAlias { name, type_params, value } => self.type_alias(s, name, type_params, value)?,
            StmtKind::With { items, body, is_async } => self.with_items(items, body, *is_async)?,
            StmtKind::Try { body, handlers, orelse, finalbody, is_star } => {
                if finalbody.is_empty() {
                    self.try_except(body, handlers, orelse, *is_star)?;
                } else {
                    self.b.open_finally();
                    if handlers.is_empty() {
                        self.stmts(body)?;
                    } else {
                        self.try_except(body, handlers, orelse, *is_star)?;
                    }
                    let ending = self.b.begin_last();
                    self.finally_body(ending, finalbody)?;
                    self.b.end_last();
                }
            }
            StmtKind::Match { subject, cases } => self.match_stmt(subject, cases)?,
        }
        Ok(())
    }

    fn ann_assign(&mut self, s: &'a Stmt, target: &'a Expr, value: Option<&'a Expr>) -> R<()> {
        if let Some(v) = value {
            let r = self.expr(v)?;
            self.store_target(target, r)?;
        }
        if self.kind() != ScopeKind::Function {
            let key = s as *const Stmt as usize;
            if let Some(index) = self.ann_index.get(&key).copied().flatten() {
                let set = self.b.reg();
                self.name_load(set, "__conditional_annotations__")?;
                let i = self.b.reg();
                self.b.constant(i, Const::Int(i64::from(index)));
                self.b.emit(Op::Append { to: set, items: Args::one(i) });
            }
        } else if value.is_none() {
            if let ExprKind::Attribute { value, .. } | ExprKind::Subscript { value, .. } = &target.kind {
                self.expr(value)?;
            }
        }
        Ok(())
    }

    fn for_stmt(&mut self, target: &'a Expr, iter: &'a Expr, body: &'a [Stmt], orelse: &'a [Stmt], is_async: bool) -> R<()> {
        let v = self.expr(iter)?;
        let it = self.b.reg();
        if is_async {
            self.b.emit(Op::IterateAsync { dst: it, src: v });
        } else {
            self.b.emit(Op::Iterate { dst: it, src: v, over: Over::Default });
        }
        self.held.push((crate::jump::Slot::Iter, it));
        let top = self.b.here();
        let brk = self.b.label();
        let els = self.b.label();
        self.b.open_targets(&[top, brk]);
        self.loops.push((top, brk));
        let item = self.b.reg();
        let has = self.b.reg();
        if is_async {
            self.b.emit(Op::NextAsync { dst: item, iterator: it, has });
        } else {
            self.b.emit(Op::Next { dst: item, iterator: it, has });
        }
        self.b.branch(has, false, els);
        self.store_target(target, item)?;
        self.stmts(body)?;
        self.b.jump(top);
        self.b.close_targets();
        self.loops.pop();
        self.b.bind(els);
        self.stmts(orelse)?;
        self.b.bind(brk);
        Ok(())
    }

    fn raise_stmt(&mut self, exc: Option<&'a Expr>, cause: Option<&'a Expr>) -> R<()> {
        match (exc, cause) {
            (None, _) => {
                let t = if self.cx.interp {
                    self.helper("__reraise", vec![])
                } else {
                    let t = self.b.reg();
                    self.b.get_global(t, "__handled");
                    t
                };
                self.b.emit(Op::Throw { value: t, keeps_frames: false });
            }
            (Some(e), None) => {
                let v = self.expr(e)?;
                let t = self.helper("__exc", vec![v]);
                self.b.emit(Op::Throw { value: t, keeps_frames: false });
            }
            (Some(e), Some(c)) => {
                let v = self.expr(e)?;
                let cv = self.expr(c)?;
                let t = self.helper("__raise_from", vec![v, cv]);
                self.b.emit(Op::Throw { value: t, keeps_frames: false });
            }
        }
        Ok(())
    }

    fn import_alias(&mut self, a: &'a Alias) -> R<()> {
        if self.cx.interp {
            return self.runtime_import_alias(a);
        }
        let aliased = a.asname.is_some();
        let r = match self.import_plan(&a.name, 0, &[], aliased) {
            Ok((loads, shown)) => self.load_modules(&loads, &shown),
            Err(why) if self.cx.natives.contains(&*a.name) => self.native_module(&a.name, &why)?,
            Err(why) => return self.raise_missing(&why),
        };
        let bind = match &a.asname {
            Some(n) => n.to_string(),
            None => a.name.split('.').next().unwrap_or("").to_owned(),
        };
        self.name_store(&bind, r)
    }

    fn import_from(&mut self, module: Option<&str>, names: &'a [Alias], level: u32) -> R<()> {
        if self.cx.interp {
            return self.runtime_import_from(module, names, level);
        }
        let from: Vec<String> = names.iter().map(|a| a.name.to_string()).collect();
        let name = module.unwrap_or("");
        let m = match self.import_plan(name, level, &from, true) {
            Ok((loads, shown)) => self.load_modules(&loads, &shown),
            Err(why) if level == 0 && self.cx.natives.contains(name) => self.native_module(name, &why)?,
            Err(why) => return self.raise_missing(&why),
        };
        if names.len() == 1 && &*names[0].name == "*" {
            let dest = self.b.reg();
            match self.module.clone() {
                Some(current) => self.b.get_global(dest, table_global(&current).as_str()),
                None => self.b.constant(dest, Const::Nil),
            }
            let f = self.b.reg();
            self.b.get_global(f, "__import_star");
            let out = self.b.reg();
            self.b.call(out, f, [m, dest]);
            return Ok(());
        }
        for a in names {
            let key = self.b.reg();
            self.b.constant(key, Const::text(&a.name));
            let f = self.b.reg();
            self.b.get_global(f, "__import_from");
            let v = self.b.reg();
            self.b.call(v, f, [m, key]);
            let bind = a.asname.clone().unwrap_or_else(|| a.name.clone());
            self.name_store(&bind, v)?;
        }
        Ok(())
    }

    /// `import a.b.c`, `import a.b as x`: the interpreter's own import.
    fn runtime_import_alias(&mut self, a: &'a Alias) -> R<()> {
        let name = self.b.reg();
        self.b.constant(name, Const::text(&a.name));
        let level = self.b.reg();
        self.b.constant(level, Const::Int(0));
        let from = self.b.reg();
        self.b.constant(from, Const::Nil);
        let mut m = self.helper("__import_name", vec![name, level, from]);
        let bind = match &a.asname {
            Some(n) => {
                for part in a.name.split('.').skip(1) {
                    let key = self.b.reg();
                    self.b.constant(key, Const::text(part));
                    m = self.helper("__import_from", vec![m, key]);
                }
                n.to_string()
            }
            None => a.name.split('.').next().unwrap_or("").to_owned(),
        };
        self.name_store(&bind, m)
    }

    /// `from a import b, c` and `from a import *`: the interpreter's own import.
    fn runtime_import_from(&mut self, module: Option<&str>, names: &'a [Alias], level: u32) -> R<()> {
        let name = self.b.reg();
        self.b.constant(name, Const::text(module.unwrap_or("")));
        let lv = self.b.reg();
        self.b.constant(lv, Const::Int(i64::from(level)));
        let items: Vec<Reg> = names
            .iter()
            .map(|a| {
                let r = self.b.reg();
                self.b.constant(r, Const::text(&a.name));
                r
            })
            .collect();
        let from = self.b.reg();
        self.b.emit(Op::New { dst: from, kind: abi::TUPLE, items });
        let m = self.helper("__import_name", vec![name, lv, from]);
        if names.len() == 1 && &*names[0].name == "*" {
            let dest = self.b.reg();
            self.b.library(dest, Intrinsic::Globals, Args::none());
            self.helper("__import_star", vec![m, dest]);
            return Ok(());
        }
        for a in names {
            let key = self.b.reg();
            self.b.constant(key, Const::text(&a.name));
            let v = self.helper("__import_from", vec![m, key]);
            let bind = a.asname.clone().unwrap_or_else(|| a.name.clone());
            self.name_store(&bind, v)?;
        }
        Ok(())
    }

    /// The modules an import runs, in order, and the global that holds the module it binds. Errors
    /// name why the import cannot run.
    fn import_plan(&self, name: &str, level: u32, from: &[String], aliased: bool) -> Result<(Vec<String>, String), String> {
        let package = self.module.as_ref().and_then(|m| self.cx.packages.get(m)).map(String::as_str);
        let resolved = resolve(package, name, level)?;
        if tier::MODULES.contains(&resolved.as_str()) {
            return Ok((vec![], format!("__module_{resolved}")));
        }
        let mut loads = chain(&resolved);
        if let Some(missing) = loads.iter().find(|m| !self.cx.packages.contains_key(*m)) {
            return Err(self.cx.unavailable.get(missing).cloned().unwrap_or_else(|| format!("No module named '{missing}'")));
        }
        for x in from {
            let sub = format!("{resolved}.{x}");
            if self.cx.packages.contains_key(&sub) {
                loads.push(sub);
            }
        }
        let shown = if from.is_empty() && level == 0 && !aliased { loads[0].clone() } else { resolved };
        Ok((loads, table_global(&shown)))
    }

    /// Runs the loaders of `loads`, then gives the module global `shown` in a new register.
    fn load_modules(&mut self, loads: &[String], shown: &str) -> Reg {
        for m in loads {
            let f = self.b.reg();
            self.b.get_global(f, load_global(m).as_str());
            self.b.call(f, f, Args::none());
        }
        let r = self.b.reg();
        self.b.get_global(r, shown);
        r
    }

    /// The native module `name` the embedder supplies, in a new register; raises
    /// `ModuleNotFoundError` with `why` when it supplies none.
    fn native_module(&mut self, name: &str, why: &str) -> R<Reg> {
        const BINDING: lumen_vm::ir::Binding = lumen_vm::ir::Binding { host: "py", records: abi::MAP, camel: false, exact_doubles: false };
        let m = self.b.reg();
        self.b.bound_module(m, name, BINDING);
        let found = self.b.label();
        self.b.branch_nil(m, false, found);
        self.raise_missing(why)?;
        self.b.bind(found);
        Ok(m)
    }

    /// Raises `ModuleNotFoundError` with `why`, when the import cannot run.
    fn raise_missing(&mut self, why: &str) -> R<()> {
        let t = self.b.regs(2);
        self.b.get_global(t, "ModuleNotFoundError");
        self.b.constant(t + 1, Const::text(why));
        self.b.call(t, t, [t + 1]);
        self.b.emit(Op::Throw { value: t, keeps_frames: false });
        Ok(())
    }

    /// The `[lower, upper, step]` registers of a slice, with None for an omitted part.
    pub fn slice_range(&mut self, lower: Option<&'a Expr>, upper: Option<&'a Expr>, step: Option<&'a Expr>) -> R<[Reg; 3]> {
        let mut range = [0; 3];
        for (k, part) in [lower, upper, step].into_iter().enumerate() {
            range[k] = match part {
                Some(x) => self.expr(x)?,
                None => {
                    let n = self.b.reg();
                    self.b.constant(n, Const::Nil);
                    n
                }
            };
        }
        Ok(range)
    }

    /// `targets = src`, for a name, an attribute, an item, a slice or a sequence of them.
    pub fn store_target(&mut self, t: &'a Expr, src: Reg) -> R<()> {
        self.at(t.pos);
        match &t.kind {
            ExprKind::Name { id, .. } => self.name_store(id, src),
            ExprKind::Attribute { value, attr, .. } => {
                if matches!(&value.kind, ExprKind::Name { id, .. } if &**id == "self") {
                    if let Some(set) = self.cx.class_attrs.last_mut() {
                        set.insert(attr.clone());
                    }
                }
                let obj = self.expr(value)?;
                self.set_attribute(obj, attr, src);
                Ok(())
            }
            ExprKind::Subscript { value, slice, .. } => {
                let obj = self.expr(value)?;
                match &slice.kind {
                    ExprKind::Slice { lower, upper, step } => {
                        let range = self.slice_range(lower.as_deref(), upper.as_deref(), step.as_deref())?;
                        self.b.emit(Op::SetSlice { on: obj, range, src });
                    }
                    _ => {
                        let key = self.expr(slice)?;
                        self.b.emit(Op::SetIndex { on: obj, key, src });
                    }
                }
                Ok(())
            }
            ExprKind::Tuple { elts, .. } | ExprKind::List { elts, .. } => {
                let first = self.b.regs(elts.len());
                let how = match elts.iter().position(|e| matches!(e.kind, ExprKind::Starred { .. })) {
                    Some(i) => Spread::Rest(i),
                    None => Spread::Exact,
                };
                self.b.emit(Op::Unpack { first, count: elts.len(), src, how });
                for (k, e) in elts.iter().enumerate() {
                    match &e.kind {
                        ExprKind::Starred { value, .. } => self.store_target(value, first + k)?,
                        _ => self.store_target(e, first + k)?,
                    }
                }
                Ok(())
            }
            ExprKind::Starred { value, .. } => self.store_target(value, src),
            _ => fail(t.pos.line, "cannot assign to this expression"),
        }
    }

    fn del_target(&mut self, t: &'a Expr) -> R<()> {
        self.at(t.pos);
        match &t.kind {
            ExprKind::Name { id, .. } => self.name_del(id),
            ExprKind::Attribute { value, attr, .. } => {
                let obj = self.expr(value)?;
                let name = self.b.reg();
                self.b.constant(name, Const::text(&self.key(attr)));
                self.helper("__delattr", vec![obj, name]);
                Ok(())
            }
            ExprKind::Subscript { value, slice, .. } => {
                let obj = self.expr(value)?;
                let key = self.expr(slice)?;
                let existed = self.b.reg();
                self.b.emit(Op::Delete { on: obj, key, existed });
                let ok = self.b.label();
                self.b.branch(existed, true, ok);
                self.b.fail(abi::MISSING_KEY);
                self.b.bind(ok);
                Ok(())
            }
            ExprKind::Tuple { elts, .. } | ExprKind::List { elts, .. } => {
                for e in elts {
                    self.del_target(e)?;
                }
                Ok(())
            }
            _ => fail(t.pos.line, "cannot delete this expression"),
        }
    }

    fn aug_assign(&mut self, target: &'a Expr, op: BinOp, rhs: &'a Expr) -> R<()> {
        match &target.kind {
            ExprKind::Name { id, .. } => {
                let cur = self.b.reg();
                self.name_load(cur, id)?;
                let v = self.expr(rhs)?;
                let out = self.in_place(cur, op, v)?;
                self.name_store(id, out)
            }
            ExprKind::Attribute { value, attr, .. } => {
                let obj = self.expr(value)?;
                let cur = self.b.reg();
                self.get_attribute(cur, obj, attr);
                let v = self.expr(rhs)?;
                let out = self.in_place(cur, op, v)?;
                self.set_attribute(obj, attr, out);
                Ok(())
            }
            ExprKind::Subscript { value, slice, .. } => {
                let obj = self.expr(value)?;
                let cur = self.b.reg();
                match &slice.kind {
                    ExprKind::Slice { lower, upper, step } => {
                        let range = self.slice_range(lower.as_deref(), upper.as_deref(), step.as_deref())?;
                        self.b.emit(Op::GetSlice { dst: cur, on: obj, range });
                        let v = self.expr(rhs)?;
                        let out = self.in_place(cur, op, v)?;
                        self.b.emit(Op::SetSlice { on: obj, range, src: out });
                    }
                    _ => {
                        let key = self.expr(slice)?;
                        self.b.emit(Op::GetIndex { dst: cur, on: obj, key });
                        let v = self.expr(rhs)?;
                        let out = self.in_place(cur, op, v)?;
                        self.b.emit(Op::SetIndex { on: obj, key, src: out });
                    }
                }
                Ok(())
            }
            _ => fail(target.pos.line, "illegal expression for augmented assignment"),
        }
    }

    /// `cur op= v`, in place where the operator allows it; returns the register of the result.
    fn in_place(&mut self, cur: Reg, op: BinOp, v: Reg) -> R<Reg> {
        let out = self.b.reg();
        match arith(op) {
            Some(a) => self.b.emit(Op::Binary { dst: out, op: a, lhs: cur, rhs: Operand::Reg(v), in_place: true }),
            None => {
                let m = self.helper("__imatmul", vec![cur, v]);
                self.b.copy(out, m);
            }
        }
        Ok(out)
    }

    /// The definition of a function, decorated and bound to its name.
    pub fn function_def(&mut self, f: &'a FunctionDef, line: u32) -> R<()> {
        let decorators = f.decorators.iter().map(|d| self.expr(d)).collect::<R<Vec<Reg>>>()?;
        let line = f.decorators.first().map_or(line, |d| d.pos.line);
        let dst = self.b.reg();
        let key = def_key(f);
        if let Some(&id) = self.cx.bodies.get(&key) {
            self.closure(dst, id, &[], Vec::new())?;
        } else if f.type_params.is_empty() {
            self.make_function(dst, key, &f.name, &f.args, f.returns.as_ref(), Body::Stmts(&f.body), line, None)?;
        } else {
            self.generic_def(dst, f, key, line)?;
        }
        for d in decorators.iter().rev() {
            self.b.call(dst, *d, [dst]);
        }
        self.name_store(&f.name, dst)
    }

    /// A function with PEP 695 type parameters: its own unit declares the parameters and makes the
    /// function with them.
    fn generic_def(&mut self, dst: Reg, f: &'a FunctionDef, key: usize, line: u32) -> R<()> {
        let (pos, kw) = self.defaults_values(&f.args)?;
        let gid = self.scope_of(type_params_key(&f.type_params))?;
        let gparams = self.src.scopes.scopes[gid].params.clone();
        let src = self.src;
        let module = self.module.clone();
        let library = self.library;
        let gname = format!("<generic parameters of {}>", f.name);
        let function = {
            let outer = (self.scope, self.qual.clone());
            let mut unit = Fx::new(&mut *self.cx, src, gid, &gname, gparams.len(), module, library);
            unit.outer = Some(outer);
            unit.at(Pos { line, col: 0 });
            unit.prologue(&gparams, None, false, false)?;
            let tuple = unit.enter_type_params(&f.type_params)?;
            let param = |u: &Fx, name: &str| match u.var(name) {
                Some(Var::Param(p)) => Some(p),
                _ => None,
            };
            let inner_pos = if pos.is_some() { param(&unit, ".defaults") } else { None };
            let inner_kw = if kw.is_some() { param(&unit, ".kwdefaults") } else { None };
            let fdst = unit.b.reg();
            unit.make_function(
                fdst,
                key,
                &f.name,
                &f.args,
                f.returns.as_ref(),
                Body::Stmts(&f.body),
                line,
                Some((inner_pos, inner_kw)),
            )?;
            let set = unit.helper("_set_type_params", vec![fdst, tuple]);
            unit.b.ret(Args::one(set));
            unit.finish()?
        };
        let id = self.cx.add(function);
        let free = free_names(&self.src.scopes.scopes[gid]);
        let gcl = self.b.reg();
        self.closure(gcl, id, &free, Vec::new())?;
        let args: Vec<Reg> = pos.into_iter().chain(kw).collect();
        self.b.call(dst, gcl, args);
        Ok(())
    }

    /// `type name[params] = value`: the alias, made with its type parameters when it has any.
    pub fn type_alias(&mut self, s: &'a Stmt, name: &'a Expr, params: &'a [TypeParam], value: &'a Expr) -> R<()> {
        let ExprKind::Name { id, .. } = &name.kind else { return fail(s.pos.line, "invalid type alias name") };
        let key = s as *const Stmt as usize;
        let line = s.pos.line;
        if params.is_empty() {
            let f = self.annotation(key, id, value, line)?;
            let n = self.b.reg();
            self.b.constant(n, Const::text(id));
            let nil = self.b.reg();
            self.b.constant(nil, Const::Nil);
            let t = self.b.reg();
            self.b.emit(Op::New { dst: t, kind: abi::TUPLE, items: vec![n, nil, f] });
            let r = self.helper("_typealias", vec![t]);
            return self.name_store(id, r);
        }
        let gid = self.scope_of(type_params_key(params))?;
        let gparams = self.src.scopes.scopes[gid].params.clone();
        let src = self.src;
        let module = self.module.clone();
        let library = self.library;
        let function = {
            let outer = (self.scope, self.qual.clone());
            let mut unit = Fx::new(&mut *self.cx, src, gid, id, gparams.len(), module, library);
            unit.outer = Some(outer);
            unit.at(Pos { line, col: 0 });
            unit.prologue(&gparams, None, false, false)?;
            let tuple = unit.enter_type_params(params)?;
            let f = unit.annotation(key, id, value, line)?;
            let n = unit.b.reg();
            unit.b.constant(n, Const::text(id));
            let t = unit.b.reg();
            unit.b.emit(Op::New { dst: t, kind: abi::TUPLE, items: vec![n, tuple, f] });
            let r = unit.helper("_typealias", vec![t]);
            unit.b.ret(Args::one(r));
            unit.finish()?
        };
        let fid = self.cx.add(function);
        let free = free_names(&self.src.scopes.scopes[gid]);
        let gcl = self.b.reg();
        self.closure(gcl, fid, &free, Vec::new())?;
        let dst = self.b.reg();
        self.b.call(dst, gcl, Args::none());
        self.name_store(id, dst)
    }

    /// Writes the `try` statement without its `finally`.
    pub fn try_except(&mut self, body: &'a [Stmt], handlers: &'a [ExceptHandler], orelse: &'a [Stmt], star: bool) -> R<()> {
        let handler = self.b.label();
        let exc = self.b.reg();
        self.held.push((crate::jump::Slot::Exc, exc));
        let done = self.b.label();
        self.b.open_try(handler, exc);
        self.stmts(body)?;
        self.b.close_try();
        self.stmts(orelse)?;
        self.b.jump(done);
        self.b.bind(handler);
        self.handle(exc, handlers, star)?;
        self.b.bind(done);
        Ok(())
    }

    /// The clauses of a `try` for the exception in `exc`. The handled exception is restored when the
    /// clauses end, normally or by an error.
    fn handle(&mut self, exc: Reg, handlers: &'a [ExceptHandler], star: bool) -> R<()> {
        // A move of the frame out of the clauses restores the exception from this register.
        let prev = self.b.kept();
        self.handled_get(prev);
        self.held.push((crate::jump::Slot::PrevExc, prev));
        let _ = self.helper("__chain", vec![exc, prev]);
        self.handled_set(exc);
        let rem = if star { Some(self.helper("_star_wrap", vec![exc])) } else { None };
        self.b.open_finally();
        let done = self.b.label();
        for h in handlers {
            self.at(h.pos);
            let next = self.b.label();
            match rem {
                None => {
                    if let Some(typ) = &h.typ {
                        let cls = self.expr(typ)?;
                        let c = self.b.reg();
                        self.b.emit(Op::InstanceOf { dst: c, src: exc, class: cls });
                        self.b.branch(c, false, next);
                    }
                    self.clause(h, exc)?;
                    self.b.jump(done);
                }
                Some(rem) => {
                    let Some(typ) = &h.typ else { return fail(h.pos.line, "except* requires an exception type") };
                    let ty = self.expr(typ)?;
                    let matched = self.helper("_star_match", vec![rem, ty]);
                    let rest = self.helper("_star_rest", vec![rem, ty]);
                    self.b.copy(rem, rest);
                    let c = self.b.reg();
                    self.b.emit(Op::Truth { dst: c, src: matched, negate: false });
                    self.b.branch(c, false, next);
                    self.clause(h, matched)?;
                }
            }
            self.b.bind(next);
        }
        match rem {
            Some(rem) => {
                let leftover = self.helper("_star_end", vec![rem]);
                let c = self.b.reg();
                self.b.emit(Op::Truth { dst: c, src: leftover, negate: false });
                self.b.branch(c, false, done);
                self.b.emit(Op::Throw { value: leftover, keeps_frames: true });
            }
            None => self.b.emit(Op::Throw { value: exc, keeps_frames: true }),
        }
        self.b.bind(done);
        let _ = self.b.begin_last();
        self.handled_set(prev);
        self.b.end_last();
        Ok(())
    }

    /// The body of the clause `h`, with its name for the exception in `exc`. The name is gone after it,
    /// however it ends and whatever it did with the name.
    fn clause(&mut self, h: &'a ExceptHandler, exc: Reg) -> R<()> {
        let Some(name) = &h.name else { return self.stmts(&h.body) };
        self.name_store(name, exc)?;
        self.b.open_finally();
        self.stmts(&h.body)?;
        let _ = self.b.begin_last();
        let none = self.b.reg();
        self.b.constant(none, Const::Nil);
        self.name_store(name, none)?;
        self.name_del(name)?;
        self.b.end_last();
        Ok(())
    }

    /// A `finally` body. Reached by an error, it runs with that error as the handled exception,
    /// which is restored when the body ends in any way.
    fn finally_body(&mut self, ending: lumen_vm::ir::Ending, body: &'a [Stmt]) -> R<()> {
        let failed = self.b.reg();
        self.b.constant(failed, Const::Num(lumen_vm::ir::Ending::FAILED));
        let (prev, plain) = (self.b.reg(), self.b.label());
        self.b.constant(prev, Const::Nil);
        self.b.emit(Op::BranchCompare { op: Compare::Eq, lhs: ending.kind, rhs: failed, when: false, to: plain });
        self.handled_get(prev);
        self.handled_set(ending.value);
        self.b.bind(plain);
        self.b.open_finally();
        self.stmts(body)?;
        let _ = self.b.begin_last();
        let kept = self.b.label();
        self.b.emit(Op::BranchCompare { op: Compare::Eq, lhs: ending.kind, rhs: failed, when: false, to: kept });
        self.handled_set(prev);
        self.b.bind(kept);
        self.b.end_last();
        Ok(())
    }

    /// `with` items, from the first one inward.
    fn with_items(&mut self, items: &'a [WithItem], body: &'a [Stmt], is_async: bool) -> R<()> {
        let Some((item, rest)) = items.split_first() else { return self.stmts(body) };
        let mgr = self.expr(&item.context_expr)?;
        let flag = self.b.reg();
        self.b.constant(flag, Const::Bool(is_async));
        let methods = self.helper("__context", vec![mgr, flag]);
        let (exit_fn, enter_fn) = (self.b.reg(), self.b.reg());
        self.b.emit(Op::Unpack { first: exit_fn, count: 2, src: methods, how: Spread::Exact });
        let value = self.b.reg();
        self.b.call(value, enter_fn, Args::none());
        if is_async {
            self.b.emit(Op::Await { dst: value, src: value });
        }
        let live = self.b.reg();
        self.b.constant(live, Const::Bool(true));
        self.b.open_finally();
        let handler = self.b.label();
        let after = self.b.label();
        let exc = self.b.reg();
        self.b.open_try(handler, exc);
        if let Some(target) = &item.optional_vars {
            self.store_target(target, value)?;
        }
        if rest.is_empty() {
            self.stmts(body)?;
        } else {
            self.with_items(rest, body, is_async)?;
        }
        self.b.close_try();
        self.b.jump(after);
        self.b.bind(handler);
        self.b.constant(live, Const::Bool(false));
        let r = self.helper("__with_exit", vec![exit_fn, exc]);
        if is_async {
            self.b.emit(Op::Await { dst: r, src: r });
        }
        let truth = self.b.reg();
        self.b.emit(Op::Truth { dst: truth, src: r, negate: false });
        self.b.branch(truth, true, after);
        self.b.emit(Op::Throw { value: exc, keeps_frames: true });
        self.b.bind(after);
        let _ = self.b.begin_last();
        let skip = self.b.label();
        self.b.branch(live, false, skip);
        let n = self.b.regs(3);
        self.b.constant(n, Const::Nil);
        self.b.constant(n + 1, Const::Nil);
        self.b.constant(n + 2, Const::Nil);
        let out = self.b.reg();
        self.b.call(out, exit_fn, [n, n + 1, n + 2]);
        if is_async {
            self.b.emit(Op::Await { dst: out, src: out });
        }
        self.b.bind(skip);
        self.b.end_last();
        Ok(())
    }
}
