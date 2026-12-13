//! `Callable` and `Signal` methods.

use lumen_vm::heap::Gc;

use crate::bind::CallableArg;
use crate::obj::{payload, CallableObj, Obj, ObjKind};
use crate::ops::{self, err, R};
use crate::runtime::GdCtx;
use crate::value::{GStr, Value};

fn callable(v: &Value) -> Option<&CallableObj> {
    match v {
        // SAFETY: callables are immutable once made.
        Value::Callable(g) => match unsafe { &payload(g).kind } {
            ObjKind::Callable(c) => Some(c),
            _ => None,
        },
        _ => None,
    }
}

fn signal_parts(v: &Value) -> Option<(Value, GStr)> {
    match v {
        // SAFETY: signals are immutable once made.
        Value::Signal(g) => match unsafe { &payload(g).kind } {
            ObjKind::Signal(s) => Some((s.obj.clone(), s.name.clone())),
            _ => None,
        },
        _ => None,
    }
}

fn instance(v: &Value) -> Option<&Gc<Obj>> {
    match v {
        // SAFETY: only inspected.
        Value::Object(g) if unsafe { crate::class::instance_ref(g) }.is_some() => Some(g),
        _ => None,
    }
}

/// Number of arguments a callable's target takes (bound arguments subtracted).
fn arg_count(rt: &mut GdCtx, c: &Value) -> i64 {
    match callable(c) {
        Some(CallableObj::Bound { inner, args }) => arg_count(rt, &inner.clone()) - args.len() as i64,
        Some(CallableObj::Unbound { inner, n }) => arg_count(rt, &inner.clone()) + *n as i64,
        Some(CallableObj::Method { obj, name }) => crate::lang::method_info(rt, obj, name.as_str()).map_or(0, |m| m.params.len() as i64),
        Some(CallableObj::Lambda { func, .. }) => crate::lang::func_param_count(func),
        _ => 0,
    }
}

/// Whether two callables are equal (same target and bound arguments).
pub fn callable_eq(a: &Value, b: &Value) -> bool {
    match (callable(a), callable(b)) {
        (Some(CallableObj::Null), Some(CallableObj::Null)) => true,
        (Some(CallableObj::Method { obj: o1, name: n1 }), Some(CallableObj::Method { obj: o2, name: n2 })) => o1.identity() == o2.identity() && n1.as_str() == n2.as_str(),
        (Some(CallableObj::Lambda { func: f1, this: t1, .. }), Some(CallableObj::Lambda { func: f2, this: t2, .. })) => f1.identity() == f2.identity() && t1.identity() == t2.identity(),
        (Some(CallableObj::Native { func: f1, this: t1, .. }), Some(CallableObj::Native { func: f2, this: t2, .. })) => {
            f1.identity() == f2.identity() && t1.as_ref().map(Value::identity) == t2.as_ref().map(Value::identity)
        }
        (Some(CallableObj::Bound { inner: i1, args: a1 }), Some(CallableObj::Bound { inner: i2, args: a2 })) => {
            callable_eq(i1, i2) && a1.len() == a2.len() && a1.iter().zip(a2).all(|(x, y)| ops::variant_eq(x, y))
        }
        (Some(CallableObj::Unbound { inner: i1, n: n1 }), Some(CallableObj::Unbound { inner: i2, n: n2 })) => n1 == n2 && callable_eq(i1, i2),
        _ => false,
    }
}

#[lumen_bind::module(name = "Callable")]
pub mod callable_methods {
    use super::*;

