//! Step sequences for the synthesized parts of a module: the module body that defines every
//! class, and the instance and value constructors.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic, Service};
use lumen_vm::bytecode::jit::llvm::dynamic::{Const, Imm, Step};

use super::plan::{accessor_key, default_spec, value_constants, zero_vector, ClassRef, ConstSpec, Handle, Plan, VALUE_TYPES};
use crate::host::shape_table::Kind;

/// Collects steps and hands out scratch registers above the prototype's own.
pub struct Emit {
    pub steps: Vec<Step>,
    base: usize,
    next: usize,
    pub max: usize,
}

impl Emit {
    pub fn new(base: usize) -> Self {
        Self { steps: Vec::new(), base, next: 0, max: 0 }
    }
    pub fn regs(&mut self, n: usize) -> usize {
        let r = self.base + self.next;
        self.next += n;
        self.max = self.max.max(self.next);
        r
    }
    pub fn reg(&mut self) -> usize {
        self.regs(1)
    }
    pub fn mark(&self) -> usize {
        self.next
    }
    pub fn release(&mut self, mark: usize) {
        self.next = mark;
    }
    pub fn push(&mut self, s: Step) {
        self.steps.push(s);
    }
    pub fn svc(&mut self, s: Service, a: usize, b: usize, c: usize, imm: u32) {
        self.steps.push(Step::service(s, a, b, c, imm));
    }
    pub fn named(&mut self, s: Service, a: usize, b: usize, c: usize, name: &str) {
        self.steps.push(Step::named(s, a, b, c, text(name)));
    }
    pub fn load(&mut self, dst: usize, value: Const) {
        self.steps.push(Step::Load { dst, value });
    }
    pub fn copy(&mut self, dst: usize, src: usize) {
        self.svc(Service::Copy, dst, src, 0, 0);
    }
    pub fn get_global(&mut self, dst: usize, name: &str) {
        self.named(Service::GetGlobal, dst, 0, 0, name);
    }
    pub fn set_global(&mut self, src: usize, name: &str) {
        self.named(Service::SetGlobal, src, 0, 0, name);
    }
    pub fn get_field(&mut self, dst: usize, on: usize, name: &str) {
        self.named(Service::GetField, dst, on, 0, name);
    }
    pub fn set_field(&mut self, value: usize, on: usize, name: &str) {
        self.named(Service::SetField, value, on, 0, name);
    }
    pub fn closure(&mut self, dst: usize, func: usize) {
        self.steps.push(Step::Service { service: Service::Closure, a: dst as u32, b: 0, c: 0, imm: Imm::Child(func) });
    }
    pub fn intrinsic(&mut self, dst: usize, id: Intrinsic, first: usize, count: usize) {
        self.steps.push(Step::Intrinsic { dst, id, first, count });
    }
    pub fn load_handle(&mut self, dst: usize, h: &Handle) {
        match h {
            Handle::Global(n) => self.get_global(dst, n),
            Handle::Intrinsic(i) => self.load(dst, Const::Native(*i)),
        }
    }

    /// Build the constant `spec` into `dst`.
    pub fn spec(&mut self, spec: &ConstSpec, dst: usize) {
        match spec {
            ConstSpec::Nil => self.load(dst, Const::Nil),
            ConstSpec::Bool(b) => self.load(dst, Const::Bool(*b)),
            ConstSpec::Int(i) => self.load(dst, Const::Int(*i)),
            ConstSpec::Num(n) => self.load(dst, Const::Num(*n)),
            ConstSpec::Text(t) => self.load(dst, Const::Text(t.clone())),
            ConstSpec::Symbol(t) => {
                self.load(dst, Const::Text(t.clone()));
                self.intrinsic(dst, Intrinsic::ToSymbol, dst, 1);
            }
            ConstSpec::Handle(h) => self.load_handle(dst, h),
            ConstSpec::List(items) => {
                let mark = self.mark();
                let first = self.regs(items.len());
                for (k, item) in items.iter().enumerate() {
                    self.spec(item, first + k);
                }
                self.svc(Service::New, dst, first, items.len(), abi::LIST);
                self.release(mark);
            }
            ConstSpec::Map(pairs) => {
                let mark = self.mark();
                let first = self.regs(pairs.len() * 2);
                for (k, (key, value)) in pairs.iter().enumerate() {
                    self.spec(key, first + 2 * k);
                    self.spec(value, first + 2 * k + 1);
                }
                self.svc(Service::New, dst, first, pairs.len(), abi::MAP);
                self.release(mark);
            }
            ConstSpec::Vector { ty, comps } => {
                let mark = self.mark();
                let proto = self.reg();
                self.get_global(proto, &format!("@v.{}", VALUE_TYPES[*ty].name));
                let value = self.reg();
                self.svc(Service::NewObject, value, proto, 0, abi::VALUE);
                let t = self.reg();
                for (name, c) in VALUE_TYPES[*ty].fields.iter().zip(comps) {
                    self.spec(c, t);
                    self.set_field(t, value, name);
                }
                self.copy(dst, value);
                self.release(mark);
            }
        }
    }
}

