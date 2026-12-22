//! The functions of a script as bytecode for the interpreter: the module of the frontend goes
//! through the shared encoder, and every function becomes a function value that the class the
//! compiler built for the script takes as its method, accessor or initializer.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::bytecode::Closure;
use lumen_vm::heap::Gc;
use lumen_vm::ir::encode;
use lumen_vm::ir::{Const, FuncId, Instance, Library, Module, Op};

use super::class::Acc;
use super::function::Body;
use super::plan::{Plan, Ty};
use super::target::Bytecode;
use super::value::VALUE_TYPES;
use super::{rules, Lower};
use crate::ast::Class as AstClass;
use crate::class::class_ref;
use crate::obj::{alloc, GdFn, Obj, ObjKind};
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{vt, Value};

thread_local! {
    static SERIAL: Cell<u64> = const { Cell::new(0) };
}

/// A script as the compiler declared it: its syntax tree and the class objects of its classes, the
/// main class first, then every inner class in the order the syntax tree declares them.
pub struct Script<'a> {
    pub ast: &'a AstClass,
    pub path: &'a str,
    pub classes: &'a [Gc<Obj>],
}

/// The function values of one class.
#[derive(Default)]
pub struct Functions {
    pub methods: Vec<(Rc<str>, Value)>,
    /// `(property, is the setter, function)` of the accessors the property declares inline.
    pub accessors: Vec<(Rc<str>, bool, Value)>,
    pub init: Option<Value>,
    pub static_init: Option<Value>,
}

/// The functions of every class of a script, in the order of [`Script::classes`].
pub struct Compiled {
    pub classes: Vec<Functions>,
}

/// The names the interpreter has for the runtime services the frontend calls.
fn services(rt: &Runtime) -> Vec<(Intrinsic, Value)> {
    let by_name = |name: &str| rt.class(name).map(Value::Class).or_else(|| rt.get_global(name));
    [
        (Intrinsic::ToBool, "bool"),
        (Intrinsic::ListFrom, "Array"),
        (Intrinsic::MapFrom, "Dictionary"),
        (Intrinsic::ToText, "str"),
        (Intrinsic::ToSymbol, "StringName"),
        (Intrinsic::Sign, "sign"),
    ]
    .into_iter()
    .filter_map(|(id, name)| by_name(name).map(|v| (id, v)))
    .collect()
}

/// The instances of value types the module loads as constants.
fn instances(rt: &mut Runtime, module: &Module) -> Result<Vec<(Const, Value)>, String> {
    let mut all: Vec<(Const, Value)> = Vec::new();
    for inst in module.functions.iter().flat_map(|f| &f.code) {
        let Op::Const { value: c @ Const::Value(made), .. } = &inst.op else { continue };
        if !all.iter().any(|(known, _)| known == c) {
            all.push((c.clone(), instance(rt, made)?));
        }
    }
    Ok(all)
}

fn instance(rt: &mut Runtime, made: &Instance) -> Result<Value, String> {
    let name = made.prototype.trim_start_matches("@v.");
    let class = rt.class(name).ok_or_else(|| format!("unknown value type {name}"))?;
    let value = rt.call_fn_quiet(&Value::Class(class), &[]).ok_or_else(|| format!("cannot make a {name}"))?;
    for (field, c) in &made.fields {
        let part = match c {
            Const::Int(n) => Value::Int(*n),
            Const::Num(n) => Value::Float(*n),
            Const::Value(inner) => instance(rt, inner)?,
            other => return Err(format!("a {name} holds no {other:?}")),
        };
        crate::lang::set_member(rt, &value, field, part).map_err(|_| format!("a {name} has no {field}"))?;
    }
    Ok(value)
}

