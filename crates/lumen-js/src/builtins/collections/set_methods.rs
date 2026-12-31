//! Set algebra and set-like protocol helpers.
//!
//! A plain Set as the argument is walked over its entries, without script code. Every other set-like
//! object is asked and stepped through the protocol.

use super::lookup::{METHODS, SET_HAS};
use super::strong::{set_size, set_values};
use super::{canonicalize_map_key, coll_live_len};
use crate::builtins::collection_data::{CollectionData, CollectionKind};
use crate::builtins::{ab, coll_of};
use crate::embed_convert::{ArgCx, JsHost};
use crate::interpreter::Interp;
use crate::value::{Callable, Gc, NativeFn, Object, Value};
use lumen_bind::{FromArg, Slot, This};

/// The values of a set's entries, in their order.
fn values(set: &CollectionData) -> impl Iterator<Item = Value> + '_ {
    set.iter().map(|(k, _)| k.unpack())
}

/// The entries of a receiver, which is a Set.
fn entries<'i>(i: &'i Interp, on: &Gc) -> &'i CollectionData {
    i.entries_of(on).expect("a set has entries")
}

/// A set of `values`.
fn set_of(values: impl Iterator<Item = Value>) -> CollectionData {
    let mut set = CollectionData::new(CollectionKind::Set);
    for v in values {
        add(&mut set, v);
    }
    set
}

/// Add `v` to a set, once (SameValueZero), as +0 when it is -0.
fn add(set: &mut CollectionData, v: Value) {
    let v = canonicalize_map_key(v);
    set.insert(v.clone(), v);
}

/// A fresh Set of `values`.
fn new_set(i: &mut Interp, values: CollectionData) -> Value {
    let obj = Object::new(i.extra_protos.get("Set").cloned());
    i.give_entries(&obj, values.into());
    Value::Obj(obj)
}
/// The entries of `other` when it is a Set whose `size`, `has`, `keys` and iteration are those of the
/// language, so that asking and stepping it runs no script code and changes nothing.
fn usual_set<'i>(i: &'i Interp, other: &Value) -> Option<&'i CollectionData> {
    let o = other.as_obj()?;
    if crate::bytecode::iter_fast::coll_ok(i, o) != Some(CollectionKind::Set) {
        return None;
    }
    if ["size", "has", "keys"].iter().any(|key| o.borrow().props.get(key).is_some()) {
        return None;
    }
    let is = |v: Option<&Value>, native: NativeFn| {
        v.and_then(Value::as_obj).is_some_and(|f| matches!(f.borrow().call, Callable::Native(f) if f as usize == native as usize))
    };
    {
        let proto = i.extra_protos.get("Set")?.borrow();
        let data = |key: &str, native: NativeFn| {
            proto.props.get(key).is_some_and(|p| !p.accessor() && is(Some(&p.value()), native))
        };
        let size = proto.props.get("size").is_some_and(|p| p.accessor() && is(p.getter(), set_size));
        if !size || !data("has", METHODS[SET_HAS as usize]) || !data("keys", set_values) {
            return None;
        }
    }
    // An early exit closes the iterator, which runs a `return` if one is inherited.
    let mut above = i.extra_protos.get("%SetIteratorPrototype%").cloned();
    while let Some(p) = above {
        let b = p.borrow();
        if !b.ic_plain.get() || b.props.get("return").is_some() {
            return None;
        }
        above = b.proto.clone();
    }
    i.entries_of(o)
}

/// A direct call runs no script code, so it gives up before it asks or steps a set-like object.
fn needs_script(i: &mut Interp) -> Result<(), Value> {
    if i.wants_script() {
        return ab(Err(i.too_deep()));
    }
    Ok(())
}

