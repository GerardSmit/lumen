//! Functions, their scopes and their variables.

use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{Intrinsic as I, TYPE};
use lumen_vm::ir::{fold_binary, Args, Builder, Capture, Compare, Const, FuncId, Function as Code, Label, Local, Op, Reg, Results, Type};

use super::annotations::Annotations;
use super::expr::arith;
use super::scope::{self, id, Facts, Id, Opens, Private, ARGUMENTS, DEFAULT, MOST_CAPTURES, NEW_TARGET, RECEIVER, THIS, WITH};
use super::{rules, Program};
use crate::ast::*;
use crate::fasthash::FastMap;
use crate::interpreter::{collect_hoist_ops, unwrap_export};

pub(super) type Res<T = ()> = Result<T, String>;

/// Where a variable lives.
#[derive(Clone, Debug)]
pub(super) enum Place {
    Reg(Reg),
    /// A cell that closures share, held by a register.
    Cell(Reg),
    /// The same of an enclosing function.
    Captured(usize),
    /// The value of a variable of an enclosing function that gets no other after this function was created.
    Held(usize),
    /// The function that runs.
    Running,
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
    pub key: u32,
    pub place: Place,
    pub kind: Kind,
    /// It can be read before its declaration ran.
    pub checked: bool,
    pub name: Rc<str>,
}

impl Variable {
    /// Something that is not a variable of a scope.
    pub fn fixed(place: Place) -> Self { Self { key: 0, place, kind: Kind::Constant, checked: false, name: "".into() } }
}

#[derive(Clone)]
pub(super) struct Scope {
    pub id: Id,
    pub names: FastMap<String, Variable>,
    /// The private names of a class.
    pub private: Rc<FastMap<String, Private>>,
}

/// A function that is compiled when something calls it, with what it uses of what is around it.
pub(super) struct Later {
    function: Rc<Function>,
    text: Rc<Function>,
    name: String,
    home: Option<&'static str>,
    role: Role,
    class: Option<Rc<Class>>,
    module: usize,
    /// The scopes around it, outermost first, with the variables that it uses. A captured one is in the
    /// register with the number of its capture.
    scopes: Vec<Scope>,
    /// The keys of the variables it captures.
    captures: Vec<u32>,
    /// The function body and, for a base constructor, the instance fields
    /// whose initializers run inside it.
    _pins: [Option<Rc<scope::Pins>>; 2],
}

impl Later {
    /// It is the constructor of a derived class.
    pub fn derived(&self) -> bool { self.role == Role::Constructor { derived: true } }

    /// The scope scan can release a text body when all its scope IDs are
    /// based on the function header. Other bodies still have a pin here.
    pub fn release_body(&self) {
        if self._pins[0].is_none() { self.function.release_body(); }
    }
}

/// A loop, `switch` or labeled statement that jumps can name.
pub(super) struct Target {
    pub names: Vec<String>,
    pub end: Label,
    /// Where `continue` goes. Only loops have one.
    pub next: Option<Label>,
    /// An unlabeled `break` reaches it.
    pub plain: bool,
}

/// The helper that makes the object of a list of arguments.
pub(super) const ARGUMENTS_OBJECT: &str = "%arguments";

/// How the `arguments` of a sloppy function with plain parameters follows them.
#[derive(Clone, Copy)]
enum Mapping {
    None,
    /// The parameters are mirrored into the list on every assignment of this function.
    List(Reg),
    /// The elements of the object are the parameters.
    Object { object: Reg, list: Reg },
}

/// What a function needs from the one that encloses it while it is written.
pub(super) struct Frame {
    pub b: Builder,
    pub scopes: Vec<Scope>,
    captures: Vec<(u32, Capture)>,
    pub targets: Vec<Target>,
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
    /// The list of the resources a `using` block disposes when it ends.
    pub resources: Option<Reg>,
    pub root: bool,
    /// The label and the register where every return of a derived constructor meets.
    pub ending: Option<(Label, Reg)>,
    /// The `arguments` list of a sloppy function and the parameters its assignments mirror there:
    /// the key of each variable, its position and its cell.
    pub mapped: Option<(Reg, Vec<(u32, usize, Reg)>)>,
    /// What the source says its variables hold, by name.
    expected: FastMap<String, Type>,
}

/// What kind of class member a function is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Role { Plain, Constructor { derived: bool } }

