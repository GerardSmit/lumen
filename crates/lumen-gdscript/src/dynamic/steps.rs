//! Operations for the synthesized parts of a module: the module body that defines every class, and
//! the instance and value constructors.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{run, Args, Compare, Const, Narrow, Op, Results};

use super::plan::{accessor_key, default_spec, value_constants, zero_vector, ClassRef, ConstSpec, Handle, Plan, VALUE_TYPES};
use crate::host::shape_table::Kind;
use crate::runtime::Runtime;

pub type Out<'a> = lumen_vm::ir::import::Unit<'a, Runtime>;

pub const ITER_STATE: &str = "@iter";
pub const ITER_HOOK: &str = "@iter_next";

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

/// Store the function `child` of the current function, as a closure without captures, into `dst`.
pub fn closure(e: &mut Out<'_>, dst: usize, child: usize) -> Result<(), String> {
    let function = e.child(child)?;
    e.emit(Op::Closure { dst, function, captures: vec![] });
    Ok(())
}

pub fn load_handle(e: &mut Out<'_>, dst: usize, h: &Handle) {
    match h {
        Handle::Global(n) => e.get_global(dst, n),
        Handle::Intrinsic(i) => e.constant(dst, Const::Native(*i)),
    }
}

/// Build the constant `s` into `dst`.
pub fn spec(e: &mut Out<'_>, s: &ConstSpec, dst: usize) {
    match s {
        ConstSpec::Nil => e.constant(dst, Const::Nil),
        ConstSpec::Bool(b) => e.constant(dst, Const::Bool(*b)),
        ConstSpec::Int(i) => e.constant(dst, Const::Int(*i)),
        ConstSpec::Num(n) => e.constant(dst, Const::Num(*n)),
        ConstSpec::Text(t) => e.constant(dst, Const::Text(t.clone())),
        ConstSpec::Symbol(t) => {
            e.constant(dst, Const::Text(t.clone()));
            e.library(dst, Intrinsic::ToSymbol, [dst]);
        }
        ConstSpec::Handle(h) => load_handle(e, dst, h),
        ConstSpec::List(items) => {
            let mark = e.mark();
            let first = e.regs(items.len());
            for (k, item) in items.iter().enumerate() {
                spec(e, item, first + k);
            }
            e.emit(Op::New { dst, kind: abi::LIST, items: run(first, items.len()) });
            e.release(mark);
        }
        ConstSpec::Map(pairs) => {
            let mark = e.mark();
            let first = e.regs(pairs.len() * 2);
            for (k, (key, value)) in pairs.iter().enumerate() {
                spec(e, key, first + 2 * k);
                spec(e, value, first + 2 * k + 1);
            }
            e.emit(Op::New { dst, kind: abi::MAP, items: run(first, 2 * pairs.len()) });
            e.release(mark);
        }
        ConstSpec::Vector { ty, comps } => {
            let mark = e.mark();
            let proto = e.reg();
            e.get_global(proto, &format!("@v.{}", VALUE_TYPES[*ty].name));
            let value = e.reg();
            e.emit(Op::NewObject { dst: value, kind: abi::VALUE, proto });
            let t = e.reg();
            for (name, c) in VALUE_TYPES[*ty].fields.iter().zip(comps) {
                spec(e, c, t);
                e.set_field(value, *name, t);
            }
            e.copy(dst, value);
            e.release(mark);
        }
    }
}

