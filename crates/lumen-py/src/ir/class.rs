//! Classes: the body that fills a namespace, the call of `__build_class__`, generic classes, and the
//! deferred annotations (PEP 649) of module and class bodies.

use std::collections::BTreeSet;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi};
use lumen_vm::ir::{Args, Const, Op, Reg};

use super::function::{free_names, Fx, Var};
use super::R;
use crate::ast::{ClassDef, Expr, ExprKind, Pos, Stmt, StmtKind};
use crate::compile::docstring;
use crate::symtable::{self, body_annotate_key, type_params_key};

impl<'c, 'a> Fx<'c, 'a> {
    /// Stores `value` under `key` in the namespace of a class body.
    fn ns_store(&mut self, key: &str, value: Reg) {
        let k = self.b.reg();
        self.b.constant(k, Const::text(key));
        self.b.emit(Op::SetIndex { on: 0, key: k, src: value });
    }

    /// Numbers the annotations of a module or class body (PEP 649), makes the conditional set when
    /// one is needed, and returns the entries that the `__annotate__` function evaluates.
    pub fn annotations(&mut self, body: &'a [Stmt], module: bool) -> R<Vec<(Rc<str>, &'a Expr, Option<u32>)>> {
        let anns = symtable::deferred_annotations(body);
        if anns.is_empty() {
            return Ok(Vec::new());
        }
        let conditional = module || anns.iter().any(|&(_, nested)| nested);
        let mut entries = Vec::with_capacity(anns.len());
        for (i, &(s, nested)) in anns.iter().enumerate() {
            let StmtKind::AnnAssign { target, annotation, .. } = &s.kind else { continue };
            let ExprKind::Name { id, .. } = &target.kind else { continue };
            let index = (module || nested).then_some(i as u32);
            self.ann_index.insert(s as *const Stmt as usize, index);
            entries.push((self.key(id), annotation, index));
        }
        if conditional {
            let set = self.b.reg();
            self.b.emit(Op::New { dst: set, kind: abi::SET, items: vec![] });
            self.name_store("__conditional_annotations__", set)?;
        }
        Ok(entries)
    }

    /// Writes the class defined by `c` into `dst`. For a generic class, `generic` holds the base
    /// the class inherits from and the tuple of its type parameters.
    pub fn class_value(&mut self, dst: Reg, c: &'a ClassDef, generic: Option<(Reg, Reg)>, line: u32) -> R<()> {
        let key = c as *const ClassDef as usize;
        let id = self.class_body(key, c, generic.is_some(), line)?;
        let free = free_names(&self.src.scopes.scopes[self.scope_of(key)?]);
        // The type parameters reach the body in a cell after its variables.
        let extra = match generic {
            Some((_, tuple)) => {
                let cell = self.b.reg();
                self.b.emit(Op::NewCell { dst: cell, src: tuple });
                vec![cell]
            }
            None => Vec::new(),
        };
        let body = self.b.reg();
        self.closure(body, id, &free, extra)?;
        let name = self.b.reg();
        self.b.constant(name, Const::text(&c.name));
        let list = self.b.reg();
        self.b.emit(Op::New { dst: list, kind: abi::LIST, items: vec![body, name] });
        for base in &c.bases {
            match &base.kind {
                ExprKind::Starred { value, .. } => {
                    let from = self.expr(value)?;
                    self.b.emit(Op::Extend { to: list, from });
                }
                _ => {
                    let r = self.expr(base)?;
                    self.b.emit(Op::Append { to: list, items: Args::one(r) });
                }
            }
        }
        if let Some((base, _)) = generic {
            self.b.emit(Op::Append { to: list, items: Args::one(base) });
        }
        let names = if c.keywords.is_empty() {
            None
        } else {
            let map = self.b.reg();
            self.b.emit(Op::New { dst: map, kind: abi::MAP, items: vec![] });
            for k in &c.keywords {
                match &k.arg {
                    Some(name) => {
                        let kr = self.b.reg();
                        self.b.constant(kr, Const::text(name));
                        let v = self.expr(&k.value)?;
                        self.b.emit(Op::SetIndex { on: map, key: kr, src: v });
                    }
                    None => {
                        let from = self.expr(&k.value)?;
                        self.b.emit(Op::Extend { to: map, from });
                    }
                }
            }
            Some(map)
        };
        let build = self.b.reg();
        self.b.get_global(build, "__build_class__");
        self.at(Pos { line, col: 0 });
        self.b.emit(Op::CallList { dst, callee: build, list, names });
        Ok(())
    }