/// Whether `new` of the function is an error.
fn only_called(f: &Function) -> bool { f.is_arrow || f.is_method || f.is_generator || f.is_async }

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
    /// Some function can be suspended.
    pub suspends: bool,
    /// What is compiled comes from text in the program, so its positions are not those of the file.
    pub quoted: bool,
    /// The function of the source that each function of the module comes from.
    pub sources: BTreeMap<FuncId, Rc<Function>>,
    /// The registers that receive the `arguments` list of a function that uses it, and the object made of
    /// it where the program can change that, by function.
    pub arguments: BTreeMap<FuncId, (Reg, Option<Reg>)>,
    /// A module function returns the value of its last expression statement.
    pub completes: bool,
    /// The constructors of derived classes.
    pub derived: BTreeSet<FuncId>,
    /// A debugger is attached: the names of local variables stay alive for it to show.
    pub debug: bool,
    /// The type annotations of every module that has them.
    pub annotations: Vec<Option<Annotations>>,
    /// Leave functions for [`Compiler::resume`] where that cannot fail.
    pub lazily: bool,
    /// Those that were left.
    pub later: BTreeMap<FuncId, Later>,
    /// What the next function captures before it asks for anything.
    captured: Vec<(u32, Capture)>,
    /// The functions of the module with the definitions, by name.
    pub defined: BTreeMap<String, FuncId>,
}

impl<'a> Compiler<'a> {
    pub fn new(program: &'a Program, facts: &'a Facts) -> Self {
        Self {
            program, facts, module: 0, functions: BTreeMap::new(), frames: vec![], keys: 0, serial: 0, suspends: false, quoted: false,
            sources: BTreeMap::new(), arguments: BTreeMap::new(), completes: false, derived: BTreeSet::new(),
            debug: false, annotations: vec![], lazily: false, later: BTreeMap::new(), captured: vec![],
            defined: BTreeMap::new(),
        }
    }

    /// Go on numbering after what was compiled before.
    pub fn number_from(&mut self, (keys, serial): (u32, usize)) { (self.keys, self.serial) = (keys, serial); }
    pub fn numbers(&self) -> (u32, usize) { (self.keys, self.serial) }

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

    pub fn frame(&mut self, name: &str, params: usize, strict: bool) -> Frame {
        Frame {
            b: Builder::new(name, params), scopes: vec![], captures: vec![], targets: vec![], chains: vec![], strict,
            generator: false, asynchronous: false, role: Role::Plain, home: None, completion: None, promoted: vec![],
            resources: None, root: false, ending: None, mapped: None, expected: FastMap::default(),
        }
    }

    /// End the innermost function and create its closure in `dst`.
    fn close_function(&mut self, at: FuncId, dst: Reg) -> Res {
        let mut frame = self.frames.pop().ok_or("no function to end")?;
        if self.debug {
            let end = frame.b.here();
            for l in &mut frame.b.function().locals {
                if l.to == l.from { l.to = end; }
            }
        }
        let mut code = frame.b.finish()?;
        code.captures = frame.captures.len();
        self.functions.insert(at, code);
        let captures = frame.captures.into_iter().map(|(_, c)| c).collect();
        self.emit(Op::Closure { dst, function: at, captures });
        Ok(())
    }

    /// A function the compiler writes: a method of `params` parameters, after its receiver.
    pub fn synthetic(&mut self, name: &str, params: usize, dst: Reg, body: impl FnOnce(&mut Self) -> Res) -> Res {
        self.synthetic_with(name, params, false, dst, body)
    }

    pub fn synthetic_with(&mut self, name: &str, params: usize, variadic: bool, dst: Reg, body: impl FnOnce(&mut Self) -> Res) -> Res {
        let at = self.serial();
        let home = self.frames.last().and_then(|f| f.home);
        let mut frame = self.frame(name, params + 1, true);
        frame.b.function().traits.method = true;
        frame.b.function().traits.variadic = variadic;
        frame.home = home;
        self.frames.push(frame);
        body(self)?;
        self.close_function(at, dst)
    }

    /// Compile a part of a class, which is strict code whatever is around the class.
    pub(super) fn strictly<T>(&mut self, part: impl FnOnce(&mut Self) -> Res<T>) -> Res<T> {
        if self.f().strict { return part(self); }
        self.f().strict = true;
        self.b().rules(Some(rules(true)));
        let made = part(self);
        self.f().strict = false;
        self.b().rules(None);
        made
    }

    /// The body of a module, as a function without captures.
    pub fn module(&mut self, name: &str, body: &std::borrow::Cow<'_, [Stmt]>, strict: bool, waits: bool) -> Res<FuncId> {
        let at = self.serial();
        // A script can ask for strict code itself.
        let strict = strict || matches!(body.first(), Some(Stmt::Expr(Expr::Str(s))) if &**s == "use strict");
        let mut frame = self.frame(name, 0, strict);
        frame.root = true;
        frame.asynchronous = waits;
        let traits = &mut frame.b.function().traits;
        (traits.asynchronous, traits.promise) = (waits, waits);
        if waits { self.suspends = true; }
        self.frames.push(frame);
        self.open(id(Opens::Module, body));
        let this = if self.program.modules[self.module].script { Place::Globals } else { Place::Const(Const::Nil) };
        self.bind(THIS, this, Kind::Constant, false);
        let completion = self.completes.then(|| {
            let value = self.reg();
            self.emit(Op::Const { dst: value, value: Const::Nil });
            value
        });
        self.f().completion = completion;
        self.body(body, strict, &[])?;
        if let Some(value) = completion.filter(|_| self.b().reaches_end()) { self.b().ret(vec![value]); }
        self.scopes().pop();
        let frame = self.frames.pop().ok_or("no module to end")?;
        let mut code = frame.b.finish()?;
        if strict != self.program.modules[self.module].strict { code.rules = Some(rules(strict)); }
        self.functions.insert(at, code);
        Ok(at)
    }

