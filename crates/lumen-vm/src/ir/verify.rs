//! Rejects modules that lowering could misunderstand, with the place of the mistake.
use super::{successors, Capture, Const, Flow, Function, Module, Op, Operand, Part, Spread, Type};
use std::collections::BTreeSet;

pub(super) fn module(m: &Module) -> Result<(), String> {
    let count = m.functions.len();
    for id in super::prune::roots(m) {
        if id >= count { return Err(format!("function {id} of {count} is used but missing")); }
    }
    layouts(m)?;
    for f in m.functions.iter().filter(|f| !f.traits.elsewhere) { function(m, f).map_err(|why| format!("cannot compile {}: {why}", f.name))?; }
    Ok(())
}

/// A base comes before what extends it, which also rules out cycles, and no name repeats along a chain.
fn layouts(m: &Module) -> Result<(), String> {
    for (id, layout) in m.layouts.iter().enumerate() {
        if let Some(base) = layout.base {
            if base >= id { return Err(format!("layout {} extends layout {base}, which does not come before it", layout.name)); }
        }
        let fields = m.layout_fields(id);
        if fields.len() > crate::aot_abi::dynamic::MAX_FIELDS { return Err(format!("layout {} has {} fields", layout.name, fields.len())); }
        let mut seen = BTreeSet::new();
        for (name, ty) in fields {
            if !seen.insert(name) { return Err(format!("layout {} has the field {name} twice", layout.name)); }
            known(m, *ty).map_err(|why| format!("field {name} of layout {}: {why}", layout.name))?;
        }
    }
    Ok(())
}

fn known(m: &Module, ty: Type) -> Result<(), String> {
    match ty {
        Type::Object(layout) if layout >= m.layouts.len() => Err(format!("layout {layout} of {}", m.layouts.len())),
        _ => Ok(()),
    }
}

