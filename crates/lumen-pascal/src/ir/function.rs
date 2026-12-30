//! Functions being written: where their variables live, which variables nested procedures capture,
//! the labels they declare, and how declarations and procedures are emitted.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use lumen_vm::ir::{Args, Builder, Capture, Const, Function, FuncId, Label, Op, Reg, Type as IrType};

use crate::ast::{Decl, Ident, Pos, ProcBody, ProcDecl, Stmt};
use crate::env::{Builtin, HostProc};
use crate::types::{same_sig, Sig, Type, TypeRef};
use crate::value::Value;

use super::emit::{assign_ref, new_cell};
use super::types::{guard_type, ir_type};
use super::{fail, proc_name, Ir, C, GLOBALS};

/// Where a variable (or a procedure) is.
#[derive(Clone, Copy, Debug)]
pub(super) enum Slot {
    /// A register holding the value.
    Plain(Reg),
    /// A register holding a cell: a pair of a key and a container (see `emit::new_cell`).
    Cell(Reg),
    /// A register holding the reference of a `var` parameter, as a pair of key and container.
    Ref(Reg),
    /// The capture with this index, holding a cell.
    UpCell(usize),
    /// The capture with this index, holding a reference.
    UpRef(usize),
    /// An element of the list of global variables.
    Global(u32),
    /// A global procedure, exported as `pas.p.N`.
    Proc(u32),
}

#[derive(Clone)]
pub(super) enum Sym {
    Type(TypeRef),
    Const(TypeRef, Value),
    Var(TypeRef, Slot),
    Proc(Rc<Sig>, Slot),
    Host(Rc<HostProc>),
    Builtin(Builtin),
}

/// A label of a statement list: its place, and where it is placed.
pub(super) struct GotoLabel {
    pub at: Label,
    /// The number of open `try` statements where the label is placed.
    pub placed: Option<usize>,
    /// Forward jumps written before the label: the `try` depth of each, and its position.
    pub pending: Vec<(usize, Pos)>,
}

pub(super) struct Func {
    pub b: Builder,
    pub key: String,
    pub syms: HashMap<String, Sym>,
    /// The variables that live in a cell (see `scan`).
    pub boxes: HashSet<String>,
    /// What the closure captures, in order: a register of its creator, or one of its captures.
    pub upvals: Vec<(Capture, String)>,
    /// The result variable of a function, and the slot that holds it.
    pub result: Option<(TypeRef, Slot)>,
    /// `(break, continue)` of each loop around the code, innermost last.
    pub loops: Vec<(Label, Label)>,
    pub withs: Vec<(Reg, TypeRef)>,
    pub labels: HashMap<String, GotoLabel>,
    /// The number of open `try` statements around the code.
    pub tries: usize,
}

impl Func {
    pub fn new(name: &str, nparams: usize) -> Self {
        Func {
            b: Builder::new(name, nparams),
            key: name.to_ascii_lowercase(),
            syms: HashMap::new(),
            boxes: HashSet::new(),
            upvals: Vec::new(),
            result: None,
            loops: Vec::new(),
            withs: Vec::new(),
            labels: HashMap::new(),
            tries: 0,
        }
    }
}