    /// The functions that a module declares, without the module itself. Each can call those before it. Returns those that
    /// define a function of the library.
    #[cfg(feature = "aot-dynamic")]
    pub fn definitions(&mut self, body: &std::borrow::Cow<'_, [Stmt]>) -> Res<Vec<(I, FuncId)>> {
        let mut frame = self.frame("", 0, true);
        frame.root = true;
        self.frames.push(frame);
        self.open(id(Opens::Module, body));
        for s in body.iter() {
            let Stmt::FuncDecl(f) = s else { continue };
            let (dst, name) = (self.reg(), f.name.clone().ok_or("a definition without a name")?);
            let at = self.function(f, Member::default(), dst)?;
            let code = self.functions.get_mut(&at).ok_or("a definition without code")?;
            if code.captures != 0 { return Err(format!("the definition {name} captures something")); }
            code.traits.in_place = true;
            self.defined.insert(name, at);
        }
        self.frames.pop();
        Ok(self.defined.iter().filter_map(|(name, &at)| Some((I::from_name(name)?, at))).collect())
    }

    /// The closure of `f` in `dst`. Only the last operation writes `dst`.
    pub fn function(&mut self, f: &Rc<Function>, mut member: Member, dst: Reg) -> Res<FuncId> {
        let mark = self.b().mark();
        let at = self.serial();
        let text = match member.class {
            Some(class) if matches!(member.role, Role::Constructor { .. }) => {
                let mut whole = f.without_body();
                if class.source.is_some() { whole.source = class.source.clone(); }
                whole.fields = scope::plain_fields(class);
                Rc::new(whole)
            }
            _ => f.clone(),
        };
        let name = member.name.or(f.name.as_deref()).filter(|n| *n != DEFAULT).unwrap_or(if f.name.is_some() { "default" } else { "" });
        member.home = member.home.or_else(|| self.frames.last().and_then(|f| f.home));
        if !self.postpone(at, f, &text, name, member, dst)? {
            self.write_function(at, f, &text, name, member)?;
            self.close_function(at, dst)?;
        }
        self.b().release(mark);
        Ok(at)
    }

    /// Leave `f` for later. False when it must be compiled now.
    fn postpone(&mut self, at: FuncId, f: &Rc<Function>, text: &Rc<Function>, name: &str, member: Member, dst: Reg) -> Res<bool> {
        if !self.lazily { return Ok(false); }
        let facts = self.facts;
        let Some((uses, pins)) = facts.free(id(Opens::Function, &**f)) else { return Ok(false) };
        // Its constructor defines the fields of a class without a parent.
        let base = member.class.filter(|_| member.role == Role::Constructor { derived: false });
        let (fields, field_pins) = match base.map(|class| facts.free(id(Opens::Fields, &**class))) {
            Some(None) => return Ok(false),
            Some(Some(fields)) => fields,
            None => (&[][..], None),
        };
        let frame = self.frame("", 0, true);
        self.frames.push(frame);
        let mut used: BTreeMap<(usize, usize), FastMap<String, Variable>> = BTreeMap::new();
        let mut found = Vec::new();
        for name in uses.iter().chain(fields).filter(|n| facts.holder(f) != Some(&n[..])) {
            if name == WITH {
                found.extend(self.withs().map(|at| (name, at)));
            } else {
                found.extend(self.find(name)?.map(|at| (name, at)));
            }
        }
        for (name, (depth, scope, var)) in found {
            let mut var = self.reach(depth, var)?;
            var.place = match var.place {
                Place::Captured(n) => Place::Cell(n),
                Place::Held(n) => Place::Reg(n),
                place => place,
            };
            used.entry((depth, scope)).or_default().insert(name.clone(), var);
        }
        let captures = self.frames.pop().ok_or("no function to end")?.captures;
        if captures.len() > MOST_CAPTURES { return Ok(false); }
        let mut scopes = Vec::new();
        for (depth, frame) in self.frames.iter().enumerate() {
            for (n, scope) in frame.scopes.iter().enumerate() {
                let names = used.remove(&(depth, n)).unwrap_or_default();
                if names.is_empty() && scope.private.is_empty() { continue; }
                scopes.push(Scope { id: scope.id, names, private: scope.private.clone() });
            }
        }
        let mut code = Code { name: name.into(), captures: captures.len(), ..Code::default() };
        code.traits.elsewhere = true;
        code.traits.only_called = only_called(f);
        self.functions.insert(at, code);
        self.later.insert(at, Later {
            function: f.clone(), text: text.clone(), name: name.into(), home: member.home, role: member.role, class: member.class.cloned(),
            module: self.module, scopes, captures: captures.iter().map(|&(key, _)| key).collect(),
            _pins: [pins, field_pins],
        });
        self.sources.insert(at, text.clone());
        self.emit(Op::Closure { dst, function: at, captures: captures.into_iter().map(|(_, c)| c).collect() });
        Ok(true)
    }