/// The module body: define natives, value types, classes, then run static initializers and
/// publish the main class's methods, bound to one instance, as globals.
pub fn module(e: &mut Out<'_>, plan: &Plan) -> Result<(), String> {
    if let Some(f) = plan.freed_text_func {
        let mark = e.mark();
        let (class, ctor) = (e.reg(), e.reg());
        e.emit(Op::NewClass { dst: class, name: "Object".into(), bases: vec![] });
        closure(e, ctor, f)?;
        e.set_field(class, "_to_string", ctor);
        e.set_global("@freed", class);
        e.release(mark);
    }
    for (name, parent) in &plan.natives {
        let mark = e.mark();
        let (r, b) = (e.reg(), e.reg());
        if let Some(p) = parent {
            e.get_global(b, &format!("@n.{p}"));
        }
        e.emit(Op::NewClass { dst: r, name: name.into(), bases: run(b, usize::from(parent.is_some())) });
        e.set_global(&format!("@n.{name}"), r);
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
        spec(e, &ConstSpec::Map(pairs), r);
        e.set_global("@colors", r);
        e.release(mark);
    }
    for (ty, t) in VALUE_TYPES.iter().enumerate() {
        let mark = e.mark();
        let (class, tmp, ctor) = (e.reg(), e.reg(), e.reg());
        e.emit(Op::NewClass { dst: class, name: t.name.into(), bases: vec![] });
        e.constant(tmp, Const::Native(Intrinsic::ComponentsText));
        e.set_field(class, "_to_string", tmp);
        e.set_global(&format!("@v.{}", t.name), class);
        closure(e, ctor, plan.value_funcs[ty])?;
        for (name, s) in value_constants(ty) {
            spec(e, &s, tmp);
            e.set_field(ctor, name, tmp);
        }
        for (_, name, f) in plan.vector_funcs.iter().filter(|(v, ..)| *v == ty) {
            let m2 = e.mark();
            let r = e.reg();
            closure(e, r, *f)?;
            e.set_field(class, name, r);
            e.release(m2);
        }
        for (_, name, f) in plan.value_statics.iter().filter(|(v, ..)| *v == ty) {
            let m2 = e.mark();
            let r = e.reg();
            closure(e, r, *f)?;
            e.set_field(ctor, name, r);
            e.release(m2);
        }
        e.set_global(&format!("@t.{}", t.name), ctor);
        e.release(mark);
    }
    if let Some(f) = plan.string_ctor {
        let mark = e.mark();
        let (ctor, tmp) = (e.reg(), e.reg());
        closure(e, ctor, f)?;
        for (name, g) in &plan.string_statics {
            closure(e, tmp, *g)?;
            e.set_field(ctor, name, tmp);
        }
        e.set_global("@t.String", ctor);
        e.release(mark);
    }
    for (name, f) in &plan.callable_funcs {
        let mark = e.mark();
        let r = e.reg();
        closure(e, r, *f)?;
        e.set_global(&format!("@u.{name}"), r);
        e.release(mark);
    }
    for (name, f) in &plan.util_funcs {
        let mark = e.mark();
        let r = e.reg();
        closure(e, r, *f)?;
        e.set_global(name, r);
        e.release(mark);
    }
    for &c in &plan.order {
        let mark = e.mark();
        let (r, b) = (e.reg(), e.reg());
        let cp = &plan.classes[c];
        if let Some(base) = &cp.base {
            e.get_global(b, &class_global(plan, base));
        }
        e.emit(Op::NewClass { dst: r, name: cp.name.as_str().into(), bases: run(b, usize::from(cp.base.is_some())) });
        e.set_global(&format!("@c{c}"), r);
        e.release(mark);
    }
    for (k, c) in plan.consts.iter().enumerate() {
        let mark = e.mark();
        let r = e.reg();
        spec(e, c, r);
        e.set_global(&format!("@k{k}"), r);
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
            closure(e, r, *f)?;
            e.set_field(class, name, r);
            e.release(m2);
        }
        for (name, f) in [(ITER_HOOK, plan.iter_funcs.get(c).copied().flatten())] {
            let Some(f) = f else { continue };
            let m2 = e.mark();
            let r = e.reg();
            closure(e, r, f)?;
            e.set_field(class, name, r);
            e.release(m2);
        }
        for (name, f) in [("new", Some(plan.new_funcs[c])), ("@init", cp.init), ("@static_init", cp.static_init)] {
            let Some(f) = f else { continue };
            let m2 = e.mark();
            let r = e.reg();
            closure(e, r, f)?;
            e.set_field(class, name, r);
            e.release(m2);
        }
        for s in &cp.statics {
            let m2 = e.mark();
            let r = e.reg();
            spec(e, &s.default, r);
            let key = if s.accessors { accessor_key(&s.name) } else { s.name.clone() };
            e.set_field(class, key, r);
            e.release(m2);
        }
        for (name, value) in &cp.constants {
            let m2 = e.mark();
            let r = e.reg();
            spec(e, value, r);
            e.set_field(class, name, r);
            e.release(m2);
        }
        for (property_class, property, f) in &plan.raw_getters {
            if *property_class != c {
                continue;
            }
            let m2 = e.mark();
            let (key, r) = (e.reg(), e.reg());
            e.constant(key, Const::text(property));
            closure(e, r, *f)?;
            e.emit(Op::Accessor { on: class, key, function: r, setter: false });
            e.release(m2);
        }
        for (property, method, setter) in &cp.accessors {
            let m2 = e.mark();
            let (key, f) = (e.reg(), e.reg());
            e.constant(key, Const::text(property));
            e.get_field(f, class, method);
            e.emit(Op::Accessor { on: class, key, function: f, setter: *setter });
            e.release(m2);
        }
        e.release(mark);
    }
    if let Some(f) = plan.native_new {
        for (name, _) in &plan.natives {
            let mark = e.mark();
            let (class, ctor) = (e.reg(), e.reg());
            e.get_global(class, &format!("@n.{name}"));
            closure(e, ctor, f)?;
            e.set_field(class, "new", ctor);
            e.release(mark);
        }
    }
    for (global, f) in &plan.class_name_funcs {
        let mark = e.mark();
        let (class, ctor) = (e.reg(), e.reg());
        e.get_global(class, global);
        closure(e, ctor, *f)?;
        e.set_field(class, "get_class", ctor);
        if let Some(free) = plan.free_func {
            closure(e, ctor, free)?;
            e.set_field(class, "free", ctor);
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
        e.emit(Op::Call { callee: f, receiver: None, args: Args::one(f + 1), results: Results::NONE });
        e.release(mark);
    }
    let main = plan.main;
    let (class, obj) = (e.reg(), e.regs(2));
    e.get_global(class, &format!("@c{main}"));
    e.get_field(obj, class, "new");
    e.copy(obj + 1, class);
    e.emit(Op::Call { callee: obj, receiver: None, args: Args::one(obj + 1), results: Results::one(obj) });
    for (name, is_static) in &plan.classes[main].exports {
        let mark = e.mark();
        let f = e.regs(2);
        let receiver = if *is_static { class } else { obj };
        e.emit(Op::Method { dst: f, on: receiver, name: name.into() });
        e.library(f, Intrinsic::Bind, [f, f + 1]);
        e.set_global(name, f);
        e.release(mark);
    }
    let entry = crate::cli::ENTRY_METHODS.iter().find(|n| plan.classes[main].exports.iter().any(|(e, _)| e == *n));
    if let Some(entry) = entry {
        let f = e.reg();
        e.get_global(f, *entry);
        e.emit(Op::Call { callee: f, receiver: None, args: Args::none(), results: Results::NONE });
    }
    Ok(())
}

