//! Protocol-free iteration of pristine Arrays, Maps and Sets for `for…of`, array
//! destructuring, spread arguments/elements and `Array.from`.
//!
//! **Protectors.** [`array_ok`] / [`coll_ok`] prove that GetIterator on an object would run no
//! user code and produce exactly the intrinsic iterator: the object is an ordinary Array (Map,
//! Set) of this realm with no own `@@iterator`, `%Array.prototype%[@@iterator]` is the intrinsic
//! `values` (`entries` / `values` for Map / Set), and the iterator prototype's `next` is the
//! intrinsic one. The proof is memoized per realm on the prototypes' slots, keyed by the
//! prototype epoch (every structural change to a marked prototype bumps it — both prototypes
//! are marked when the proof is built); the two values are re-read from their slots on every
//! check (an ordinary assignment `Array.prototype[Symbol.iterator] = f` is not structural), and
//! a subclass instance, an own `@@iterator` (a different shape) or a swapped prototype fails
//! the per-object part.

use std::cell::{Cell, RefCell};

use crate::builtins::collection_data::CollectionKind;
use crate::interpreter::Interp;
use crate::value::{proto_epoch, Exotic, Gc, Value};

const TEXT_ITERATOR: &str = "%StringIteratorPrototype%";
const MAP_ITER_FN: &str = "%MapIteratorFnIntrinsic%";
const SET_ITER_FN: &str = "%SetIteratorFnIntrinsic%";
const MAP_NEXT_FN: &str = "%MapIteratorNextIntrinsic%";
const SET_NEXT_FN: &str = "%SetIteratorNextIntrinsic%";

/// One memoized protector proof: `proto[slot]` holds `iter_fn` and `ip[ip_slot]` holds `next`.
struct Proof {
    epoch: u32,
    /// The realm prototype the proof is for (`Array.prototype`, `Map.prototype`, …).
    proto: Gc,
    /// The iterator prototype (`%ArrayIteratorPrototype%`, …).
    ip: Gc,
    proto_slot: usize,
    ip_slot: usize,
    iter_fn: Gc,
    next: Gc,
    /// An instance shape verified to have no own `@@iterator`.
    shape: Cell<u32>,
}

impl Proof {
    #[inline]
    fn holds(&self, proto: &Gc, shape: u32) -> bool {
        self.epoch == proto_epoch()
            && Gc::ptr_eq(&self.proto, proto)
            && self.shape.get() == shape
            && holds_at(&self.proto, self.proto_slot, &self.iter_fn)
            && holds_at(&self.ip, self.ip_slot, &self.next)
    }
}

/// Per-interpreter protector memos (see the module docs).
#[derive(Default)]
pub(crate) struct IterProof {
    arr: RefCell<Option<Proof>>,
    /// Map, Set.
    coll: [RefCell<Option<Proof>>; 2],
    text: RefCell<Option<Proof>>,
}

impl IterProof {
    fn caches(&self) -> [&RefCell<Option<Proof>>; 4] {
        [&self.arr, &self.coll[0], &self.coll[1], &self.text]
    }

    pub(crate) fn count_intrinsic_edges(&self, visit: &mut dyn FnMut(&Gc)) {
        for cache in self.caches() {
            if let Ok(proof) = cache.try_borrow_mut() {
                if let Some(proof) = proof.as_ref() {
                    for object in [&proof.proto, &proof.ip, &proof.iter_fn, &proof.next] { visit(object); }
                }
            }
        }
    }

    pub(crate) fn anchors(&self, out: &mut Vec<usize>) {
        for cache in self.caches() {
            if let Ok(proof) = cache.try_borrow() {
                if let Some(proof) = proof.as_ref() { out.push(Gc::as_ptr(&proof.proto) as usize); }
            }
        }
    }

    pub(crate) fn trace_intrinsic_edges(&self, pointer: usize, visit: &mut dyn FnMut(&Gc)) {
        for cache in self.caches() {
            if let Ok(proof) = cache.try_borrow() {
                if let Some(proof) = proof.as_ref().filter(|proof| Gc::as_ptr(&proof.proto) as usize == pointer) {
                    for object in [&proof.proto, &proof.ip, &proof.iter_fn, &proof.next] { visit(object); }
                }
            }
        }
    }

    pub(crate) fn sweep_intrinsics(&self, garbage: &[Gc]) {
        for cache in self.caches() {
            if let Ok(mut proof) = cache.try_borrow_mut() {
                if proof.as_ref().is_some_and(|proof| garbage.iter().any(|object| Gc::ptr_eq(object, &proof.proto))) { *proof = None; }
            }
        }
    }
}

