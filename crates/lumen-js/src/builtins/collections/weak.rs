//! Weak collection brand checks and prototype methods.
//! The table owns its entries like that of a Map; the cycle collector treats them as ephemerons and
//! removes those whose key only weak collections still hold.

use super::lookup::{METHODS, WEAK_MAP_GET, WEAK_MAP_HAS, WEAK_SET_HAS};
use crate::builtins::collection_data::CollectionKind;
use crate::builtins::{ab, arg, can_be_held_weakly, set_to_string_tag};
use crate::embed_convert::{ArgCx, JsHost};
use crate::interpreter::Interp;
use crate::value::{Gc, NativeFn, Object, Property, Value, set_builtin};
use lumen_bind::{FromArg, Slot, This};

/// Require the exact weak collection slot; ordinary properties cannot supply it.
fn weak_brand<'a>(i: &Interp, this: &'a Value, want: CollectionKind) -> Result<&'a Gc, Value> {
    this.as_obj()
        .filter(|on| i.entries_of(on).is_some_and(|data| data.kind() == want))
        .ok_or_else(|| i.make_error("TypeError", "method called on incompatible receiver"))
}

/// A WeakSet (`SET`) or a WeakMap as a receiver.
struct WeakThis<const SET: bool>(Gc);

impl<'a, const SET: bool> FromArg<'a, JsHost> for WeakThis<SET> {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        let kind = if SET { CollectionKind::WeakSet } else { CollectionKind::WeakMap };
        weak_brand(cx.interp(), v, kind).map(|on| WeakThis(on.clone()))
    }
}

fn check_key(i: &Interp, key: &Value, message: &str) -> Result<(), Value> {
    if can_be_held_weakly(i, key) {
        Ok(())
    } else {
        Err(i.make_error("TypeError", message))
    }
}

fn store(i: &mut Interp, on: &Gc, key: Value, value: Value) {
    if let Some(data) = i.entries_of_mut(on) {
        data.insert(key, value);
    }
}

fn remove(i: &mut Interp, on: &Gc, key: &Value) -> bool {
    i.entries_of_mut(on).is_some_and(|data| data.remove(key))
}

#[lumen_bind::module(name = "WeakMap")]
mod weak_map {
    use super::*;

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn set(i: &mut Interp, this: This<WeakThis<false>>, key: Value, value: Value) -> Result<Value, Value> {
        check_key(i, &key, "Invalid value used as weak map key")?;
        store(i, &this.0.0, key, value);
        Ok(Value::Obj(this.0.0))
    }

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn get_or_insert(i: &mut Interp, this: This<WeakThis<false>>, key: Value, value: Value) -> Result<Value, Value> {
        check_key(i, &key, "Invalid value used as weak map key")?;
        if let Some(found) = i.entries_of(&this.0.0).and_then(|data| data.lookup(&key)) {
            return Ok(found);
        }
        store(i, &this.0.0, key, value.clone());
        Ok(value)
    }

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn delete(i: &mut Interp, this: This<WeakThis<false>>, key: Value) -> bool {
        remove(i, &this.0.0, &key)
    }
}

#[lumen_bind::module(name = "WeakSet")]
mod weak_set {
    use super::*;

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn add(i: &mut Interp, this: This<WeakThis<true>>, value: Value) -> Result<Value, Value> {
        check_key(i, &value, "Invalid value used in weak set")?;
        store(i, &this.0.0, value.clone(), value);
        Ok(Value::Obj(this.0.0))
    }

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn delete(i: &mut Interp, this: This<WeakThis<true>>, value: Value) -> bool {
        remove(i, &this.0.0, &value)
    }
}

pub(super) fn install_weak(it: &mut Interp, name: &'static str, is_set: bool, ctor_fn: NativeFn) {
    let proto = Object::new(Some(it.object_proto.clone()));
    it.extra_protos.insert(name, proto.clone());
    if is_set {
        it.install_builtins::<weak_set::Module>(&proto);
    } else {
        it.install_builtins::<weak_map::Module>(&proto);
    }
    if !is_set {
        it.def_method(&proto, "get", 1, METHODS[WEAK_MAP_GET as usize]);
        it.def_method(&proto, "getOrInsertComputed", 2, |i, this, a| {
            let on = weak_brand(i, &this, CollectionKind::WeakMap)?;
            let key = arg(a, 0);
            if !can_be_held_weakly(i, &key) {
                return Err(i.make_error("TypeError", "Invalid value used as weak map key"));
            }
            let cb = arg(a, 1);
            if !cb.is_callable() {
                return Err(i.make_error("TypeError", "callback is not callable"));
            }
            if let Some(v) = i.entries_of(on).and_then(|data| data.lookup(&key)) {
                return Ok(v.clone());
            }
            let value = ab(i.call(cb, Value::Undefined, std::slice::from_ref(&key)))?;
            // The callback may have inserted the key; the computed value overwrites that mutation.
            if let Some(data) = i.entries_of_mut(on) {
            data.insert(key, value.clone());
        }
            Ok(value)
        });
    }
    let has = METHODS[if is_set { WEAK_SET_HAS } else { WEAK_MAP_HAS } as usize];
    it.def_method(&proto, "has", 1, has);
    let ctor = it.make_native(name, 0, ctor_fn);
    ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(proto.clone()), false, false, false),
    );
    proto
        .borrow_mut()
        .props
        .insert("constructor", Property::builtin(Value::Obj(ctor.clone())));
    set_to_string_tag(it, &proto, name);
    set_builtin(&it.global, name, Value::Obj(ctor));
}
