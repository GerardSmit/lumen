//! `Reflect`.

use super::declared::Key;
use super::*;
use crate::embed_convert::{ArgCx, JsHost};
use crate::eval::KeyStr;
use crate::value::PropRef;
use lumen_bind::{FromArg, Passed, Slot};

/// The object that a function of `Reflect` is about.
pub(super) struct Target(Value);

impl Target {
    #[inline]
    fn object(&self) -> &Gc {
        self.0.as_obj().expect("a target is an object")
    }

    /// [`Interp::find_str`] of a `key` that is a text.
    #[inline]
    fn found<R>(&self, i: &Interp, key: &Key, read: impl FnOnce(PropRef<'_>) -> R) -> Option<Option<R>> {
        match &key.0 {
            KeyStr::Str(key) => i.find_str(self.object(), key, read),
            KeyStr::Owned(_) => None,
        }
    }

    /// What `receiver` is when it is not passed.
    #[inline]
    fn or_passed(&self, receiver: Passed<Value>) -> Value {
        receiver.0.unwrap_or_else(|| self.0.clone())
    }
}

impl<'a> FromArg<'a, JsHost> for Target {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        match v {
            Value::Obj(_) => Ok(Target(v.clone())),
            _ => Err(cx.interp().make_error("TypeError", format!("Reflect.{} called on non-object", cx.label()))),
        }
    }
}

/// The parent that an object is given.
pub(super) struct Parent(Value);

impl<'a> FromArg<'a, JsHost> for Parent {
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        match v {
            Value::Obj(_) | Value::Null => Ok(Parent(v.clone())),
            _ => Err(cx.interp().make_error("TypeError", "prototype must be an object or null")),
        }
    }
}

#[lumen_bind::module(name = "Reflect")]
pub(crate) mod ops {
    use super::*;