    #[op]
    pub fn call(rt: &mut GdCtx, c: CallableArg, #[varargs] args: &[Value]) -> R<Value> {
        rt.call_callable(&c.0, args)
    }
    #[op]
    pub fn call_deferred(rt: &mut GdCtx, c: CallableArg, #[varargs] args: &[Value]) {
        rt.deferred.push((c.0, args.to_vec()));
    }
    #[op]
    pub fn callv(rt: &mut GdCtx, c: CallableArg, arguments: &Value) -> R<Value> {
        let args = ops::array_items(arguments).ok_or_else(|| err("Invalid type in function 'callv' in base 'Callable'. Cannot convert argument 1 to Array."))?;
        rt.call_callable(&c.0, &args)
    }
    #[op]
    pub fn bind(c: CallableArg, #[varargs] args: &[Value]) -> Value {
        ops::new_callable(CallableObj::Bound { inner: c.0, args: args.to_vec() })
    }
    #[op]
    pub fn bindv(c: CallableArg, arguments: &Value) -> Value {
        ops::new_callable(CallableObj::Bound { inner: c.0, args: ops::array_items(arguments).unwrap_or_default() })
    }
    #[op]
    pub fn unbind(c: CallableArg, argcount: i64) -> Value {
        ops::new_callable(CallableObj::Unbound { inner: c.0, n: argcount.max(0) as usize })
    }
    #[op]
    pub fn is_null(c: CallableArg) -> bool {
        matches!(callable(&c.0), Some(CallableObj::Null) | None)
    }
    #[op]
    pub fn is_valid(rt: &mut GdCtx, c: CallableArg) -> bool {
        match callable(&c.0) {
            Some(CallableObj::Null) | None => false,
            Some(CallableObj::Method { obj, name }) => !ops::is_freed(obj) && crate::lang::method_of(rt, &obj.clone(), &name.clone()).is_ok(),
            _ => true,
        }
    }
    #[op]
    pub fn is_custom(c: CallableArg) -> bool {
        !matches!(callable(&c.0), Some(CallableObj::Method { .. }) | Some(CallableObj::Null))
    }
    #[op]
    pub fn is_standard(c: CallableArg) -> bool {
        matches!(callable(&c.0), Some(CallableObj::Method { .. }) | Some(CallableObj::Null))
    }
    #[op]
    pub fn get_object(c: CallableArg) -> Value {
        match callable(&c.0) {
            Some(CallableObj::Method { obj, .. }) => obj.clone(),
            Some(CallableObj::Lambda { this, .. }) => match this {
                Value::Object(_) => this.clone(),
                _ => Value::Nil,
            },
            Some(CallableObj::Native { this: Some(t), .. }) => t.clone(),
            Some(CallableObj::Bound { inner, .. }) | Some(CallableObj::Unbound { inner, .. }) => get_object(CallableArg(inner.clone())),
            _ => Value::Nil,
        }
    }
    #[op]
    pub fn get_method(c: CallableArg) -> Value {
        match callable(&c.0) {
            Some(CallableObj::Lambda { name, .. }) if name.is_empty() => Value::name("<anonymous lambda>"),
            Some(CallableObj::Method { name, .. }) | Some(CallableObj::Lambda { name, .. }) | Some(CallableObj::Native { name, .. }) => Value::name(name.as_str()),
            Some(CallableObj::Bound { inner, .. }) | Some(CallableObj::Unbound { inner, .. }) => get_method(CallableArg(inner.clone())),
            _ => Value::name(""),
        }
    }
    #[op]
    pub fn get_argument_count(rt: &mut GdCtx, c: CallableArg) -> i64 {
        arg_count(rt, &c.0)
    }
    #[op]
    pub fn get_bound_arguments(c: CallableArg) -> Value {
        let mut out = Vec::new();
        let mut cur = c.0;
        while let Some(CallableObj::Bound { inner, args }) = callable(&cur) {
            let mut a = args.clone();
            a.extend(out);
            out = a;
            cur = inner.clone();
        }
        ops::new_array(out, None)
    }
    #[op]
    pub fn get_bound_arguments_count(c: CallableArg) -> i64 {
        match callable(&c.0) {
            Some(CallableObj::Bound { inner, args }) => args.len() as i64 + get_bound_arguments_count(CallableArg(inner.clone())),
            Some(CallableObj::Unbound { inner, n }) => get_bound_arguments_count(CallableArg(inner.clone())) - *n as i64,
            _ => 0,
        }
    }
    #[op]
    pub fn get_unbound_arguments_count(c: CallableArg) -> i64 {
        match callable(&c.0) {
            Some(CallableObj::Unbound { inner, n }) => *n as i64 + get_unbound_arguments_count(CallableArg(inner.clone())),
            Some(CallableObj::Bound { inner, .. }) => get_unbound_arguments_count(CallableArg(inner.clone())),
            _ => 0,
        }
    }
    #[op]
    pub fn hash(c: CallableArg) -> i64 {
        (ops::key_hash(&c.0) & 0xffff_ffff) as i64
    }
}


