//! Weak collection brand checks and prototype methods.
//! The table owns its entries like that of a Map; the cycle collector treats them as ephemerons and
//! removes those whose key only weak collections still hold.

use super::lookup::{METHODS, WEAK_MAP_GET, WEAK_MAP_HAS, WEAK_SET_HAS};
use crate::builtins::collection_data::CollectionKind;
use crate::builtins::{ab, arg, can_be_held_weakly, set_to_string_tag};
use crate::interpreter::Interp;
use crate::value::{Gc, NativeFn, Object, Property, Value, set_builtin};

/// Require the exact weak collection slot; ordinary properties cannot supply it.
fn weak_brand<'a>(i: &Interp, this: &'a Value, want: CollectionKind) -> Result<&'a Gc, Value> {
    this.as_obj()
        .filter(|on| i.entries_of(on).is_some_and(|data| data.kind() == want))
        .ok_or_else(|| i.make_error("TypeError", "method called on incompatible receiver"))
}

fn weak_delete<const SET: bool>(
    i: &mut Interp,
    this: Value,
    args: &[Value],
) -> Result<Value, Value> {
    let kind = if SET {
        CollectionKind::WeakSet
    } else {
        CollectionKind::WeakMap
    };
    let on = weak_brand(i, &this, kind)?;
    let key = args.first().unwrap_or(&Value::Undefined);
    Ok(Value::Bool(i.entries_of_mut(on).is_some_and(|data| data.remove(key))))
}

pub(super) fn install_weak(it: &mut Interp, name: &'static str, is_set: bool, ctor_fn: NativeFn) {
    let proto = Object::new(Some(it.object_proto.clone()));
    it.extra_protos.insert(name, proto.clone());
    let adder: NativeFn = if is_set {
        |i, this, a| {
            let on = weak_brand(i, &this, CollectionKind::WeakSet)?;
            let key = arg(a, 0);
            if !can_be_held_weakly(i, &key) {
                return Err(i.make_error("TypeError", "Invalid value used in weak set"));
            }
            if let Some(e) = i.entries_of_mut(on) {
                e.insert(key.clone(), key);
            }
            Ok(this)
        }
    } else {
        |i, this, a| {
            let on = weak_brand(i, &this, CollectionKind::WeakMap)?;
            let (key, val) = (arg(a, 0), arg(a, 1));
            if !can_be_held_weakly(i, &key) {
                return Err(i.make_error("TypeError", "Invalid value used as weak map key"));
            }
            if let Some(e) = i.entries_of_mut(on) {
                e.insert(key, val);
            }
            Ok(this)
        }
    };
    it.def_method(
        &proto,
        if is_set { "add" } else { "set" },
        if is_set { 1 } else { 2 },
        adder,
    );
    if !is_set {
        it.def_method(&proto, "get", 1, METHODS[WEAK_MAP_GET as usize]);
        // Upsert proposal: getOrInsert(key, value) / getOrInsertComputed(key, callbackfn).
        it.def_method(&proto, "getOrInsert", 2, |i, this, a| {
            let on = weak_brand(i, &this, CollectionKind::WeakMap)?;
            let key = arg(a, 0);
            if !can_be_held_weakly(i, &key) {
                return Err(i.make_error("TypeError", "Invalid value used as weak map key"));
            }
            if let Some(v) = i.entries_of(on).and_then(|data| data.lookup(&key)) {
                return Ok(v.clone());
            }
            let value = arg(a, 1);
            if let Some(data) = i.entries_of_mut(on) {
            data.insert(key, value.clone());
        }
            Ok(value)
        });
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
    let delete: NativeFn = if is_set {
        weak_delete::<true>
    } else {
        weak_delete::<false>
    };
    it.def_method(&proto, "has", 1, has);
    it.def_method(&proto, "delete", 1, delete);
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
