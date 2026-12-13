//! `Object`, `RefCounted` and `Node` methods, and `get_stack`.

use crate::bind::CallableArg;
use crate::class::{class_ref, instance_ref};
use crate::obj::ObjKind;
use crate::ops::{self, err, R};
use crate::runtime::{GdCtx, Runtime};
use crate::types::{self, TypeSpec};
use crate::value::{vt, Value};

/// `get_stack()`: the script frames of the running thread, innermost first.
pub fn stack(rt: &mut Runtime) -> Value {
    let th = rt.th;
    // SAFETY: the running thread outlives this native call and is only read.
    let th = unsafe { &*th };
    let mut out = Vec::new();
    for f in th.frames() {
        let d = &f.proto.data;
        let func = d.func.rsplit('.').next().unwrap_or(&d.func).to_string();
        let line = f.proto.line_at(f.pc) as i64;
        out.push((func, line, crate::compile::path_display(&d.path)));
    }
    let items = out
        .into_iter()
        .map(|(func, line, src)| {
            let dv = ops::new_dict(None, None);
            let Value::Dict(g) = &dv else { unreachable!() };
            ops::dict_set(g, Value::str("function"), Value::string(func));
            ops::dict_set(g, Value::str("line"), Value::Int(line));
            ops::dict_set(g, Value::str("source"), Value::string(src));
            dv
        })
        .collect();
    ops::new_array(items, None)
}

fn freed_error(name: &str) -> Value {
    err(format!("Attempt to call function '{name}' on a previously freed instance."))
}

fn check_live(obj: &Value, name: &str) -> R<()> {
    if ops::is_freed(obj) {
        return Err(freed_error(name));
    }
    Ok(())
}

fn class_chain_has(obj: &Value, name: &str) -> bool {
    let mut cur = ops::class_of(obj);
    while let Some(c) = cur {
        // SAFETY: classes are immutable once built.
        let k = unsafe { class_ref(&c) };
        if &*k.name == name || k.global_name.as_deref() == Some(name) {
            return true;
        }
        cur = k.base.clone();
    }
    false
}

fn dict(pairs: Vec<(&str, Value)>) -> Value {
    let dv = ops::new_dict(None, None);
    let Value::Dict(g) = &dv else { unreachable!() };
    for (k, v) in pairs {
        ops::dict_set(g, Value::str(k), v);
    }
    dv
}

/// A `PropertyInfo` dictionary for a value of static type `t`.
pub fn property_info(name: &str, t: &TypeSpec, usage: i64) -> Value {
    const HINT_ARRAY_TYPE: i64 = 31;
    const HINT_DICTIONARY_TYPE: i64 = 38;
    const USAGE_CLASS_IS_ENUM: i64 = 65536;
    const USAGE_NIL_IS_VARIANT: i64 = 131072;
    let (ty, hint, hint_string, class_name, extra) = match t {
        TypeSpec::Variant => (vt::NIL, 0, String::new(), String::new(), USAGE_NIL_IS_VARIANT),
        TypeSpec::Void | TypeSpec::Nil => (vt::NIL, 0, String::new(), String::new(), 0),
        TypeSpec::Builtin(i) => (*i, 0, String::new(), String::new(), 0),
        TypeSpec::Array(e) => (vt::ARRAY, HINT_ARRAY_TYPE, e.name(), String::new(), 0),
        TypeSpec::Dict(k, v) => (vt::DICTIONARY, HINT_DICTIONARY_TYPE, format!("{};{}", k.name(), v.name()), String::new(), 0),
        TypeSpec::Object(c) => (vt::OBJECT, 0, String::new(), types::class_name(c), 0),
        TypeSpec::Enum(n) => (vt::INT, 0, String::new(), n.to_string(), USAGE_CLASS_IS_ENUM),
        TypeSpec::Meta(_) => (vt::OBJECT, 0, String::new(), "GDScript".into(), 0),
    };
    dict(vec![
        ("name", Value::string(name.to_string())),
        ("class_name", Value::name(&class_name)),
        ("type", Value::Int(ty)),
        ("hint", Value::Int(hint)),
        ("hint_string", Value::string(hint_string)),
        ("usage", Value::Int(usage | extra)),
    ])
}

#[lumen_bind::module(name = "Object")]
pub mod object_methods {
    use super::*;