/// Whether `o` is a data property slot `slot` of `holder` holding exactly `f`.
#[inline]
fn holds_at(holder: &Gc, slot: usize, f: &Gc) -> bool {
    // SAFETY: a pure read; nothing below can borrow mutably.
    let Ok(b) = (unsafe { holder.try_borrow_unguarded() }) else {
        return false;
    };
    b.ic_plain.get() && b.props.entry_at(slot).is_some_and(|p| p.holds_obj(f))
}

/// The protector for Arrays: iterating `o` is exactly the intrinsic Array Iterator, with no
/// user code to find or create it (see the module docs).
#[inline]
pub(crate) fn array_ok(i: &Interp, o: &Gc) -> bool {
    // SAFETY: a pure read; nothing below can borrow mutably.
    let shape = {
        let Ok(b) = (unsafe { o.try_borrow_unguarded() }) else {
            return false;
        };
        if !matches!(b.exotic, Exotic::Array)
            || !b.ic_plain.get()
            || !matches!(&*b.proto, Some(p) if Gc::ptr_eq(p, &i.array_proto))
        {
            return false;
        }
        b.props.shape()
    };
    if let Some(p) = &*i.lang.iter_proof.arr.borrow() {
        if p.holds(&i.array_proto, shape) {
            return true;
        }
    }
    array_ok_slow(i, o, shape)
}

/// The shape of arrays [`array_ok`] is known to hold for with the realm's prototypes as they are,
/// and those two: neither has changed since for as long as the word it watches reads 1.
#[cfg(feature = "jit")]
pub(crate) fn array_proof(i: &Interp) -> Option<(u32, [Gc; 2])> {
    let proof = i.lang.iter_proof.arr.borrow();
    let p = proof.as_ref()?;
    let shape = p.shape.get();
    p.holds(&i.array_proto, shape).then(|| (shape, [p.proto.clone(), p.ip.clone()]))
}

/// The objects an Array Iterator would find a `return` on, when none has one.
#[cfg(feature = "jit")]
pub(crate) fn no_return_proof(i: &Interp) -> Option<Vec<Gc>> {
    if !i.array_iter_return_absent() {
        return None;
    }
    let mut chain = Vec::new();
    for key in ["%MapIteratorPrototype%", "%SetIteratorPrototype%"] {
        let p = i.extra_protos.get(key)?.clone();
        if !coll_return_absent(i, &p) {
            return None;
        }
        chain.push(p);
    }
    chain.push(i.extra_protos.get("%ArrayIteratorPrototype%")?.clone());
    loop {
        let next = chain.last()?.borrow().proto.clone();
        match next {
            Some(p) => chain.push(p),
            None => return Some(chain),
        }
    }
}

/// Whether the iterators with the prototype `ip`, whose own prototype is that of all built-in ones,
/// have no `return`.
fn coll_return_absent(i: &Interp, ip: &Gc) -> bool {
    let Ok(b) = ip.try_borrow() else { return false };
    let above = |p: &Gc| i.extra_protos.get("%IteratorPrototype%").is_some_and(|q| Gc::ptr_eq(p, q));
    b.ic_plain.get()
        && matches!(b.exotic, Exotic::None)
        && b.props.get("return").is_none()
        && b.proto.as_ref().is_some_and(above)
        && i.array_iter_return_absent()
}

/// Whether closing the iterator `o`, which has no property of its own that the program gave it, has nothing to call.
pub(crate) fn iterator_closes_free(i: &Interp, o: &Gc) -> bool {
    o.try_borrow().is_ok_and(|b| b.proto.as_ref().is_some_and(|ip| coll_return_absent(i, ip)))
}

/// Whether leaving a loop at the position `at` in `over` early has nothing to call.
pub(crate) fn closes_free(i: &Interp, over: &Value, at: f64) -> bool {
    if at >= 0.0 {
        let text = matches!(over, Value::Str(_));
        let absent = |i: &Interp| i.extra_protos.get(TEXT_ITERATOR).is_some_and(|ip| coll_return_absent(i, ip));
        return if text { absent(i) } else { i.array_iter_return_absent() };
    }
    let kind = over.as_obj().and_then(|o| i.entries_of(o)).map(|data| data.kind());
    let key = if kind == Some(CollectionKind::Set) { "%SetIteratorPrototype%" } else { "%MapIteratorPrototype%" };
    i.extra_protos.get(key).is_some_and(|ip| coll_return_absent(i, ip))
}