    /// Compile a function that was left. Returns a function whose parameters are the variables it
    /// captures and that returns the closure of it, and the function itself.
    pub fn resume(&mut self, later: Later) -> Res<(FuncId, FuncId)> {
        later.function.ensure_body().map_err(|why| why.message)?;
        self.module = later.module;
        let (maker, at) = (self.serial(), self.serial());
        let mut frame = self.frame("", later.captures.len(), true);
        frame.scopes = later.scopes;
        self.frames.push(frame);
        let dst = self.reg();
        let member = Member { name: Some(&later.name), home: later.home, role: later.role, class: later.class.as_ref() };
        self.captured = later.captures.into_iter().enumerate().map(|(n, key)| (key, Capture::Reg(n))).collect();
        self.write_function(at, &later.function, &later.text, &later.name, member)?;
        self.close_function(at, dst)?;
        self.b().ret(vec![dst]);
        let frame = self.frames.pop().ok_or("no function to end")?;
        self.functions.insert(maker, frame.b.finish()?);
        // A caller can retain the original header after lowering. Release the
        // parsed statements now, unless another scope scan still needs them.
        drop(later._pins);
        later.function.release_body();
        Ok((maker, at))
    }

    /// The code of `f`, in a frame that the caller closes.
    fn write_function(&mut self, at: FuncId, f: &Rc<Function>, text: &Rc<Function>, name: &str, member: Member) -> Res {
        let annotations = self.annotations.get(self.module).and_then(Option::as_ref);
        let expected = annotations.map_or_else(FastMap::default, |a| a.variables(f, text));
        self.sources.insert(at, text.clone());
        if member.role == (Role::Constructor { derived: true }) { self.derived.insert(at); }
        let uses_arguments = !f.is_arrow && f.scan_flags() & SCAN_ARGUMENTS != 0 && !scope::parameter_names(f).iter().any(|n| n == ARGUMENTS);
        let receiver = usize::from(!f.is_arrow);
        let rest = f.params.last().is_some_and(|p| p.rest);
        let plain = f.params.len() - usize::from(rest);
        let optional = f.params[..plain].iter().position(|p| p.default.is_some()).unwrap_or(plain);
        // `arguments` holds every argument, so the parameters are copies of them.
        let mut frame = self.frame(name, receiver + if uses_arguments { 0 } else { plain }, f.is_strict);
        let code = frame.b.function();
        code.required = receiver + optional;
        code.traits.method = !f.is_arrow;
        code.traits.only_called = only_called(f);
        code.traits.variadic = rest || uses_arguments;
        code.traits.generator = f.is_generator;
        code.traits.asynchronous = f.is_async;
        code.traits.promise = f.is_async && !f.is_generator;
        if f.is_strict != self.program.modules[self.module].strict { code.rules = Some(rules(f.is_strict)); }
        if f.is_generator || f.is_async { self.suspends = true; }
        (frame.generator, frame.asynchronous, frame.role) = (f.is_generator, f.is_async, member.role);
        frame.home = member.home;
        frame.captures = std::mem::take(&mut self.captured);
        frame.expected = expected;
        self.frames.push(frame);
        // What always holds the function while it runs, and its own name before that.
        self.open(id(Opens::Name, &**f));
        let facts = self.facts;
        for (name, kind) in facts.holder(f).map(|n| (n, Kind::Variable)).into_iter().chain(scope::own_name(f).map(|n| (n, Kind::Own))) {
            self.bind(name, Place::Running, kind, false);
        }
        let first = if uses_arguments && plain > 0 { self.b().regs(plain) } else { receiver };
        if uses_arguments {
            self.b().function().required = receiver;
            if plain > 0 { self.emit(Op::Varargs { results: Results::To { first, count: plain } }); }
        }
        self.receiver(f, member)?;
        let scope = id(Opens::Function, &**f);
        let mut mapping = Mapping::None;
        if uses_arguments {
            let list = self.reg();
            self.emit(Op::RestList { dst: list, tuple: false });
            self.arguments.insert(at, (list, None));
            let simple = f.params.iter().all(|p| !p.rest && p.default.is_none() && matches!(p.pattern, Pattern::Ident(_)));
            let mapped = simple && !f.is_strict;
            let names = scope::parameter_names(f);
            let facts = self.facts;
            let assigned = |inside| mapped && names.iter().any(|n| facts.assigned(scope, n, inside));
            // The list of the arguments serves while nothing but the parameters of this function
            // changes it; else it is an object of its own whose length is a property.
            if facts.exposed(scope) || assigned(true) {
                let object = self.reg();
                self.helper(ARGUMENTS_OBJECT, &[list], object);
                self.arguments.insert(at, (list, Some(object)));
                self.declare_value(scope, ARGUMENTS, object)?;
                if mapped { mapping = Mapping::Object { object, list }; }
            } else {
                let assigned = assigned(false);
                self.declare_value(scope, ARGUMENTS, list)?;
                if assigned { mapping = Mapping::List(list); }
            }
        }
        self.parameters(f, scope, first, rest, mapping)?;
        for p in &f.params {
            if let Pattern::Ident(name) = &p.pattern { self.expect(name); }
        }
        // The defaults and patterns of a generator's parameters run at its call.
        let computed = |p: &crate::ast::Param| !matches!(p.pattern, Pattern::Ident(_)) || p.default.as_deref().is_some_and(|d| literal(d).is_none());
        if f.is_generator && f.params.iter().any(computed) {
            self.b().function().traits.primed = true;
            self.emit(Op::Yield { values: Args::none(), results: Results::NONE });
        }
        let derived = matches!(member.role, Role::Constructor { derived: true });
        if derived {
            let (end, result) = (self.b().label(), self.reg());
            self.b().open_targets(&[end]);
            self.f().ending = Some((end, result));
        }
        let own_names = scope::shadowed(f);
        if own_names.is_empty() {
            self.body(&f.body(), f.is_strict, &scope::parameter_names(f))?;
        } else {
            // A variable of the body starts with the value of the parameter.
            let values = own_names.iter().map(|n| {
                let value = self.reg();
                let var = self.own(n).ok_or("a parameter without its variable")?;
                self.load(&var, value).map(|()| value)
            }).collect::<Res<Vec<_>>>()?;
            let at = id(Opens::Body, &**f);
            self.open(at);
            for (n, value) in own_names.iter().zip(values) { self.declare_value(at, n, value)?; }
            self.body(&f.body(), f.is_strict, &own_names)?;
            self.scopes().pop();
        }
        if let Some((end, result)) = self.f().ending.take() {
            if self.b().reaches_end() { self.constant(result, Const::Nil); }
            self.b().close_targets();
            self.b().bind(end);
            self.complete_derived(result)?;
        } else if self.b().reaches_end() {
            self.return_(None)?;
        }
        Ok(())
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
        let derived = member.role == (Role::Constructor { derived: true });
        if derived {
            // The receiver is not there until the parent returned it.
            let unset = self.reg();
            self.emit(Op::Const { dst: unset, value: Const::Hole });
            let place = if self.facts.celled(scope, THIS) {
                self.emit(Op::NewCell { dst: unset, src: unset });
                Place::Cell(unset)
            } else {
                Place::Reg(unset)
            };
            let checked = self.facts.early(scope, THIS);
            self.bind(THIS, place, Kind::Variable, checked);
            self.declare_value(scope, RECEIVER, 0)?;
        } else if uses & SCAN_THIS != 0 {
            if !f.is_strict && !f.is_method { self.emit(Op::library(0, I::NilToGlobals, [0])); }
            self.declare_value(scope, THIS, 0)?;
        }
        if derived || uses & SCAN_NEW_TARGET != 0 {
            let target = self.reg();
            // Nothing constructs a generator or an asynchronous function.
            if self.f().generator || self.f().asynchronous { self.constant(target, Const::Nil); } else { self.emit(Op::NewTarget { dst: target }); }
            self.declare_value(scope, NEW_TARGET, target)?;
        }
        Ok(())
    }

