//! Functions, their scopes and their variables.

use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, MISSING, TYPE};
use lumen_vm::ir::{Builder, Capture, Compare, Const, FuncId, Function as Code, Label, Op, Reg, Results};

use super::scope::{self, id, Facts, Id, Opens, ARGUMENTS, DEFAULT, NEW_TARGET, THIS, WITH};
use super::Program;
use crate::ast::*;
use crate::interpreter::{collect_hoist_ops, unwrap_export};

/// The running function itself.
const CALLEE: &str = "%callee";

pub(super) type Res<T = ()> = Result<T, String>;

/// Where a variable lives.
#[derive(Clone, Debug)]
pub(super) enum Place {
    Reg(Reg),
    /// A cell that closures share, held by a register.
    Cell(Reg),
    /// The same of an enclosing function.
    Captured(usize),
    Global(String),
    Const(Const),
    /// The exports of a module.
    Namespace(usize),
    /// The object that holds the globals.
    Globals,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Variable,
    Constant,
    /// A function's own name inside it. Assigning it does nothing in sloppy code.
    Own,
}

#[derive(Clone, Debug)]
pub(super) struct Variable {
    key: u32,
    pub place: Place,
    pub kind: Kind,
    /// It can be read before its declaration ran.
    pub checked: bool,
}

impl Variable {
    /// Something that is not a variable of a scope.
    pub fn fixed(place: Place) -> Self { Self { key: 0, place, kind: Kind::Constant, checked: false } }
}

pub(super) struct Scope {
    pub id: Id,
    pub names: HashMap<String, Variable>,
    /// The private names of a class: the key, and whether it is a method that cannot be assigned.
    pub private: HashMap<String, (String, bool)>,
}

/// What a jump out of a statement passes.
pub(super) enum Exit {
    /// A loop or `switch`, or a labeled statement when it is not `plain`. `kept` of the exits above it stay
    /// when the loop continues.
    Target { labels: Vec<String>, end: Label, next: Option<Label>, plain: bool, kept: usize },
    /// An active handler.
    Handler,
    Iterator(Source),
    Finally { at: Label, kind: Reg, value: Reg, uses: Vec<Use> },
}

/// What a loop takes values from. With `waits`, that register tells whether it is an iterator whose
/// results are awaited.
#[derive(Clone, Copy)]
pub(super) struct Source { pub iterator: Reg, pub waits: Option<Reg> }

/// How control goes on after a `finally` block.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Use { Return, Jump { to: Label, depth: usize } }

/// What kind of class member a function is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role { Plain, Constructor { derived: bool } }

pub(super) struct Frame {
    pub b: Builder,
    pub scopes: Vec<Scope>,
    captures: Vec<(u32, Capture)>,
    pub exits: Vec<Exit>,
    /// Where an optional chain goes when a value is missing.
    pub chains: Vec<Label>,
    pub strict: bool,
    pub generator: bool,
    pub asynchronous: bool,
    pub role: Role,
    /// The scope name of the object `super` starts from.
    pub home: Option<&'static str>,
    /// Where the values of expression statements go, when something wants the last one.
    pub completion: Option<Reg>,
    /// Functions in blocks that also set a variable of this function.
    pub promoted: Vec<*const Function>,
    pub root: bool,
}

/// How a function is created.
#[derive(Clone, Copy)]
pub(super) struct Member<'a> {
    pub name: Option<&'a str>,
    pub home: Option<&'static str>,
    pub role: Role,
    pub class: Option<&'a Rc<Class>>,
}

impl Default for Member<'_> {
    fn default() -> Self { Self { name: None, home: None, role: Role::Plain, class: None } }
}

pub(super) struct Compiler<'a> {
    pub program: &'a Program,
    pub facts: &'a Facts,
    /// The module being compiled.
    pub module: usize,
    pub functions: BTreeMap<FuncId, Code>,
    pub frames: Vec<Frame>,
    keys: u32,
    /// Numbers things that need a name of their own.
    pub serial: usize,
}

impl<'a> Compiler<'a> {
    pub fn new(program: &'a Program, facts: &'a Facts) -> Self {
        Self { program, facts, module: 0, functions: BTreeMap::new(), frames: vec![], keys: 0, serial: 0 }
    }