/// GetSetRecord: a set-like `other` exposes a numeric `size`, and callable `has` and `keys`.
fn set_record(i: &mut Interp, other: &Value) -> Result<(Value, Value, f64), Value> {
    if !matches!(other, Value::Obj(_)) {
        return Err(i.make_error("TypeError", "argument is not an object"));
    }
    // GetSetRecord: size → ToNumber (NaN throws TypeError), ToIntegerOrInfinity (negative throws
    // RangeError); then `has` and `keys` must be callable.
    let size_v = ab(i.get_member(other, "size"))?;
    let size = ab(i.to_number(&size_v))?;
    if size.is_nan() {
        return Err(i.make_error("TypeError", "set-like size is NaN"));
    }
    let int_size = if size.is_infinite() {
        size
    } else {
        size.trunc()
    };
    if int_size < 0.0 {
        return Err(i.make_error("RangeError", "set-like size is negative"));
    }
    let has = ab(i.get_member(other, "has"))?;
    if !has.is_callable() {
        return Err(i.make_error("TypeError", "set-like has is not callable"));
    }
    let keys = ab(i.get_member(other, "keys"))?;
    if !keys.is_callable() {
        return Err(i.make_error("TypeError", "set-like keys is not callable"));
    }
    Ok((has, keys, int_size))
}
fn set_like_has(i: &mut Interp, has: &Value, other: &Value, v: &Value) -> Result<bool, Value> {
    let r = ab(i.call(has.clone(), other.clone(), std::slice::from_ref(v)))?;
    Ok(i.to_boolean(&r))
}
/// Open a set-like's keys iterator record: `(iterator, nextMethod)`.
fn set_like_open(i: &mut Interp, keys: &Value, other: &Value) -> Result<(Value, Value), Value> {
    let iter = ab(i.call(keys.clone(), other.clone(), &[]))?;
    if !matches!(iter, Value::Obj(_)) {
        return Err(i.make_error("TypeError", "set-like keys did not return an object"));
    }
    let next = ab(i.get_member(&iter, "next"))?;
    if !next.is_callable() {
        return Err(i.make_error("TypeError", "set-like keys iterator has no next method"));
    }
    Ok((iter, next))
}

/// Step a set-like keys iterator: `Some(value)` or `None` when done. `-0` is canonicalized to `+0`.
fn set_like_next(i: &mut Interp, iter: &Value, next: &Value) -> Result<Option<Value>, Value> {
    let r = ab(i.call(next.clone(), iter.clone(), &[]))?;
    if !matches!(r, Value::Obj(_)) {
        return Err(i.make_error("TypeError", "iterator result is not an object"));
    }
    let done = ab(i.get_member(&r, "done"))?;
    if i.to_boolean(&done) {
        Ok(None)
    } else {
        Ok(Some(canonicalize_map_key(ab(i.get_member(&r, "value"))?)))
    }
}

/// The next value of a receiver at or after `cursor`. The walk sees what script code does to the set.
fn next_value(i: &Interp, on: &Gc, cursor: &mut u64) -> Option<Value> {
    i.entries_of(on)?.next(cursor).map(|(k, _)| k.unpack())
}

/// SetDataHas against the LIVE backing data (skipping tombstones) — set-like callbacks may have
/// mutated the receiver since any snapshot was taken.
fn set_data_has(i: &Interp, on: &Gc, v: &Value) -> bool {
    i.entries_of(on).is_some_and(|entries| entries.contains(v))
}

/// A Set as a receiver.
struct SetThis(Gc);

impl<'a> FromArg<'a, JsHost> for SetThis {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        coll_of(cx.interp(), v, Some("Set")).map(|on| SetThis(on.clone()))
    }
}

#[lumen_bind::module(name = "Set")]
mod methods {
    use super::*;