    #[op(atomic, hint(js(builtin)))]
    pub fn get(i: &mut Interp, target: Target, key: Key, receiver: Passed<Value>) -> Result<Value, Value> {
        if let Some(found) = target.found(i, &key, |p| p.value()) {
            return Ok(found.unwrap_or(Value::Undefined));
        }
        let receiver = target.or_passed(receiver);
        reflect_ordinary_get(i, &target.0, &key.0, &receiver)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn set(i: &mut Interp, target: Target, key: Key, value: Value, receiver: Passed<Value>) -> Result<bool, Value> {
        let receiver = target.or_passed(receiver);
        // [[Set]] of what a proxy stands for reports failure as `false`, never as the error of strict code.
        let strict = std::mem::replace(&mut i.strict, false);
        let done = reflect_ordinary_set(i, &target.0, &key.0, value, &receiver);
        i.strict = strict;
        done
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn has(i: &mut Interp, target: Target, key: Key) -> Result<bool, Value> {
        match target.found(i, &key, |_| ()) {
            Some(found) => Ok(found.is_some()),
            None => ab(i.js_has_property(&target.0, &key.0)),
        }
    }

    #[op(name = "getOwnPropertyDescriptor", atomic, hint(js(builtin)))]
    pub fn own_descriptor(i: &mut Interp, target: Target, key: Key) -> Result<Value, Value> {
        descriptor_of(i, target.object(), &key.0)
    }

    #[op(name = "deleteProperty", atomic, hint(js(builtin)))]
    pub fn delete(i: &mut Interp, target: Target, key: Key) -> Result<Value, Value> {
        delete_from(i, target.object(), &key.0)
    }

    #[op(name = "ownKeys", atomic, hint(js(builtin)))]
    pub fn own_keys(i: &mut Interp, target: Target) -> Result<Value, Value> {
        keys_of(i, target.object())
    }

    #[op(name = "getPrototypeOf", atomic, hint(js(builtin)))]
    pub fn parent(i: &mut Interp, target: Target) -> Result<Value, Value> {
        js_get_prototype_of(i, &target.0)
    }

    #[op(name = "setPrototypeOf", atomic, hint(js(builtin)))]
    pub fn set_parent(i: &mut Interp, target: Target, proto: Parent) -> Result<bool, Value> {
        js_set_prototype_of(i, &target.0, &proto.0)
    }

    #[op(name = "defineProperty", atomic, hint(js(builtin)))]
    pub fn define(i: &mut Interp, target: Target, key: Key, attributes: Value) -> Result<bool, Value> {
        if let Some((inner, handler)) = proxy_pair(i, &target.0) {
            return ab(proxy_define_property(i, &inner, &handler, &key.0, &attributes));
        }
        ab(define_own_property(i, target.object(), &key.0, &attributes))
    }

    #[op(name = "isExtensible", atomic, hint(js(builtin)))]
    pub fn is_extensible(i: &mut Interp, target: Target) -> Result<bool, Value> {
        js_is_extensible(i, &target.0)
    }

    #[op(name = "preventExtensions", atomic, hint(js(builtin)))]
    pub fn prevent_extensions(i: &mut Interp, target: Target) -> Result<bool, Value> {
        js_prevent_extensions(i, &target.0)
    }
}

pub(super) fn install_reflect(it: &mut Interp) {
    let r = it.new_object();
    it.install_builtins::<ops::Module>(&r);
    it.def_method(&r, "apply", 3, reflect_apply);
    it.def_method(&r, "construct", 2, |i, _t, a| {
        crate::bytecode::reflect::native_transparent(i);
        let target = arg(a, 0);
        if !is_constructor_value(&target) {
            return Err(i.make_error("TypeError", "Reflect.construct target is not a constructor"));
        }
        // The optional newTarget (3rd arg) must also be a constructor.
        if a.len() >= 3 && !is_constructor_value(&arg(a, 2)) {
            return Err(i.make_error(
                "TypeError",
                "Reflect.construct newTarget is not a constructor",
            ));
        }
        let args = create_list_from_array_like(i, &arg(a, 1))?;
        let new_target = if a.len() >= 3 {
            arg(a, 2)
        } else {
            target.clone()
        };
        ab(i.construct_nt(target, &args, new_target))
    });
    set_to_string_tag(it, &r, "Reflect");
    set_builtin(&it.global, "Reflect", Value::Obj(r));
}

pub(super) fn reflect_apply(i: &mut Interp, _this: Value, a: &[Value]) -> Result<Value, Value> {
    crate::bytecode::reflect::native_transparent(i);
    // IsCallable(target) is checked before the argument list is read.
    if !arg(a, 0).is_callable() {
        return Err(i.make_error("TypeError", "Reflect.apply target is not callable"));
    }
    let args = create_list_from_array_like(i, &arg(a, 2))?;
    ab(i.call(arg(a, 0), arg(a, 1), &args))
}

/// The descriptor of the own property `key` of `o`, or undefined.
fn descriptor_of(i: &mut Interp, o: &Gc, key: &str) -> Result<Value, Value> {
    ab(i.defer_trigger(o, Some(key)))?;
    i.materialize_lazy_globals(o, Some(key))?;
    if Interp::is_private_key(key) {
        return Ok(Value::Undefined); // private-name slot is not an own property
    }
    if let Some(descriptor) = window_proxy_get_own_property(i, &Value::Obj(o.clone()), key)? {
        return Ok(descriptor);
    }
    i.materialize(o);
    // A mapped arguments index reports the live parameter value.
    if let Some(v) = i.mapped_arg_value(Gc::as_ptr(o) as usize, key) {
        if let Some(mut p) = o.borrow_mut().props.get_mut(key) {
            p.set_value(v);
        }
    }
    // A TypedArray canonical numeric index reads from the buffer (out-of-range → undefined).
    if let Some(info) = ta_info(i, o) {
        if i.canonical_numeric_index(key).is_some() {
            return Ok(match i.ta_index_kind(&info, key) {
                TaIndex::Element(idx) => {
                    let val = i.ta_read(&info, idx);
                    descriptor_from_prop(i, Property::data(val, true, true, true))
                }
                _ => Value::Undefined,
            });
        }
    }
    // A proxy's [[GetOwnProperty]] goes through its getOwnPropertyDescriptor trap.
    if let Some((target, handler)) = proxy_pair(i, &Value::Obj(o.clone())) {
        return proxy_gopd_value(i, &target, &handler, key);
    }
    let ptr = Gc::as_ptr(o) as usize;
    if i.is_namespace(ptr) {
        if let Some(res) = i.namespace_own_property(ptr, key) {
            return Ok(descriptor_from_prop(i, ab(res)?));
        }
    }
    let prop = o.borrow().props.get(key).map(|p| p.clone());
    Ok(prop
        .map(|p| descriptor_from_prop(i, p))
        .unwrap_or(Value::Undefined))
}

fn delete_from(i: &mut Interp, o: &Gc, key: &str) -> Result<Value, Value> {
    if i.is_window_proxy(o) {
        return ab(i.delete_prop_with(Value::Obj(o.clone()), key, false));
    }
    ab(i.defer_trigger(o, Some(key)))?;
    if let Some((target, handler)) = proxy_pair(i, &Value::Obj(o.clone())) {
        return Ok(Value::Bool(ab(i.proxy_delete(target, handler, key))?));
    }
    i.materialize(o);
    // A TypedArray integer index can't be deleted; a canonical-numeric non-index reports true.
    if let Some(info) = ta_info(i, o) {
        match i.ta_index_kind(&info, key) {
            TaIndex::Element(_) => return Ok(Value::Bool(false)),
            TaIndex::Exotic => return Ok(Value::Bool(true)),
            TaIndex::Ordinary => {}
        }
    }
    let configurable = o.borrow().props.get(key).is_none_or(|p| p.configurable());
    if configurable {
        o.borrow_mut().props.remove(key);
    }
    Ok(Value::Bool(configurable))
}

/// The own keys of `o`, in a new array.
fn keys_of(i: &mut Interp, o: &Gc) -> Result<Value, Value> {
    ab(i.defer_trigger(o, None))?;
    if let Some(keys) = window_proxy_own_property_keys(i, &Value::Obj(o.clone()))? {
        return Ok(i.make_array(keys));
    }
    if let Some((target, handler)) = proxy_pair(i, &Value::Obj(o.clone())) {
        let keys = proxy_own_keys(i, &target, &handler)?;
        return Ok(i.make_array(keys));
    }
    i.materialize(o);
    // A TypedArray's integer indices come first (ascending), then string keys, then symbols.
    let mut out: Vec<Value> = if let Some(info) = ta_info(i, o) {
        (0..i.ta_len(&info).unwrap_or(0))
            .map(|k| Value::from_string(k.to_string()))
            .collect()
    } else {
        Vec::new()
    };
    // Spec [[OwnPropertyKeys]] order: array-index keys ascending, then string keys (insertion
    // order), then symbol keys (insertion order) — exactly what `ordered_keys` produces.
    let ordered = o.borrow().props.ordered_keys();
    for k in ordered {
        if Interp::is_sym_key(&k) {
            if let Some(s) = i.sym_from_key(&k) {
                out.push(s);
            }
        } else {
            out.push(Value::Str(crate::value::key_value(&k)));
        }
    }
    Ok(i.make_array(out))
}