    pub fn f(&mut self) -> &mut Frame { self.frames.last_mut().expect("a function is being compiled") }
    pub fn b(&mut self) -> &mut Builder { &mut self.f().b }
    pub fn reg(&mut self) -> Reg { self.b().reg() }
    pub fn emit(&mut self, op: Op) { self.b().emit(op); }
    /// Run `f` and reuse its registers afterwards.
    pub fn temporary<T>(&mut self, f: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        let mark = self.b().mark();
        let out = f(self)?;
        self.b().release(mark);
        Ok(out)
    }
    pub fn serial(&mut self) -> usize {
        self.serial += 1;
        self.serial
    }

    // Functions.

    fn frame(&mut self, name: &str, params: usize, strict: bool) -> Frame {
        Frame {
            b: Builder::new(name, params), scopes: vec![], captures: vec![], exits: vec![], chains: vec![], strict,
            generator: false, asynchronous: false, role: Role::Plain, home: None, completion: None, promoted: vec![], root: false,
        }
    }

    /// End the innermost function and create its closure in `dst`.
    fn close_function(&mut self, at: FuncId, dst: Reg) -> Res {
        let frame = self.frames.pop().ok_or("no function to end")?;
        let mut code = frame.b.finish()?;
        code.captures = frame.captures.len();
        self.functions.insert(at, code);
        let captures = frame.captures.into_iter().map(|(_, c)| c).collect();
        self.emit(Op::Closure { dst, function: at, captures });
        Ok(())
    }

    /// A function the compiler writes: a method of `params` parameters, after its receiver.
    pub fn synthetic(&mut self, name: &str, params: usize, dst: Reg, body: impl FnOnce(&mut Self) -> Res) -> Res {
        let at = self.serial();
        let home = self.frames.last().and_then(|f| f.home);
        let mut frame = self.frame(name, params + 1, true);
        frame.b.function().traits.method = true;
        frame.home = home;
        self.frames.push(frame);
        body(self)?;
        self.close_function(at, dst)
    }

    /// The body of a module, as a function without captures.
    pub fn module(&mut self, name: &str, body: &Vec<Stmt>, strict: bool, waits: bool) -> Res<FuncId> {
        let at = self.serial();
        let mut frame = self.frame(name, 0, strict);
        frame.root = true;
        frame.asynchronous = waits;
        let traits = &mut frame.b.function().traits;
        (traits.asynchronous, traits.promise) = (waits, waits);
        self.frames.push(frame);
        self.open(id(Opens::Module, body));
        let this = if self.program.modules[self.module].script { Place::Globals } else { Place::Const(Const::Nil) };
        self.bind(THIS, this, Kind::Constant, false);
        self.body(body, strict, &[])?;
        self.scopes().pop();
        let frame = self.frames.pop().ok_or("no module to end")?;
        self.functions.insert(at, frame.b.finish()?);
        Ok(at)
    }