pub const ITER_STATE: &str = "@iter";
pub const ITER_HOOK: &str = "@iter_next";

pub fn text(s: &str) -> Const {
    Const::Text(s.as_bytes().to_vec())
}

pub fn class_global(plan: &Plan, r: &ClassRef) -> String {
    let _ = plan;
    match r {
        ClassRef::Script(i) => format!("@c{i}"),
        ClassRef::Native(n) => format!("@n.{n}"),
    }
}

fn field_key(plan: &Plan, class: usize, name: &str) -> String {
    let has_accessor = plan.classes[class].fields.iter().any(|f| &*f.name == name && (f.setter.is_some() || f.getter.is_some()));
    if has_accessor { accessor_key(name) } else { name.to_owned() }
}

pub fn raw_field_key(plan: &Plan, class: usize, index: usize) -> Option<String> {
    let f = plan.classes[class].fields.get(index)?;
    Some(field_key(plan, class, &f.name))
}

/// The static `name` visible from `class`: its key on the declaring class's table.
pub fn raw_static_key(plan: &Plan, class: usize, name: &str) -> String {
    let mut cur = Some(class);
    while let Some(c) = cur {
        if let Some(s) = plan.classes[c].statics.iter().find(|s| s.name == name) {
            return if s.accessors { accessor_key(name) } else { name.to_owned() };
        }
        cur = match &plan.classes[c].base {
            Some(ClassRef::Script(b)) => Some(*b),
            _ => None,
        };
    }
    name.to_owned()
}

fn chain(plan: &Plan, class: usize) -> Vec<usize> {
    let mut out = vec![class];
    let mut cur = class;
    while let Some(ClassRef::Script(b)) = &plan.classes[cur].base {
        out.push(*b);
        cur = *b;
    }
    out.reverse();
    out
}

