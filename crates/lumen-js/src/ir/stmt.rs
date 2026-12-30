//! Statements and patterns.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, LIST, OBJECT, TYPE};
use lumen_vm::ir::{Args, Arith, Cleanup, Compare, Const, Ending, Label, Op, Over, Reg, Results, Spread};

use super::function::{name_of, Compiler, Kind, Place, Res, Role, Target};
use super::expr::Target as Assigned;
use super::scope::{self, id, names_in, Id, Opens, DEFAULT, WITH};
use crate::ast::*;

impl Compiler<'_> {
    pub fn statements(&mut self, list: &[Stmt]) -> Res { list.iter().try_for_each(|s| self.statement(s)) }

    pub fn statement(&mut self, s: &Stmt) -> Res { self.labeled(s, vec![]) }

    fn labeled(&mut self, s: &Stmt, labels: Vec<String>) -> Res {
        if let Some(dst) = self.f().completion {
            if matches!(s, Stmt::If { .. } | Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. } | Stmt::ForInOf { .. }
                | Stmt::Switch { .. } | Stmt::Try { .. } | Stmt::With { .. }) {
                self.constant(dst, Const::Nil);
            }
        }
        match s {
            Stmt::Expr(e) => match self.f().completion {
                Some(dst) => {
                    let value = self.reg();
                    self.expr(e, value)?;
                    self.b().copy(dst, value);
                    self.b().release(value);
                }
                None => self.effect(e)?,
            },
            Stmt::VarDecl { kind, decls } => self.declarations(*kind, decls)?,
            Stmt::FuncDecl(f) if self.facts.late(f) => self.set_function(f.name.as_deref().unwrap_or(DEFAULT), f)?,
            Stmt::FuncDecl(f) => self.promote(f)?,
            Stmt::Debugger => {
                let unused = self.reg();
                self.emit(Op::library(unused, I::BreakIntoDebugger, Args::none()));
                self.b().release(unused);
            }
            Stmt::Empty | Stmt::Import(_) | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } => {}
            Stmt::Return(Some(e)) if self.tail_calls() => self.temporary(|c| c.tail(e))?,
            Stmt::Return(e) => self.temporary(|c| {
                let mut value = e.as_ref().map(|e| c.operand(e, &[])).transpose()?;
                if let (Some(src), true, true) = (value, c.f().generator, c.f().asynchronous) {
                    let dst = c.reg();
                    c.emit(Op::Await { dst, src });
                    value = Some(dst);
                }
                c.return_(value)
            })?,
            Stmt::Throw(e) => self.temporary(|c| {
                let value = c.operand(e, &[])?;
                c.emit(Op::Throw { value, keeps_frames: false });
                Ok(())
            })?,
            Stmt::If { test, cons, alt } => {
                let (other, end) = (self.b().label(), self.b().label());
                self.jump_if(test, false, other)?;
                self.branch(cons)?;
                if let Some(alt) = alt {
                    self.b().jump(end);
                    self.b().bind(other);
                    self.branch(alt)?;
                } else {
                    self.b().bind(other);
                }
                self.b().bind(end);
            }
            Stmt::Block(body) => self.exit_named(labels, |c| c.block(id(Opens::Block, body), body, |_| Ok(())))?,
            Stmt::While { test, body } => {
                let (head, end) = (self.b().here(), self.b().label());
                self.jump_if(test, false, end)?;
                self.targets(labels, end, Some(head), true, |c| c.branch(body))?;
                self.b().jump(head);
                self.b().bind(end);
            }
            Stmt::DoWhile { body, test } => {
                let (head, next, end) = (self.b().here(), self.b().label(), self.b().label());
                self.targets(labels, end, Some(next), true, |c| c.branch(body))?;
                self.b().bind(next);
                self.jump_if(test, true, head)?;
                self.b().bind(end);
            }
            Stmt::For { init, test, update, body } => {
                self.temporary(|c| c.counted(labels, init.as_deref(), test.as_deref(), update.as_deref(), body))?;
            }
            Stmt::ForInOf { decl, left, right, of, is_await, body } => {
                self.temporary(|c| c.over(labels, *decl, left, right, *of, *is_await, body))?;
            }
            Stmt::Break(label) => self.jump_out(label.as_deref(), false)?,
            Stmt::Continue(label) => self.jump_out(label.as_deref(), true)?,
            Stmt::Try { block, handler, finalizer } => self.exit_named(labels, |c| c.temporary(|c| match finalizer {
                Some(last) => c.finally(
                    |c| c.caught(block, handler.as_deref()),
                    |c, _, _| c.block(id(Opens::Block, last), last, |_| Ok(())),
                ),
                None => c.caught(block, handler.as_deref()),
            }))?,
            Stmt::Switch { disc, cases } => self.temporary(|c| c.switch(labels, disc, cases))?,
            Stmt::Labeled { label, body } => {
                let mut labels = labels;
                labels.push(label.clone());
                match &**body {
                    body @ Stmt::FuncDecl(_) => self.branch(body)?,
                    body @ (Stmt::Labeled { .. } | Stmt::Block(_) | Stmt::While { .. } | Stmt::DoWhile { .. } | Stmt::For { .. }
                    | Stmt::ForInOf { .. } | Stmt::Switch { .. } | Stmt::Try { .. }) => self.labeled(body, labels)?,
                    body => self.exit_named(labels, |c| c.statement(body))?,
                }
            }
            Stmt::With { obj, body } => self.temporary(|c| {
                let holder = c.reg();
                c.expr(obj, holder)?;
                c.emit(Op::library(holder, I::ToObject, [holder]));
                let at = id(Opens::With, obj);
                c.open(at);
                c.declare_value(at, WITH, holder)?;
                c.branch(body)?;
                c.scopes().pop();
                Ok(())
            })?,
            Stmt::ClassDecl(class) => {
                let dst = self.reg();
                let shown = class.name.is_none().then_some("default");
                self.temporary(|c| c.class(class, shown, dst))?;
                self.initialize(class.name.as_deref().unwrap_or(DEFAULT), DeclKind::Let, dst)?;
            }
            Stmt::ExportDecl(inner) => self.statement(inner)?,
            Stmt::ExportDefault(inner) => match &**inner {
                Stmt::Expr(e) => {
                    let dst = self.reg();
                    self.temporary(|c| c.named(e, Some("default"), dst))?;
                    self.initialize(DEFAULT, DeclKind::Const, dst)?;
                }
                inner => self.statement(inner)?,
            },
        }
        Ok(())
    }

    /// The statement that is the body of another one. A function declared there has its own block.
    fn branch(&mut self, s: &Stmt) -> Res {
        match s {
            Stmt::FuncDecl(_) => self.block(id(Opens::Block, s), std::slice::from_ref(s), |_| Ok(())),
            s => self.temporary(|c| c.statement(s)),
        }
    }

    /// A function in a block also sets the variable of the function around it, when sloppy code says so.
    fn promote(&mut self, f: &Rc<Function>) -> Res {
        let at = Rc::as_ptr(f);
        if !self.f().promoted.contains(&at) { return Ok(()); }
        let name = f.name.as_deref().unwrap_or(DEFAULT);
        let outer = self.f().scopes.iter().rev().find(|s| matches!(s.id.0, Opens::Function | Opens::Module))
            .and_then(|s| s.names.get(name).cloned());
        let (Some(outer), Some(inner)) = (outer, self.resolve(name)?.1) else { return Ok(()) };
        self.temporary(|c| {
            let value = c.reg();
            c.load(&inner, value)?;
            c.store(&outer, value)
        })
    }

    /// A block with its own scope. `first` runs when its names exist.
    fn block(&mut self, at: Id, body: &[Stmt], first: impl FnOnce(&mut Self) -> Res) -> Res {
        self.temporary(|c| {
            c.open(at);
            first(c)?;
            c.declare_early(at, &scope::lexical_names(body))?;
            c.functions(at, body)?;
            c.disposing(body, |c| c.statements(body))?;
            c.scopes().pop();
            Ok(())
        })
    }

    /// Declare the functions of a block, which can refer to each other.
    fn functions<'s>(&mut self, at: Id, body: impl IntoIterator<Item = &'s Stmt>) -> Res {
        let functions = scope::block_functions(body);
        for f in &functions {
            let name = f.name.as_deref().unwrap_or("");
            if self.own(name).is_none() { self.declare_nil(at, name)?; }
        }
        functions.iter().try_for_each(|f| self.set_function(f.name.as_deref().unwrap_or(""), f))
    }

    // Declarations.

    fn declarations(&mut self, kind: DeclKind, decls: &[(Pattern, Option<Expr>)]) -> Res {
        for (pattern, value) in decls {
            match (pattern, value) {
                (_, None) if kind == DeclKind::Var => {}
                (Pattern::Ident(name), Some(value)) if kind == DeclKind::Var && self.constant_variable(name, value) => {}
                (pattern, Some(value)) if kind == DeclKind::Var => self.temporary(|c| match pattern {
                    Pattern::Ident(n) => c.effect_assign(n, value),
                    pattern => {
                        let src = c.operand(value, &[])?;
                        c.bind_pattern(pattern, src, None)
                    }
                })?,
                (Pattern::Ident(name), value) => {
                    let at = self.scopes().last().ok_or("no scope")?.id;
                    let fixed = value.as_ref().and_then(|v| self.known(v, false)).filter(|_| match kind {
                        DeclKind::Const => !self.facts.early(at, name),
                        DeclKind::Let => self.facts.constant(at, name),
                        _ => false,
                    });
                    let dst = self.reg();
                    match value {
                        Some(value) => self.temporary(|c| c.named(value, Some(name), dst))?,
                        None => self.constant(dst, Const::Nil),
                    }
                    if let (Some(value), None) = (fixed, self.own(name)) { self.bind(name, Place::Const(value), Kind::Constant, false); }
                    if matches!(kind, DeclKind::Using | DeclKind::AwaitUsing) { self.dispose_later(dst, kind)?; }
                    self.initialize(name, kind, dst)?;
                    if value.is_some() { self.expect(name); }
                }
                (pattern, value) => {
                    let value = value.as_ref().ok_or("a destructuring declaration without a value")?;
                    for n in names_in(pattern) { self.declare_unset(&n, kind)?; }
                    self.temporary(|c| {
                        let src = c.operand(value, &[])?;
                        c.bind_pattern(pattern, src, Some(kind))
                    })?;
                }
            }
        }
        Ok(())
    }

    /// A `var` that always has the value `value`, a constant, stands for it; false for another one.
    fn constant_variable(&mut self, name: &str, value: &Expr) -> bool {
        let Some(at) = self.scopes().last().map(|s| s.id) else { return false };
        if at.0 != Opens::Function || self.own(name).is_none() || !self.facts.constant(at, name) { return false; }
        let Some(value) = self.known(value, false) else { return false };
        self.bind(name, Place::Const(value), Kind::Variable, false);
        true
    }

    fn effect_assign(&mut self, name: &str, value: &Expr) -> Res {
        let target = Expr::Ident(name.into());
        self.assignment("=", &target, value, None)
    }

    /// Give `value` the default when it is missing.
    pub fn default(&mut self, value: Reg, default: &Expr, name: Option<&str>) -> Res {
        let end = self.b().label();
        self.b().branch_nil(value, false, end);
        self.temporary(|c| c.named(default, name, value))?;
        self.b().bind(end);
        Ok(())
    }

    /// Take `src` apart. The names are declared by a declaration of some kind, or assigned.
    pub fn bind_pattern(&mut self, pattern: &Pattern, src: Reg, declares: Option<DeclKind>) -> Res {
        match (pattern, declares) {
            (Pattern::Ident(name), Some(kind)) => {
                if self.own(name).is_none() { self.declare_unset(name, kind)?; }
                self.initialize(name, kind, src)
            }
            (Pattern::Member(e), _) if matches!(**e, Expr::Array(_) | Expr::Object(_)) => {
                let pattern = crate::parser::destructuring_target(e).ok_or("an invalid destructuring target")?;
                self.bind_pattern(&pattern, src, declares)
            }
            (Pattern::Ident(_), None) | (Pattern::Member(_), _) => self.temporary(|c| {
                let target = c.assigned_target(pattern, None)?.ok_or("a pattern without a target")?;
                c.put(&target, src)
            }),
            (Pattern::Object(o), _) => self.temporary(|c| c.bind_object(o, src, declares)),
            (Pattern::Array(elems), _) => self.temporary(|c| c.bind_array(elems, src, declares)),
        }
    }

    /// What an assignment to `pattern` writes, which is found before the value is.
    fn assigned_target(&mut self, pattern: &Pattern, declares: Option<DeclKind>) -> Res<Option<Assigned>> {
        Ok(match (pattern, declares) {
            (Pattern::Member(e), None) => Some(self.written(e, &[])?),
            (Pattern::Ident(name), None) => Some(self.assigned(name)?),
            _ => None,
        })
    }

    fn bind_object(&mut self, o: &ObjectPat, src: Reg, declares: Option<DeclKind>) -> Res {
        let present = self.b().label();
        self.emit(Op::BranchNil { test: src, when: false, empty: true, to: present });
        self.emit(Op::Fail { code: TYPE });
        self.b().bind(present);
        let mut taken = Vec::new();
        for p in &o.props {
            let key = self.property_key(&p.key)?;
            self.temporary(|c| {
                let target = c.assigned_target(&p.value, declares)?;
                let value = c.reg();
                c.emit(match &key {
                    Ok(name) => Op::GetField { dst: value, on: src, name: name.into(), called: false },
                    Err(key) => Op::GetIndex { dst: value, on: src, key: *key },
                });
                if let Some(d) = &p.default { c.default(value, d, name_of(&p.value))?; }
                match target {
                    Some(target) => c.put(&target, value),
                    None => c.bind_pattern(&p.value, value, declares),
                }
            })?;
            taken.push(key);
        }
        let Some(rest) = &o.rest else { return Ok(()) };
        let (object, unused) = (self.reg(), self.reg());
        self.emit(Op::New { dst: object, kind: OBJECT, items: vec![] });
        // Exclude the selected keys before any remaining getters run.
        let mut args = vec![object, src];
        args.extend(taken.into_iter().map(|key| self.key_register(key)));
        self.emit(Op::library(unused, I::CopyProperties, args));
        self.bind_pattern(rest, object, declares)
    }

    /// Whether a pattern declares names that no other code sees before all have their values: how far
    /// it got does not show, so its values can be taken at once.
    fn declares_at_once(&mut self, elems: &[ArrayPatElem], declares: Option<DeclKind>) -> bool {
        const MOST: usize = 8;
        let Some(at) = self.scopes().last().map(|s| s.id) else { return false };
        matches!(declares, Some(DeclKind::Let | DeclKind::Const))
            && (1..=MOST).contains(&elems.len())
            && elems.iter().all(|e| match e {
                ArrayPatElem::Hole => true,
                ArrayPatElem::Elem { pattern: Pattern::Ident(name), default: None } => !self.facts.celled(at, name),
                _ => false,
            })
    }

    fn bind_array(&mut self, elems: &[ArrayPatElem], src: Reg, declares: Option<DeclKind>) -> Res {
        if self.declares_at_once(elems, declares) {
            let first = self.b().regs(elems.len());
            self.emit(Op::Unpack { first, count: elems.len(), src, how: Spread::Pad });
            for (k, e) in elems.iter().enumerate() {
                if let ArrayPatElem::Elem { pattern, .. } = e { self.bind_pattern(pattern, first + k, declares)?; }
            }
            return Ok(());
        }
        let (iterator, has) = (self.reg(), self.reg());
        self.emit(Op::Iterate { dst: iterator, src, over: Over::Default });
        self.b().open_cleanup(Cleanup::Iterator(iterator));
        for e in elems {
            self.temporary(|c| {
                let (pattern, default, rest) = match e {
                    ArrayPatElem::Hole => {
                        let skipped = c.reg();
                        c.emit(Op::Next { dst: skipped, iterator, has });
                        return Ok(());
                    }
                    ArrayPatElem::Elem { pattern, default } => (pattern, default.as_ref(), false),
                    ArrayPatElem::Rest(pattern) => (pattern, None, true),
                };
                let target = c.assigned_target(pattern, declares)?;
                let value = c.reg();
                if rest {
                    c.emit(Op::New { dst: value, kind: LIST, items: vec![] });
                    c.emit(Op::Extend { to: value, from: iterator });
                } else {
                    c.emit(Op::Next { dst: value, iterator, has });
                }
                if let Some(d) = default { c.default(value, d, name_of(pattern))?; }
                match target {
                    Some(target) => c.put(&target, value),
                    None => c.bind_pattern(pattern, value, declares),
                }
            })?;
        }
        self.b().close_cleanup();
        self.emit(Op::CloseIterator { iterator, result: None });
        Ok(())
    }

    // Jumps.

    /// Run `body` as the statement that `labels` name.
    fn exit_named(&mut self, labels: Vec<String>, body: impl FnOnce(&mut Self) -> Res) -> Res {
        if labels.is_empty() { return body(self); }
        let end = self.b().label();
        self.targets(labels, end, None, false, body)?;
        self.b().bind(end);
        Ok(())
    }

    /// Run `body` where jumps to `end`, and to `next` when there is one, are targets.
    fn targets(&mut self, names: Vec<String>, end: Label, next: Option<Label>, plain: bool, body: impl FnOnce(&mut Self) -> Res) -> Res {
        let opens: Vec<Label> = std::iter::once(end).chain(next).collect();
        self.b().open_targets(&opens);
        self.f().targets.push(Target { names, end, next, plain });
        body(self)?;
        self.f().targets.pop();
        self.b().close_targets();
        Ok(())
    }

    fn jump_out(&mut self, label: Option<&str>, continues: bool) -> Res {
        let found = self.f().targets.iter().rev().find_map(|t| {
            let hit = match label {
                Some(l) => t.names.iter().any(|n| n == l),
                None if continues => t.next.is_some(),
                None => t.plain,
            };
            hit.then_some(t)
        });
        let target = found.ok_or("a jump without a target")?;
        let to = if continues { target.next.ok_or("a continue outside a loop")? } else { target.end };
        self.b().exit(to);
        Ok(())
    }

    pub fn return_(&mut self, value: Option<Reg>) -> Res {
        // A derived constructor checks what it returns after everything that guards its body is left.
        if let Some((end, result)) = self.f().ending {
            match value {
                Some(v) => self.b().copy(result, v),
                None => self.constant(result, Const::Nil),
            }
            self.b().exit(end);
            return Ok(());
        }
        // A function that can be constructed always returns a value: a construct that gets none
        // has no value to replace with the instance.
        let values = match value {
            Some(v) => Args::one(v),
            None if self.f().generator || self.f().asynchronous || self.f().root => Args::none(),
            None => {
                let nil = self.reg();
                self.constant(nil, Const::Nil);
                Args::one(nil)
            }
        };
        self.b().exit_return(values);
        Ok(())
    }

    /// Whether a call a `return` gives the value of replaces this function's frame: in strict code
    /// that is not a constructor, a generator or asynchronous, with nothing open that the return
    /// would have to pass, unless the host has no tail calls.
    fn tail_calls(&mut self) -> bool {
        let f = self.f();
        let plain = crate::tail_calls_enabled() && f.strict && !f.generator && !f.asynchronous && !f.root && f.ending.is_none() && f.role == Role::Plain;
        plain && self.b().returns_plainly()
    }

    /// `return e`, with the calls in tail position of `e` replacing this function's frame.
    fn tail(&mut self, e: &Expr) -> Res {
        match e {
            Expr::Paren(e) => self.tail(e),
            Expr::Call { callee, args, optional, pos }
                if !args.iter().any(|a| matches!(a, ArrayElem::Spread(_))) && !self.special_callee(callee)? =>
            {
                let later: Vec<&Expr> = args.iter().filter_map(|a| match a { ArrayElem::Item(e) => Some(e), _ => None }).collect();
                let (callee, receiver) = self.callee(callee, &later)?;
                if *optional { self.link(callee)?; }
                let args = self.items(args)?;
                self.position(*pos);
                self.emit(Op::TailCall { callee, receiver: Some(receiver), args: args.into() });
                Ok(())
            }
            Expr::TaggedTemplate { tag, quasis, subs, .. } => {
                let (callee, receiver, args) = self.tagged_call(tag, quasis, subs)?;
                self.emit(Op::TailCall { callee, receiver: Some(receiver), args: args.into() });
                Ok(())
            }
            Expr::Cond { test, cons, alt } => {
                let other = self.b().label();
                self.jump_if(test, false, other)?;
                self.temporary(|c| c.tail(cons))?;
                self.b().bind(other);
                self.temporary(|c| c.tail(alt))
            }
            Expr::Seq(list) if !list.is_empty() => {
                let (last, first) = list.split_last().ok_or("an empty sequence")?;
                first.iter().try_for_each(|e| self.effect(e))?;
                self.tail(last)
            }
            Expr::Logical { op, left, right } => {
                let (value, right_side) = (self.reg(), self.b().label());
                self.expr(left, value)?;
                match *op {
                    "&&" => self.b().branch(value, true, right_side),
                    "||" => self.b().branch(value, false, right_side),
                    _ => self.emit(Op::BranchNil { test: value, when: true, empty: true, to: right_side }),
                }
                self.return_(Some(value))?;
                self.b().bind(right_side);
                self.temporary(|c| c.tail(right))
            }
            Expr::OptionalChain(inner) => {
                let none = self.b().label();
                self.f().chains.push(none);
                let outcome = self.temporary(|c| c.tail(inner));
                self.f().chains.pop();
                outcome?;
                self.b().bind(none);
                self.return_(None)
            }
            e => {
                let value = self.operand(e, &[])?;
                self.return_(Some(value))
            }
        }
    }

    /// Run `last` after `body`, however that ends. `last` receives the kind of the end and its value.
    pub fn finally(&mut self, body: impl FnOnce(&mut Self) -> Res, last: impl FnOnce(&mut Self, Reg, Reg) -> Res) -> Res {
        self.b().open_finally();
        self.temporary(body)?;
        let ending = self.b().begin_last();
        self.temporary(|c| last(c, ending.kind, ending.value))?;
        self.b().end_last();
        Ok(())
    }

    fn caught(&mut self, block: &Vec<Stmt>, handler: Option<&(Option<Pattern>, Vec<Stmt>)>) -> Res {
        let at = id(Opens::Block, block);
        let Some(h) = handler else { return self.block(at, block, |_| Ok(())) };
        let error = self.reg();
        let (catch, end) = (self.b().label(), self.b().label());
        self.b().open_try(catch, error);
        self.block(at, block, |_| Ok(()))?;
        self.b().close_try();
        self.b().jump(end);
        self.b().bind(catch);
        self.block(id(Opens::Catch, h), &h.1, |c| match &h.0 {
            Some(p) => c.bind_caught(p, error),
            None => Ok(()),
        })?;
        self.b().bind(end);
        Ok(())
    }

    fn bind_caught(&mut self, pattern: &Pattern, error: Reg) -> Res {
        let names: Vec<_> = names_in(pattern).into_iter().map(|n| (n, DeclKind::Let)).collect();
        let at = self.scopes().last().ok_or("no scope")?.id;
        self.declare_early(at, &names)?;
        for (n, kind) in &names { self.declare_unset(n, *kind)?; }
        self.bind_pattern(pattern, error, Some(DeclKind::Let))
    }

    fn switch(&mut self, labels: Vec<String>, disc: &Expr, cases: &Vec<SwitchCase>) -> Res {
        let value = self.reg();
        self.expr(disc, value)?;
        let at = id(Opens::Block, cases);
        let body = || cases.iter().flat_map(|c| &c.body);
        self.open(at);
        self.declare_early(at, &scope::lexical_names(body()))?;
        self.functions(at, body())?;
        // A case can be reached without the declarations before it.
        for (name, kind) in scope::lexical_names(body()) { self.declare_unset(&name, kind)?; }
        let end = self.b().label();
        let first = self.b().labels(cases.len());
        for (i, case) in cases.iter().enumerate() {
            let Some(test) = &case.test else { continue };
            self.temporary(|c| {
                let rhs = c.operand(test, &[])?;
                c.emit(Op::BranchCompare { op: Compare::Strict, lhs: value, rhs, when: true, to: first + i });
                Ok(())
            })?;
        }
        let other = cases.iter().position(|c| c.test.is_none()).map_or(end, |i| first + i);
        self.b().jump(other);
        self.targets(labels, end, None, true, |c| {
            for (i, case) in cases.iter().enumerate() {
                c.b().bind(first + i);
                c.statements(&case.body)?;
            }
            Ok(())
        })?;
        self.b().bind(end);
        self.scopes().pop();
        Ok(())
    }

    // Loops.

    fn counted(&mut self, labels: Vec<String>, init: Option<&ForInit>, test: Option<&Expr>, update: Option<&Expr>, body: &Stmt) -> Res {
        let mut names = Vec::new();
        if let Some(ForInit::VarDecl { kind, decls }) = init {
            if *kind != DeclKind::Var { scope::declared(*kind, decls, &mut names); }
        }
        let at = init.filter(|_| !names.is_empty()).map(|i| id(Opens::Loop, i));
        if let Some(at) = at {
            self.open(at);
            self.declare_early(at, &names)?;
        }
        let disposes = match init {
            Some(ForInit::VarDecl { kind: DeclKind::Using, .. }) => Some(false),
            Some(ForInit::VarDecl { kind: DeclKind::AwaitUsing, .. }) => Some(true),
            _ => None,
        };
        self.disposing_kinds(disposes, |c| c.rounds(labels, init, &names, test, update, body))?;
        if at.is_some() { self.scopes().pop(); }
        Ok(())
    }

    /// The loop of [`Self::counted`], in the scope of the variables that it declares.
    #[allow(clippy::too_many_arguments)]
    fn rounds(
        &mut self, labels: Vec<String>, init: Option<&ForInit>, names: &[(String, DeclKind)], test: Option<&Expr>, update: Option<&Expr>, body: &Stmt,
    ) -> Res {
        match init {
            Some(ForInit::VarDecl { kind, decls }) => self.declarations(*kind, decls)?,
            Some(ForInit::Expr(e)) => self.effect(e)?,
            None => {}
        }
        // Closures made in one round keep the variables of that round, and those made before the first
        // round keep variables that no round has.
        let made = |e: &Expr| crate::ast::any(e, &mut |e| matches!(e, Expr::Func(_) | Expr::Class(_)));
        if let Some(ForInit::VarDecl { decls, .. }) = init {
            let plain = |(p, v): &(Pattern, Option<Expr>)| matches!(p, Pattern::Ident(_)) && !v.as_ref().is_some_and(made);
            if !decls.iter().all(plain) { self.next_round(names)?; }
        }
        let (head, next, end) = (self.b().here(), self.b().label(), self.b().label());
        if let Some(test) = test { self.jump_if(test, false, end)?; }
        self.targets(labels, end, Some(next), true, |c| c.branch(body))?;
        self.b().bind(next);
        self.next_round(names)?;
        if let Some(update) = update { self.effect(update)?; }
        self.b().jump(head);
        self.b().bind(end);
        Ok(())
    }

    /// Give the variables of a loop to a new round.
    fn next_round(&mut self, names: &[(String, DeclKind)]) -> Res {
        for (name, _) in names {
            if let Some(Place::Cell(cell)) = self.own(name).map(|v| v.place) {
                self.temporary(|c| {
                    let value = c.reg();
                    c.emit(Op::GetCell { dst: value, cell, unset: true });
                    c.emit(Op::NewCell { dst: cell, src: value });
                    Ok(())
                })?;
            }
        }
        Ok(())
    }

    /// `for (left in right)`, `for (left of right)` and `for await`.
    #[allow(clippy::too_many_arguments)]
    fn over(
        &mut self, labels: Vec<String>, decl: Option<DeclKind>, left: &Pattern, right: &Expr, of: bool, waits: bool, body: &Stmt,
    ) -> Res {
        let at = id(Opens::Loop, left);
        let kind = decl.filter(|k| *k != DeclKind::Var);
        self.open(at);
        let names: Vec<_> = kind.iter().flat_map(|k| names_in(left).into_iter().map(|n| (n, *k))).collect();
        self.declare_early(at, &names)?;
        let (head, end, next) = (self.b().label(), self.b().label(), self.b().label());
        let value = self.reg();
        if !of {
            self.keys(right, value, head, end)?;
            self.targets(labels, end, Some(head), true, |c| c.round(kind, &names, left, value, body))?;
            self.b().jump(head);
            self.b().bind(end);
            self.scopes().pop();
            return Ok(());
        }
        let (iterator, has) = (self.reg(), self.reg());
        let (right, over) = match right {
            Expr::Call { callee, args, .. } if self.operation(callee) == Some("pairs") => match &args[..] {
                [ArrayElem::Item(on)] => (on, Over::Pairs),
                _ => return Err("the pairs of one map".into()),
            },
            _ => (right, Over::Default),
        };
        self.temporary(|c| {
            // What only the loop goes over is where its iterator will be.
            let src = match c.register_of(right)? {
                Some((_, r)) => r,
                None => {
                    c.expr(right, iterator)?;
                    iterator
                }
            };
            c.emit(if waits { Op::IterateAsync { dst: iterator, src } } else { Op::Iterate { dst: iterator, src, over } });
            Ok(())
        })?;
        self.b().bind(head);
        self.emit(if waits { Op::NextAsync { dst: value, iterator, has } } else { Op::Next { dst: value, iterator, has } });
        self.b().branch(has, false, end);
        // A break leaves the loop and closes the iterator; a continue only goes to the next round. The one of an
        // operation has nothing to close.
        let closes = matches!(over, Over::Default);
        let cleanup = if waits { Cleanup::AsyncIterator(iterator) } else { Cleanup::Iterator(iterator) };
        self.b().open_targets(&[end]);
        if closes { self.b().open_cleanup(cleanup); }
        self.f().targets.push(Target { names: labels, end, next: Some(next), plain: true });
        self.b().open_targets(&[next]);
        self.round(kind, &names, left, value, body)?;
        self.b().close_targets();
        self.b().bind(next);
        if closes { self.b().close_cleanup(); }
        self.f().targets.pop();
        self.b().close_targets();
        self.b().jump(head);
        self.b().bind(end);
        self.scopes().pop();
        Ok(())
    }

    /// One round of a loop over values.
    fn round(&mut self, kind: Option<DeclKind>, names: &[(String, DeclKind)], left: &Pattern, value: Reg, body: &Stmt) -> Res {
        for (name, _) in names {
            let Some(var) = self.own(name) else { continue };
            match var.place {
                // A closure keeps the variable of its round.
                Place::Cell(cell) => {
                    self.constant(cell, Const::Hole);
                    self.emit(Op::NewCell { dst: cell, src: cell });
                }
                Place::Reg(r) if var.checked => self.constant(r, Const::Hole),
                _ => {}
            }
        }
        match (kind, left) {
            (Some(kind), Pattern::Ident(name)) if self.own(name).is_none() => {
                let own = self.reg();
                self.b().copy(own, value);
                self.initialize(name, kind, own)?;
            }
            (kind, left) => {
                if let Some(kind) = kind { for n in names_in(left) { self.declare_unset(&n, kind)?; } }
                self.bind_pattern(left, value, kind)?;
            }
        }
        match kind {
            Some(kind @ (DeclKind::Using | DeclKind::AwaitUsing)) => {
                let waits = kind == DeclKind::AwaitUsing;
                self.disposing_kinds(Some(waits), |c| {
                    c.dispose_later(value, kind)?;
                    c.branch(body)
                })
            }
            _ => self.branch(body),
        }
    }

    /// The names of the properties of an object and its prototypes, one per round.
    fn keys(&mut self, right: &Expr, value: Reg, head: Label, end: Label) -> Res {
        let (keys, at, count, object) = (self.reg(), self.reg(), self.reg(), self.reg());
        self.expr(right, keys)?;
        self.emit(Op::BranchNil { test: keys, when: true, empty: true, to: end });
        self.b().copy(object, keys);
        self.emit(Op::library(keys, I::AllKeys, [keys]));
        // Only an object can lose a property while the loop runs.
        let live = self.reg();
        self.emit(Op::IsKind { dst: live, src: object, kinds: super::library::any_object(), negate: false });
        self.constant(at, Const::Num(0.0));
        self.emit(Op::Length { dst: count, src: keys });
        self.b().bind(head);
        self.emit(Op::BranchCompare { op: Compare::Lt, lhs: at, rhs: count, when: false, to: end });
        self.emit(Op::GetIndex { dst: value, on: keys, key: at });
        self.b().binary(at, Arith::Add, at, Const::Num(1.0));
        let (has, present) = (self.reg(), self.b().label());
        self.b().branch(live, false, present);
        self.emit(Op::library(has, I::HasAttribute, [object, value]));
        self.b().branch(has, false, head);
        self.b().bind(present);
        Ok(())
    }

    // Resources.

    pub(super) fn disposing(&mut self, body: &[Stmt], run: impl FnOnce(&mut Self) -> Res) -> Res {
        let kinds: Vec<_> = scope::lexical_names(body).into_iter().map(|(_, k)| k).collect();
        let waits = kinds.contains(&DeclKind::AwaitUsing);
        self.disposing_kinds((waits || kinds.contains(&DeclKind::Using)).then_some(waits), run)
    }

    /// Dispose what `run` declared when it ends. Nothing is declared that needs it without `waits`.
    fn disposing_kinds(&mut self, waits: Option<bool>, run: impl FnOnce(&mut Self) -> Res) -> Res {
        let Some(waits) = waits else { return run(self) };
        let list = self.reg();
        self.emit(Op::New { dst: list, kind: LIST, items: vec![] });
        let outer = self.f().resources.replace(list);
        self.finally(run, |c, kind, value| {
            let (failed, error, one, end) = (c.reg(), c.reg(), c.reg(), c.b().label());
            c.b().copy(error, value);
            c.constant(one, Const::Num(Ending::FAILED));
            c.emit(Op::Compare { dst: failed, op: Compare::Strict, lhs: kind, rhs: one });
            c.b().branch(failed, false, end);
            // The end of a generator that is closed is no error that another one could suppress.
            c.emit(Op::library(failed, I::IsClosing, [value]));
            c.emit(Op::Truth { dst: failed, src: failed, negate: true });
            c.b().bind(end);
            c.dispose(list, failed, error, waits)
        })?;
        self.f().resources = outer;
        Ok(())
    }

    /// Add `value` to the resources of the block: three elements of the list, the value, the method
    /// that disposes it (nil for none) and how.
    fn dispose_later(&mut self, value: Reg, kind: DeclKind) -> Res {
        let list = self.f().resources.ok_or("a resource outside a block")?;
        let waits = kind == DeclKind::AwaitUsing;
        self.temporary(|c| {
            let at = c.b().regs(3);
            let (method, how) = (at + 1, at + 2);
            let (missing, found, bad, end) = (c.b().label(), c.b().label(), c.b().label(), c.b().label());
            c.b().copy(at, value);
            c.emit(Op::BranchNil { test: value, when: true, empty: true, to: missing });
            c.check_object(value)?;
            for (symbol, disposal) in [("asyncDispose", Disposal::Awaited), ("dispose", if waits { Disposal::Settled } else { Disposal::Plain })] {
                if !waits && symbol == "asyncDispose" { continue; }
                c.constant(how, disposal.number());
                c.constant(method, super::symbol(symbol));
                c.emit(Op::GetIndex { dst: method, on: value, key: method });
                c.emit(Op::BranchNil { test: method, when: false, empty: true, to: found });
            }
            c.b().jump(bad);
            c.b().bind(found);
            let (name, other, callable) = (c.reg(), c.reg(), c.b().label());
            c.emit(Op::library(name, I::TypeName, [method]));
            c.constant(other, "function");
            c.emit(Op::BranchCompare { op: Compare::Strict, lhs: name, rhs: other, when: true, to: callable });
            c.b().bind(bad);
            c.throw_new("TypeError", "the value of a using declaration has no dispose method")?;
            c.b().bind(missing);
            // Nothing to dispose; the end of the block still waits once.
            if waits {
                c.constant(method, Const::Nil);
                c.constant(how, Disposal::Awaited.number());
            } else {
                c.b().jump(end);
            }
            c.b().bind(callable);
            c.emit(Op::Append { to: list, items: Args::run(at, 3) });
            c.b().bind(end);
            Ok(())
        })
    }

    /// Dispose the resources in `list`, the last one first, and throw what went wrong: `error` when the
    /// block `failed`, in the end with every later error around it.
    fn dispose(&mut self, list: Reg, failed: Reg, error: Reg, waits: bool) -> Res {
        let (at, zero, key, value, method, how) = (self.reg(), self.reg(), self.reg(), self.reg(), self.reg(), self.reg());
        let (pending, awaited, kind) = (self.reg(), self.reg(), self.reg());
        let (nil, caught) = (self.reg(), self.reg());
        self.constant(zero, Const::Num(0.0));
        self.constant(nil, Const::Nil);
        self.constant(pending, Const::Bool(false));
        self.constant(awaited, Const::Bool(false));
        self.emit(Op::Length { dst: at, src: list });
        let (head, end, catch) = (self.b().here(), self.b().label(), self.b().label());
        self.emit(Op::BranchCompare { op: Compare::Lt, lhs: zero, rhs: at, when: false, to: end });
        for part in [how, method, value] {
            self.b().binary(at, Arith::Sub, at, Const::Num(1.0));
            self.b().copy(key, at);
            self.emit(Op::GetIndex { dst: part, on: list, key });
        }
        let is = |c: &mut Self, disposal: Disposal, when: bool, to: Label| {
            c.constant(kind, disposal.number());
            c.emit(Op::BranchCompare { op: Compare::Strict, lhs: how, rhs: kind, when, to });
        };
        if waits {
            // A resource that was missing is waited for once, unless another one was.
            let (ready, present) = (self.b().label(), self.b().label());
            is(self, Disposal::Plain, false, ready);
            self.wait_pending(pending, awaited, nil)?;
            self.b().bind(ready);
            self.b().branch_nil(method, false, present);
            self.constant(pending, Const::Bool(true));
            self.b().jump(head);
            self.b().bind(present);
        }
        self.b().open_try(catch, caught);
        let result = self.reg();
        self.emit(Op::Call { callee: method, receiver: Some(value), args: Args::none(), results: Results::one(result) });
        if waits {
            let (plain, settled) = (self.b().label(), self.b().label());
            is(self, Disposal::Plain, true, plain);
            is(self, Disposal::Awaited, true, settled);
            self.constant(result, Const::Nil);
            self.b().bind(settled);
            self.emit(Op::Await { dst: result, src: result });
            self.constant(awaited, Const::Bool(true));
            self.b().bind(plain);
        }
        self.b().close_try();
        self.b().jump(head);
        self.b().bind(catch);
        if waits {
            // The promise that stands for a method that does not wait is rejected before it is awaited.
            let other = self.b().label();
            is(self, Disposal::Settled, false, other);
            self.emit(Op::Await { dst: nil, src: nil });
            self.constant(nil, Const::Nil);
            self.constant(awaited, Const::Bool(true));
            self.b().bind(other);
        }
        let first = self.b().label();
        self.b().branch(failed, false, first);
        self.temporary(|c| {
            let at = c.b().regs(4);
            c.emit(Op::GetGlobal { dst: at, name: "SuppressedError".into(), optional: true });
            c.b().branch_nil(at, true, first);
            c.b().copy(at + 1, caught);
            c.b().copy(at + 2, error);
            c.constant(at + 3, "An error was suppressed during disposal.");
            c.emit(Op::Construct { dst: caught, class: at, args: vec![at + 1, at + 2, at + 3] });
            Ok(())
        })?;
        self.b().bind(first);
        self.b().copy(error, caught);
        self.constant(failed, Const::Bool(true));
        self.b().jump(head);
        self.b().bind(end);
        if waits { self.wait_pending(pending, awaited, nil)?; }
        let done = self.b().label();
        self.b().branch(failed, false, done);
        self.emit(Op::Throw { value: error, keeps_frames: true });
        self.b().bind(done);
        Ok(())
    }

    /// Wait once when that is `pending` and nothing was `awaited`.
    fn wait_pending(&mut self, pending: Reg, awaited: Reg, nil: Reg) -> Res {
        let skip = self.b().label();
        self.b().branch(pending, false, skip);
        self.b().branch(awaited, true, skip);
        self.temporary(|c| {
            let unused = c.reg();
            c.emit(Op::Await { dst: unused, src: nil });
            Ok(())
        })?;
        self.constant(pending, Const::Bool(false));
        self.b().bind(skip);
        Ok(())
    }

    /// Whether a call treats the callee apart from others: `super`, or the global `eval` or `Function`.
    fn special_callee(&mut self, callee: &Expr) -> Res<bool> {
        Ok(match callee {
            Expr::Paren(e) => self.special_callee(e)?,
            Expr::Super => true,
            Expr::Ident(n) => matches!(n.as_str(), "eval" | "Function") && self.resolve(n)?.1.is_none(),
            _ => false,
        })
    }

    /// Call a function of the library written in JavaScript.
    pub fn helper(&mut self, name: &str, args: &[Reg], dst: Reg) {
        let b = self.b();
        let mark = b.mark();
        let (callee, receiver) = (b.reg(), b.reg());
        b.get_global(callee, name);
        b.constant(receiver, Const::Nil);
        b.emit(Op::Call { callee, receiver: Some(receiver), args: args.to_vec().into(), results: Results::one(dst) });
        b.release(mark);
    }
}

/// How the resource of a `using` declaration is disposed.
#[derive(Clone, Copy)]
enum Disposal {
    /// Its method is called.
    Plain,
    /// What its method returns is awaited.
    Awaited,
    /// The same as if its method returned a promise for nothing, or one that is rejected.
    Settled,
}

impl Disposal {
    fn number(self) -> Const { Const::Num(f64::from(self as u8)) }
}

#[cfg(all(test, feature = "aot-dynamic"))]
#[test]
fn a_loop_head_can_be_any_target() {
    for head in ["x", "o.a", "o[x]", "[x]", "[x, o.a = 1, ...y]", "{ x, a: o.a, ...y }", "[[x], { a: [y] }]"] {
        for kind in ["of", "in"] {
            let source = format!("var x, y, o = {{}};\nfor ({head} {kind} [[1]]) console.log(x);\nfunction f() {{ for ({head} {kind} [[1]]) return () => x; }}\nf();\n");
            if let Err(why) = super::build(&[("input.js".into(), source.clone())], false, &|_| false) { panic!("{why}\n{source}"); }
        }
    }
}