/// `new` of class `class`: allocate, default the fields, create the signals, run the field
/// initializers base first, then `_init` with this function's arguments.
pub fn instance(e: &mut Out<'_>, plan: &Plan, class: usize, dst: usize) -> Result<(), String> {
    let cp = &plan.classes[class];
    e.emit(Op::NewObject { dst, kind: abi::OBJECT, proto: 0 });
    for f in &cp.fields {
        let s = default_spec(&f.ty);
        let mark = e.mark();
        let r = e.reg();
        spec(e, &s, r);
        super::lower::label_elements(e, plan, r, &f.ty);
        e.set_field(dst, field_key(plan, class, &f.name), r);
        e.release(mark);
    }
    if plan.defines(class, "_iter_init") {
        let mark = e.mark();
        let r = e.reg();
        e.constant(r, Const::Nil);
        e.set_field(dst, ITER_STATE, r);
        e.release(mark);
    }
    for s in &cp.signals {
        let mark = e.mark();
        let r = e.reg();
        e.constant(r, Const::text(s));
        e.library(r, Intrinsic::SignalNew, [r]);
        e.set_field(dst, s, r);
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
        e.emit(Op::Call { callee: f, receiver: None, args: Args::one(f + 1), results: Results::NONE });
        e.release(mark);
    }
    if let Some(n) = cp.init_params {
        let mark = e.mark();
        let f = e.regs(2 + n);
        e.emit(Op::Method { dst: f, on: dst, name: "_init".into() });
        for j in 0..n {
            e.copy(f + 2 + j, 1 + j);
        }
        e.emit(Op::Call { callee: f, receiver: None, args: Args::run(f + 1, 1 + n), results: Results::NONE });
        e.release(mark);
    }
    Ok(())
}