/// The module body: define natives, value types, classes, then run static initializers and
/// publish the main class's methods, bound to one instance, as globals.
pub fn module(plan: &Plan, base: usize) -> (Vec<Step>, usize) {
    let mut e = Emit::new(base);
    if let Some(f) = plan.freed_text_func {
        let mark = e.mark();
        let (class, ctor) = (e.reg(), e.reg());
        e.named(Service::NewClass, class, 0, 0, "Object");
        e.closure(ctor, f);
        e.set_field(ctor, class, "_to_string");
        e.set_global(class, "@freed");
        e.release(mark);
    }
    for (name, parent) in &plan.natives {
        let mark = e.mark();
        let (r, b) = (e.reg(), e.reg());
        if let Some(p) = parent {
            e.get_global(b, &format!("@n.{p}"));
        }
        e.named(Service::NewClass, r, b, usize::from(parent.is_some()), name);
        e.set_global(r, &format!("@n.{name}"));
        e.release(mark);
    }
    {
        let mark = e.mark();
        let r = e.reg();
        let pairs = crate::host::shape_table::NAMED_COLORS
            .iter()
            .flat_map(|(names, rgba)| {
                names.iter().map(move |n| (ConstSpec::Text(n.as_bytes().to_vec()), ConstSpec::List(rgba.iter().map(|&v| ConstSpec::Num(v)).collect())))
            })
            .collect();
        e.spec(&ConstSpec::Map(pairs), r);
        e.set_global(r, "@colors");
        e.release(mark);
    }
    for (ty, t) in VALUE_TYPES.iter().enumerate() {
        let mark = e.mark();
        let (class, tmp, ctor) = (e.reg(), e.reg(), e.reg());
        e.named(Service::NewClass, class, 0, 0, t.name);
        e.load(tmp, Const::Native(Intrinsic::ComponentsText));
        e.set_field(tmp, class, "_to_string");
        e.set_global(class, &format!("@v.{}", t.name));
        e.closure(ctor, plan.value_funcs[ty]);
        for (name, spec) in value_constants(ty) {
            e.spec(&spec, tmp);
            e.set_field(tmp, ctor, name);
        }
        for (_, name, f) in plan.vector_funcs.iter().filter(|(v, ..)| *v == ty) {
            let m2 = e.mark();
            let r = e.reg();
            e.closure(r, *f);
            e.set_field(r, class, name);
            e.release(m2);
        }
        for (_, name, f) in plan.value_statics.iter().filter(|(v, ..)| *v == ty) {
            let m2 = e.mark();
            let r = e.reg();
            e.closure(r, *f);
            e.set_field(r, ctor, name);
            e.release(m2);
        }
        e.set_global(ctor, &format!("@t.{}", t.name));
        e.release(mark);
    }
    if let Some(f) = plan.string_ctor {
        let mark = e.mark();
        let (ctor, tmp) = (e.reg(), e.reg());
        e.closure(ctor, f);
        for (name, g) in &plan.string_statics {
            e.closure(tmp, *g);
            e.set_field(tmp, ctor, name);
        }
        e.set_global(ctor, "@t.String");
        e.release(mark);
    }
    for (name, f) in &plan.callable_funcs {
        let mark = e.mark();
        let r = e.reg();
        e.closure(r, *f);
        e.set_global(r, &format!("@u.{name}"));
        e.release(mark);
    }
    for (name, f) in &plan.util_funcs {
        let mark = e.mark();
        let r = e.reg();
        e.closure(r, *f);
        e.set_global(r, name);
        e.release(mark);
    }
    for &c in &plan.order {
        let mark = e.mark();
        let (r, b) = (e.reg(), e.reg());
        let cp = &plan.classes[c];
        if let Some(base) = &cp.base {
            e.get_global(b, &class_global(plan, base));
        }
        e.named(Service::NewClass, r, b, usize::from(cp.base.is_some()), &cp.name);
        e.set_global(r, &format!("@c{c}"));
        e.release(mark);
    }
    for (k, spec) in plan.consts.iter().enumerate() {
        let mark = e.mark();
        let r = e.reg();
        e.spec(spec, r);
        e.set_global(r, &format!("@k{k}"));
        e.release(mark);
    }
    for &c in &plan.order {
        let mark = e.mark();
        let cp = &plan.classes[c];
        let class = e.reg();
        e.get_global(class, &format!("@c{c}"));
        for (name, f) in &cp.methods {
            let m2 = e.mark();
            let r = e.reg();
            e.closure(r, *f);
            e.set_field(r, class, name);
            e.release(m2);
        }
        for (name, f) in [(ITER_HOOK, plan.iter_funcs.get(c).copied().flatten())] {
            let Some(f) = f else { continue };
            let m2 = e.mark();
            let r = e.reg();
            e.closure(r, f);
            e.set_field(r, class, name);
            e.release(m2);
        }
        for (name, f) in [("new", Some(plan.new_funcs[c])), ("@init", cp.init), ("@static_init", cp.static_init)] {
            let Some(f) = f else { continue };
            let m2 = e.mark();
            let r = e.reg();
            e.closure(r, f);
            e.set_field(r, class, name);
            e.release(m2);
        }
        for s in &cp.statics {
            let m2 = e.mark();
            let r = e.reg();
            e.spec(&s.default, r);
            e.set_field(r, class, &if s.accessors { accessor_key(&s.name) } else { s.name.clone() });
            e.release(m2);
        }
        for (name, spec) in &cp.constants {
            let m2 = e.mark();
            let r = e.reg();
            e.spec(spec, r);
            e.set_field(r, class, name);
            e.release(m2);
        }
        for (property_class, property, f) in &plan.raw_getters {
            if *property_class != c {
                continue;
            }
            let m2 = e.mark();
            let (key, r) = (e.reg(), e.reg());
            e.load(key, text(property));
            e.closure(r, *f);
            e.svc(Service::Accessor, class, key, r, 0);
            e.release(m2);
        }
        for (property, method, setter) in &cp.accessors {
            let m2 = e.mark();
            let (key, f) = (e.reg(), e.reg());
            e.load(key, text(property));
            e.get_field(f, class, method);
            e.svc(Service::Accessor, class, key, f, u32::from(*setter));
            e.release(m2);
        }
        e.release(mark);
    }
    if let Some(f) = plan.native_new {
        for (name, _) in &plan.natives {
            let mark = e.mark();
            let (class, ctor) = (e.reg(), e.reg());
            e.get_global(class, &format!("@n.{name}"));
            e.closure(ctor, f);
            e.set_field(ctor, class, "new");
            e.release(mark);
        }
    }
    for (global, f) in &plan.class_name_funcs {
        let mark = e.mark();
        let (class, ctor) = (e.reg(), e.reg());
        e.get_global(class, global);
        e.closure(ctor, *f);
        e.set_field(ctor, class, "get_class");
        if let Some(free) = plan.free_func {
            e.closure(ctor, free);
            e.set_field(ctor, class, "free");
        }
        e.release(mark);
    }
    let depth = |mut c: usize| {
        let mut d = 0;
        while let Some(o) = plan.classes[c].outer {
            c = o;
            d += 1;
        }
        d
    };
    let mut static_order = plan.order.clone();
    static_order.sort_by_key(|&c| depth(c));
    for c in static_order {
        if plan.classes[c].static_init.is_none() {
            continue;
        }
        let mark = e.mark();
        let (f, class) = (e.regs(2), e.reg());
        e.get_global(class, &format!("@c{c}"));
        e.get_field(f, class, "@static_init");
        e.copy(f + 1, class);
        e.svc(Service::Call, f, 2, 1, 0);
        e.release(mark);
    }
    let main = plan.main;
    let (class, obj) = (e.reg(), e.regs(2));
    e.get_global(class, &format!("@c{main}"));
    e.get_field(obj, class, "new");
    e.copy(obj + 1, class);
    e.svc(Service::Call, obj, 2, 2, 0);
    for (name, is_static) in &plan.classes[main].exports {
        let mark = e.mark();
        let f = e.regs(2);
        let receiver = if *is_static { class } else { obj };
        e.named(Service::Method, f, receiver, 0, name);
        e.intrinsic(f, Intrinsic::Bind, f, 2);
        e.set_global(f, name);
        e.release(mark);
    }
    let entry = crate::cli::ENTRY_METHODS.iter().find(|n| plan.classes[main].exports.iter().any(|(e, _)| e == *n));
    if let Some(entry) = entry {
        let f = e.reg();
        e.get_global(f, entry);
        e.svc(Service::Call, f, 1, 1, 0);
    }
    (e.steps, e.max)
}