/// How many elements a loop over `o` finds as it is now, when that runs no code but the loop's own, also
/// where it is left early.
#[cfg(feature = "compiler")]
pub(crate) fn plain_count(i: &Interp, o: &Gc) -> Option<u64> {
    if array_ok(i, o) {
        let len = o.try_borrow().ok()?.props.length_property()?.num_value()?;
        return i.array_iter_return_absent().then_some(len as u64);
    }
    let kind = coll_ok(i, o)?;
    let key = if kind == CollectionKind::Set { "%SetIteratorPrototype%" } else { "%MapIteratorPrototype%" };
    if !coll_return_absent(i, i.extra_protos.get(key)?) {
        return None;
    }
    Some(i.entries_of(o)?.len() as u64)
}

#[cold]
fn array_ok_slow(i: &Interp, o: &Gc, shape: u32) -> bool {
    if !i.pristine_array_iteration(o) {
        return false;
    }
    // Proven for this array; memoize the prototype half and this shape.
    let (Some(key), Some(aip), Some(next)) = (
        iter_key(i),
        i.extra_protos.get("%ArrayIteratorPrototype%").cloned(),
        i.array_iter_next_intrinsic(),
    ) else {
        return true;
    };
    let ap = i.array_proto.clone();
    let values = match ap.borrow().props.get(&key).map(|p| p.value()) {
        Some(Value::Obj(f)) => f,
        _ => return true,
    };
    remember(
        &i.lang.iter_proof.arr,
        ap,
        aip,
        &key,
        "next",
        values,
        next,
        shape,
    );
    true
}

fn iter_key(i: &Interp) -> Option<crate::lstr::LStr> {
    i.iterator_sym.as_ref().map(|s| Interp::sym_key(s))
}

/// Mark both prototypes (so structural changes bump the epoch), then record the proof.
fn remember(
    cell: &RefCell<Option<Proof>>,
    proto: Gc,
    ip: Gc,
    key: &str,
    ip_key: &str,
    iter_fn: Gc,
    next: Gc,
    shape: u32,
) {
    proto.borrow().props.mark_proto();
    ip.borrow().props.mark_proto();
    let epoch = proto_epoch();
    if epoch == u32::MAX {
        return;
    }
    let (Some(proto_slot), Some(ip_slot)) = (
        proto.borrow().props.slot_of(key),
        ip.borrow().props.slot_of(ip_key),
    ) else {
        return;
    };
    let p = Proof {
        epoch,
        proto,
        ip,
        proto_slot,
        ip_slot,
        iter_fn,
        next,
        shape: Cell::new(shape),
    };
    if !(p.holds(&p.proto.clone(), shape)) {
        return;
    }
    *cell.borrow_mut() = Some(p);
}

/// The protector for primitive texts.
#[inline]
pub(crate) fn text_ok(i: &Interp) -> bool {
    i.lang.iter_proof.text.borrow().as_ref().is_some_and(|p| p.holds(&i.string_proto, 0)) || text_ok_slow(i)
}

#[cold]
fn text_ok_slow(i: &Interp) -> bool {
    let (Some(key), Some(ip)) = (iter_key(i), i.extra_protos.get(TEXT_ITERATOR)) else { return false };
    let function = |of: &Gc, key: &str| of.borrow().props.get(key).filter(|p| !p.accessor()).and_then(|p| p.value().as_obj().cloned());
    let (Some(make), Some(next)) = (function(&i.string_proto, &key), function(ip, "next")) else { return false };
    if !crate::builtins::steps_texts(&make, &next) {
        return false;
    }
    remember(&i.lang.iter_proof.text, i.string_proto.clone(), ip.clone(), &key, "next", make, next, 0);
    true
}

/// The protector for Maps (`set == false`) and Sets: `o` is a genuine Map/Set of this realm on
/// the intrinsic prototype, whose `@@iterator` and iterator `next` are the intrinsic ones.
pub(crate) fn coll_ok(i: &Interp, o: &Gc) -> Option<CollectionKind> {
    let kind = i.entries_of(o)?.kind();
    let (idx, proto_key) = match kind {
        CollectionKind::Map => (0, "Map"),
        CollectionKind::Set => (1, "Set"),
        _ => return None,
    };
    // SAFETY: a pure read; nothing below can borrow mutably.
    let (shape, proto) = {
        let b = unsafe { o.try_borrow_unguarded() }.ok()?;
        if !matches!(b.exotic, Exotic::None) || !b.ic_plain.get() {
            return None;
        }
        (b.props.shape(), b.proto.clone()?)
    };
    if let Some(p) = &*i.lang.iter_proof.coll[idx].borrow() {
        if Gc::ptr_eq(&p.proto, &proto) && p.holds(&proto, shape) {
            return Some(kind);
        }
    }
    coll_ok_slow(i, o, idx, proto_key, &proto, shape).then_some(kind)
}