    #[op]
    pub fn get_class(obj: &Value) -> String {
        ops::native_name(obj).to_string()
    }
    #[op]
    pub fn is_class(obj: &Value, class: &str) -> bool {
        let mut cur = ops::class_of(obj);
        while let Some(c) = cur {
            // SAFETY: as above.
            let k = unsafe { class_ref(&c) };
            if !k.is_script && &*k.name == class {
                return true;
            }
            cur = k.base.clone();
        }
        class == "Object"
    }
    #[op]
    pub fn has_method(rt: &mut GdCtx, obj: &Value, method: &str) -> bool {
        crate::lang::method_of(rt, obj, method).is_ok()
    }
    #[op]
    pub fn has_signal(obj: &Value, signal: &str) -> bool {
        let mut cur = ops::class_of(obj);
        while let Some(c) = cur {
            // SAFETY: as above.
            let k = unsafe { class_ref(&c) };
            if k.has_signal(signal) {
                return true;
            }
            cur = k.base.clone();
        }
        false
    }
    #[op]
    pub fn get_script(obj: &Value) -> Value {
        match ops::class_of(obj) {
            // SAFETY: as above.
            Some(c) if unsafe { class_ref(&c) }.is_script => Value::Class(c),
            _ => Value::Nil,
        }
    }
    #[op]
    pub fn get_instance_id(obj: &Value) -> i64 {
        match obj {
            // SAFETY: only inspected.
            Value::Object(g) => unsafe { instance_ref(g) }.map_or(g.as_ptr() as i64, |i| i.id),
            _ => 0,
        }
    }
    #[op]
    pub fn call(rt: &mut GdCtx, obj: &Value, method: &str, #[varargs] args: &[Value]) -> R<Value> {
        rt.call_method(obj, method, args)
    }
    #[op]
    pub fn callv(rt: &mut GdCtx, obj: &Value, method: &str, arg_array: &Value) -> R<Value> {
        let args = ops::array_items(arg_array).unwrap_or_default();
        rt.call_method(obj, method, &args)
    }
    #[op]
    pub fn call_deferred(rt: &mut GdCtx, obj: &Value, method: &str, #[varargs] args: &[Value]) {
        let c = ops::new_callable(crate::obj::CallableObj::Method { obj: obj.clone(), name: method.into() });
        rt.deferred.push((c, args.to_vec()));
    }
    #[op]
    pub fn get(rt: &mut GdCtx, obj: &Value, property: &str) -> R<Value> {
        if !crate::lang::has_property(rt, obj, property) {
            return Ok(Value::Nil);
        }
        crate::lang::get_member(rt, obj, property)
    }
    #[op]
    pub fn set(rt: &mut GdCtx, obj: &Value, property: &str, value: Value) -> R<()> {
        if !crate::lang::has_property(rt, obj, property) {
            return Ok(());
        }
        crate::lang::set_member(rt, obj, property, value)
    }
    #[op]
    pub fn emit_signal(rt: &mut GdCtx, obj: &Value, signal: &str, #[varargs] args: &[Value]) -> R<i64> {
        check_live(obj, "emit_signal")?;
        crate::lang::emit_signal(rt, obj, signal, args)?;
        Ok(0)
    }
    #[op]
    pub fn connect(rt: &mut GdCtx, obj: &Value, signal: &str, callable: CallableArg, #[default(0)] flags: i64) -> R<i64> {
        check_live(obj, "connect")?;
        let s = ops::new_signal(obj.clone(), signal);
        crate::builtins::callable::signal_methods::connect(rt, &s, callable, flags)
    }
    #[op]
    pub fn disconnect(rt: &mut GdCtx, obj: &Value, signal: &str, callable: CallableArg) {
        let s = ops::new_signal(obj.clone(), signal);
        crate::builtins::callable::signal_methods::disconnect(rt, &s, callable)
    }
    #[op]
    pub fn is_connected(obj: &Value, signal: &str, callable: CallableArg) -> bool {
        let s = ops::new_signal(obj.clone(), signal);
        crate::builtins::callable::signal_methods::is_connected(&s, callable)
    }
    #[op]
    pub fn add_user_signal(_obj: &Value, _signal: &str, _arguments: Option<Value>) {}
    #[op]
    pub fn free(rt: &mut GdCtx, obj: &Value) -> R<()> {
        let Value::Object(g) = obj else { return Ok(()) };
        check_live(obj, "free")?;
        let Some(c) = ops::class_of(obj) else { return Ok(()) };
        // SAFETY: as above.
        if unsafe { class_ref(&c) }.ref_counted {
            return Err(err("Can't free a RefCounted object."));
        }
        if crate::lang::method_of(rt, obj, "_notification").is_ok() {
            rt.call_method(obj, "_notification", &[Value::Int(1)])?;
        }
        if let ObjKind::Instance(i) = &mut g.borrow_mut().kind {
            i.freed = true;
            i.clear();
        }
        Ok(())
    }
    #[op]
    pub fn notification(rt: &mut GdCtx, obj: &Value, what: i64, #[default(false)] reversed: bool) -> R<()> {
        let _ = reversed;
        // Godot calls `_notification` of every script class in the chain, base first.
        let mut chain = Vec::new();
        let mut cur = ops::class_of(obj);
        while let Some(c) = cur {
            // SAFETY: as above.
            let k = unsafe { class_ref(&c) };
            if let Some(m) = k.methods.get("_notification") {
                if chain.last().is_none_or(|f: &Value| f.identity() != m.func.identity()) {
                    chain.push(m.func.clone());
                }
            }
            cur = k.base.clone();
        }
        chain.reverse();
        for f in chain {
            rt.call_fn(&f, &[obj.clone(), Value::Int(what)])?;
        }
        Ok(())
    }
    #[op]
    pub fn to_string(rt: &mut GdCtx, obj: &Value) -> String {
        ops::stringify(rt, obj)
    }
    #[op]
    pub fn is_queued_for_deletion(_obj: &Value) -> bool {
        false
    }
    #[op]
    pub fn set_meta(obj: &Value, name: &str, value: Value) {
        let Value::Object(g) = obj else { return };
        if let ObjKind::Instance(i) = &mut g.borrow_mut().kind {
            match i.meta.iter_mut().find(|(k, _)| k.as_str() == name) {
                Some(slot) => slot.1 = value,
                None => i.meta.push((name.into(), value)),
            }
        }
    }
    #[op]
    pub fn get_meta(rt: &mut GdCtx, obj: &Value, name: &str, default: Option<Value>) -> Value {
        let found = match obj {
            // SAFETY: only inspected.
            Value::Object(g) => unsafe { instance_ref(g) }.and_then(|i| i.meta.iter().find(|(k, _)| k.as_str() == name).map(|e| e.1.clone())),
            _ => None,
        };
        match (found, default) {
            (Some(v), _) => v,
            (None, Some(d)) => d,
            (None, None) => {
                rt.engine_error(&format!("The object does not have any 'meta' values with the key '{name}'."), None);
                Value::Nil
            }
        }
    }
    #[op]
    pub fn has_meta(obj: &Value, name: &str) -> bool {
        match obj {
            // SAFETY: only inspected.
            Value::Object(g) => unsafe { instance_ref(g) }.is_some_and(|i| i.meta.iter().any(|(k, _)| k.as_str() == name)),
            _ => false,
        }
    }
    #[op]
    pub fn remove_meta(obj: &Value, name: &str) {
        let Value::Object(g) = obj else { return };
        if let ObjKind::Instance(i) = &mut g.borrow_mut().kind {
            i.meta.retain(|(k, _)| k.as_str() != name);
        }
    }
    #[op]
    pub fn get_meta_list(obj: &Value) -> Value {
        let names = match obj {
            // SAFETY: only inspected.
            Value::Object(g) => unsafe { instance_ref(g) }.map(|i| i.meta.iter().map(|(k, _)| Value::name(k.as_str())).collect()).unwrap_or_default(),
            _ => Vec::new(),
        };
        ops::new_array(names, None)
    }
    #[op]
    pub fn get_property_list(obj: &Value) -> Value {
        const USAGE: i64 = 4096 | 6;
        let mut out = Vec::new();
        let mut classes = Vec::new();
        let mut cur = ops::class_of(obj);
        while let Some(c) = cur {
            // SAFETY: as above.
            let k = unsafe { class_ref(&c) };
            cur = k.base.clone();
            if k.is_script {
                classes.push(c);
            }
        }
        for c in classes.iter().rev() {
            // SAFETY: as above.
            let k = unsafe { class_ref(c) };
            out.push(dict(vec![
                ("name", Value::string(crate::compile::path_display(&k.path).rsplit('/').next().unwrap_or("").to_string())),
                ("class_name", Value::name("")),
                ("type", Value::Int(vt::NIL)),
                ("hint", Value::Int(0)),
                ("hint_string", Value::str(&crate::compile::path_display(&k.path))),
                ("usage", Value::Int(128)),
            ]));
            let skip = k.base.as_ref().map_or(0, |b| unsafe { class_ref(b) }.fields.len());
            for f in k.fields.iter().skip(skip) {
                out.push(property_info(&f.name, &f.ty, USAGE));
            }
        }
        ops::new_array(out, None)
    }
    #[op]
    pub fn get_method_list(obj: &Value) -> Value {
        let mut out = Vec::new();
        let Some(c) = ops::class_of(obj) else { return ops::new_array(out, None) };
        // SAFETY: as above.
        let k = unsafe { class_ref(&c) };
        let mut ms: Vec<_> = k.methods.values().filter(|m| m.script).collect();
        ms.sort_by(|a, b| a.name.cmp(&b.name));
        for m in ms {
            out.push(method_info_dict(m));
        }
        ops::new_array(out, None)
    }
    #[op]
    pub fn get_signal_list(obj: &Value) -> Value {
        let mut out = Vec::new();
        if let Some(c) = ops::class_of(obj) {
            // SAFETY: as above.
            let k = unsafe { class_ref(&c) };
            for (name, params) in &k.signals {
                out.push(signal_info_dict(name, params));
            }
        }
        ops::new_array(out, None)
    }
    #[op]
    pub fn get_signal_connection_list(obj: &Value, signal: &str) -> Value {
        let s = ops::new_signal(obj.clone(), signal);
        crate::builtins::callable::signal_methods::get_connections(&s)
    }
    #[op]
    pub fn get_incoming_connections(_obj: &Value) -> Value {
        ops::new_array(Vec::new(), None)
    }
    #[op]
    pub fn is_instance_of_class(obj: &Value, class: &str) -> bool {
        class_chain_has(obj, class)
    }
}