    /// The closure of `f` in `dst`. Only the last operation writes `dst`.
    pub fn function(&mut self, f: &Rc<Function>, member: Member, dst: Reg) -> Res<FuncId> {
        let own = f.name.as_deref().filter(|_| f.is_fn_expr && !f.is_arrow);
        let name_scope = id(Opens::Name, &**f);
        let mark = self.b().mark();
        let mut itself = None;
        // Only its own identity tells a function whether `new` called it.
        let constructible = !f.is_arrow && !f.is_method && member.role == Role::Plain && f.scan_flags() & SCAN_NEW_TARGET != 0;
        let used = own.filter(|n| self.facts.shared(name_scope, n));
        self.open(name_scope);
        if constructible || used.is_some() {
            let cell = self.reg();
            self.emit(Op::Const { dst: cell, value: Const::Nil });
            self.emit(Op::NewCell { dst: cell, src: cell });
            self.bind(CALLEE, Place::Cell(cell), Kind::Constant, false);
            if let Some(name) = used { self.bind(name, Place::Cell(cell), Kind::Own, false); }
            itself = Some(cell);
        }
        let at = self.serial();
        let uses_arguments = !f.is_arrow && f.scan_flags() & SCAN_ARGUMENTS != 0 && !scope::parameter_names(f).iter().any(|n| n == ARGUMENTS);
        let receiver = usize::from(!f.is_arrow);
        let rest = f.params.last().is_some_and(|p| p.rest);
        let plain = f.params.len() - usize::from(rest);
        let optional = f.params[..plain].iter().position(|p| p.default.is_some()).unwrap_or(plain);
        let name = member.name.or(f.name.as_deref()).filter(|n| *n != DEFAULT).unwrap_or(if f.name.is_some() { "default" } else { "" });
        // `arguments` holds every argument, so the parameters are copies of them.
        let mut frame = self.frame(name, receiver + if uses_arguments { 0 } else { plain }, f.is_strict);
        let code = frame.b.function();
        code.required = receiver + optional;
        code.traits.method = !f.is_arrow;
        code.traits.variadic = rest || uses_arguments;
        code.traits.generator = f.is_generator;
        code.traits.asynchronous = f.is_async;
        code.traits.promise = f.is_async && !f.is_generator;
        (frame.generator, frame.asynchronous, frame.role) = (f.is_generator, f.is_async, member.role);
        frame.home = member.home.or_else(|| self.frames.last().and_then(|f| f.home));
        self.frames.push(frame);
        let first = if uses_arguments && plain > 0 { self.b().regs(plain) } else { receiver };
        if uses_arguments {
            self.b().function().required = receiver;
            if plain > 0 { self.emit(Op::Varargs { results: Results::To { first, count: plain } }); }
        }
        self.receiver(f, member)?;
        let scope = id(Opens::Function, &**f);
        if uses_arguments {
            let list = self.reg();
            self.emit(Op::RestList { dst: list, tuple: false });
            self.declare_value(scope, ARGUMENTS, list)?;
        }
        self.parameters(f, scope, first, rest)?;
        self.body(&f.body(), f.is_strict, &scope::parameter_names(f))?;
        if matches!(member.role, Role::Constructor { derived: true }) && self.b().falls() { self.return_(None)?; }
        self.close_function(at, dst)?;
        if let Some(cell) = itself { self.emit(Op::SetCell { cell, src: dst }); }
        self.scopes().pop();
        self.b().release(mark);
        Ok(at)
    }

    /// A function that sees nothing but the globals.
    pub fn detached(&mut self, f: &Rc<Function>) -> Res<FuncId> {
        let outer = std::mem::take(&mut self.frames);
        let frame = self.frame("", 0, false);
        self.frames.push(frame);
        let dst = self.reg();
        let made = self.function(f, Member::default(), dst);
        self.frames = outer;
        made
    }

    /// Open the scope of a function and set what it knows about its call.
    fn receiver(&mut self, f: &Rc<Function>, member: Member) -> Res {
        let scope = id(Opens::Function, &**f);
        let base = member.class.filter(|_| member.role == Role::Constructor { derived: false });
        if let Some(class) = base { self.define_fields(class, 0)?; }
        self.open(scope);
        if f.is_arrow { return Ok(()); }
        let uses = f.scan_flags();
        if member.role == (Role::Constructor { derived: true }) {
            // The receiver is not there until the parent returned it.
            let unset = self.reg();
            self.emit(Op::Const { dst: unset, value: Const::Hole });
            let place = if self.facts.shared(scope, THIS) {
                self.emit(Op::NewCell { dst: unset, src: unset });
                Place::Cell(unset)
            } else {
                Place::Reg(unset)
            };
            let checked = self.facts.early(scope, THIS);
            self.bind(THIS, place, Kind::Variable, checked);
        } else if uses & SCAN_THIS != 0 {
            if !f.is_strict && !f.is_method { self.emit(Op::library(0, I::NilToGlobals, [0])); }
            self.declare_value(scope, THIS, 0)?;
        }
        if uses & SCAN_NEW_TARGET != 0 {
            let target = self.reg();
            self.new_target(f, member, target)?;
            self.declare_value(scope, NEW_TARGET, target)?;
        }
        Ok(())
    }