    fn parameters(&mut self, f: &Rc<Function>, scope: Id, first: Reg, rest: bool, mapping: Mapping) -> Res {
        let plain = f.params.len() - usize::from(rest);
        for (i, p) in f.params[..plain].iter().enumerate() {
            if let Some(value) = p.default.as_deref().and_then(literal) {
                let n = self.b().function().params;
                let defaults = &mut self.b().function().defaults;
                if defaults.len() < n { defaults.resize(n, None); }
                if let Some(slot) = defaults.get_mut(first + i) { *slot = Some(value); }
            }
        }
        // Every name exists before the first default value runs.
        let mut cells = Vec::new();
        for (i, p) in f.params[..plain].iter().enumerate() {
            match &p.pattern {
                Pattern::Ident(n) if p.default.is_none() && !matches!(mapping, Mapping::None) => {
                    let cell = self.reg();
                    self.emit(Op::NewCell { dst: cell, src: first + i });
                    self.bind(n, Place::Cell(cell), Kind::Variable, false);
                    cells.push((n, i, self.own(n).ok_or("a parameter without its variable")?));
                }
                Pattern::Ident(n) if p.default.is_none() && !self.facts.early(scope, n) => self.declare_value(scope, n, first + i)?,
                pattern => self.declare_parameters(scope, pattern)?,
            }
        }
        if let Some(p) = f.params.last().filter(|_| rest) { self.declare_parameters(scope, &p.pattern)?; }
        // Of a repeated name only the last parameter is mapped.
        let last: Vec<(usize, Variable)> = cells.iter().enumerate()
            .filter(|(k, (n, ..))| !cells[k + 1..].iter().any(|(m, ..)| m == n))
            .map(|(_, (_, i, var))| (*i, var.clone()))
            .collect();
        match mapping {
            Mapping::None => {}
            Mapping::List(list) => {
                let params = last.iter().filter_map(|(i, var)| match var.place {
                    Place::Cell(cell) => Some((var.key, *i, cell)),
                    _ => None,
                }).collect();
                self.f().mapped = Some((list, params));
            }
            Mapping::Object { object, list } => {
                for (i, var) in last {
                    if let Place::Cell(cell) = var.place { self.map_argument(object, list, i, cell)?; }
                }
            }
        }
        for (i, p) in f.params[..plain].iter().enumerate() {
            if matches!((&p.pattern, &p.default), (Pattern::Ident(n), None) if !self.facts.early(scope, n)) { continue; }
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
            self.bind_pattern(&p.pattern, list, Some(DeclKind::Let))?;
        }
        // The body runs with every parameter set.
        for n in scope::parameter_names(f) {
            if let Some(var) = self.scopes().last_mut().and_then(|s| s.names.get_mut(&n)) { var.checked = false; }
        }
        Ok(())
    }