/// A `MethodInfo` dictionary.
pub fn method_info_dict(m: &crate::class::MethodInfo) -> Value {
    let args: Vec<Value> = m.params.iter().enumerate().map(|(i, t)| property_info(m.param_names.get(i).map_or("", |n| n), t, 6)).collect();
    let mut flags = 1;
    if m.is_static {
        flags |= 32;
    }
    if m.rest {
        flags |= 16;
    }
    if m.is_abstract {
        flags |= 128;
    }
    dict(vec![
        ("name", Value::string(m.name.to_string())),
        ("args", ops::new_array(args, Some(std::rc::Rc::new(TypeSpec::Builtin(vt::DICTIONARY))))),
        ("default_args", ops::new_array(Vec::new(), None)),
        ("flags", Value::Int(flags)),
        ("id", Value::Int(0)),
        ("return", property_info("", &m.ret, 6)),
    ])
}

fn signal_info_dict(name: &str, params: &[std::rc::Rc<str>]) -> Value {
    let args: Vec<Value> = params.iter().map(|n| property_info(n, &TypeSpec::Variant, 6)).collect();
    dict(vec![
        ("name", Value::string(name.to_string())),
        ("args", ops::new_array(args, Some(std::rc::Rc::new(TypeSpec::Builtin(vt::DICTIONARY))))),
        ("default_args", ops::new_array(Vec::new(), None)),
        ("flags", Value::Int(1)),
        ("id", Value::Int(0)),
        ("return", property_info("", &TypeSpec::Void, 6)),
    ])
}


#[lumen_bind::module(name = "RefCounted")]
pub mod refcounted_methods {
    use super::*;

    #[op]
    pub fn get_reference_count(obj: &Value) -> i64 {
        match obj {
            Value::Object(g) => lumen_vm::heap::Gc::strong_count(g) as i64 - 1,
            _ => 0,
        }
    }
    #[op]
    pub fn reference(_obj: &Value) -> bool {
        true
    }
    #[op]
    pub fn unreference(_obj: &Value) -> bool {
        false
    }
    #[op]
    pub fn init_ref(_obj: &Value) -> bool {
        true
    }
}


#[lumen_bind::module(name = "Node")]
pub mod node_methods {
    use super::*;

    #[op]
    pub fn queue_free(rt: &mut GdCtx, obj: &Value) -> R<()> {
        object_methods::free(rt, obj)
    }
}