    /// The class body function. It fills the namespace in register 0, from the class's name,
    /// docstring and static attributes, and the cells that methods share.
    fn class_body(&mut self, key: usize, c: &'a ClassDef, generic: bool, line: u32) -> R<usize> {
        let sid = self.scope_of(key)?;
        let qual = self.qualname_of(&c.name);
        let src = self.src;
        let module = self.module.clone();
        let library = self.library;
        let first_line = c.decorators.first().map_or(line, |d| d.pos.line);
        self.cx.class_attrs.push(BTreeSet::new());
        let function = {
            let mut unit = Fx::new(&mut *self.cx, src, sid, &c.name, 1, module, library);
            unit.qual = qual.clone();
            unit.at(Pos { line, col: 0 });
            unit.prologue(&[".ns".into()], None, false, false)?;
            let type_params = if generic {
                let index = free_names(unit.sc()).len() + usize::from(unit.cx.interp);
                unit.b.function().captures += 1;
                unit.more_free.push(".type_params".into());
                Some(index)
            } else {
                None
            };
            unit.class_namespace(c, &qual, type_params, first_line)?;
            let entries = unit.annotations(&c.body, false)?;
            unit.stmts(&c.body)?;
            if !entries.is_empty() {
                let f = unit.annotate(body_annotate_key(&c.body), &entries, line)?;
                unit.ns_store("__annotate_func__", f);
            }
            let attrs: Vec<Reg> = unit
                .cx
                .class_attrs
                .last()
                .map(|set| {
                    set.iter()
                        .map(|n| {
                            let r = unit.b.reg();
                            unit.b.constant(r, Const::text(n));
                            r
                        })
                        .collect()
                })
                .unwrap_or_default();
            let tuple = unit.b.reg();
            unit.b.emit(Op::New { dst: tuple, kind: abi::TUPLE, items: attrs });
            unit.ns_store("__static_attributes__", tuple);
            if let Some(Var::Cell(cell)) = unit.var("__class__") {
                unit.ns_store("__classcell__", cell);
            }
            if let Some(Var::Cell(cell)) = unit.var("__classdict__") {
                unit.ns_store("__classdictcell__", cell);
            }
            let nil = unit.b.reg();
            unit.b.constant(nil, Const::Nil);
            unit.b.ret(Args::one(nil));
            unit.finish()?
        };
        self.cx.class_attrs.pop();
        Ok(self.cx.add(function))
    }

    /// The entries every class body starts with.
    fn class_namespace(&mut self, c: &'a ClassDef, qual: &str, type_params: Option<usize>, first_line: u32) -> R<()> {
        let module_name = self.b.reg();
        self.name_load(module_name, "__name__")?;
        self.ns_store("__module__", module_name);
        let q = self.b.reg();
        self.b.constant(q, Const::text(qual));
        self.ns_store("__qualname__", q);
        let fl = self.b.reg();
        self.b.constant(fl, Const::Int(i64::from(first_line)));
        self.ns_store("__firstlineno__", fl);
        if let Some(doc) = docstring(&c.body) {
            let d = self.b.reg();
            self.b.constant(d, Const::text(&doc));
            self.ns_store("__doc__", d);
        }
        if let Some(index) = type_params {
            let tp = self.b.reg();
            self.b.emit(Op::GetCapturedCell { dst: tp, index });
            self.ns_store("__type_params__", tp);
        }
        Ok(())
    }

    /// A `class` statement: the class, decorated and bound to its name.
    pub fn class_def(&mut self, c: &'a ClassDef, line: u32) -> R<()> {
        let decorators = c.decorators.iter().map(|d| self.expr(d)).collect::<R<Vec<Reg>>>()?;
        let dst = self.b.reg();
        if c.type_params.is_empty() {
            self.class_value(dst, c, None, line)?;
        } else {
            self.generic_class(dst, c, line)?;
        }
        for d in decorators.iter().rev() {
            self.b.call(dst, *d, [dst]);
        }
        self.name_store(&c.name, dst)
    }

    /// A generic class: its own unit declares the type parameters and builds the class with the
    /// base `Generic[...]` that they give.
    fn generic_class(&mut self, dst: Reg, c: &'a ClassDef, line: u32) -> R<()> {
        let gid = self.scope_of(type_params_key(&c.type_params))?;
        let gparams = self.src.scopes.scopes[gid].params.clone();
        let src = self.src;
        let module = self.module.clone();
        let library = self.library;
        let gname = format!("<generic parameters of {}>", c.name);
        let function = {
            let outer = (self.scope, self.qual.clone());
            let mut unit = Fx::new(&mut *self.cx, src, gid, &gname, gparams.len(), module, library);
            unit.outer = Some(outer);
            unit.at(Pos { line, col: 0 });
            unit.prologue(&gparams, None, false, false)?;
            let tuple = unit.enter_type_params(&c.type_params)?;
            let base = unit.helper("_subscript_generic", vec![tuple]);
            let out = unit.b.reg();
            unit.class_value(out, c, Some((base, tuple)), line)?;
            unit.b.ret(Args::one(out));
            unit.finish()?
        };
        let id = self.cx.add(function);
        let free = free_names(&self.src.scopes.scopes[gid]);
        let g = self.b.reg();
        self.closure(g, id, &free, Vec::new())?;
        self.b.call(dst, g, Args::none());
        Ok(())
    }
}
