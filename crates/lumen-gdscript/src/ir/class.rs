//! The module body: the classes with their layouts, constants, static state, methods and
//! accessors, and the constructors that build instances.

use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Args, Binding, Builder, Const, FuncId, Layout, Op, Reg, Results};

use super::function::Body;
use super::plan::{Base, ClassPlan, Field, Ty};
use super::{synth, Lower, HOST};
use crate::ast::{Accessor, Expr, ExprKind, Func};
use crate::class::class_ref;

/// What a class compiles to: its functions, by name.
#[derive(Default)]
pub struct ClassCode {
    pub methods: Vec<(Rc<str>, FuncId)>,
    /// `(property, setter, function)`: the setter or getter of a property.
    pub accessors: Vec<(Rc<str>, bool, Acc)>,
    pub init: Option<FuncId>,
    pub static_init: Option<FuncId>,
    pub new: Option<FuncId>,
    /// The number of parameters of `new`: those of the `_init` it calls.
    pub new_params: usize,
}

/// The field that holds the state of a `for` loop over an object, and the method that advances it.
const ITER_STATE: &str = "@iter";
pub const ITER_NEXT: &str = "@iter_next";

/// How a property's accessor is reached.
#[derive(Clone)]
pub enum Acc {
    Func(FuncId),
    /// A named method of the class.
    Method(Rc<str>),
}