impl Ir<'_> {
    pub(super) fn f(&mut self) -> &mut Func {
        self.funcs.last_mut().expect("inside a function")
    }

    pub(super) fn b(&mut self) -> &mut Builder {
        &mut self.f().b
    }

    pub(super) fn alloc(&mut self) -> Reg {
        self.b().reg()
    }

    pub(super) fn mark(&mut self) -> Reg {
        self.b().mark()
    }

    pub(super) fn release(&mut self, mark: Reg) {
        self.b().release(mark);
    }

    /// A register holding the integer `n`.
    pub(super) fn int(&mut self, n: i64) -> Reg {
        super::emit::int(self.b(), n)
    }

    /// A register holding the constant `value`.
    pub(super) fn konst(&mut self, value: Const) -> Reg {
        let r = self.alloc();
        self.b().constant(r, value);
        r
    }

    /// The list of global variables.
    pub(super) fn globals_list(&mut self) -> Reg {
        super::emit::global(self.b(), GLOBALS)
    }

    /// The position of the code emitted from now on.
    pub(super) fn at(&mut self, pos: Pos) {
        self.cur = pos;
        if !self.funcs.is_empty() {
            self.b().at(pos.line, pos.col as u16);
        }
    }

    /// The variable `d` levels out, as the current function reaches it through captures.
    pub(super) fn reach(&mut self, d: usize, slot: Slot, key: &str) -> Slot {
        if d + 1 == self.funcs.len() {
            return slot;
        }
        let (reg, by_ref) = match slot {
            // The scan before a body puts every variable nested procedures name in a cell.
            Slot::Plain(r) | Slot::Cell(r) => (r, false),
            Slot::Ref(r) => (r, true),
            s => return s,
        };
        let mut cap = Capture::Reg(reg);
        let mut last = 0;
        for f in &mut self.funcs[d + 1..] {
            last = match f.upvals.iter().position(|u| u.0 == cap) {
                Some(i) => i,
                None => {
                    f.upvals.push((cap, key.to_string()));
                    f.upvals.len() - 1
                }
            };
            cap = Capture::Outer(last);
        }
        if by_ref {
            Slot::UpRef(last)
        } else {
            Slot::UpCell(last)
        }
    }

    pub(super) fn lookup(&mut self, key: &str) -> Option<Sym> {
        for d in (0..self.funcs.len()).rev() {
            let Some(s) = self.funcs[d].syms.get(key) else { continue };
            let s = s.clone();
            return Some(match s {
                Sym::Var(t, slot) => Sym::Var(t, self.reach(d, slot, key)),
                Sym::Proc(sig, slot) => Sym::Proc(sig, self.reach(d, slot, key)),
                s => s,
            });
        }
        if let Some(s) = self.syms.get(key) {
            return Some(s.clone());
        }
        Some(match self.rt.env.symbols.get(key)? {
            crate::env::Symbol::Type(t) => Sym::Type(t.clone()),
            crate::env::Symbol::Const(t, v) => Sym::Const(t.clone(), v.clone()),
            crate::env::Symbol::Proc(p) => Sym::Host(p.clone()),
            crate::env::Symbol::Var(t, s) => Sym::Var(t.clone(), Slot::Global(*s)),
            crate::env::Symbol::Builtin(b) => Sym::Builtin(*b),
        })
    }

    pub(super) fn declare(&mut self, id: &Ident, s: Sym) -> C<()> {
        let key = id.key();
        let map = match self.funcs.last_mut() {
            Some(f) => &mut f.syms,
            None => &mut self.syms,
        };
        if map.contains_key(&key) {
            return fail(id.pos, format!("Duplicate identifier '{}'", id.name));
        }
        map.insert(key, s);
        Ok(())
    }

    pub(super) fn declare_labels(&mut self, names: &[Ident]) {
        for n in names {
            let key = n.key();
            if self.f().labels.contains_key(&key) {
                continue;
            }
            let at = self.b().label();
            self.f().labels.insert(key, GotoLabel { at, placed: None, pending: Vec::new() });
        }
    }

    /// The statements of a body. Its labels are targets of the `goto` statements in it.
    pub(super) fn body(&mut self, body: &[Stmt]) -> C<()> {
        let targets: Vec<Label> = self.f().labels.values().map(|l| l.at).collect();
        self.b().open_targets(&targets);
        self.stmts(body)?;
        self.b().close_targets();
        self.check_labels()
    }

    pub(super) fn check_labels(&mut self) -> C<()> {
        let missing = self
            .f()
            .labels
            .iter()
            .filter(|(_, l)| l.placed.is_none())
            .filter_map(|(name, l)| l.pending.first().map(|p| (name.clone(), p.1)))
            .min_by_key(|(_, pos)| (pos.line, pos.col));
        match missing {
            Some((name, pos)) => fail(pos, format!("Unknown label '{name}'")),
            None => Ok(()),
        }
    }

    /// The slot of the variable whose value is in register `r`: boxed when the scan of the
    /// function found that it must be.
    pub(super) fn home(&mut self, key: &str, r: Reg) -> Slot {
        if self.f().boxes.contains(key) {
            new_cell(self.b(), r, r);
            Slot::Cell(r)
        } else {
            Slot::Plain(r)
        }
    }

    pub(super) fn var(&mut self, id: &Ident, t: &TypeRef) -> C<()> {
        if self.funcs.is_empty() {
            let slot = self.rt.alloc_globals(1);
            self.rt.global_names.insert(slot, id.name.clone());
            self.script_vars.push((slot, t.clone()));
            return self.declare(id, Sym::Var(t.clone(), Slot::Global(slot)));
        }
        let r = self.alloc();
        self.at(id.pos);
        self.default_into(t, r)?;
        let slot = self.home(&id.key(), r);
        self.declare(id, Sym::Var(t.clone(), slot))
    }

    pub(super) fn decls(&mut self, decls: &[Decl]) -> C<()> {
        for d in decls {
            match d {
                Decl::Const { name, ty, value } => {
                    let want = match ty {
                        Some(t) => Some(self.ty(t, "")?),
                        None => None,
                    };
                    let (mut t, mut v) = self.const_value(value, want.as_ref())?;
                    if let Some(w) = want {
                        v = super::types::convert_const(&v, &t, &w).ok_or_else(|| self.mismatch(value.pos, &t, &w))?;
                        t = w;
                    }
                    self.declare(name, Sym::Const(t, v))?;
                }
                Decl::Type { name, ty } => {
                    let t = self.ty(ty, &name.name)?;
                    self.declare(name, Sym::Type(t))?;
                }
                Decl::Var { names, ty } => {
                    let t = self.ty(ty, "")?;
                    for n in names {
                        self.var(n, &t)?;
                    }
                }
                Decl::Label(names) => {
                    if !self.funcs.is_empty() {
                        self.declare_labels(names);
                    }
                }
                Decl::Proc(p) => self.proc(p)?,
            }
        }
        Ok(())
    }

    pub(super) fn proc(&mut self, p: &ProcDecl) -> C<()> {
        let key = p.name.key();
        let nested = !self.funcs.is_empty();
        let mut sig = Rc::new(self.sig(&p.sig)?);
        let forward = match self.forwards.get(&key) {
            Some(_) if matches!(p.body, ProcBody::Forward) => {
                return fail(p.name.pos, format!("Duplicate identifier '{}'", p.name.name));
            }
            Some((_, s, _)) => {
                // The second heading may leave out the parameters.
                if p.sig.params.is_empty() && p.sig.ret.is_none() {
                    sig = s.clone();
                } else if !same_sig(s, &sig) {
                    return fail(p.name.pos, format!("'{}' differs from its forward declaration", p.name.name));
                }
                self.forwards.remove(&key)
            }
            None => None,
        };
        let slot = match &forward {
            Some((_, _, slot)) => *slot,
            None => {
                let slot = if nested {
                    let r = self.alloc();
                    self.at(p.name.pos);
                    self.b().constant(r, Const::Nil);
                    new_cell(self.b(), r, r);
                    Slot::Cell(r)
                } else {
                    let global = self.rt.alloc_globals(1);
                    self.rt.global_names.insert(global, p.name.name.clone());
                    Slot::Proc(global)
                };
                self.declare(&p.name, Sym::Proc(sig.clone(), slot))?;
                slot
            }
        };
        let (decls, body, end) = match &p.body {
            ProcBody::Forward => {
                self.forwards.insert(key, (p.name.clone(), sig, slot));
                return Ok(());
            }
            ProcBody::External(_) => return fail(p.name.pos, "external procedures are not supported"),
            ProcBody::Block { decls, body, end } => (decls, body, *end),
        };
        if let Slot::Proc(n) = slot {
            self.proc_pos.insert(key.clone(), p.name.pos);
            self.procs.insert(key.clone(), (p.name.name.clone(), sig.clone(), n));
        }
        // Parameter names come from the heading with the body, or the forward one.
        let names: Vec<Ident> = if p.sig.params.is_empty() {
            sig.params.iter().map(|q| Ident { name: q.name.clone(), pos: p.name.pos }).collect()
        } else {
            p.sig.params.iter().map(|q| q.name.clone()).collect()
        };
        if names.len() > 200 {
            return fail(p.name.pos, "too many parameters");
        }
        let boxes = super::scan::boxes(self, decls, body);
        self.funcs.push(Func::new(&p.name.name, names.len()));
        self.f().boxes = boxes;
        self.at(p.name.pos);
        let mut param_types = Vec::with_capacity(names.len());
        for (i, (id, q)) in names.iter().zip(&sig.params).enumerate() {
            let ty = q.ty.clone().unwrap_or_else(|| Rc::new(Type::Variant));
            if q.by_ref() {
                param_types.push(IrType::Any);
                self.declare(id, Sym::Var(ty, Slot::Ref(i)))?;
                continue;
            }
            param_types.push(ir_type(&ty));
            if let Some(guard) = guard_type(&ty) {
                self.b().typed(i, guard, false);
            }
            let slot = self.home(&id.key(), i);
            self.declare(id, Sym::Var(ty, slot))?;
        }
        self.b().function().param_types = param_types;
        if let Some(t) = &sig.ret {
            let r = self.alloc();
            self.default_into(t, r)?;
            // Nested procedures may name the result by the function's name.
            if self.f().boxes.contains(&key) {
                self.f().boxes.insert("result".into());
            }
            let slot = self.home("result", r);
            self.f().result = Some((t.clone(), slot));
            self.f().syms.entry("result".into()).or_insert(Sym::Var(t.clone(), slot));
            self.b().function().result = ir_type(t);
        }
        let outer_forwards = std::mem::take(&mut self.forwards);
        self.decls(decls)?;
        if let Some((id, _, _)) = self.forwards.values().next() {
            return fail(id.pos, format!("Unsatisfied forward '{}'", id.name));
        }
        self.forwards = outer_forwards;
        self.body(body)?;
        self.finish_body(end)?;
        let (function, caps) = self.finish_func(p.name.pos)?;
        match slot {
            Slot::Proc(n) => {
                let id = self.add_function(function);
                self.exports.push((proc_name(n), id));
            }
            Slot::Cell(cell) => {
                let mark = self.mark();
                let id = self.add_function(function);
                let r = self.alloc();
                self.at(p.name.pos);
                self.b().emit(Op::Closure { dst: r, function: id, captures: caps });
                assign_ref(self.b(), cell, r);
                self.release(mark);
            }
            _ => return fail(p.name.pos, "a procedure is a global or a nested variable"),
        }
        Ok(())
    }

    /// Where a body ends: the function returns its result, a procedure returns nothing.
    pub(super) fn finish_body(&mut self, end: Pos) -> C<()> {
        self.at(end);
        match self.f().result.clone() {
            Some((_, slot)) => {
                let r = self.alloc();
                self.load_into(&super::place::Place::Slot(slot), r, end)?;
                self.b().ret(Args::one(r));
            }
            None => self.b().ret(Args::none()),
        }
        Ok(())
    }

    /// Finishes the current function: its code and what its closures capture.
    pub(super) fn finish_func(&mut self, pos: Pos) -> C<(Function, Vec<Capture>)> {
        let mut f = self.funcs.pop().expect("inside a function");
        let caps: Vec<Capture> = f.upvals.iter().map(|u| u.0).collect();
        f.b.function().captures = caps.len();
        let function = f.b.finish().map_err(|e| crate::error::CompileError::new(pos, e))?;
        Ok((function, caps))
    }

    pub(super) fn check_stack(&self, pos: Pos) -> C<()> {
        if lumen_common::stack::exhausted() {
            return fail(pos, "expression or statement is nested too deeply");
        }
        Ok(())
    }

    pub(super) fn add_function(&mut self, function: Function) -> FuncId {
        let id = self.next_func;
        self.next_func += 1;
        self.functions.insert(id, function);
        id
    }
}