fn function(m: &Module, f: &Function) -> Result<(), String> {
    if let Some(s) = &f.source {
        if s.text.len() > u32::MAX as usize || s.text.get(s.start as usize..s.end as usize).is_none() {
            return Err("invalid function source range".into());
        }
    }
    if f.required > f.params || f.names.len() > f.params || f.params > f.regs {
        return Err(format!("{} required and {} named of {} parameters in {} registers", f.required, f.names.len(), f.params, f.regs));
    }
    if f.param_types.len() > f.params { return Err(format!("{} parameter types for {} parameters", f.param_types.len(), f.params)); }
    f.param_types.iter().chain([&f.result]).try_for_each(|&ty| known(m, ty).map_err(|why| format!("a type of the signature: {why}")))?;
    for e in &f.expects {
        known(m, e.ty).map_err(|why| format!("an expected type: {why}"))?;
        if e.reg >= f.regs || e.at > f.code.len() { return Err(format!("expects register {} of {} at {} of {}", e.reg, f.regs, e.at, f.code.len())); }
    }
    parameters(f)?;
    if f.frame_handler.is_some_and(|h| h.at >= f.code.len() || h.value >= f.regs) { return Err("its handler is outside the function".into()); }
    if let Some(rule) = f.rules.and_then(|own| m.rules.data_difference(own)) {
        return Err(format!("its rules differ from those of the module in the rule for {rule}, which describes data"));
    }
    for (at, i) in f.code.iter().enumerate() {
        let wrong = |why: String| Err(format!("line {}, at {at}: {why}", i.at.line));
        if let Some(rule) = i.rules.and_then(|own| m.rules.data_difference(own)) {
            return wrong(format!("its rules differ from those of the module in the rule for {rule}, which describes data"));
        }
        let mut bad = None;
        i.op.visit(&mut |r, _| if r >= f.regs { bad = Some(r); });
        if let Some(r) = bad { return wrong(format!("register {r} of {}", f.regs)); }
        let to = match i.op { Op::Enter { handler, .. } => Some(handler), _ => i.op.target() };
        if let Some(to) = to { if to >= f.code.len() { return wrong(format!("branch to {to} of {}", f.code.len())); } }
        match &i.op {
            Op::GetPath { names, .. } if names.is_empty() || !names.iter().all(|n| matches!(n, Const::Text(_))) =>
                return wrong(format!("a path that is not made of names: {names:?}")),
            Op::GetField { name, .. } | Op::GetHostField { name, .. } | Op::SetField { name, .. } | Op::DefineField { name, .. } | Op::Method { name, .. } | Op::GetParent { name, .. }
            | Op::CheckSet { name, .. } | Op::GetGlobal { name, .. } | Op::SetGlobal { name, .. } | Op::NewClass { name, .. } | Op::Line { chunk: name, .. } | Op::Initialize { member: name, .. } | Op::InitializeList { member: name, .. } | Op::FindAccessor { name, .. } | Op::HasAccessor { name, .. } | Op::FindInitializer { member: name, .. } | Op::GetInherited { name, .. }
                if !matches!(name, Const::Text(_)) && !(matches!(name, Const::Symbol(_)) && matches!(i.op, Op::GetField { .. } | Op::SetField { .. })) =>
                    return wrong(format!("a name that is not text: {name:?}")),
            Op::Const { value, .. } if holds_instance(value) => return wrong(format!("an instance inside another constant: {value:?}")),
            Op::Binary { rhs: Operand::Const(c @ Const::Value(_)), .. } => return wrong(format!("an instance as an operand: {c:?}")),
            Op::GetCapture { index, .. } | Op::GetCapturedCell { index, .. } | Op::SetCapturedCell { index, .. } if *index >= f.captures =>
                return wrong(format!("capture {index} of {}", f.captures)),
            Op::GetStatic { index, .. } | Op::SetStatic { index, .. } if *index >= m.statics => return wrong(format!("static {index} of {}", m.statics)),
            Op::Closure { function, captures, .. } => {
                let Some(target) = m.functions.get(*function) else { return wrong(format!("missing function {function}")) };
                if captures.len() > target.captures { return wrong(format!("{} captures for the {} of {}", captures.len(), target.captures, target.name)); }
                if captures.iter().any(|c| matches!(c, Capture::Outer(n) if *n >= f.captures)) { return wrong("captures a missing capture".into()); }
            }
            Op::Attempt { id, args, .. } if super::op::attempted(*id).is_none_or(|n| !n.contains(&args.len())) =>
                return wrong(format!("an attempt of {id:?} with {} arguments", args.len())),
            Op::IsClosure { function, .. } | Op::HasAccessor { function, .. } if *function >= m.functions.len() => return wrong(format!("missing function {function}")),
            Op::CaptureOf { function, index, .. } if m.functions.get(*function).is_none_or(|g| *index >= g.captures) =>
                return wrong(format!("capture {index} of function {function}")),
            Op::CallList { parts, .. } | Op::ConstructList { parts, .. } | Op::NewList { parts, .. } | Op::InitializeList { parts, .. } if parts.len() > Part::MOST => return wrong("calls with too many parts".into()),
            Op::NewInstance { dst, proto, items } if items.len() % 2 != 0 || dst == proto || items.contains(dst) || items.iter().enumerate().any(|(n, &r)| r != proto + 1 + n) =>
                return wrong("a new instance whose names and values do not follow its prototype, or that replaces one of them".into()),
            Op::Expand { dst, src } if dst == src => return wrong("expands a value into its own register".into()),
            Op::Unpack { count, how: Spread::Rest(n), .. } if n >= count => return wrong("collects the rest outside its registers".into()),
            Op::IterateAsync { .. } | Op::NextAsync { .. } | Op::CloseAsync { .. } if !f.traits.asynchronous =>
                return wrong("iterates asynchronously in a function that is not asynchronous".into()),
            Op::NewTarget { .. } if f.traits.generator || f.traits.asynchronous =>
                return wrong("asks a generator or asynchronous function for the class that constructed it".into()),
            Op::BranchGiven { .. } if !f.traits.marks_missing => return wrong("asks whether a parameter was given in a function that does not mark missing parameters".into()),
            Op::BranchGiven { param, .. } if *param >= f.params => return wrong(format!("asks whether register {param}, which is no parameter, was given")),
            Op::Typed { ty, .. } => if let Err(why) = known(m, *ty) { return wrong(why); },
            Op::UseLayout { layout, .. } if *layout >= m.layouts.len() => return wrong(format!("layout {layout} of {}", m.layouts.len())),
            _ => {}
        }
    }
    Flow::of(f)?;
    open(f)
}