impl Lower<'_> {
    /// The module body, which defines everything, runs the static initializers, and publishes the
    /// main class's methods as globals.
    pub fn module_body(&mut self, publish: bool) -> Result<FuncId, String> {
        self.make_layouts();
        let natives_fn = self.reserve();
        let order = self.plan.order.clone();
        let mut code: Vec<ClassCode> = (0..self.plan.classes.len()).map(|_| ClassCode::default()).collect();
        for &c in &order {
            code[c] = self.class_code(c)?;
        }
        let exports = self.exports(self.plan.main);
        let entry = crate::cli::ENTRY_METHODS.into_iter().find(|e| exports.iter().any(|(n, _)| &**n == *e));
        if !publish {
            if let Some(id) = entry.and_then(|name| self.independent_entry(&code, &exports, name)) {
                // Register zero is unused. Leave all other register numbers
                // intact while changing the entry ABI to a no-argument call.
                self.funcs.retain(|&key, _| key == id);
                let f = self.funcs.get_mut(&id).unwrap();
                f.params = 0;
                f.required = 0;
                f.defaults.clear();
                f.param_types.clear();
                f.names.clear();
                f.only_positional = 0;
                f.only_named = 0;
                f.traits.method = false;
                return Ok(id);
            }
        }
        self.bodies.push(Body::new("@module", 0, self.plan.main, true, false, Ty::Any));
        let f = self.b().reg();
        self.b().emit(Op::Closure { dst: f, function: natives_fn, captures: vec![] });
        self.b().emit(Op::Call { callee: f, receiver: None, args: Args::none(), results: Results::NONE });
        for &c in &order {
            self.define_class(c)?;
        }
        for &c in &order {
            self.class_members(c, &code)?;
        }
        self.static_inits(&code)?;
        self.main_instance(&exports, entry)?;
        let module = self.end_body()?;
        self.bodies.push(Body::new("@natives", 0, self.plan.main, true, false, Ty::Any));
        self.define_natives()?;
        self.define_modules();
        // Lower the initializers first so references in class constants and static
        // defaults are visible. At runtime @natives still runs before those reads.
        synth::globals(self)?;
        let body = self.bodies.pop().ok_or("no natives body is being written")?;
        let natives = body.b.finish()?;
        self.finish_function(natives_fn, natives);
        Ok(module)
    }

    pub(super) fn make_layouts(&mut self) {
        let n = self.plan.classes.len();
        self.layout_of = vec![usize::MAX; n];
        // A layout comes after the one it extends: number them in the order of the classes, bases first.
        for c in self.plan.order.iter().copied().chain(0..n) {
            if self.layout_of[c] != usize::MAX { continue; }
            self.layout_of[c] = self.layouts.len();
            self.layouts.push(Layout::default());
        }
        for &c in &self.plan.order.clone() {
            let cp = self.plan.classes[c].clone();
            let base = match cp.base {
                Some(Base::Script(b)) => Some(self.layout_of[b]),
                _ => None,
            };
            let fields: Vec<(String, lumen_vm::ir::Type)> = cp
                .fields
                .iter()
                .map(|f| (self.raw_key(c, &f.name).to_string(), self.ir_type(&f.ty)))
                .collect();
            self.layouts[self.layout_of[c]] = Layout { name: cp.name.to_string(), base, fields };
        }
    }

    /// Define every native class the functions refer to, with its bases, root first.
    fn define_natives(&mut self) -> Result<(), String> {
        for c in 0..self.plan.classes.len() {
            if let Some(Base::Native(n)) = self.plan.classes[c].base.clone() {
                self.native_global(&n);
            }
        }
        let names = self.natives.clone();
        let mut done: Vec<String> = Vec::new();
        for n in names {
            for name in self.native_chain(&n) {
                if done.contains(&name) {
                    continue;
                }
                let mark = self.b().mark();
                let (r, b) = (self.b().reg(), self.b().reg());
                let bases = match self.native_parent(&name) {
                    Some(p) => {
                        self.b().get_global(b, format!("@n.{p}"));
                        vec![b]
                    }
                    None => vec![],
                };
                self.b().emit(Op::NewClass { dst: r, name: Const::text(&name), bases, members: None });
                self.b().set_global(format!("@n.{name}"), r);
                synth::object_methods(self, r, &name)?;
                self.b().release(mark);
                done.push(name);
            }
        }
        Ok(())
    }

    /// Define the global of every native module the functions name: the module the runtime
    /// registered, with records as dictionaries. A module the runtime lacks fails.
    fn define_modules(&mut self) {
        const BINDING: Binding = Binding { host: HOST, records: abi::MAP, camel: false, exact_doubles: false };
        for name in self.used_modules.clone() {
            let mark = self.b().mark();
            let (module, message) = (self.b().reg(), self.b().reg());
            self.b().bound_module(module, &name, BINDING);
            let found = self.b().label();
            self.b().branch_nil(module, false, found);
            self.b().constant(message, Const::text(&format!("Native module \"{name}\" is not available.")));
            self.b().emit(Op::Throw { value: message, keeps_frames: false });
            self.b().bind(found);
            self.b().set_global(name.as_str(), module);
            self.b().release(mark);
        }
    }

    /// The native class `name` and its bases, root first.
    fn native_chain(&self, name: &str) -> Vec<String> {
        let mut out = vec![name.to_owned()];
        while let Some(p) = self.native_parent(out.last().map_or(name, |s| s.as_str())) {
            out.push(p);
        }
        out.reverse();
        out
    }

    fn native_parent(&self, name: &str) -> Option<String> {
        let g = self.rt.class(name)?;
        // SAFETY: native classes are immutable once the runtime is set up.
        let base = unsafe { class_ref(&g) }.base.clone()?;
        // SAFETY: as above.
        Some(unsafe { class_ref(&base) }.name.to_string())
    }

    /// The functions of class `c` the language itself defines: methods, accessors, the field
    /// initializer and the static initializer.
    pub(super) fn class_bodies(&mut self, c: usize) -> Result<ClassCode, String> {
        let cp: ClassPlan = self.plan.classes[c].clone();
        let mut out = ClassCode::default();
        for f in &cp.methods {
            let Some(name) = f.name.clone() else { continue };
            if f.bodyless {
                continue;
            }
            let display = format!("{}{}", self.display_prefix(c), name);
            let (id, _) = self.compile_function(&display, c, f.is_static, f, false, None)?;
            out.methods.push((name, id));
        }
        for field in cp.fields.iter().chain(cp.statics.iter()) {
            let decl = &field.decl;
            let is_static = decl.is_static;
            if let Some(a) = &decl.setter {
                out.accessors.push((field.name.clone(), true, self.accessor(c, field, a, true, is_static)?));
            }
            if let Some(a) = &decl.getter {
                out.accessors.push((field.name.clone(), false, self.accessor(c, field, a, false, is_static)?));
            }
        }
        if cp.fields.iter().any(|f| f.decl.value.is_some()) {
            out.init = Some(self.field_init(c, false)?);
        }
        let has_static_init = cp.methods.iter().any(|m| m.name.as_deref() == Some("_static_init"));
        if has_static_init || cp.statics.iter().any(|f| f.decl.value.is_some()) {
            out.static_init = Some(self.field_init(c, true)?);
        }
        Ok(out)
    }

    /// The functions of class `c`: those of the language, the iteration protocol, the getters of
    /// properties that only have a setter, and `new`.
    fn class_code(&mut self, c: usize) -> Result<ClassCode, String> {
        let cp: ClassPlan = self.plan.classes[c].clone();
        let mut out = self.class_bodies(c)?;
        if defines_iteration(&cp) {
            out.methods.push((ITER_NEXT.into(), self.iteration(c)?));
        }
        for field in &cp.fields {
            if field.decl.setter.is_some() && field.decl.getter.is_none() {
                let id = self.raw_getter(c, &field.name)?;
                out.accessors.push((field.name.clone(), false, Acc::Func(id)));
            }
        }
        let (new, params) = self.new_function(c)?;
        out.new = Some(new);
        out.new_params = params;
        Ok(out)
    }

    pub(super) fn accessor(&mut self, c: usize, field: &Field, a: &Accessor, setter: bool, is_static: bool) -> Result<Acc, String> {
        match a {
            Accessor::Named(n, _) => Ok(Acc::Method(n.clone())),
            Accessor::Inline { param, body, line } => {
                let func = Func::accessor(&field.name, setter, param, body, *line, is_static);
                let display = format!("{}@{}_{}", self.display_prefix(c), field.name, if setter { "setter" } else { "getter" });
                let (id, _) = self.compile_function(&display, c, is_static, &func, false, Some(field.name.clone()))?;
                Ok(Acc::Func(id))
            }
        }
    }

    /// What a `for` loop asks an object that has `_iter_init`: start or advance, then give the value.
    fn iteration(&mut self, c: usize) -> Result<FuncId, String> {
        self.bodies.push(Body::new(ITER_NEXT, 1, c, false, false, Ty::Any));
        let b = self.b();
        b.function().traits.method = true;
        let (state, result, zero) = (b.reg(), b.reg(), b.reg());
        let (started, value) = (b.label(), b.label());
        b.get_field(state, 0, ITER_STATE);
        b.branch_nil(state, false, started);
        b.emit(Op::New { dst: state, kind: abi::LIST, items: vec![state] });
        b.set_field(0, ITER_STATE, state);
        ask(b, "_iter_init", state, result);
        b.branch(result, true, value);
        let end = b.label();
        b.jump(end);
        b.bind(started);
        ask(b, "_iter_next", state, result);
        b.branch(result, true, value);
        b.bind(end);
        b.constant(state, Const::Nil);
        b.set_field(0, ITER_STATE, state);
        b.fail(abi::STOPPED);
        b.bind(value);
        b.constant(zero, Const::Int(0));
        b.emit(Op::GetIndex { dst: state, on: state, key: zero });
        ask(b, "_iter_get", state, result);
        b.ret(Args::one(result));
        self.end_body()
    }

    /// The getter of a property that only has a setter: it reads the raw storage.
    fn raw_getter(&mut self, c: usize, name: &str) -> Result<FuncId, String> {
        self.bodies.push(Body::new(format!("@get_{name}"), 1, c, false, false, Ty::Any));
        self.b().function().traits.method = true;
        let r = self.b().reg();
        let key = self.raw_key(c, name);
        self.b().get_field(r, 0, Const::text(&key));
        self.b().ret(Args::one(r));
        self.end_body()
    }

    /// The function initializing the fields of class `c` (or its static variables, which then run
    /// `_static_init`).
    pub(super) fn field_init(&mut self, c: usize, statics: bool) -> Result<FuncId, String> {
        let cp = self.plan.classes[c].clone();
        let name = if statics { "@static_init" } else { "@implicit_new" };
        self.bodies.push(Body::new(name, 1, c, statics, false, Ty::Void));
        self.b().function().traits.method = true;
        let fields: Vec<Field> = if statics { cp.statics.clone() } else { cp.fields.clone() };
        for f in fields.iter().filter(|f| f.decl.value.is_some() && !f.decl.annotations.iter().any(|a| &*a.name == "onready")) {
            let value = f.decl.value.clone().ok_or("a field without a value")?;
            self.at(f.decl.line, 0);
            let r = self.b().reg();
            self.expr_to(&value, r)?;
            self.guarantee(r, &f.ty);
            let key = self.raw_key(c, &f.name);
            self.b().set_field(0, Const::text(&key), r);
        }
        if statics && cp.methods.iter().any(|m| m.name.as_deref() == Some("_static_init")) {
            let dst = self.b().reg();
            self.call_method(0, "_static_init", &[], dst)?;
        }
        self.implicit_return();
        self.end_body()
    }

    /// The prefix errors show before the name of a function of class `c`: `B.` in inner class `B`.
    pub(super) fn display_prefix(&self, c: usize) -> String {
        match self.plan.classes[c].outer {
            Some(o) => format!("{}{}.", self.display_prefix(o), self.plan.classes[c].name),
            None => String::new(),
        }
    }

    /// `new` of class `c`: allocate, default the fields, create the signals, run the field
    /// initializers base first, then `_init` with this function's arguments.
    fn new_function(&mut self, c: usize) -> Result<(FuncId, usize), String> {
        let chain = self.chain(c);
        let params = chain
            .iter()
            .find_map(|&k| self.plan.classes[k].methods.iter().find(|m| m.name.as_deref() == Some("_init")).map(|m| m.params.len()))
            .unwrap_or(0);
        self.bodies.push(Body::new("new", 1 + params, c, true, false, Ty::Any));
        self.b().function().traits.method = true;
        self.b().function().traits.marks_missing = true;
        let obj = self.b().reg();
        let class = self.b().reg();
        self.load_class(c, class);
        self.b().emit(Op::NewObject { dst: obj, kind: abi::OBJECT, proto: class });
        if chain.iter().any(|&k| defines_iteration(&self.plan.classes[k])) {
            let state = self.b().reg();
            self.b().constant(state, Const::Nil);
            self.b().set_field(obj, ITER_STATE, state);
        }
        for &k in &chain {
            for f in self.plan.classes[k].fields.clone() {
                let tmp = self.b().reg();
                self.default_into(tmp, &f.ty);
                let key = self.raw_key(k, &f.name);
                self.b().set_field(obj, Const::text(&key), tmp);
            }
            for s in self.plan.classes[k].signals.clone() {
                let (name, r) = (self.b().reg(), self.b().reg());
                self.b().constant(name, Const::text(&s));
                self.b().library(r, Intrinsic::SignalNew, [name]);
                self.b().set_field(obj, Const::text(&s), r);
            }
        }
        for &k in &chain {
            if !self.plan.classes[k].fields.iter().any(|f| f.decl.value.is_some()) {
                continue;
            }
            let class = self.b().reg();
            self.load_class(k, class);
            let f = self.b().reg();
            self.b().get_field(f, class, Const::text("@init"));
            self.b().emit(Op::Call { callee: f, receiver: Some(obj), args: Args::none(), results: Results::NONE });
        }
        if params > 0 || chain.iter().any(|&k| self.plan.classes[k].methods.iter().any(|m| m.name.as_deref() == Some("_init"))) {
            let f = self.b().regs(2);
            self.b().emit(Op::Method { dst: f, on: obj, name: Const::text("_init") });
            let args = Args::run(1, params);
            self.b().emit(Op::Call { callee: f, receiver: Some(f + 1), args, results: Results::NONE });
        }
        self.b().ret(Args::one(obj));
        Ok((self.end_body()?, params))
    }

    /// How many classes class `c` is nested in.
    fn depth_of(&self, c: usize) -> usize {
        let mut d = 0;
        let mut cur = c;
        while let Some(o) = self.plan.classes[cur].outer {
            cur = o;
            d += 1;
        }
        d
    }

    /// Class `c` and its bases, root first.
    pub fn chain(&self, c: usize) -> Vec<usize> {
        let mut out = vec![c];
        let mut cur = c;
        while let Some(Base::Script(b)) = self.plan.classes[cur].base {
            out.push(b);
            cur = b;
        }
        out.reverse();
        out
    }

    /// Create the class value of every script class, with its layout.
    fn define_class(&mut self, c: usize) -> Result<(), String> {
        let mark = self.b().mark();
        let (r, b) = (self.b().reg(), self.b().reg());
        let cp = self.plan.classes[c].clone();
        let bases = match &cp.base {
            Some(Base::Script(k)) => {
                self.load_class(*k, b);
                vec![b]
            }
            Some(Base::Native(n)) => {
                self.b().get_global(b, format!("@n.{n}"));
                vec![b]
            }
            None => vec![],
        };
        self.b().emit(Op::NewClass { dst: r, name: Const::text(&cp.name), bases, members: None });
        let layout = self.layout_of[c];
        self.b().emit(Op::UseLayout { class: r, layout });
        let global = self.class_global(c);
        self.b().set_global(global, r);
        self.b().release(mark);
        Ok(())
    }

    /// Constants, static variables, methods, accessors and the constructors of class `c`.
    fn class_members(&mut self, c: usize, code: &[ClassCode]) -> Result<(), String> {
        self.body().class = c;
        let cp = self.plan.classes[c].clone();
        let class = self.b().reg();
        self.load_class(c, class);
        for k in cp.consts.clone() {
            let r = self.b().reg();
            self.expr_to(&k.value, r)?;
            self.b().set_field(class, Const::text(&k.name), r);
        }
        for s in &cp.statics {
            let r = self.b().reg();
            self.default_into(r, &s.ty);
            let key = self.raw_key(c, &s.name);
            self.b().set_field(class, Const::text(&key), r);
        }
        for (name, id) in &code[c].methods {
            self.closure_field(class, name, *id);
        }
        for (name, setter, acc) in &code[c].accessors {
            let (key, f) = (self.b().reg(), self.b().reg());
            self.b().constant(key, Const::text(name));
            match acc {
                Acc::Func(id) => self.b().emit(Op::Closure { dst: f, function: *id, captures: vec![] }),
                Acc::Method(m) => self.b().get_field(f, class, Const::text(m)),
            }
            self.b().emit(Op::Accessor { on: class, key, function: f, setter: *setter, enumerable: true });
        }
        if let Some(id) = code[c].init {
            self.closure_field(class, "@init", id);
        }
        if let Some(id) = code[c].static_init {
            self.closure_field(class, "@static_init", id);
        }
        if let Some(id) = code[c].new {
            self.closure_field(class, "new", id);
        }
        Ok(())
    }

    fn closure_field(&mut self, class: Reg, name: &str, id: FuncId) {
        let r = self.b().reg();
        self.b().emit(Op::Closure { dst: r, function: id, captures: vec![] });
        self.b().set_field(class, Const::text(name), r);
    }

    /// Run the static initializers, the outer classes first.
    fn static_inits(&mut self, code: &[ClassCode]) -> Result<(), String> {
        let mut order: Vec<(usize, usize)> = self.plan.order.iter().map(|&c| (self.depth_of(c), c)).collect();
        order.sort_by_key(|&(d, _)| d);
        for (_, c) in order {
            if code[c].static_init.is_none() {
                continue;
            }
            let (class, f) = (self.b().reg(), self.b().reg());
            self.load_class(c, class);
            self.b().get_field(f, class, Const::text("@static_init"));
            self.b().emit(Op::Call { callee: f, receiver: Some(class), args: Args::none(), results: Results::NONE });
        }
        Ok(())
    }

    /// Without an exported API, an entry independent of the script object
    /// can run directly. Check the lowered operands so implicit reads of
    /// self, including captures, count in the same way as explicit reads.
    fn independent_entry(&self, code: &[ClassCode], exports: &[(Rc<str>, bool)], name: &str) -> Option<FuncId> {
        let main = self.plan.main;
        let class = &self.plan.classes[main];
        if self.plan.classes.len() != 1 || !self.used_modules.is_empty() || !self.natives.is_empty()
            || !class.fields.is_empty() || !class.statics.is_empty() || !class.consts.is_empty()
            || !class.signals.is_empty() || code[main].static_init.is_some()
            || class.methods.iter().any(|m| m.name.as_deref() == Some("_init")) {
            return None;
        }
        let mut methods = code[main].methods.iter().filter(|(n, _)| &**n == name);
        let id = methods.next()?.1;
        if methods.next().is_some() { return None; }
        let f = self.funcs.get(&id)?;
        if f.params != 1 || f.traits.variadic || f.traits.asynchronous || f.captures != 0 { return None; }
        for i in &f.code {
            let mut receiver = false;
            i.op.visit(&mut |reg, written| receiver |= reg == 0 && !written);
            if receiver || matches!(i.op, Op::Closure { .. } | Op::SetGlobal { .. } | Op::Running { .. }) { return None; }
        }
        synth::only_builtins(f, exports).then_some(id)
    }

    /// Create the main instance and publish its methods, bound to it, as globals; then run the
    /// entry method when there is one.
    fn main_instance(&mut self, exports: &[(Rc<str>, bool)], entry: Option<&str>) -> Result<(), String> {
        let main = self.plan.main;
        let class = self.b().reg();
        self.load_class(main, class);
        let (f, obj) = (self.b().reg(), self.b().reg());
        self.b().get_field(f, class, Const::text("new"));
        self.b().emit(Op::Call { callee: f, receiver: Some(class), args: Args::none(), results: Results::one(obj) });
        for (name, is_static) in exports {
            let g = self.b().regs(2);
            let receiver = if *is_static { class } else { obj };
            self.b().emit(Op::Method { dst: g, on: receiver, name: Const::text(name) });
            self.b().library(g, Intrinsic::Bind, [g, g + 1]);
            self.b().set_global(name.to_string(), g);
        }
        if let Some(entry) = entry {
            let g = self.b().reg();
            self.b().get_global(g, Const::text(entry));
            self.b().emit(Op::Call { callee: g, receiver: None, args: Args::none(), results: Results::NONE });
        }
        Ok(())
    }

    /// The methods of class `c` callable from outside, with whether each is static, inherited ones
    /// included.
    fn exports(&self, c: usize) -> Vec<(Rc<str>, bool)> {
        let mut out: Vec<(Rc<str>, bool)> = Vec::new();
        for k in self.chain(c).into_iter().rev() {
            for m in &self.plan.classes[k].methods {
                let Some(name) = m.name.clone() else { continue };
                if m.bodyless {
                    continue;
                }
                if !out.iter().any(|(n, _)| *n == name) {
                    out.push((name, m.is_static));
                }
            }
        }
        out
    }
}

fn defines_iteration(class: &ClassPlan) -> bool { class.methods.iter().any(|m| m.name.as_deref() == Some("_iter_init")) }

/// Call the method `name` of the object in register 0 with `argument`.
fn ask(b: &mut Builder, name: &str, argument: Reg, dst: Reg) {
    let mark = b.mark();
    let f = b.regs(2);
    b.emit(Op::Method { dst: f, on: 0, name: Const::text(name) });
    b.emit(Op::Call { callee: f, receiver: Some(f + 1), args: Args::one(argument), results: Results::one(dst) });
    b.release(mark);
}

/// The constant value of a literal expression, when it is one.
pub fn constant_of(e: &Expr) -> Option<Const> {
    match &e.kind {
        ExprKind::Lit(l) => super::literal(l),
        _ => None,
    }
}