/// `new` of class `class`: allocate, default the fields, create the signals, run the field
/// initializers base first, then `_init` with this function's arguments.
pub fn instance(plan: &Plan, class: usize, base: usize, dst: usize) -> (Vec<Step>, usize) {
    let mut e = Emit::new(base);
    let cp = &plan.classes[class];
    e.svc(Service::NewObject, dst, 0, 0, abi::OBJECT);
    for f in &cp.fields {
        let spec = default_spec(&f.ty);
        let mark = e.mark();
        let r = e.reg();
        e.spec(&spec, r);
        super::lower::label_elements(&mut e, plan, r, &f.ty);
        e.set_field(r, dst, &field_key(plan, class, &f.name));
        e.release(mark);
    }
    if plan.defines(class, "_iter_init") {
        let mark = e.mark();
        let r = e.reg();
        e.load(r, Const::Nil);
        e.set_field(r, dst, ITER_STATE);
        e.release(mark);
    }
    for s in &cp.signals {
        let mark = e.mark();
        let r = e.reg();
        e.load(r, text(s));
        e.intrinsic(r, Intrinsic::SignalNew, r, 1);
        e.set_field(r, dst, s);
        e.release(mark);
    }
    for k in chain(plan, class) {
        if plan.classes[k].init.is_none() {
            continue;
        }
        let mark = e.mark();
        let (f, owner) = (e.regs(2), e.reg());
        e.get_global(owner, &format!("@c{k}"));
        e.get_field(f, owner, "@init");
        e.copy(f + 1, dst);
        e.svc(Service::Call, f, 2, 1, 0);
        e.release(mark);
    }
    if let Some(n) = cp.init_params {
        let mark = e.mark();
        let f = e.regs(2 + n);
        e.named(Service::Method, f, dst, 0, "_init");
        for j in 0..n {
            e.copy(f + 2 + j, 1 + j);
        }
        e.svc(Service::Call, f, 2 + n, 1, 0);
        e.release(mark);
    }
    (e.steps, e.max)
}