    /// What `new` was applied to: an instance knows its class.
    fn new_target(&mut self, f: &Rc<Function>, member: Member, dst: Reg) -> Res {
        if member.role != Role::Plain { self.b().get_field(dst, 0, "constructor"); return Ok(()); }
        self.emit(Op::Const { dst, value: Const::Nil });
        if f.is_method { return Ok(()); }
        self.temporary(|c| {
            let (callee, end) = (c.reg(), c.b().label());
            let var = c.internal(CALLEE)?;
            c.load(&var, callee)?;
            c.emit(Op::BranchNil { test: 0, when: true, empty: true, to: end });
            c.emit(Op::InstanceOf { dst: callee, src: 0, class: callee });
            c.b().branch(callee, false, end);
            c.b().get_field(dst, 0, "constructor");
            c.b().bind(end);
            Ok(())
        })
    }

    fn parameters(&mut self, f: &Rc<Function>, scope: Id, first: Reg, rest: bool) -> Res {
        let plain = f.params.len() - usize::from(rest);
        // Every name exists before the first default value runs.
        for (i, p) in f.params[..plain].iter().enumerate() {
            match &p.pattern {
                Pattern::Ident(n) if p.default.is_none() => self.declare_value(scope, n, first + i)?,
                pattern => for n in scope::names_in(pattern) { self.declare_nil(scope, &n)?; },
            }
        }
        for (i, p) in f.params[..plain].iter().enumerate() {
            if matches!((&p.pattern, &p.default), (Pattern::Ident(_), None)) { continue; }
            let value = first + i;
            if let Some(d) = &p.default { self.default(value, d, name_of(&p.pattern))?; }
            self.bind_pattern(&p.pattern, value, Some(DeclKind::Let))?;
        }
        if let Some(p) = f.params.last().filter(|_| rest) {
            let list = self.reg();
            self.emit(Op::RestList { dst: list, tuple: false });
            if self.b().function().params < first + plain {
                // The list starts at the first argument.
                self.temporary(|c| {
                    let from = c.reg();
                    c.emit(Op::Const { dst: from, value: Const::Num(plain as f64) });
                    c.emit(Op::library(list, I::ListSlice, [list, from]));
                    Ok(())
                })?;
            }
            for n in scope::names_in(&p.pattern) { self.declare_nil(scope, &n)?; }
            self.bind_pattern(&p.pattern, list, Some(DeclKind::Let))?;
        }
        Ok(())
    }

    /// The statements of a function or module, in the scope that is open.
    pub fn body(&mut self, body: &[Stmt], strict: bool, params: &[String]) -> Res {
        let scope = self.scopes().last().ok_or("no scope")?.id;
        let mut functions = Vec::new();
        for op in collect_hoist_ops(body, strict, params) {
            let name = match op {
                HoistOp::Var(n) | HoistOp::VarForce(n) => n,
                HoistOp::AnnexB(n, f) => {
                    self.f().promoted.push(Rc::as_ptr(&f));
                    n
                }
                HoistOp::Fn(n, f) => {
                    functions.push((n.clone(), f));
                    n
                }
            };
            if !self.f().scopes.last().is_some_and(|s| s.names.contains_key(&name)) { self.declare_nil(scope, &name)?; }
        }
        for name in self.facts.evaluated.get(&scope).cloned().unwrap_or_default() {
            if !self.f().scopes.last().is_some_and(|s| s.names.contains_key(&name)) { self.declare_nil(scope, &name)?; }
        }
        self.settled_constants(body);
        self.declare_early(scope, &scope::lexical_names(body))?;
        for (name, f) in functions { self.set_function(&name, &f)?; }
        self.statements(body)
    }

    pub fn set_function(&mut self, name: &str, f: &Rc<Function>) -> Res {
        self.temporary(|c| {
            let dst = c.reg();
            let shown = if name == DEFAULT { "default" } else { name };
            c.function(f, Member { name: Some(shown), ..Member::default() }, dst)?;
            let var = c.own(name).ok_or("an undeclared function")?;
            c.store(&var, dst)
        })
    }