#[lumen_bind::module(name = "Signal")]
pub mod signal_methods {
    use super::*;

    #[op]
    pub fn emit(rt: &mut GdCtx, s: &Value, #[varargs] args: &[Value]) -> R<()> {
        let Some((obj, name)) = signal_parts(s) else { return Ok(()) };
        crate::lang::emit_signal(rt, &obj, name.as_str(), args)
    }
    #[op]
    pub fn connect(rt: &mut GdCtx, s: &Value, callable: CallableArg, #[default(0)] flags: i64) -> R<i64> {
        let Some((obj, name)) = signal_parts(s) else { return Ok(1) };
        let Some(g) = instance(&obj) else {
            return Err(err("Attempt to connect to a signal of a null instance."));
        };
        // SAFETY: only inspected.
        let dup = unsafe { crate::class::instance_ref(g) }
            .is_some_and(|i| i.conns.iter().any(|c| c.signal.as_str() == name.as_str() && callable_eq(&c.callable, &callable.0)));
        if dup {
            let m = callable_methods::get_method(CallableArg(callable.0.clone()));
            let ms = ops::stringify(rt, &m);
            rt.engine_error(
                &format!("Signal '{}' is already connected to given callable '{}' in that object.", name.as_str(), ms),
                None,
            );
            return Ok(31);
        }
        crate::lang::connect(g, name.as_str(), callable.0, flags);
        Ok(0)
    }
    #[op]
    pub fn disconnect(rt: &mut GdCtx, s: &Value, callable: CallableArg) {
        let Some((obj, name)) = signal_parts(s) else { return };
        let Some(g) = instance(&obj) else { return };
        let mut found = false;
        if let ObjKind::Instance(i) = &mut g.borrow_mut().kind {
            if let Some(p) = i.conns.iter().position(|c| c.signal.as_str() == name.as_str() && callable_eq(&c.callable, &callable.0)) {
                i.conns.remove(p);
                found = true;
            }
        }
        if !found {
            let o = ops::stringify(rt, &obj);
            rt.engine_error(&format!("Attempt to disconnect a nonexistent connection from '{o}'. Signal: '{}'.", name.as_str()), None);
        }
    }
    #[op]
    pub fn is_connected(s: &Value, callable: CallableArg) -> bool {
        let Some((obj, name)) = signal_parts(s) else { return false };
        let Some(g) = instance(&obj) else { return false };
        // SAFETY: only inspected.
        unsafe { crate::class::instance_ref(g) }.is_some_and(|i| i.conns.iter().any(|c| c.signal.as_str() == name.as_str() && callable_eq(&c.callable, &callable.0)))
    }
    #[op]
    pub fn get_connections(s: &Value) -> Value {
        let Some((obj, name)) = signal_parts(s) else { return ops::new_array(Vec::new(), None) };
        let Some(g) = instance(&obj) else { return ops::new_array(Vec::new(), None) };
        // SAFETY: only inspected.
        let conns: Vec<(Value, i64)> = unsafe { crate::class::instance_ref(g) }
            .map(|i| i.conns.iter().filter(|c| c.signal.as_str() == name.as_str()).map(|c| (c.callable.clone(), c.flags)).collect())
            .unwrap_or_default();
        let items = conns
            .into_iter()
            .map(|(c, f)| {
                let d = ops::new_dict(None, None);
                let Value::Dict(dg) = &d else { unreachable!() };
                ops::dict_set(dg, Value::str("signal"), s.clone());
                ops::dict_set(dg, Value::str("callable"), c);
                ops::dict_set(dg, Value::str("flags"), Value::Int(f));
                d
            })
            .collect();
        ops::new_array(items, None)
    }
    #[op]
    pub fn get_name(s: &Value) -> Value {
        signal_parts(s).map_or_else(|| Value::name(""), |(_, n)| Value::name(n.as_str()))
    }
    #[op]
    pub fn get_object(s: &Value) -> Value {
        signal_parts(s).map(|(o, _)| o).unwrap_or_default()
    }
    #[op]
    pub fn is_null(s: &Value) -> bool {
        signal_parts(s).is_none_or(|(o, _)| o.is_nil())
    }
}