/// The class object of class `c` of the plan, for a class that is not in the script itself.
fn dependency(rt: &mut Runtime, plan: &Plan, c: usize) -> Result<Gc<Obj>, String> {
    let mut chain = vec![c];
    while let Some(outer) = plan.classes[*chain.last().unwrap_or(&c)].outer {
        chain.push(outer);
    }
    let root = *chain.last().unwrap_or(&c);
    let loaded = crate::compile::load_script(rt, &plan.classes[root].path).map_err(|e| {
        let (line, msg) = e.errors.first().cloned().unwrap_or_default();
        format!("line {line}: {msg}")
    })?;
    let Value::Class(mut class) = loaded else { return Err(format!("\"{}\" is not a script", plan.classes[root].path)) };
    for pair in chain.windows(2).rev() {
        let (inner, outer) = (pair[0], pair[1]);
        let at = plan.classes[outer].inner.iter().position(|(_, i)| *i == inner).ok_or("an inner class its outer class does not know")?;
        // SAFETY: classes are not mutably borrowed once built.
        let next = unsafe { class_ref(&class) }.inner.get(at).cloned().ok_or("an inner class the script did not declare")?;
        class = next;
    }
    Ok(class)
}

/// The type a property holds, from the class that declares it.
fn property_type(class: &Gc<Obj>, name: &str) -> TypeSpec {
    // SAFETY: as above.
    let k = unsafe { class_ref(class) };
    match k.field_map.get(name) {
        Some(&i) => k.fields[i as usize].ty.clone(),
        None => k.statics.iter().find(|s| &*s.name == name).map_or(TypeSpec::Variant, |s| s.ty.clone()),
    }
}

fn function_value(proto: Rc<lumen_vm::bytecode::Proto<Runtime>>) -> Value {
    let coroutine = proto.data.coroutine;
    let cl = Closure::new(proto, Vec::new().into_boxed_slice());
    Value::Func(alloc(if coroutine { ObjKind::CoClosure(GdFn { cl }) } else { ObjKind::Closure(GdFn { cl }) }))
}

/// What the names of the globals start with that code finds the script classes in. The number of the
/// compilation and the path of the script follow, so that no two scripts share one.
pub const CLASS_GLOBAL: &str = "@class.";

/// The number of the last compilation.
pub fn serial() -> u64 {
    SERIAL.get()
}

/// Number the next compilation behind `serial`, which code from elsewhere was numbered up to.
pub fn skip_serials(serial: u64) {
    SERIAL.set(SERIAL.get().max(serial));
}