    #[op(atomic, hint(js(builtin)))]
    pub fn union(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<Value, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            let out = set_of(values(entries(i, on)).chain(values(theirs)));
            return Ok(new_set(i, out));
        }
        needs_script(i)?;
        // GetSetRecord and GetKeysIterator, which may change this Set, come before [[SetData]] is copied.
        let (_has, keys, _size) = set_record(i, &other)?;
        let (iter, next) = set_like_open(i, &keys, &other)?;
        let mut out = set_of(values(entries(i, on)));
        while let Some(k) = set_like_next(i, &iter, &next)? {
            add(&mut out, k);
        }
        Ok(new_set(i, out))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn intersection(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<Value, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            // The result has the order of the smaller set, of this one if they are equal.
            let ours = entries(i, on);
            let (walked, probed) = if ours.len() <= theirs.len() { (ours, theirs) } else { (theirs, ours) };
            let out = set_of(values(walked).filter(|v| probed.contains(v)));
            return Ok(new_set(i, out));
        }
        needs_script(i)?;
        let (has, keys, other_size) = set_record(i, &other)?;
        let mut out = CollectionData::new(CollectionKind::Set);
        if (coll_live_len(i, on) as f64) <= other_size {
            let mut cursor = 0u64;
            while let Some(k) = next_value(i, on, &mut cursor) {
                if set_like_has(i, &has, &other, &k)? {
                    add(&mut out, k);
                }
            }
        } else {
            let (iter, next) = set_like_open(i, &keys, &other)?;
            while let Some(k) = set_like_next(i, &iter, &next)? {
                if set_data_has(i, on, &k) {
                    add(&mut out, k);
                }
            }
        }
        Ok(new_set(i, out))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn difference(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<Value, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            let out = set_of(values(entries(i, on)).filter(|v| !theirs.contains(v)));
            return Ok(new_set(i, out));
        }
        needs_script(i)?;
        let (has, keys, other_size) = set_record(i, &other)?;
        let mut out = set_of(values(entries(i, on)));
        if (out.len() as f64) <= other_size {
            // Iterate the copy, dropping elements the other's `has` reports.
            let copied: Vec<Value> = values(&out).collect();
            for v in copied {
                if set_like_has(i, &has, &other, &v)? {
                    out.remove(&v);
                }
            }
        } else {
            let (iter, next) = set_like_open(i, &keys, &other)?;
            while let Some(k) = set_like_next(i, &iter, &next)? {
                out.remove(&k);
            }
        }
        Ok(new_set(i, out))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn symmetric_difference(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<Value, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            let ours = entries(i, on);
            let mut out = set_of(values(ours));
            for k in values(theirs) {
                if ours.contains(&k) {
                    out.remove(&k);
                } else {
                    add(&mut out, k);
                }
            }
            return Ok(new_set(i, out));
        }
        needs_script(i)?;
        let (_has, keys, _size) = set_record(i, &other)?;
        // GetKeysIterator precedes the [[SetData]] copy. For each key of `other`: present in the
        // LIVE receiver → remove it from the result (in both); absent → append if not already in
        // the result (only in other).
        let (iter, next) = set_like_open(i, &keys, &other)?;
        let mut out = set_of(values(entries(i, on)));
        while let Some(k) = set_like_next(i, &iter, &next)? {
            if set_data_has(i, on, &k) {
                out.remove(&k);
            } else {
                add(&mut out, k);
            }
        }
        Ok(new_set(i, out))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn is_subset_of(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<bool, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            let ours = entries(i, on);
            return Ok(ours.len() <= theirs.len() && values(ours).all(|v| theirs.contains(&v)));
        }
        needs_script(i)?;
        let (has, _keys, other_size) = set_record(i, &other)?;
        if (coll_live_len(i, on) as f64) > other_size {
            return Ok(false);
        }
        let mut cursor = 0u64;
        while let Some(k) = next_value(i, on, &mut cursor) {
            if !set_like_has(i, &has, &other, &k)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn is_superset_of(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<bool, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            let ours = entries(i, on);
            return Ok(ours.len() >= theirs.len() && values(theirs).all(|v| ours.contains(&v)));
        }
        needs_script(i)?;
        let (_has, keys, other_size) = set_record(i, &other)?;
        if (coll_live_len(i, on) as f64) < other_size {
            return Ok(false);
        }
        // The other's keys are iterated lazily against the LIVE receiver data (the iterator may add
        // entries), closing the iterator if a missing key exits early.
        let (iter, next) = set_like_open(i, &keys, &other)?;
        while let Some(k) = set_like_next(i, &iter, &next)? {
            if !set_data_has(i, on, &k) {
                ab(i.iterator_close_normal(&iter))?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn is_disjoint_from(i: &mut Interp, this: This<SetThis>, other: Value) -> Result<bool, Value> {
        let on = &this.0.0;
        if let Some(theirs) = usual_set(i, &other) {
            let ours = entries(i, on);
            let (walked, probed) = if ours.len() <= theirs.len() { (ours, theirs) } else { (theirs, ours) };
            return Ok(!values(walked).any(|v| probed.contains(&v)));
        }
        needs_script(i)?;
        let (has, keys, other_size) = set_record(i, &other)?;
        if (coll_live_len(i, on) as f64) <= other_size {
            let mut cursor = 0u64;
            while let Some(k) = next_value(i, on, &mut cursor) {
                if set_like_has(i, &has, &other, &k)? {
                    return Ok(false);
                }
            }
        } else {
            let (iter, next) = set_like_open(i, &keys, &other)?;
            while let Some(k) = set_like_next(i, &iter, &next)? {
                if set_data_has(i, on, &k) {
                    ab(i.iterator_close_normal(&iter))?;
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

pub(super) fn install_set_methods(it: &mut Interp) {
    let sp = it.extra_protos.get("Set").cloned().unwrap();
    it.install_builtins::<methods::Module>(&sp);
}