    /// Constants that are set before anything can run need no variable.
    fn settled_constants(&mut self, body: &[Stmt]) {
        for stmt in body {
            match unwrap_export(stmt) {
                Stmt::VarDecl { kind: kind @ (DeclKind::Const | DeclKind::Let | DeclKind::Var), decls } => for (p, v) in decls {
                    let (Pattern::Ident(name), Some(value)) = (p, v.as_ref().map_or(Some(Const::Nil), literal)) else { return };
                    if *kind == DeclKind::Const { self.bind(name, Place::Const(value), Kind::Constant, false); }
                },
                Stmt::FuncDecl(_) | Stmt::Import(_) | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } | Stmt::Empty => {}
                Stmt::Expr(Expr::Str(_)) => {}
                _ => return,
            }
        }
    }

    // Scopes and variables.

    pub fn scopes(&mut self) -> &mut Vec<Scope> { &mut self.f().scopes }
    pub fn open(&mut self, id: Id) { self.scopes().push(Scope { id, names: HashMap::new(), private: HashMap::new() }); }

    pub fn bind(&mut self, name: &str, place: Place, kind: Kind, checked: bool) {
        self.keys += 1;
        let var = Variable { key: self.keys, place, kind, checked };
        if let Some(s) = self.scopes().last_mut() { s.names.insert(name.into(), var); }
    }

    /// Whether variables of the scope `at` that closures use are globals.
    fn publishes(&self, at: Id) -> bool { at.0 == Opens::Module }

    /// A new variable in the innermost scope that holds `value`. An unshared one may use the register itself.
    pub fn declare_value(&mut self, at: Id, name: &str, value: Reg) -> Res {
        let place = if !self.facts.shared(at, name) {
            Place::Reg(value)
        } else if self.publishes(at) {
            let key = self.program.key(self.module, name);
            self.emit(Op::SetGlobal { name: key.as_str().into(), src: value });
            Place::Global(key)
        } else {
            let cell = self.reg();
            self.emit(Op::NewCell { dst: cell, src: value });
            Place::Cell(cell)
        };
        self.bind(name, place, Kind::Variable, false);
        Ok(())
    }

    /// A variable that is undefined until it is set.
    pub fn declare_nil(&mut self, at: Id, name: &str) -> Res {
        let value = self.reg();
        self.emit(Op::Const { dst: value, value: Const::Nil });
        self.declare_value(at, name, value)
    }

    /// Declare the names of a block that something reads before their declaration runs.
    pub fn declare_early(&mut self, at: Id, names: &[(String, DeclKind)]) -> Res {
        for (name, kind) in names {
            if !self.facts.early(at, name) { continue; }
            if self.scopes().last().is_some_and(|s| s.names.contains_key(name)) { continue; }
            let place = if self.publishes(at) && self.facts.shared(at, name) {
                // A global that was never set reads as an error.
                Place::Global(self.program.key(self.module, name))
            } else {
                let unset = self.reg();
                self.emit(Op::Const { dst: unset, value: Const::Hole });
                if self.facts.shared(at, name) {
                    self.emit(Op::NewCell { dst: unset, src: unset });
                    Place::Cell(unset)
                } else {
                    Place::Reg(unset)
                }
            };
            let constant = !matches!(kind, DeclKind::Let | DeclKind::Var);
            self.bind(name, place, if constant { Kind::Constant } else { Kind::Variable }, true);
        }
        Ok(())
    }

    /// A variable whose declaration is about to set it.
    pub fn declare_unset(&mut self, name: &str, kind: DeclKind) -> Res {
        let at = self.scopes().last().ok_or("no scope")?.id;
        if self.own(name).is_some() { return Ok(()); }
        if self.publishes(at) && self.facts.shared(at, name) {
            let key = self.program.key(self.module, name);
            self.bind(name, Place::Global(key), Kind::Variable, false);
        } else {
            self.declare_nil(at, name)?;
        }
        if !matches!(kind, DeclKind::Let | DeclKind::Var) {
            if let Some(var) = self.scopes().last_mut().and_then(|s| s.names.get_mut(name)) { var.kind = Kind::Constant; }
        }
        Ok(())
    }

    /// The declaration of `name` in the innermost scope ran, with `value` in a register of its own.
    pub fn initialize(&mut self, name: &str, kind: DeclKind, value: Reg) -> Res {
        let scope = self.scopes().last().ok_or("no scope")?;
        let at = scope.id;
        if let Some(var) = scope.names.get(name).cloned() {
            if let Place::Const(_) = var.place {
                if self.publishes(at) && self.facts.shared(at, name) {
                    let key = self.program.key(self.module, name);
                    self.emit(Op::SetGlobal { name: key.as_str().into(), src: value });
                }
                return Ok(());
            }
            return self.store(&Variable { kind: Kind::Variable, checked: false, ..var }, value);
        }
        self.declare_value(at, name, value)?;
        if !matches!(kind, DeclKind::Let | DeclKind::Var) {
            if let Some(var) = self.scopes().last_mut().and_then(|s| s.names.get_mut(name)) { var.kind = Kind::Constant; }
        }
        Ok(())
    }

    /// The variable `name` of the innermost scope.
    pub fn own(&mut self, name: &str) -> Option<Variable> { self.scopes().last()?.names.get(name).cloned() }

    /// The variable as the innermost function sees it.
    fn reach(&mut self, depth: usize, var: Variable) -> Res<Variable> {
        let top = self.frames.len() - 1;
        if depth == top { return Ok(var); }
        let mut capture = match var.place {
            Place::Cell(r) => Capture::Reg(r),
            Place::Reg(_) | Place::Captured(_) => return Err("a closure uses a variable that is not shared".into()),
            _ => return Ok(var),
        };
        let mut found = 0;
        for frame in &mut self.frames[depth + 1..=top] {
            found = frame.captures.iter().position(|(k, _)| *k == var.key).unwrap_or_else(|| {
                frame.captures.push((var.key, capture));
                frame.captures.len() - 1
            });
            capture = Capture::Outer(found);
        }
        Ok(Variable { place: Place::Captured(found), ..var })
    }

    /// The variable `name` means here, and the objects of `with` statements that can hold it
    /// instead, innermost first.
    pub fn resolve(&mut self, name: &str) -> Res<(Vec<Variable>, Option<Variable>)> {
        let mut withs = Vec::new();
        let mut found = None;
        'search: for depth in (0..self.frames.len()).rev() {
            for s in (0..self.frames[depth].scopes.len()).rev() {
                let scope = &self.frames[depth].scopes[s];
                if let Some(var) = scope.names.get(name) {
                    found = Some((depth, var.clone()));
                    break 'search;
                }
                if let Some(var) = scope.names.get(WITH).cloned() { withs.push((depth, var)); }
            }
        }
        let withs = if name.starts_with('%') || matches!(name, THIS | NEW_TARGET) { vec![] } else { withs };
        let withs = withs.into_iter().map(|(d, v)| self.reach(d, v)).collect::<Res<Vec<_>>>()?;
        let var = match found {
            Some((d, v)) => Some(self.reach(d, v)?),
            None => self.program.imported(self.module, name).map(|place| Variable { key: 0, place, kind: Kind::Constant, checked: false }),
        };
        Ok((withs, var))
    }

    /// A variable the compiler declared.
    pub fn internal(&mut self, name: &str) -> Res<Variable> {
        self.resolve(name)?.1.ok_or_else(|| format!("`{}` outside of where it has a meaning", name.trim_start_matches('%')))
    }

    /// The key of a private name, and whether it is a method.
    pub fn private(&self, name: &str) -> Res<(String, bool)> {
        self.frames.iter().rev().flat_map(|f| f.scopes.iter().rev()).find_map(|s| s.private.get(name).cloned())
            .ok_or_else(|| format!("{name} is not declared in an enclosing class"))
    }

    pub fn load(&mut self, var: &Variable, dst: Reg) -> Res {
        match &var.place {
            Place::Reg(r) => {
                let r = *r;
                if var.checked { self.check_set(r); }
                self.b().copy(dst, r);
            }
            Place::Cell(cell) => self.emit(Op::GetCell { dst, cell: *cell, unset: false }),
            Place::Captured(index) => self.emit(Op::GetCapturedCell { dst, index: *index }),
            Place::Global(name) => self.emit(Op::GetGlobal { dst, name: name.as_str().into(), optional: false }),
            Place::Const(value) => self.emit(Op::Const { dst, value: value.clone() }),
            Place::Globals => self.emit(Op::library(dst, I::Globals, [])),
            Place::Namespace(module) => {
                let module = *module;
                self.namespace(module, dst)?;
            }
        }
        Ok(())
    }

    /// Fail when the variable in `r` was not set yet.
    pub fn check_set(&mut self, r: Reg) {
        let b = self.b();
        let mark = b.mark();
        let (hole, test, end) = (b.reg(), b.reg(), b.label());
        b.constant(hole, Const::Hole);
        b.compare(test, Compare::Same, r, hole);
        b.branch(test, false, end);
        b.fail(MISSING);
        b.bind(end);
        b.release(mark);
    }

    /// Set the variable, whatever its kind.
    pub fn store(&mut self, var: &Variable, src: Reg) -> Res {
        match &var.place {
            Place::Reg(r) => { let r = *r; self.b().copy(r, src); }
            Place::Cell(cell) => self.emit(Op::SetCell { cell: *cell, src }),
            Place::Captured(index) => self.emit(Op::SetCapturedCell { index: *index, src }),
            Place::Global(name) => self.emit(Op::SetGlobal { name: name.as_str().into(), src }),
            Place::Const(_) | Place::Namespace(_) | Place::Globals => self.emit(Op::Fail { code: TYPE }),
        }
        Ok(())
    }

    /// An assignment in the program.
    pub fn assign(&mut self, var: &Variable, src: Reg) -> Res {
        if var.checked {
            // Assigning a variable that does not exist yet is as wrong as reading it.
            self.temporary(|c| { let old = c.reg(); c.load(var, old) })?;
        }
        match var.kind {
            Kind::Variable => self.store(var, src),
            Kind::Own if !self.f().strict => Ok(()),
            _ => { self.emit(Op::Fail { code: TYPE }); Ok(()) }
        }
    }

    /// An object with the exports of a module.
    fn namespace(&mut self, module: usize, dst: Reg) -> Res {
        let name = format!("%namespace{module}");
        let end = self.b().label();
        self.emit(Op::GetGlobal { dst, name: name.as_str().into(), optional: true });
        self.b().branch_nil(dst, false, end);
        self.temporary(|c| {
            let (object, value) = (c.reg(), c.reg());
            c.emit(Op::New { dst: object, kind: lumen_vm::aot_abi::dynamic::OBJECT, items: vec![] });
            c.emit(Op::SetGlobal { name: name.as_str().into(), src: object });
            for export in c.program.exports(module) {
                let place = c.program.exported(module, &export).ok_or("an export without a variable")?;
                // Reads see the variable, which can still change.
                let key = c.reg();
                c.emit(Op::Const { dst: key, value: export.as_str().into() });
                c.synthetic(&export, 0, value, |c| {
                    let r = c.reg();
                    c.load(&Variable { key: 0, place, kind: Kind::Constant, checked: false }, r)?;
                    c.b().ret(vec![r]);
                    Ok(())
                })?;
                c.emit(Op::Accessor { on: object, key, function: value, setter: false });
            }
            c.b().copy(dst, object);
            Ok(())
        })?;
        self.b().bind(end);
        Ok(())
    }
}

/// The name a function gets from what it is assigned to.
pub(super) fn name_of(p: &Pattern) -> Option<&str> {
    match p { Pattern::Ident(n) => Some(n), _ => None }
}

/// The value of an expression that cannot fail and has no identity.
pub(super) fn literal(e: &Expr) -> Option<Const> {
    Some(match e {
        Expr::Num(n) => Const::Num(*n),
        Expr::Str(s) => Const::text(s),
        Expr::Bool(b) => Const::Bool(*b),
        Expr::Null => Const::Null,
        Expr::Undefined => Const::Nil,
        Expr::Paren(e) => literal(e)?,
        Expr::Unary { op: "-", arg } => match literal(arg)? { Const::Num(n) => Const::Num(-n), _ => return None },
        _ => return None,
    })
}