#[cold]
fn coll_ok_slow(i: &Interp, o: &Gc, idx: usize, proto_key: &str, proto: &Gc, shape: u32) -> bool {
    let (ip_key, fn_key, next_key) = if idx == 0 {
        ("%MapIteratorPrototype%", MAP_ITER_FN, MAP_NEXT_FN)
    } else {
        ("%SetIteratorPrototype%", SET_ITER_FN, SET_NEXT_FN)
    };
    let (Some(realm_proto), Some(ip), Some(iter_fn), Some(next), Some(key)) = (
        i.extra_protos.get(proto_key),
        i.extra_protos.get(ip_key),
        i.extra_protos.get(fn_key),
        i.extra_protos.get(next_key),
        iter_key(i),
    ) else {
        return false;
    };
    if !Gc::ptr_eq(realm_proto, proto) {
        return false;
    }
    // No own `@@iterator` on the instance, and the intrinsic data properties in place.
    let plain = |g: &Gc| {
        let b = g.borrow();
        b.ic_plain.get() && matches!(b.exotic, Exotic::None)
    };
    if !plain(proto) || !plain(ip) || o.borrow().props.get(&key).is_some() {
        return false;
    }
    let data_is = |g: &Gc, k: &str, f: &Gc| {
        matches!(g.borrow().props.get(k), Some(p) if !p.accessor()
            && matches!(p.value(), Value::Obj(v) if Gc::ptr_eq(&v, f)))
    };
    if !data_is(proto, &key, iter_fn) || !data_is(ip, "next", next) {
        return false;
    }
    remember(
        &i.lang.iter_proof.coll[idx],
        proto.clone(),
        ip.clone(),
        &key,
        "next",
        iter_fn.clone(),
        next.clone(),
        shape,
    );
    true
}

/// Realm setup: remember a Map/Set `@@iterator` function (`set`) and iterator `next`.
pub(crate) fn remember_collection_intrinsics(i: &mut Interp, set: bool, iter_fn: &Value) {
    if let Value::Obj(f) = iter_fn {
        i.extra_protos
            .insert(if set { SET_ITER_FN } else { MAP_ITER_FN }, f.clone());
    }
}

/// Realm setup: remember the `next` of `%MapIteratorPrototype%` / `%SetIteratorPrototype%`.
pub(crate) fn remember_collection_next(i: &mut Interp, set: bool, proto: &Gc) {
    if let Some(Value::Obj(f)) = proto.borrow().props.get("next").map(|p| p.value()) {
        i.extra_protos
            .insert(if set { SET_NEXT_FN } else { MAP_NEXT_FN }, f);
    }
}

fn disabled() -> bool {
    thread_local! {
        static OFF: bool = std::env::var_os("LUMEN_NO_ITER_FAST").is_some();
    }
    OFF.with(|o| *o)
}

/// The values iterating the pristine Array `v` yields (see [`array_ok`]), read without any
/// user code: `None` when `v` fails the protector or an element can't be read natively (an
/// accessor, or a hole under indexed prototype properties).
pub(crate) fn array_values(i: &Interp, v: &Value) -> Option<Vec<Value>> {
    if let Some((o, len)) = pristine_len(i, v) {
        // SAFETY: a pure read.
        let b = unsafe { o.try_borrow_unguarded() }.ok()?;
        let mut out = Vec::with_capacity(len as usize);
        if b.props.copy_dense_run(0, len, &mut out) == len {
            return Some(out);
        }
    }
    let mut out = Vec::new();
    array_elems(i, v, |x| out.push(x)).then_some(out)
}

/// A pristine Array (see [`array_ok`]) and its `length`.
#[inline]
fn pristine_len<'a>(i: &Interp, v: &'a Value) -> Option<(&'a Gc, u32)> {
    if disabled() {
        return None;
    }
    let Value::Obj(o) = v else {
        return None;
    };
    if !array_ok(i, o) {
        return None;
    }
    // SAFETY: a pure read.
    let b = unsafe { o.try_borrow_unguarded() }.ok()?;
    match b.props.length_property() {
        Some(p) if !p.accessor() => match p.value() {
            Value::Num(n) if (0.0..=67_108_864.0).contains(&n) => Some((o, n as u32)),
            _ => None,
        },
        _ => None,
    }
}