/// Compile the functions of `script`.
pub fn compile(rt: &mut Runtime, script: Script<'_>) -> Result<Compiled, String> {
    let plan = Plan::collect(rt, script.ast, script.path)?;
    let local = script.classes.len();
    if plan.classes.len() < local {
        return Err("the script declares fewer classes than the compiler found".into());
    }
    let mut objects: Vec<Gc<Obj>> = script.classes.to_vec();
    for c in local..plan.classes.len() {
        objects.push(dependency(rt, &plan, c)?);
    }
    skip_serials(serial() + 1);
    let prefix = format!("{CLASS_GLOBAL}{:x}.{}.", serial(), script.path);
    for (c, class) in objects.iter().enumerate() {
        rt.set_global(&format!("{prefix}{c}"), Value::Class(class.clone()));
    }

    let mut lower = Lower::new(rt, plan);
    lower.class_prefix = prefix;
    lower.counted = true;
    lower.packed_values = true;
    lower.converts_statics = true;
    lower.recovers = true;
    lower.named_callables = true;
    lower.make_layouts();
    let mut code = Vec::with_capacity(local);
    for c in 0..local {
        code.push(lower.class_bodies(c)?);
    }

    let mut ids: Vec<FuncId> = Vec::new();
    let mut results: BTreeMap<FuncId, TypeSpec> = BTreeMap::new();
    let mut params: BTreeMap<FuncId, Vec<TypeSpec>> = BTreeMap::new();
    for (c, bodies) in code.iter().enumerate() {
        // SAFETY: as above.
        let k = unsafe { class_ref(&script.classes[c]) };
        for (name, id) in &bodies.methods {
            ids.push(*id);
            if let Some(m) = k.methods.get(name) {
                results.insert(*id, m.ret.clone());
                params.insert(*id, m.params.clone());
            }
        }
        for (property, setter, acc) in &bodies.accessors {
            let Acc::Func(id) = acc else { continue };
            ids.push(*id);
            let ty = property_type(&script.classes[c], property);
            params.insert(*id, if *setter { vec![ty.clone()] } else { vec![] });
            results.insert(*id, if *setter { TypeSpec::Void } else { ty });
        }
        ids.extend(bodies.init.into_iter().chain(bodies.static_init));
    }
    lower.bodies.push(Body::new("@root", 1, 0, true, false, Ty::Void));
    for &id in &ids {
        let dst = lower.b().reg();
        lower.b().emit(Op::Closure { dst, function: id, captures: vec![] });
    }
    let root = lower.end_body()?;

    let funcs = std::mem::take(&mut lower.funcs);
    let layouts = std::mem::take(&mut lower.layouts);
    let layout_of = std::mem::take(&mut lower.layout_of);
    let infos = std::mem::take(&mut lower.infos);
    let natives = std::mem::take(&mut lower.natives);
    let plan = std::mem::take(&mut lower.plan);
    let prefix = std::mem::take(&mut lower.class_prefix);
    drop(lower);
    for c in objects.len()..plan.classes.len() {
        let class = dependency(rt, &plan, c)?;
        rt.set_global(&format!("{prefix}{c}"), Value::Class(class.clone()));
        objects.push(class);
    }

    let mut module = Module {
        rules: rules(),
        init: vec![root],
        suspends: true,
        library: Library { reflects: true, ..Library::default() },
        layouts,
        ..Module::default()
    };
    module.link(funcs)?;
    module.prepare()?;

    let mut by_layout: Vec<Option<Gc<Obj>>> = vec![None; module.layouts.len()];
    for (c, class) in objects.iter().enumerate() {
        if let Some(slot) = layout_of.get(c).and_then(|&l| by_layout.get_mut(l)) {
            *slot = Some(class.clone());
        }
    }
    let target = Bytecode {
        natives: natives.iter().map(|n| rt.class(n)).collect(),
        path: crate::compile::normalize_path(script.path).into(),
        instances: instances(rt, &module)?,
        services: services(rt),
        layouts: by_layout.into_iter().map(|c| c.ok_or("a layout of no class")).collect::<Result<_, _>>()?,
        infos,
        results,
        types: Default::default(),
    };
    let protos = encode::module(&mut module, &target)?;
    let mut values: BTreeMap<FuncId, Value> = BTreeMap::new();
    for (function, proto) in module.functions.iter().zip(protos) {
        if let (Some(p), Some(info)) = (params.get(&function.origin), target.infos.get(&function.origin)) {
            let masks: Vec<u64> = std::iter::once(0).chain(p.iter().map(|t| match crate::lang::coerce_hint(t) { 0 => 0, c => 1u64 << (c - 1) })).collect();
            let ret = target.results.get(&function.origin).cloned().unwrap_or(TypeSpec::Variant);
            let typed = !info.rest && masks[1..].iter().all(|&m| m != 0) && (matches!(ret, TypeSpec::Void) || crate::lang::coerce_hint(&ret) != 0) && !info.coroutine;
            if masks.iter().any(|&m| m != 0) {
                proto.set_param_guards(masks);
            }
            if typed {
                proto.request_native();
            }
        }
        values.insert(function.origin, function_value(proto));
    }

    for name in &natives {
        if let Some(class) = rt.class(&name) {
            rt.set_global(&format!("@n.{name}"), Value::Class(class));
        }
    }
    for ty in VALUE_TYPES {
        if let Some(class) = rt.class(ty.name) {
            rt.set_global(&format!("@t.{}", ty.name), Value::Class(class.clone()));
            rt.set_global(&format!("@v.{}", ty.name), Value::Class(class));
        }
    }
    for id in 29..=38 {
        let name = vt::NAMES[id];
        if let Some(class) = rt.class(name) {
            rt.set_global(name, Value::Class(class));
        }
    }
    if let Some(class) = rt.class("String") {
        rt.set_global("@t.String", Value::Class(class));
    }

    let value = |id: FuncId| values.get(&id).cloned().ok_or_else(|| "a function the encoder dropped".to_string());
    let mut classes = Vec::with_capacity(local);
    for bodies in &code {
        let mut out = Functions::default();
        for (name, id) in &bodies.methods {
            out.methods.push((name.clone(), value(*id)?));
        }
        for (property, setter, acc) in &bodies.accessors {
            if let Acc::Func(id) = acc {
                out.accessors.push((property.clone(), *setter, value(*id)?));
            }
        }
        out.init = bodies.init.map(value).transpose()?;
        out.static_init = bodies.static_init.map(value).transpose()?;
        classes.push(out);
    }
    Ok(Compiled { classes })
}