/// A vector constructor: fields default to zero, and each present argument sets one.
pub fn value(e: &mut Out<'_>, ty: usize, dst: usize, next_pc: usize) -> Result<(), String> {
    let t = &VALUE_TYPES[ty];
    let proto = e.reg();
    e.get_global(proto, &format!("@v.{}", t.name));
    e.emit(Op::NewObject { dst, kind: abi::VALUE, proto });
    let tmp = e.reg();
    if let Some(shape) = t.shape {
        let ConstSpec::Vector { comps, .. } = zero_vector(ty) else { return Ok(()) };
        for (name, c) in t.fields.iter().zip(&comps) {
            spec(e, c, tmp);
            e.set_field(dst, *name, tmp);
        }
        if shape.name == "Color" {
            let q = e.regs(3);
            let l = e.reg();
            e.copy(q, 0);
            e.get_global(q + 1, "@colors");
            e.constant(q + 2, Const::Bool(true));
            e.library(l, Intrinsic::ParseHexColor, [q, q + 1, q + 2]);
            for (k, name) in t.fields.iter().enumerate() {
                let m = e.regs(3);
                e.copy(m, l);
                e.constant(m + 1, Const::Int(k as i64 + 1));
                e.get_field(m + 2, dst, *name);
                e.library(m, Intrinsic::MapGetOr, [m, m + 1, m + 2]);
                e.set_field(dst, *name, m);
            }
            let (n, c, parsed) = (e.reg(), e.reg(), e.reg());
            e.library(n, Intrinsic::Length, [l]);
            e.constant(c, Const::Int(4));
            e.emit(Op::Compare { dst: parsed, op: Compare::Eq, lhs: n, rhs: c });
            e.emit(Op::Branch { test: parsed, when: true, to: next_pc });
        }
        for (j, f) in shape.fields.iter().enumerate() {
            e.emit(Op::BranchNil { test: j, when: true, empty: false, to: next_pc });
            if matches!(f.kind, Kind::Num) {
                e.emit(Op::Convert { dst: tmp, src: j, to: abi::NUM, narrow: Narrow::Wrap });
            } else {
                e.copy(tmp, j);
            }
            e.set_field(dst, f.name, tmp);
        }
        return Ok(());
    }
    let (zero, tag) = if t.int { (Const::Int(0), abi::INT) } else { (Const::Num(0.0), abi::NUM) };
    for name in t.fields {
        e.constant(tmp, zero.clone());
        e.set_field(dst, *name, tmp);
    }
    for (j, name) in t.fields.iter().enumerate() {
        e.emit(Op::BranchNil { test: j, when: true, empty: false, to: next_pc });
        e.emit(Op::Convert { dst: tmp, src: j, to: tag, narrow: Narrow::Wrap });
        e.set_field(dst, *name, tmp);
    }
    Ok(())
}