    /// The names of a parameter that gets its value after others were computed.
    fn declare_parameters(&mut self, scope: Id, pattern: &Pattern) -> Res {
        for n in scope::names_in(pattern) {
            self.declare_early(scope, &[(n.clone(), DeclKind::Let)])?;
            if self.own(&n).is_none() { self.declare_nil(scope, &n)?; }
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
        for (name, f) in functions {
            if !self.facts.late(&f) { self.set_function(&name, &f)?; }
        }
        self.disposing(body, |c| c.statements(body))
    }

    pub fn set_function(&mut self, name: &str, f: &Rc<Function>) -> Res {
        self.temporary(|c| {
            let dst = c.reg();
            let shown = if name == DEFAULT { "default" } else { name };
            c.function(f, Member { name: Some(shown), ..Member::default() }, dst)?;
            let var = c.own(name).ok_or("an undeclared function")?;
            let module = &c.program.modules[c.module];
            match &var.place {
                Place::Global(global) if module.declared && !module.script => {
                    let (key, unused) = (c.reg(), c.reg());
                    c.constant(key, global.as_str());
                    c.emit(Op::library(unused, I::DeclareFunction, [key, dst]));
                    Ok(())
                }
                _ => c.store(&var, dst),
            }
        })
    }

    /// Constants that are set before anything can run need no variable.
    fn settled_constants(&mut self, body: &[Stmt]) {
        for stmt in body {
            match unwrap_export(stmt) {
                Stmt::VarDecl { kind: kind @ (DeclKind::Const | DeclKind::Let | DeclKind::Var), decls } => for (p, v) in decls {
                    let (Pattern::Ident(name), Some(value)) = (p, v.as_ref().map_or(Some(Const::Nil), |v| self.known(v, true))) else { return };
                    if *kind == DeclKind::Const { self.bind(name, Place::Const(value), Kind::Constant, false); }
                },
                Stmt::FuncDecl(_) | Stmt::Import(_) | Stmt::ExportNamed { .. } | Stmt::ExportAll { .. } | Stmt::Empty => {}
                Stmt::Expr(Expr::Str(_)) => {}
                _ => return,
            }
        }
    }

    /// The value of `e` when names that stand for constants, only those of the innermost scope
    /// (`own`) or any, and arithmetic on them make up all of it.
    pub fn known(&self, e: &Expr, own: bool) -> Option<Const> {
        match e {
            Expr::Paren(e) => self.known(e, own),
            Expr::Ident(name) => {
                let mut scopes = self.frames.iter().rev().flat_map(|f| f.scopes.iter().rev()).take(if own { 1 } else { usize::MAX });
                let var = scopes.find_map(|s| s.names.get(&name[..]).or_else(|| s.names.get(WITH)))?;
                match &var.place {
                    Place::Const(value) if !var.checked => Some(value.clone()),
                    _ => None,
                }
            }
            Expr::Binary { op, left, right } => {
                let (x, y) = (self.known(left, own)?, self.known(right, own)?);
                fold_binary(rules(self.program.modules[self.module].strict), arith(op)?, &x, &y)
            }
            e => literal(e),
        }
    }

    // Scopes and variables.

    pub fn scopes(&mut self) -> &mut Vec<Scope> { &mut self.f().scopes }
    pub fn open(&mut self, id: Id) { self.scopes().push(Scope { id, names: FastMap::default(), private: Rc::default() }); }

    pub fn bind(&mut self, name: &str, place: Place, kind: Kind, checked: bool) {
        self.keys += 1;
        let shown = match &place {
            Place::Reg(reg) | Place::Cell(reg) if self.debug && !name.starts_with('%') && !matches!(name, THIS | NEW_TARGET) => Some(*reg),
            _ => None,
        };
        let var = Variable { key: self.keys, place, kind, checked, name: name.into() };
        if let Some(s) = self.scopes().last_mut() { s.names.insert(name.into(), var); }
        if let Some(reg) = shown {
            let from = self.b().here();
            self.b().function().locals.push(Local { name: name.into(), reg, from, to: from });
        }
    }

    /// Whether variables of the scope `at` that closures use are globals.
    fn publishes(&self, at: Id) -> bool { at.0 == Opens::Module }

    /// A new variable in the innermost scope that holds `value`. An unshared one may use the register itself.
    pub fn declare_value(&mut self, at: Id, name: &str, value: Reg) -> Res {
        let place = if !self.facts.celled(at, name) {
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
        if self.publishes(at) && self.facts.shared(at, name) && self.program.modules[self.module].declared {
            let key = self.program.key(self.module, name);
            self.bind(name, Place::Global(key), Kind::Variable, false);
            return Ok(());
        }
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
                if self.facts.celled(at, name) {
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

    /// The variable `name` of the innermost scope was just set: pass on what the source says it holds.
    pub fn expect(&mut self, name: &str) {
        let Some(&ty) = self.f().expected.get(name) else { return };
        if let Some(Variable { place: Place::Reg(reg), .. }) = self.own(name) { self.b().expect(reg, ty); }
    }

    /// The variable as the innermost function sees it.
    fn reach(&mut self, depth: usize, var: Variable) -> Res<Variable> {
        let top = self.frames.len() - 1;
        if depth == top { return Ok(var); }
        let (mut capture, place): (_, fn(usize) -> Place) = match var.place {
            Place::Cell(r) => (Capture::Reg(r), Place::Captured),
            Place::Reg(r) => (Capture::Reg(r), Place::Held),
            Place::Running => {
                let known = self.frames[depth + 1].captures.iter().any(|(k, _)| *k == var.key);
                let b = &mut self.frames[depth].b;
                let r = b.reg();
                if !known { b.emit(Op::Running { dst: r }); }
                (Capture::Reg(r), Place::Held)
            }
            Place::Captured(_) | Place::Held(_) => return Err("a closure uses a variable that is not shared".into()),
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
        Ok(Variable { place: place(found), ..var })
    }

    /// The variable `name` of a scope around here, with the numbers of its function and scope.
    fn find(&self, name: &str) -> Res<Option<(usize, usize, Variable)>> {
        for (depth, frame) in self.frames.iter().enumerate().rev() {
            for (n, scope) in frame.scopes.iter().enumerate().rev() {
                let Some(var) = scope.names.get(name) else { continue };
                // What holds a function while it runs keeps its value for as long.
                let held = || scope.id.0 == Opens::Name || self.facts.shared(scope.id, name) && !self.facts.celled(scope.id, name);
                if depth + 1 < self.frames.len() && matches!(var.place, Place::Reg(_)) && !held() {
                    return Err(format!("a closure uses `{name}`, which is not shared"));
                }
                return Ok(Some((depth, n, var.clone())));
            }
        }
        Ok(None)
    }

    /// The objects of the `with` statements around this, innermost first, with their frame and scope.
    fn withs(&self) -> impl Iterator<Item = (usize, usize, Variable)> + '_ {
        self.frames.iter().enumerate().rev().flat_map(|(depth, frame)| {
            frame.scopes.iter().enumerate().rev().filter_map(move |(n, scope)| Some((depth, n, scope.names.get(WITH)?.clone())))
        })
    }

    /// The variable `name` means here, and the objects of `with` statements that can hold it
    /// instead, innermost first.
    pub fn resolve(&mut self, name: &str) -> Res<(Vec<Variable>, Option<Variable>)> {
        let found = self.find(name)?;
        let mut withs = Vec::new();
        if self.facts.withs && !name.starts_with('%') && !matches!(name, THIS | NEW_TARGET) {
            let inside = |depth, n| found.as_ref().is_none_or(|&(d, s, _)| (depth, n) > (d, s));
            withs.extend(self.withs().filter(|&(depth, n, _)| inside(depth, n)).map(|(depth, _, var)| (depth, var)));
        }
        let withs = withs.into_iter().map(|(d, v)| self.reach(d, v)).collect::<Res<Vec<_>>>()?;
        let var = match found {
            Some((d, _, v)) => Some(self.reach(d, v)?),
            None => self.program.imported(self.module, name).map(|place| Variable { key: 0, place, kind: Kind::Constant, checked: false, name: name.into() }),
        };
        Ok((withs, var))
    }

    /// A variable the compiler declared.
    pub fn internal(&mut self, name: &str) -> Res<Variable> {
        self.resolve(name)?.1.ok_or_else(|| format!("`{}` outside of where it has a meaning", name.trim_start_matches('%')))
    }

    /// What a private name stands for.
    pub fn private(&self, name: &str) -> Res<Private> {
        self.frames.iter().rev().flat_map(|f| f.scopes.iter().rev()).find_map(|s| s.private.get(name).copied())
            .ok_or_else(|| format!("{name} is not declared in an enclosing class"))
    }

    pub fn load(&mut self, var: &Variable, dst: Reg) -> Res {
        match &var.place {
            Place::Reg(r) => {
                let r = *r;
                if var.checked { self.check_set(r, &var.name); }
                self.b().copy(dst, r);
            }
            Place::Cell(_) | Place::Captured(_) if var.checked => {
                self.load_unset(var, dst)?;
                self.check_set(dst, &var.name);
            }
            Place::Cell(cell) => self.emit(Op::GetCell { dst, cell: *cell, unset: false }),
            Place::Captured(index) => self.emit(Op::GetCapturedCell { dst, index: *index }),
            Place::Held(index) => self.emit(Op::GetCapture { dst, index: *index }),
            Place::Running => self.emit(Op::Running { dst }),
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

    /// The value of `var`, which is a hole while it is not set.
    pub fn load_unset(&mut self, var: &Variable, dst: Reg) -> Res {
        match var.place {
            Place::Cell(cell) => self.emit(Op::GetCell { dst, cell, unset: true }),
            Place::Captured(index) => {
                self.emit(Op::GetCapture { dst, index });
                self.emit(Op::GetCell { dst, cell: dst, unset: true });
            }
            _ => self.load(&Variable { checked: false, ..var.clone() }, dst)?,
        }
        Ok(())
    }

    /// Fail when the variable `name` in `r` was not set yet.
    pub fn check_set(&mut self, r: Reg, name: &str) { self.b().check_set(r, name); }

    /// Set the variable, whatever its kind.
    pub fn store(&mut self, var: &Variable, src: Reg) -> Res {
        match &var.place {
            Place::Reg(r) => { let r = *r; self.b().copy(r, src); }
            Place::Cell(cell) => {
                self.emit(Op::SetCell { cell: *cell, src });
                self.mirror_parameter(var.key, src)?;
            }
            Place::Captured(index) => self.emit(Op::SetCapturedCell { index: *index, src }),
            Place::Global(name) => self.emit(Op::SetGlobal { name: name.as_str().into(), src }),
            Place::Held(_) | Place::Running => return Err(format!("a function sets `{}`, which keeps its value", var.name)),
            Place::Const(_) | Place::Namespace(_) | Place::Globals => self.emit(Op::Fail { code: TYPE }),
        }
        Ok(())
    }

    /// A parameter of a sloppy function shares its value with the element of `arguments` at its
    /// position while the call passed that many arguments.
    fn mirror_parameter(&mut self, key: u32, src: Reg) -> Res {
        let Some((list, params)) = &self.f().mapped else { return Ok(()) };
        let list = *list;
        let Some(&(_, at, _)) = params.iter().find(|(k, ..)| *k == key) else { return Ok(()) };
        self.temporary(|c| {
            let (index, inside, length, skip) = (c.reg(), c.reg(), c.reg(), c.b().label());
            c.emit(Op::Length { dst: length, src: list });
            c.emit(Op::Const { dst: index, value: Const::Num(at as f64) });
            c.emit(Op::Compare { dst: inside, op: Compare::Lt, lhs: index, rhs: length });
            c.b().branch(inside, false, skip);
            c.emit(Op::SetIndex { on: list, key: index, src });
            c.b().bind(skip);
            Ok(())
        })
    }

    /// Make element `at` of the `arguments` object and the parameter in `cell` one, when the call
    /// passed it.
    fn map_argument(&mut self, object: Reg, list: Reg, at: usize, cell: Reg) -> Res {
        self.temporary(|c| {
            let (index, inside, length, unused, skip) = (c.reg(), c.reg(), c.reg(), c.reg(), c.b().label());
            c.emit(Op::Length { dst: length, src: list });
            c.emit(Op::Const { dst: index, value: Const::Num(at as f64) });
            c.emit(Op::Compare { dst: inside, op: Compare::Lt, lhs: index, rhs: length });
            c.b().branch(inside, false, skip);
            c.emit(Op::library(unused, I::ShareElement, [object, index, cell]));
            c.b().bind(skip);
            Ok(())
        })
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
            _ => self.throw_new("TypeError", "Assignment to constant variable."),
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
                    c.load(&Variable { key: 0, place, kind: Kind::Constant, checked: false, name: export.as_str().into() }, r)?;
                    c.b().ret(vec![r]);
                    Ok(())
                })?;
                c.emit(Op::Accessor { on: object, key, function: value, setter: false, enumerable: true });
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