/// A vector constructor: fields default to zero, and each present argument sets one.
pub fn value(ty: usize, base: usize, dst: usize, next_pc: usize) -> (Vec<Step>, usize) {
    let t = &VALUE_TYPES[ty];
    let mut e = Emit::new(base);
    let proto = e.reg();
    e.get_global(proto, &format!("@v.{}", t.name));
    e.svc(Service::NewObject, dst, proto, 0, abi::VALUE);
    let tmp = e.reg();
    if let Some(shape) = t.shape {
        let ConstSpec::Vector { comps, .. } = zero_vector(ty) else { return (e.steps, e.max) };
        for (name, c) in t.fields.iter().zip(&comps) {
            e.spec(c, tmp);
            e.set_field(tmp, dst, name);
        }
        if shape.name == "Color" {
            let q = e.regs(3);
            let l = e.reg();
            e.copy(q, 0);
            e.get_global(q + 1, "@colors");
            e.load(q + 2, Const::Bool(true));
            e.intrinsic(l, Intrinsic::ParseHexColor, q, 3);
            for (k, name) in t.fields.iter().enumerate() {
                let m = e.regs(3);
                e.copy(m, l);
                e.load(m + 1, Const::Int(k as i64 + 1));
                e.get_field(m + 2, dst, name);
                e.intrinsic(m, Intrinsic::MapGetOr, m, 3);
                e.set_field(m, dst, name);
            }
            let (n, c, parsed) = (e.reg(), e.reg(), e.reg());
            e.intrinsic(n, Intrinsic::Length, l, 1);
            e.load(c, Const::Int(4));
            e.svc(Service::Compare, parsed, n, c, 0);
            e.push(Step::Branch { test: parsed, when: true, target: next_pc });
        }
        for (j, f) in shape.fields.iter().enumerate() {
            e.push(Step::BranchNil { test: j, when: true, empty: false, target: next_pc });
            if matches!(f.kind, Kind::Num) {
                e.svc(Service::Convert, tmp, j, 0, abi::NUM);
            } else {
                e.copy(tmp, j);
            }
            e.set_field(tmp, dst, f.name);
        }
        return (e.steps, e.max);
    }
    let (zero, tag) = if t.int { (Const::Int(0), abi::INT) } else { (Const::Num(0.0), abi::NUM) };
    for name in t.fields {
        e.load(tmp, zero.clone());
        e.set_field(tmp, dst, name);
    }
    for (j, name) in t.fields.iter().enumerate() {
        e.push(Step::BranchNil { test: j, when: true, empty: false, target: next_pc });
        e.svc(Service::Convert, tmp, j, 0, tag);
        e.set_field(tmp, dst, name);
    }
    (e.steps, e.max)
}