/// [`array_elems`] for a pristine Array of at most `max` packed plain data elements (no holes,
/// no accessors); `false` = nothing was pushed.
#[cfg(feature = "embed")]
#[inline]
pub(crate) fn array_packed(i: &Interp, v: &Value, max: usize, mut push: impl FnMut(Value)) -> bool {
    let Some((o, len)) = pristine_len(i, v) else {
        return false;
    };
    if len as usize > max {
        return false;
    }
    // SAFETY: a pure read.
    let Ok(b) = (unsafe { o.try_borrow_unguarded() }) else {
        return false;
    };
    match b
        .props
        .packed_elements()
        .and_then(|e| e.get(..len as usize))
    {
        Some(run) if !run.iter().any(|p| p.is_hole()) => {
            for p in run {
                push(p.unpack());
            }
            true
        }
        _ => false,
    }
}

/// [`array_values`] into `push`: all-or-nothing (`false` = nothing was pushed).
pub(crate) fn array_elems(i: &Interp, v: &Value, mut push: impl FnMut(Value)) -> bool {
    let Some((o, len)) = pristine_len(i, v) else {
        return false;
    };
    // SAFETY: a pure read; `array_append_unshadowed` only takes shared borrows.
    let Ok(b) = (unsafe { o.try_borrow_unguarded() }) else {
        return false;
    };
    let run = b.props.packed_elements().and_then(|all| all.get(..len as usize));
    if let Some(run) = run.filter(|run| !run.iter().any(|p| p.is_hole())) {
        run.iter().for_each(|p| push(p.unpack()));
        return true;
    }
    // Pass 1: every element readable without user code.
    let mut holes = false;
    for k in 0..len {
        match b.props.get_index(k) {
            Some(p) if !p.accessor() => {}
            Some(_) => return false,
            None => match b.props.get(&k.to_string()) {
                Some(p) if !p.accessor() => {}
                Some(_) => return false,
                None => holes = true,
            },
        }
    }
    if holes && !i.array_append_unshadowed(o) {
        return false;
    }
    for k in 0..len {
        push(match b.props.get_index(k) {
            Some(p) => p.value(),
            None => b
                .props
                .get(&k.to_string())
                .map_or(Value::Undefined, |p| p.value()),
        });
    }
    true
}

/// The values iterating a pristine Map (its `[key, value]` entries) or Set yields, read from
/// the backing list without user code (see [`coll_ok`]).
pub(crate) fn coll_values(i: &Interp, v: &Value) -> Option<Vec<Value>> {
    if disabled() {
        return None;
    }
    let Value::Obj(o) = v else {
        return None;
    };
    let kind = coll_ok(i, o)?;
    let data = i.entries_of(o)?;
    let mut out = Vec::with_capacity(data.len());
    for (k, v) in data.iter() {
        out.push(match kind {
            CollectionKind::Map => i.make_array(vec![k.unpack(), v.unpack()]),
            _ => v.unpack(),
        });
    }
    Some(out)
}

/// The elements iterating a typed array yields, when that runs no code.
pub(crate) fn view_values(i: &Interp, v: &Value) -> Option<Vec<Value>> {
    let Value::Obj(o) = v else { return None };
    let info = i.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
    if disabled() || !i.plain_list_iteration(o) {
        return None;
    }
    i.ta_values(info)
}

/// A new array of the elements iterating the array `v` yields, when that runs no code and none is a hole.
pub(crate) fn copied(i: &Interp, v: &Value) -> Option<Value> {
    let Value::Obj(o) = v else { return None };
    if disabled() || !array_ok(i, o) {
        return None;
    }
    let b = o.try_borrow().ok()?;
    let n = b.props.elements_without_holes()?.len();
    if !matches!(b.props.length_property()?.value(), Value::Num(len) if len == n as f64) {
        return None;
    }
    crate::value::Object::slice_packed(&b, 0, n, i.array_proto.clone()).map(Value::Obj)
}

/// [`array_values`], [`coll_values`] or [`view_values`].
pub(crate) fn values(i: &Interp, v: &Value) -> Option<Vec<Value>> {
    array_values(i, v).or_else(|| coll_values(i, v)).or_else(|| view_values(i, v))
}
