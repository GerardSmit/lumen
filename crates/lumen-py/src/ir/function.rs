//! One function body: registers, cells and captures, parameters and defaults, and the name
//! operations that depend on where a name lives.

use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Builder, Capture, Compare, Const, Function, Label, Op, Reg, Spread, Traits};

use super::{fail, Cx, Source, UnitInfo, R};
use crate::bytecode::{CO_ASYNC_GENERATOR, CO_CLASS_BODY, CO_COROUTINE, CO_GENERATOR, CO_VARARGS, CO_VARKEYWORDS};
use crate::ast::{Arguments, Expr, ExprKind, Stmt};
use crate::import::dynamic::table_global;
use crate::symtable::{self, Sc, Scope, ScopeKind};

/// Where a name of the function lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Var {
    /// A parameter, which is never unset.
    Param(Reg),
    /// A local variable: HOLE while unset.
    Local(Reg),
    /// A variable that closures share: the register holds the cell.
    Cell(Reg),
    /// A variable of an enclosing function, by index into the captures.
    Capture(usize),
}

/// The body of a unit: statements, or the one expression of a lambda.
#[derive(Clone, Copy)]
pub(super) enum Body<'a> {
    Stmts(&'a [Stmt]),
    Expr(&'a Expr),
}

/// The function being written. `cx` collects the functions of the program, and `src` is the
/// source whose tree and scopes the function comes from.
pub(super) struct Fx<'c, 'a> {
    pub cx: &'c mut Cx,
    pub src: &'a Source,
    pub scope: usize,
    pub b: Builder,
    pub vars: BTreeMap<Rc<str>, Var>,
    /// The library module whose attribute table holds the globals of this code.
    pub module: Option<String>,
    /// Whether this is code of a library module: its failures become stubs.
    pub library: bool,
    /// The namespace of a class body is register 0.
    pub class: bool,
    /// The qualified name of the unit's code, as `__qualname__` spells it.
    pub qual: String,
    /// The scope and qualified name of the unit that writes this one.
    pub outer: Option<(usize, String)>,
    /// The line of the code object: that of the first decorator of a decorated definition.
    pub first_line: u32,
    /// The `(continue, break)` labels of the loops enclosing the statement being written.
    pub loops: Vec<(Label, Label)>,
    /// The conditional-annotation index of each annotated statement of the body, by address.
    pub ann_index: BTreeMap<usize, Option<u32>>,
    /// The first positional parameter, which `super()` without arguments takes.
    pub receiver: Option<Rc<str>>,
    /// The local variables in the order the interpreter numbers them, and the signature counts.
    pub varnames: Vec<Rc<str>>,
    pub shape: [u32; 3],
    pub flags: u32,
    pub doc: Option<Rc<str>>,
    /// Captures after the free variables, as the interpreter names them.
    pub more_free: Vec<Rc<str>>,
    /// The registers that hold what a block keeps while it runs, outer blocks first.
    pub held: Vec<(crate::jump::Slot, Reg)>,
}

/// The variables a closure of this scope takes from its creator, in capture order.
/// The variables a unit takes from the units around it. A class also passes on the variables of
/// those that its own scope binds and the functions in it use (`extra_free`).
pub(super) fn free_names(sc: &Scope) -> Vec<Rc<str>> {
    let mut out: Vec<Rc<str>> = sc.syms.iter().filter(|(_, s)| s.scope == Sc::Free).map(|(n, _)| n.clone()).collect();
    for n in &sc.extra_free {
        if !out.contains(n) {
            out.push(n.clone());
        }
    }
    out
}

/// The variables a unit makes cells of on entry.
pub(super) fn cell_names(sc: &Scope) -> Vec<Rc<str>> {
    let mut out: Vec<Rc<str>> = sc.syms.iter().filter(|(_, s)| s.scope == Sc::Cell).map(|(n, _)| n.clone()).collect();
    if sc.has_class_cell {
        out.push("__class__".into());
    }
    if sc.needs_classdict {
        out.push("__classdict__".into());
    }
    out
}

/// Whether a signature names this argument, for the parameters that are not in the symbol table.
fn signature_names(a: &Arguments) -> Vec<Rc<str>> {
    a.vararg.iter().chain(a.kwonlyargs.iter()).chain(a.kwarg.iter()).map(|x| x.arg.clone()).collect()
}

impl<'c, 'a> Fx<'c, 'a> {
    pub fn new(cx: &'c mut Cx, src: &'a Source, scope: usize, name: &str, params: usize, module: Option<String>, library: bool) -> Self {
        let class = src.scopes.scopes[scope].kind == ScopeKind::Class;
        Self {
            cx,
            src,
            scope,
            b: Builder::new(name, params),
            vars: BTreeMap::new(),
            module,
            library,
            class,
            qual: name.to_owned(),
            outer: None,
            first_line: src.scopes.scopes[scope].line,
            loops: Vec::new(),
            ann_index: BTreeMap::new(),
            varnames: Vec::new(),
            shape: [0; 3],
            flags: 0,
            doc: None,
            more_free: Vec::new(),
            held: Vec::new(),
            receiver: None,
        }
    }

    pub fn sc(&self) -> &'a Scope {
        let src: &'a Source = self.src;
        &src.scopes.scopes[self.scope]
    }

    pub fn kind(&self) -> ScopeKind {
        self.sc().kind
    }

    pub fn line(&self) -> u32 {
        self.sc().line
    }

    /// The unit of the scope a node of the tree was given, by the address of the node.
    pub fn scope_of(&self, key: usize) -> R<usize> {
        match self.src.scopes.ids.get(&key) {
            Some(&id) => Ok(id),
            None => fail(self.line(), "a scope of the program was not found"),
        }
    }

    pub fn at(&mut self, pos: crate::ast::Pos) {
        self.b.at(pos.line, pos.col.min(u32::from(u16::MAX)) as u16);
    }

    /// The name as the symbol table keys it: private names are mangled.
    pub fn key(&self, name: &str) -> Rc<str> {
        symtable::mangle(&self.sc().private, name)
    }

    pub fn var(&self, name: &str) -> Option<Var> {
        self.vars.get(name).copied()
    }

    /// Reads a variable of this unit into `dst`, checking that a local is set.
    pub fn read_var(&mut self, dst: Reg, name: &str, var: Var) {
        match var {
            Var::Param(r) | Var::Local(r) => {
                self.b.check_set(r, name);
                self.b.copy(dst, r);
            }
            Var::Cell(c) => self.b.emit(Op::GetCell { dst, cell: c, unset: false }),
            Var::Capture(i) => self.b.emit(Op::GetCapturedCell { dst, index: i }),
        }
    }

    /// Writes `src` into a variable of this unit.
    pub fn write_var(&mut self, var: Var, src: Reg) {
        match var {
            Var::Param(r) | Var::Local(r) => self.b.copy(r, src),
            Var::Cell(c) => self.b.emit(Op::SetCell { cell: c, src }),
            Var::Capture(i) => self.b.emit(Op::SetCapturedCell { index: i, src }),
        }
    }

    /// `dst` is the value of `key` in the namespace of a class body, else what the caller wrote.
    fn namespace_or_else(&mut self, dst: Reg, key: &str, global: bool, fallback: Option<Var>) {
        let ns = 0;
        let has = self.b.reg();
        let key_reg = self.b.reg();
        self.b.constant(key_reg, Const::text(key));
        self.b.library(has, Intrinsic::HasOwn, [ns, key_reg]);
        let end = self.b.label();
        let other = self.b.label();
        self.b.branch(has, false, other);
        self.b.library(dst, Intrinsic::RawGet, [ns, key_reg]);
        self.b.jump(end);
        self.b.bind(other);
        match (fallback, global) {
            (Some(v), _) => self.read_var(dst, key, v),
            (None, _) => self.global_get(dst, key),
        }
        self.b.bind(end);
    }

    /// `dst` is the value of a global of the program, or of the module table of library code.
    pub fn global_get(&mut self, dst: Reg, name: &str) {
        if name == "NotImplemented" && !self.cx.interp {
            self.b.constant(dst, Const::Hole);
            return;
        }
        match self.module.clone() {
            None => self.b.get_global(dst, name),
            Some(m) => {
                let t = self.b.regs(3);
                self.b.get_global(t, table_global(&m).as_str());
                self.b.constant(t + 1, Const::text(name));
                self.b.library(t + 2, Intrinsic::HasOwn, [t, t + 1]);
                self.b.library(dst, Intrinsic::RawGet, [t, t + 1]);
                let end = self.b.label();
                self.b.branch(t + 2, true, end);
                self.b.get_global(dst, name);
                self.b.bind(end);
            }
        }
    }

    /// Stores `src` in a global of the program, or in the module table of library code.
    pub fn global_set(&mut self, name: &str, src: Reg) {
        match self.module.clone() {
            None => self.b.set_global(name, src),
            Some(m) => {
                let t = self.b.regs(4);
                self.b.get_global(t, table_global(&m).as_str());
                self.b.constant(t + 1, Const::text(name));
                self.b.copy(t + 2, src);
                self.b.library(t + 3, Intrinsic::SetAttribute, [t, t + 1, t + 2]);
            }
        }
    }

    /// `dst = name`, as this unit reads the name.
    pub fn name_load(&mut self, dst: Reg, name: &str) -> R<()> {
        if name == "__debug__" {
            self.b.constant(dst, Const::Bool(true));
            return Ok(());
        }
        let key = self.key(name);
        let sc = self.sc().sym_scope(&key);
        if self.sc().can_see_class_scope && matches!(sc, Sc::Free | Sc::GlobalImplicit) {
            if let Some(dict) = self.var("__classdict__") {
                let ns = self.b.reg();
                self.read_var(ns, "__classdict__", dict);
                let key_reg = self.b.reg();
                self.b.constant(key_reg, Const::text(&key));
                let has = self.b.reg();
                self.b.library(has, Intrinsic::HasOwn, [ns, key_reg]);
                let end = self.b.label();
                let other = self.b.label();
                self.b.branch(has, false, other);
                self.b.library(dst, Intrinsic::RawGet, [ns, key_reg]);
                self.b.jump(end);
                self.b.bind(other);
                match (sc, self.var(&key)) {
                    (Sc::Free, Some(v)) => self.read_var(dst, &key, v),
                    _ => self.global_get(dst, &key),
                }
                self.b.bind(end);
                return Ok(());
            }
        }
        match (self.kind(), sc) {
            (ScopeKind::Function, Sc::Local) | (ScopeKind::Function, Sc::Cell) | (ScopeKind::Function, Sc::Free) => {
                match self.var(&key) {
                    Some(v) => self.read_var(dst, &key, v),
                    None => return fail(self.line(), format!("'{key}' has no register")),
                }
            }
            (_, Sc::Cell) => match self.var(&key) {
                Some(v) => self.read_var(dst, &key, v),
                None => return fail(self.line(), format!("'{key}' has no cell")),
            },
            (ScopeKind::Class, Sc::Free) => {
                let fallback = self.var(&key);
                self.namespace_or_else(dst, &key, false, fallback);
            }
            (ScopeKind::Function, _) | (_, Sc::GlobalExplicit) => self.global_get(dst, &key),
            (ScopeKind::Class, _) => self.namespace_or_else(dst, &key, true, None),
            (ScopeKind::Module, _) => self.global_get(dst, &key),
        }
        Ok(())
    }

    /// `name = src`, as this unit stores the name.
    pub fn name_store(&mut self, name: &str, src: Reg) -> R<()> {
        let key = self.key(name);
        let sc = self.sc().sym_scope(&key);
        match (self.kind(), sc) {
            (ScopeKind::Function, Sc::Local) => match self.var(&key) {
                Some(v) => self.write_var(v, src),
                None => return fail(self.line(), format!("'{key}' has no register")),
            },
            (_, Sc::Cell) | (_, Sc::Free) => match self.var(&key) {
                Some(v) => self.write_var(v, src),
                None => return fail(self.line(), format!("'{key}' has no cell")),
            },
            (_, Sc::GlobalExplicit) | (ScopeKind::Function, _) | (ScopeKind::Module, _) => self.global_set(&key, src),
            (ScopeKind::Class, _) => {
                let k = self.b.reg();
                self.b.constant(k, Const::text(&key));
                self.b.emit(Op::SetIndex { on: 0, key: k, src });
            }
        }
        Ok(())
    }

    /// `del name`, as this unit deletes the name.
    pub fn name_del(&mut self, name: &str) -> R<()> {
        let key = self.key(name);
        let sc = self.sc().sym_scope(&key);
        match (self.kind(), sc) {
            (ScopeKind::Function, Sc::Local) => match self.var(&key) {
                Some(Var::Param(r) | Var::Local(r)) => {
                    self.b.check_set(r, &key);
                    self.b.emit(Op::Release { src: r });
                    self.b.constant(r, Const::Hole);
                    Ok(())
                }
                _ => fail(self.line(), format!("cannot delete '{key}'")),
            },
            (_, Sc::Cell) | (_, Sc::Free) => {
                let hole = self.b.reg();
                self.b.constant(hole, Const::Hole);
                match self.var(&key) {
                    Some(v) => {
                        self.write_var(v, hole);
                        Ok(())
                    }
                    None => fail(self.line(), format!("'{key}' has no cell")),
                }
            }
            (_, Sc::GlobalExplicit) | (ScopeKind::Function, _) | (ScopeKind::Module, _) => self.global_del(&key, false),
            (ScopeKind::Class, _) => self.global_del(&key, true),
        }
    }

    /// Removes a global of the program, or a name of the class namespace, and raises `MISSING_NAME`
    /// when there was none.
    fn global_del(&mut self, key: &str, in_class: bool) -> R<()> {
        let t = self.b.regs(4);
        if in_class {
            self.b.copy(t, 0);
        } else if let Some(m) = self.module.clone() {
            self.b.get_global(t, table_global(&m).as_str());
        } else {
            self.b.library(t, Intrinsic::Globals, Args::none());
        }
        self.b.constant(t + 1, Const::text(key));
        self.b.library(t + 2, Intrinsic::RawRemove, [t, t + 1]);
        if self.module.is_none() && !in_class {
            self.internal(t + 3, "__restore_builtin");
            self.b.call(t + 3, t + 3, [t + 1]);
        }
        let ok = self.b.label();
        self.b.branch(t + 2, true, ok);
        self.b.fail(abi::MISSING_NAME);
        self.b.bind(ok);
        Ok(())
    }

    /// `dst` is the runtime service `name`: a function of the interpreter where it has one, else a
    /// global.
    pub fn internal(&mut self, dst: Reg, name: &str) {
        if self.cx.interp && super::natives::provides(name) {
            self.b.emit(Op::GetGlobal { dst, name: Const::text(name), optional: true });
        } else {
            self.b.get_global(dst, name);
        }
    }

    /// `dst` is the exception being handled, or nothing.
    pub fn handled_get(&mut self, dst: Reg) {
        if self.cx.interp {
            let r = self.helper("__get_handled", vec![]);
            self.b.copy(dst, r);
        } else {
            self.b.get_global(dst, "__handled");
        }
    }

    /// `src` is the exception being handled from here on.
    pub fn handled_set(&mut self, src: Reg) {
        if self.cx.interp {
            self.helper("__set_handled", vec![src]);
        } else {
            self.b.set_global("__handled", src);
        }
    }

    /// The result of calling the prelude function `name` with `args`.
    pub fn helper(&mut self, name: &str, args: Vec<Reg>) -> Reg {
        let f = self.b.reg();
        self.internal(f, name);
        let dst = self.b.reg();
        self.b.call(dst, f, args);
        dst
    }

    /// `dst = obj.name`.
    pub fn get_attribute(&mut self, dst: Reg, obj: Reg, name: &str) {
        let name = Const::text(&self.key(name));
        self.b.emit(Op::GetField { dst, on: obj, name, called: false });
    }

    /// `obj.name = src`.
    pub fn set_attribute(&mut self, obj: Reg, name: &str, src: Reg) {
        let name = Const::text(&self.key(name));
        self.b.emit(Op::SetField { on: obj, name, src });
    }

    /// How this unit gives a variable of the closure it creates.
    pub fn capture_of(&self, name: &str) -> R<Capture> {
        match self.var(name) {
            Some(Var::Cell(r)) => Ok(Capture::Reg(r)),
            Some(Var::Capture(i)) => Ok(Capture::Outer(i)),
            _ => fail(self.line(), format!("'{name}' is not a cell of the enclosing function")),
        }
    }

    /// `dst` is a closure of `function`: the variables `free` first, then the values `extra`. The
    /// interpreter keeps cells only, so there `extra` must be cells.
    pub fn closure(&mut self, dst: Reg, function: usize, free: &[Rc<str>], extra: Vec<Reg>) -> R<()> {
        let mut captures = Vec::with_capacity(free.len() + extra.len() + 1);
        if self.cx.interp {
            captures.push(Capture::Outer(0));
        }
        for name in free {
            captures.push(self.capture_of(name)?);
        }
        captures.extend(extra.into_iter().map(Capture::Reg));
        self.b.emit(Op::Closure { dst, function, captures });
        Ok(())
    }

    /// Writes what every unit starts with: its parameters, its locals and captures, the defaults
    /// and the signature, and the cells. `params` are the first registers; `args` gives the Python
    /// signature when there is one.
    pub fn prologue(&mut self, params: &[Rc<str>], args: Option<&'a Arguments>, pos_defaults: bool, kw_defaults: bool) -> R<()> {
        let sc = self.sc();
        let frees = super::function::free_names(sc);
        let nparams = params.len();
        let bound = self.cx.interp && args.is_some();
        let shift = usize::from(self.cx.interp);
        let (pos_defaults, kw_defaults) = if bound { (false, false) } else { (pos_defaults, kw_defaults) };
        let collects = !bound && args.is_some_and(|a| !a.kwonlyargs.is_empty() || a.kwarg.is_some());
        let ndefaults = args.map_or(0, |a| a.defaults.len());
        let posonly = args.map_or(0, |a| a.posonlyargs.len());
        let traits = Traits {
            generator: sc.is_gen,
            asynchronous: sc.is_async,
            variadic: !bound && args.is_some_and(|a| a.vararg.is_some()),
            collects_named: collects,
            defaults_captured: pos_defaults,
            named_defaults_captured: kw_defaults,
            marks_missing: pos_defaults,
            ..Traits::default()
        };
        {
            let f: &mut Function = self.b.function();
            f.traits = traits;
            f.params = nparams;
            f.required = if pos_defaults { nparams - ndefaults } else { nparams };
            f.only_positional = posonly;
            f.only_named = 0;
            f.captures = shift + frees.len() + usize::from(pos_defaults) + usize::from(kw_defaults);
            f.names = if args.is_some() { params.iter().map(|n| n.to_string()).collect() } else { Vec::new() };
        }
        self.receiver = params.first().filter(|_| args.is_some_and(|a| !a.posonlyargs.is_empty() || !a.args.is_empty())).cloned();
        let map = if collects { Some(self.b.reg()) } else { None };
        for (i, n) in params.iter().enumerate() {
            self.vars.insert(n.clone(), Var::Param(i));
        }
        self.varnames = params.to_vec();
        if let Some(a) = args {
            self.shape = [(a.posonlyargs.len() + a.args.len()) as u32, a.posonlyargs.len() as u32, a.kwonlyargs.len() as u32];
            self.flags = if a.vararg.is_some() { CO_VARARGS } else { 0 } | if a.kwarg.is_some() { CO_VARKEYWORDS } else { 0 };
        }
        if self.kind() == ScopeKind::Function {
            let mut locals: Vec<Rc<str>> = sc.syms.iter().filter(|(_, s)| s.scope == Sc::Local).map(|(n, _)| n.clone()).collect();
            if let Some(a) = args {
                locals.extend(signature_names(a));
            }
            for n in locals {
                if self.vars.contains_key(&n) {
                    continue;
                }
                let r = self.b.reg();
                self.b.constant(r, Const::Hole);
                self.varnames.push(n.clone());
                self.vars.insert(n, Var::Local(r));
            }
        }
        for (i, n) in frees.iter().enumerate() {
            self.vars.insert(n.clone(), Var::Capture(i + shift));
        }
        if let Some(a) = args.filter(|_| !bound) {
            if pos_defaults {
                self.default_fallbacks(params, ndefaults, frees.len() + shift);
            }
            self.signature(a, map, frees.len() + shift + usize::from(pos_defaults), kw_defaults)?;
        }
        for n in cell_names(sc) {
            let cell = self.b.reg();
            let src = match self.var(&n) {
                Some(Var::Param(p)) | Some(Var::Local(p)) => p,
                _ => {
                    let hole = self.b.reg();
                    self.b.constant(hole, Const::Hole);
                    hole
                }
            };
            self.b.emit(Op::NewCell { dst: cell, src });
            self.vars.insert(n, Var::Cell(cell));
        }
        if let Some(Var::Cell(c)) = self.var("__classdict__") {
            if self.class {
                self.b.emit(Op::SetCell { cell: c, src: 0 });
            }
        }
        Ok(())
    }

    /// Positional parameters with a default that the caller did not supply take the value from the
    /// captured tuple of defaults.
    fn default_fallbacks(&mut self, params: &[Rc<str>], ndefaults: usize, first_capture: usize) {
        let tuple = self.b.reg();
        self.b.emit(Op::GetCapture { dst: tuple, index: first_capture });
        let first = params.len() - ndefaults;
        for (k, name) in params[first..].iter().enumerate() {
            let Some(Var::Param(p)) = self.var(name) else { continue };
            let have = self.b.label();
            self.b.branch_given(p, have);
            let idx = self.b.reg();
            self.b.constant(idx, Const::Int(k as i64));
            self.b.emit(Op::GetIndex { dst: p, on: tuple, key: idx });
            self.b.bind(have);
        }
    }

    /// Binds the variadic and keyword-only parameters from the extra arguments and the call's map.
    fn signature(&mut self, a: &'a Arguments, map: Option<Reg>, kw_capture: usize, kw_defaults: bool) -> R<()> {
        if let Some(vararg) = &a.vararg {
            if let Some(Var::Local(r)) = self.var(&vararg.arg) {
                self.b.emit(Op::RestList { dst: r, tuple: true });
            }
        }
        let Some(map) = map else { return Ok(()) };
        let skip = self.b.label();
        self.b.branch_nil(map, false, skip);
        self.b.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
        self.b.bind(skip);
        let defaults = if kw_defaults {
            let d = self.b.reg();
            self.b.emit(Op::GetCapture { dst: d, index: kw_capture });
            Some(d)
        } else {
            None
        };
        for (arg, default) in a.kwonlyargs.iter().zip(a.kw_defaults.iter()) {
            let Some(Var::Local(dst)) = self.var(&arg.arg) else { continue };
            let name = self.b.reg();
            self.b.constant(name, Const::text(&arg.arg));
            let present = self.b.reg();
            self.b.emit(Op::Contains { dst: present, item: name, on: map });
            let take = self.b.label();
            let done = self.b.label();
            self.b.branch(present, true, take);
            match (default.as_ref(), defaults) {
                (Some(_), Some(d)) => self.b.library(dst, Intrinsic::MapGetOr, [d, name]),
                _ => self.b.fail(abi::TYPE),
            }
            self.b.jump(done);
            self.b.bind(take);
            self.b.emit(Op::GetIndex { dst, on: map, key: name });
            let gone = self.b.reg();
            self.b.emit(Op::Delete { on: map, key: name, existed: gone });
            self.b.bind(done);
        }
        match &a.kwarg {
            Some(kwarg) => {
                if let Some(Var::Local(r)) = self.var(&kwarg.arg) {
                    self.b.copy(r, map);
                }
            }
            None if !a.kwonlyargs.is_empty() => {
                let n = self.b.reg();
                self.b.emit(Op::Length { dst: n, src: map });
                let ok = self.b.label();
                self.b.branch(n, false, ok);
                self.b.fail(abi::TYPE);
                self.b.bind(ok);
            }
            None => {}
        }
        Ok(())
    }

    /// Writes the body of a unit after its prologue.
    pub fn body(&mut self, body: Body<'a>) -> R<()> {
        match body {
            Body::Stmts(stmts) => self.stmts(stmts),
            Body::Expr(e) => {
                let r = self.expr(e)?;
                self.b.ret(Args::one(r));
                Ok(())
            }
        }
    }

    /// The function of this unit, which must be complete.
    pub fn finish(mut self) -> R<Function> {
        let line = self.sc().line;
        let namespace = self.kind() == ScopeKind::Module && self.module.is_none();
        let name = self.b.function().name.clone();
        if self.cx.interp {
            let none = self.b.reg();
            self.b.constant(none, Const::Nil);
            self.b.ret(Args::one(none));
        }
        // A variable keeps its value until the function ends, as weak references and finalizers observe.
        let (from, to) = (self.b.start(), self.b.here());
        let named: Vec<_> = self.vars.iter().filter_map(|(n, v)| match v {
            Var::Param(r) | Var::Local(r) | Var::Cell(r) => Some(lumen_vm::ir::Local { name: (&**n).into(), reg: *r, from, to }),
            Var::Capture(_) => None,
        }).collect();
        self.b.function().locals.extend(named);
        let function = self.b.finish().or_else(|why| fail(line, format!("{name}: {why}")))?;
        let sc = &self.src.scopes.scopes[self.scope];
        let mut flags = self.flags;
        flags |= match (function.traits.generator, function.traits.asynchronous) {
            (true, true) => CO_ASYNC_GENERATOR,
            (true, false) => CO_GENERATOR,
            (false, true) => CO_COROUTINE,
            _ => 0,
        };
        if self.class {
            flags |= CO_CLASS_BODY;
        }
        let short = name.rsplit('.').next().unwrap_or(&name).to_owned();
        self.cx.pending = Some(UnitInfo {
            name: short.into(),
            qualname: self.qual.as_str().into(),
            filename: self.src.file.as_str().into(),
            first_line: self.first_line,
            varnames: std::mem::take(&mut self.varnames),
            cellvars: cell_names(sc),
            freevars: free_names(sc).into_iter().chain(std::mem::take(&mut self.more_free)).collect(),
            argcount: self.shape[0],
            posonly: self.shape[1],
            kwonly: self.shape[2],
            flags,
            doc: self.doc.take(),
            namespace,
            held: std::mem::take(&mut self.held),
        });
        Ok(function)
    }

    /// Replaces the body of this unit by a raise of `why`, keeping its signature.
    pub fn stub(&mut self, why: &str) {
        let t = self.b.regs(2);
        self.b.get_global(t, "NotImplementedError");
        self.b.constant(t + 1, Const::text(why));
        self.b.call(t, t, [t + 1]);
        self.b.emit(Op::Throw { value: t, keeps_frames: false });
    }

    /// Writes the closure of a compiler-made `__annotate__` function that evaluates `entries`.
    /// An entry with an index is evaluated only when that index is in `__conditional_annotations__`:
    /// when its statement ran.
    pub fn annotate(&mut self, key: usize, entries: &[(Rc<str>, &'a Expr, Option<u32>)], line: u32) -> R<Reg> {
        let id = self.scope_of(key)?;
        let src = self.src;
        let module = self.module.clone();
        let library = self.library;
        let (function, free) = {
            let mut unit = Fx::new(&mut *self.cx, src, id, "__annotate__", 1, module, library);
            unit.b.at(line, 0);
            unit.shape[0] = 1;
            unit.prologue(&[symtable::ANNOTATE_FORMAT.into()], None, false, false)?;
            unit.annotate_body(entries)?;
            let free = free_names(unit.sc());
            (unit.finish()?, free)
        };
        let fid = self.cx.reserve();
        self.cx.define(fid, function);
        let dst = self.b.reg();
        self.closure(dst, fid, &free, Vec::new())?;
        Ok(dst)
    }

    fn annotate_body(&mut self, entries: &[(Rc<str>, &'a Expr, Option<u32>)]) -> R<()> {
        let fmt: Reg = 0;
        let two = self.b.reg();
        self.b.constant(two, Const::Int(2));
        let high = self.b.reg();
        self.b.compare(high, Compare::Gt, fmt, two);
        let ok = self.b.label();
        self.b.branch(high, false, ok);
        let t = self.b.regs(2);
        self.b.get_global(t, "NotImplementedError");
        self.b.call(t, t, Args::none());
        self.b.emit(Op::Throw { value: t, keeps_frames: false });
        self.b.bind(ok);
        let map = self.b.reg();
        self.b.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
        let ran = if entries.iter().any(|e| e.2.is_some()) {
            let set = self.b.reg();
            self.name_load(set, "__conditional_annotations__")?;
            Some(set)
        } else {
            None
        };
        for &(ref name, e, index) in entries {
            self.at(e.pos);
            let skip = self.b.label();
            if let (Some(set), Some(i)) = (ran, index) {
                let (item, has) = (self.b.reg(), self.b.reg());
                self.b.constant(item, Const::Int(i64::from(i)));
                self.b.emit(Op::Contains { dst: has, item, on: set });
                self.b.branch(has, false, skip);
            }
            let k = self.b.reg();
            self.b.constant(k, Const::text(name));
            let v = match &e.kind {
                // `*args: *Ts` stands for the one item that unpacking `Ts` gives.
                ExprKind::Starred { value, .. } => {
                    let seq = self.expr(value)?;
                    let one = self.b.reg();
                    self.b.emit(Op::Unpack { first: one, count: 1, src: seq, how: Spread::Exact });
                    one
                }
                _ => self.expr(e)?,
            };
            self.b.emit(Op::SetIndex { on: map, key: k, src: v });
            self.b.bind(skip);
        }
        self.b.ret(Args::one(map));
        Ok(())
    }
}

/// The names of a function's parameters, positional first.
pub(super) fn positional_names(a: &Arguments) -> Vec<Rc<str>> {
    a.posonlyargs.iter().chain(a.args.iter()).map(|x| x.arg.clone()).collect()
}

/// The names of a function's parameters in the order the interpreter binds them: positional,
/// keyword-only, `*args`, `**kwargs`.
pub(super) fn signature_order(a: &Arguments) -> Vec<Rc<str>> {
    positional_names(a)
        .into_iter()
        .chain(a.kwonlyargs.iter().map(|x| x.arg.clone()))
        .chain(a.vararg.iter().map(|x| x.arg.clone()))
        .chain(a.kwarg.iter().map(|x| x.arg.clone()))
        .collect()
}
