//! Statements and patterns.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, LIST, OBJECT, TYPE};
use lumen_vm::ir::{Arith, Compare, Const, Label, Op, Over, Reg, Results, Spread};

use super::function::{literal, name_of, Compiler, Exit, Kind, Place, Res, Role, Source, Use};
use super::scope::{self, id, names_in, Id, Opens, DEFAULT, THIS, WITH};
use crate::ast::*;

/// The kind a `finally` block starts with when nothing went wrong, and when an error did. Other jumps
/// count on from there.
const NORMAL: f64 = 0.0;
const FAILED: f64 = 1.0;
const FIRST_USE: usize = 2;

impl Compiler<'_> {
    pub fn statements(&mut self, list: &[Stmt]) -> Res { list.iter().try_for_each(|s| self.statement(s)) }

    pub fn statement(&mut self, s: &Stmt) -> Res { self.labeled(s, vec![]) }

    fn labeled(&mut self, s: &Stmt, labels: Vec<String>) -> Res {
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
            Stmt::FuncDecl(f) => self.promote(f)?,
            Stmt::Empty | Stmt::Debugger | Stmt::Import(_) | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } => {}
            Stmt::Return(e) => self.temporary(|c| {
                let value = e.as_ref().map(|e| c.operand(e, &[])).transpose()?;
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
                self.looped(labels, end, head, 0, |c| c.branch(body))?;
                self.b().jump(head);
                self.b().bind(end);
            }
            Stmt::DoWhile { body, test } => {
                let (head, next, end) = (self.b().here(), self.b().label(), self.b().label());
                self.looped(labels, end, next, 0, |c| c.branch(body))?;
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
            c.functions(at, body)?;
            c.declare_early(at, &scope::lexical_names(body))?;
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
                (pattern, Some(value)) if kind == DeclKind::Var => self.temporary(|c| match pattern {
                    Pattern::Ident(n) => c.effect_assign(n, value),
                    pattern => {
                        let src = c.operand(value, &[])?;
                        c.bind_pattern(pattern, src, None)
                    }
                })?,
                (Pattern::Ident(name), value) => {
                    let at = self.scopes().last().ok_or("no scope")?.id;
                    let fixed = value.as_ref().and_then(literal).filter(|_| kind == DeclKind::Const && !self.facts.early(at, name));
                    let dst = self.reg();
                    match value {
                        Some(value) => self.temporary(|c| c.named(value, Some(name), dst))?,
                        None => self.constant(dst, Const::Nil),
                    }
                    if let (Some(value), None) = (fixed, self.own(name)) { self.bind(name, Place::Const(value), Kind::Constant, false); }
                    if matches!(kind, DeclKind::Using | DeclKind::AwaitUsing) { self.dispose_later(dst, kind)?; }
                    self.initialize(name, kind, dst)?;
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
            (Pattern::Ident(name), None) => self.temporary(|c| {
                let target = c.variable(name)?;
                c.put(&target, src)
            }),
            (Pattern::Member(e), _) => self.temporary(|c| {
                let target = c.target(e, &[])?;
                c.put(&target, src)
            }),
            (Pattern::Object(o), _) => self.temporary(|c| c.bind_object(o, src, declares)),
            (Pattern::Array(elems), _) => self.temporary(|c| c.bind_array(elems, src, declares)),
        }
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
                let value = c.reg();
                c.emit(match &key {
                    Ok(name) => Op::GetField { dst: value, on: src, name: name.into(), called: false },
                    Err(key) => Op::GetIndex { dst: value, on: src, key: *key },
                });
                if let Some(d) = &p.default { c.default(value, d, name_of(&p.value))?; }
                c.bind_pattern(&p.value, value, declares)
            })?;
            taken.push(key);
        }
        let Some(rest) = &o.rest else { return Ok(()) };
        let (object, existed) = (self.reg(), self.reg());
        self.emit(Op::New { dst: object, kind: OBJECT, items: vec![] });
        self.emit(Op::library(existed, I::ObjectAssign, [object, src]));
        for key in taken {
            let key = self.key_register(key);
            self.emit(Op::Delete { on: object, key, existed });
        }
        self.bind_pattern(&Pattern::Ident(rest.clone()), object, declares)
    }

    fn bind_array(&mut self, elems: &[ArrayPatElem], src: Reg, declares: Option<DeclKind>) -> Res {
        let first = self.b().regs(elems.len());
        let rest = matches!(elems.last(), Some(ArrayPatElem::Rest(_)));
        if rest {
            let (iterator, has) = (self.reg(), self.reg());
            self.emit(Op::Iterate { dst: iterator, src, over: Over::Default });
            for i in 0..elems.len() - 1 { self.emit(Op::Next { dst: first + i, iterator, has }); }
            let list = first + elems.len() - 1;
            self.emit(Op::New { dst: list, kind: LIST, items: vec![] });
            self.emit(Op::Extend { to: list, from: iterator });
        } else {
            let from = self.reg();
            self.b().copy(from, src);
            self.emit(Op::Unpack { first, count: elems.len(), src: from, how: Spread::Pad });
        }
        for (i, e) in elems.iter().enumerate() {
            let value = first + i;
            match e {
                ArrayPatElem::Hole => {}
                ArrayPatElem::Elem { pattern, default } => {
                    if let Some(d) = default { self.default(value, d, name_of(pattern))?; }
                    self.bind_pattern(pattern, value, declares)?;
                }
                ArrayPatElem::Rest(p) => self.bind_pattern(p, value, declares)?,
            }
        }
        Ok(())
    }

    // Jumps.

    /// Run `body` as the statement that `labels` name.
    fn exit_named(&mut self, labels: Vec<String>, body: impl FnOnce(&mut Self) -> Res) -> Res {
        if labels.is_empty() { return body(self); }
        let end = self.b().label();
        self.f().exits.push(Exit::Target { labels, end, next: None, plain: false, kept: 0 });
        body(self)?;
        self.f().exits.pop();
        self.b().bind(end);
        Ok(())
    }

    fn looped(&mut self, labels: Vec<String>, end: Label, next: Label, kept: usize, body: impl FnOnce(&mut Self) -> Res) -> Res {
        self.f().exits.push(Exit::Target { labels, end, next: Some(next), plain: true, kept });
        body(self)?;
        self.f().exits.pop();
        Ok(())
    }

    fn jump_out(&mut self, label: Option<&str>, continues: bool) -> Res {
        let found = self.f().exits.iter().enumerate().rev().find_map(|(i, e)| match e {
            Exit::Target { labels, end, next, plain, kept } => {
                let named = label.map_or(*plain && (!continues || next.is_some()), |l| labels.iter().any(|n| n == l));
                let to = if continues { next.map(|n| (n, i + 1 + kept)) } else { Some((*end, i + 1)) };
                if named { to } else { None }
            }
            _ => None,
        });
        let (to, depth) = found.ok_or("a jump without a target")?;
        self.leave(depth, Use::Jump { to, depth }, None)
    }

    /// Leave everything above `depth`, and then go where `target` says.
    fn leave(&mut self, depth: usize, target: Use, value: Option<Reg>) -> Res {
        for i in (depth..self.f().exits.len()).rev() {
            match &mut self.f().exits[i] {
                Exit::Target { .. } => {}
                Exit::Handler => self.b().leave(),
                Exit::Iterator(source) => {
                    let source = *source;
                    self.close_source(source)?;
                }
                Exit::Finally { at, kind, value: kept, uses } => {
                    let (at, kind, kept) = (*at, *kind, *kept);
                    let n = uses.iter().position(|u| *u == target).unwrap_or_else(|| { uses.push(target); uses.len() - 1 });
                    if target == Use::Return {
                        match value { Some(v) => self.b().copy(kept, v), None => self.constant(kept, Const::Nil) }
                    }
                    self.constant(kind, Const::Num((FIRST_USE + n) as f64));
                    self.b().jump(at);
                    return Ok(());
                }
            }
        }
        match target {
            Use::Jump { to, .. } => self.b().jump(to),
            Use::Return => self.b().ret(value.into_iter().collect::<Vec<_>>()),
        }
        Ok(())
    }

    pub fn return_(&mut self, value: Option<Reg>) -> Res {
        if self.f().role != (Role::Constructor { derived: true }) { return self.leave(0, Use::Return, value); }
        // A constructor returns its receiver, unless it returns another object.
        let result = self.reg();
        let end = self.b().label();
        match value {
            Some(v) => {
                self.b().copy(result, v);
                self.b().branch_nil(result, false, end);
            }
            None => {}
        }
        let this = self.internal(THIS)?;
        self.load(&this, result)?;
        self.b().bind(end);
        self.leave(0, Use::Return, Some(result))
    }

    /// Run `last` after `body`, however that ends. `last` receives the kind of the end and its value.
    pub fn finally(&mut self, body: impl FnOnce(&mut Self) -> Res, last: impl FnOnce(&mut Self, Reg, Reg) -> Res) -> Res {
        let (kind, value) = (self.reg(), self.reg());
        let (handler, at, end) = (self.b().label(), self.b().label(), self.b().label());
        self.b().enter(handler, value);
        let exits = &mut self.f().exits;
        exits.push(Exit::Finally { at, kind, value, uses: vec![] });
        exits.push(Exit::Handler);
        self.temporary(body)?;
        self.f().exits.pop();
        self.b().leave();
        self.constant(kind, Const::Num(NORMAL));
        self.b().jump(at);
        self.b().bind(handler);
        self.constant(kind, Const::Num(FAILED));
        self.b().bind(at);
        let Some(Exit::Finally { uses, .. }) = self.f().exits.pop() else { return Err("unbalanced exits".into()) };
        self.temporary(|c| last(c, kind, value))?;
        self.b().branch(kind, false, end);
        for (n, target) in uses.into_iter().enumerate() {
            let other = self.b().label();
            let expected = self.reg();
            self.constant(expected, Const::Num((FIRST_USE + n) as f64));
            self.emit(Op::BranchCompare { op: Compare::Strict, lhs: kind, rhs: expected, when: false, to: other });
            let depth = match target { Use::Return => 0, Use::Jump { depth, .. } => depth };
            self.leave(depth, target, Some(value).filter(|_| target == Use::Return))?;
            self.b().bind(other);
        }
        self.emit(Op::Throw { value, keeps_frames: true });
        self.b().bind(end);
        Ok(())
    }

    fn caught(&mut self, block: &Vec<Stmt>, handler: Option<&(Option<Pattern>, Vec<Stmt>)>) -> Res {
        let at = id(Opens::Block, block);
        let Some(h) = handler else { return self.block(at, block, |_| Ok(())) };
        let error = self.reg();
        let (catch, end) = (self.b().label(), self.b().label());
        self.emit(Op::Enter { handler: catch, value: error, cleanup: false });
        self.f().exits.push(Exit::Handler);
        self.block(at, block, |_| Ok(()))?;
        self.f().exits.pop();
        self.b().leave();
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
        for n in names_in(pattern) { self.declare_unset(&n, DeclKind::Let)?; }
        self.bind_pattern(pattern, error, Some(DeclKind::Let))
    }

    fn switch(&mut self, labels: Vec<String>, disc: &Expr, cases: &Vec<SwitchCase>) -> Res {
        let value = self.reg();
        self.expr(disc, value)?;
        let at = id(Opens::Block, cases);
        let body = || cases.iter().flat_map(|c| &c.body);
        self.open(at);
        self.functions(at, body())?;
        self.declare_early(at, &scope::lexical_names(body()))?;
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
        self.f().exits.push(Exit::Target { labels, end, next: None, plain: true, kept: 0 });
        for (i, case) in cases.iter().enumerate() {
            self.b().bind(first + i);
            self.statements(&case.body)?;
        }
        self.f().exits.pop();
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
        match init {
            Some(ForInit::VarDecl { kind, decls }) => self.declarations(*kind, decls)?,
            Some(ForInit::Expr(e)) => self.effect(e)?,
            None => {}
        }
        let (head, next, end) = (self.b().here(), self.b().label(), self.b().label());
        if let Some(test) = test { self.jump_if(test, false, end)?; }
        self.looped(labels, end, next, 0, |c| c.branch(body))?;
        self.b().bind(next);
        // Closures made in one round keep the variables of that round.
        for (name, _) in &names {
            if let Some(Place::Cell(cell)) = self.own(name).map(|v| v.place) {
                self.temporary(|c| {
                    let value = c.reg();
                    c.emit(Op::GetCell { dst: value, cell, unset: true });
                    c.emit(Op::NewCell { dst: cell, src: value });
                    Ok(())
                })?;
            }
        }
        if let Some(update) = update { self.effect(update)?; }
        self.b().jump(head);
        self.b().bind(end);
        if at.is_some() { self.scopes().pop(); }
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
        let (head, end) = (self.b().label(), self.b().label());
        let value = self.reg();
        if !of {
            self.keys(right, value, head, end)?;
            self.looped(labels, end, head, 0, |c| c.round(kind, &names, left, value, body))?;
            self.b().jump(head);
            self.b().bind(end);
            self.scopes().pop();
            return Ok(());
        }
        let source = if waits { self.awaited(right, value, head, end)? } else { self.values(right, value, head, end)? };
        let (error, abort) = (self.reg(), self.b().label());
        self.b().enter(abort, error);
        self.looped(labels, end, head, 1, |c| {
            c.f().exits.push(Exit::Iterator(source));
            c.f().exits.push(Exit::Handler);
            c.round(kind, &names, left, value, body)?;
            c.f().exits.truncate(c.frames_exits() - 2);
            Ok(())
        })?;
        self.b().leave();
        self.b().jump(head);
        self.b().bind(abort);
        self.close_source(source)?;
        self.emit(Op::Throw { value: error, keeps_frames: true });
        self.b().bind(end);
        self.scopes().pop();
        Ok(())
    }

    fn frames_exits(&mut self) -> usize { self.f().exits.len() }

    /// One round of a loop over values.
    fn round(&mut self, kind: Option<DeclKind>, names: &[(String, DeclKind)], left: &Pattern, value: Reg, body: &Stmt) -> Res {
        for (name, _) in names {
            // A closure keeps the variable of its round.
            if let Some(Place::Cell(cell)) = self.own(name).map(|v| v.place) {
                self.constant(cell, Const::Hole);
                self.emit(Op::NewCell { dst: cell, src: cell });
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
        let (keys, at, count) = (self.reg(), self.reg(), self.reg());
        self.expr(right, keys)?;
        self.emit(Op::BranchNil { test: keys, when: true, empty: true, to: end });
        self.constant(at, "constructor");
        self.emit(Op::library(keys, I::AllKeys, [keys, at]));
        self.constant(at, Const::Num(0.0));
        self.b().bind(head);
        self.emit(Op::Length { dst: count, src: keys });
        self.emit(Op::BranchCompare { op: Compare::Lt, lhs: at, rhs: count, when: false, to: end });
        self.emit(Op::GetIndex { dst: value, on: keys, key: at });
        self.b().binary(at, Arith::Add, at, Const::Num(1.0));
        Ok(())
    }

    fn values(&mut self, right: &Expr, value: Reg, head: Label, end: Label) -> Res<Source> {
        let (iterator, has) = (self.reg(), self.reg());
        self.temporary(|c| {
            let src = c.operand(right, &[])?;
            c.emit(Op::Iterate { dst: iterator, src, over: Over::Default });
            Ok(())
        })?;
        self.b().bind(head);
        self.emit(Op::Next { dst: value, iterator, has });
        self.b().branch(has, false, end);
        Ok(Source { iterator, waits: None })
    }

    /// Values that can take time to arrive: of an asynchronous iterator, or of another one whose values
    /// are promises.
    fn awaited(&mut self, right: &Expr, value: Reg, head: Label, end: Label) -> Res<Source> {
        let (iterator, has, waits, settles) = (self.reg(), self.reg(), self.reg(), self.reg());
        self.temporary(|c| {
            let (src, method) = (c.reg(), c.reg());
            c.expr(right, src)?;
            let (own, plain) = (c.b().label(), c.b().label());
            c.constant(waits, Const::Bool(true));
            c.constant(settles, Const::Bool(false));
            c.b().get_field(method, src, "Symbol.asyncIterator");
            c.emit(Op::BranchNil { test: method, when: false, empty: true, to: own });
            // A generator is its own iterator.
            c.constant(settles, Const::Bool(true));
            c.b().copy(iterator, src);
            c.b().get_field(method, src, "next");
            c.emit(Op::BranchNil { test: method, when: true, empty: true, to: plain });
            c.b().jump(head);
            c.b().bind(plain);
            c.constant(waits, Const::Bool(false));
            c.emit(Op::Iterate { dst: iterator, src, over: Over::Default });
            c.b().jump(head);
            c.b().bind(own);
            c.emit(Op::Call { callee: method, receiver: Some(src), args: vec![].into(), results: Results::one(iterator) });
            Ok(())
        })?;
        self.b().bind(head);
        let (cursor, settle, ready) = (self.b().label(), self.b().label(), self.b().label());
        self.b().branch(waits, false, cursor);
        self.temporary(|c| {
            let (method, result) = (c.reg(), c.reg());
            c.b().get_field(method, iterator, "next");
            c.emit(Op::Call { callee: method, receiver: Some(iterator), args: vec![].into(), results: Results::one(result) });
            c.emit(Op::Await { dst: result, src: result });
            c.b().get_field(has, result, "done");
            c.b().branch(has, true, end);
            c.b().get_field(value, result, "value");
            c.b().branch(settles, false, ready);
            c.b().jump(settle);
            Ok(())
        })?;
        self.b().bind(cursor);
        self.emit(Op::Next { dst: value, iterator, has });
        self.b().branch(has, false, end);
        self.b().bind(settle);
        self.emit(Op::Await { dst: value, src: value });
        self.b().bind(ready);
        Ok(Source { iterator, waits: Some(waits) })
    }

    /// Tell an iterator that nothing more is taken from it.
    fn close_source(&mut self, source: Source) -> Res {
        let Source { iterator, waits } = source;
        let (end, cursor) = (self.b().label(), self.b().label());
        if let Some(waits) = waits {
            self.b().branch(waits, false, cursor);
            self.temporary(|c| {
                let method = c.reg();
                c.b().get_field(method, iterator, "return");
                c.emit(Op::BranchNil { test: method, when: true, empty: true, to: end });
                c.emit(Op::Call { callee: method, receiver: Some(iterator), args: vec![].into(), results: Results::one(method) });
                c.emit(Op::Await { dst: method, src: method });
                c.b().jump(end);
                Ok(())
            })?;
        }
        self.b().bind(cursor);
        self.emit(Op::CloseIterator { iterator, result: None });
        self.b().bind(end);
        Ok(())
    }

    // Resources.

    fn disposing(&mut self, body: &[Stmt], run: impl FnOnce(&mut Self) -> Res) -> Res {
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
            let (failed, result, one) = (c.reg(), c.reg(), c.reg());
            c.constant(one, Const::Num(FAILED));
            c.emit(Op::Compare { dst: failed, op: Compare::Strict, lhs: kind, rhs: one });
            c.helper(if waits { "__disposeAsync" } else { "__dispose" }, &[list, failed, value], result);
            if waits { c.emit(Op::Await { dst: result, src: result }); }
            Ok(())
        })?;
        self.f().resources = outer;
        Ok(())
    }

    fn dispose_later(&mut self, value: Reg, kind: DeclKind) -> Res {
        let list = self.f().resources.ok_or("a resource outside a block")?;
        self.temporary(|c| {
            let (waits, unused) = (c.reg(), c.reg());
            c.constant(waits, Const::Bool(kind == DeclKind::AwaitUsing));
            c.helper("__use", &[list, value, waits], unused);
            Ok(())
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