/// What the parameters say about how a call binds its arguments.
fn parameters(f: &Function) -> Result<(), String> {
    if f.only_positional + f.only_named > f.params {
        return Err(format!("{} parameters that cannot be named and {} that must be, of {}", f.only_positional, f.only_named, f.params));
    }
    if f.only_named > 0 && f.names.len() != f.params { return Err(format!("parameters that must be named, but {} names for {} parameters", f.names.len(), f.params)); }
    if f.defaults.len() > f.params { return Err(format!("{} defaults for {} parameters", f.defaults.len(), f.params)); }
    for (at, default) in f.defaults.iter().enumerate() {
        let Some(value) = default else { continue };
        if at < f.required { return Err(format!("parameter {at} is required and has a default")); }
        if mutable(value) { return Err(format!("the default of parameter {at} is a container that can change: {value:?}")); }
    }
    Ok(())
}

/// Whether a constant holds a container that a program can change. A default is made once, so it would be shared by all calls.
fn mutable(value: &Const) -> bool {
    match value {
        Const::List(_) | Const::Set(_) | Const::Map(_) | Const::Spelled(_) | Const::Regex { .. } => true,
        Const::Tuple(items) | Const::FrozenSet(items) => items.iter().any(mutable),
        Const::Value(_) => true,
        _ => false,
    }
}

/// Whether a constant other than an instance of a value type holds one.
fn holds_instance(value: &Const) -> bool {
    let is = |c: &Const| matches!(c, Const::Value(_)) || holds_instance(c);
    match value {
        Const::List(items) | Const::Tuple(items) | Const::Set(items) | Const::FrozenSet(items) => items.iter().any(is),
        Const::Map(entries) => entries.iter().any(|(k, v)| is(k) || is(v)),
        Const::Value(v) => v.fields.iter().any(|(_, c)| holds_instance(c)),
        _ => false,
    }
}

/// Open values must have been left on every path to an operation that takes them. Only
/// operations that run no other code may come between.
fn open(f: &Function) -> Result<(), String> {
    if f.code.is_empty() { return Ok(()); }
    let mut left: Vec<Option<bool>> = vec![None; f.code.len()];
    left[0] = Some(false);
    let mut work = vec![0];
    while let Some(at) = work.pop() {
        let op = &f.code[at].op;
        let (takes, leaves) = op.open();
        let here = left[at] == Some(true);
        if takes && !here { return Err(format!("line {}, at {at}: takes open values that nothing left", f.code[at].at.line)); }
        let keeps = matches!(op, Op::Nop | Op::Const { .. } | Op::Copy { .. } | Op::Line { .. } | Op::Leave | Op::Jump { .. });
        let out = leaves || here && keeps;
        let handler = match op { Op::Enter { handler, .. } => Some((*handler, false)), _ => None };
        for (to, out) in successors(at, op).map(|to| (to, out)).chain(handler) {
            match left[to] {
                None => { left[to] = Some(out); work.push(to); }
                Some(true) if !out => { left[to] = Some(false); work.push(to); }
                Some(_) => {}
            }
        }
    }
    Ok(())
}
