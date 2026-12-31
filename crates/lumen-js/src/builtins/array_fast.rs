//! Dense-array fast paths for the `Array.prototype` methods.
//!
//! Every helper here performs exactly ONE spec step — HasProperty+Get, Get, Set(…, true),
//! DeletePropertyOrThrow, Set(O, "length", n, true) — and takes its fast route only when a guard
//! proves, at that very moment, that the step reduces to a plain slot operation with no
//! observable side effects (own plain data element on an ordinary object: no getter, no proxy
//! trap, no typed-array / arguments / module-namespace semantics). Otherwise the generic step
//! runs. Because the guard is re-evaluated per step, callbacks that mutate the receiver mid-walk
//! (adding accessors, punching holes, freezing, …) are handled exactly: the next step simply
//! takes the generic route.
//!
//! Result arrays (map/filter/slice/splice/concat/flat/Array.from) are accumulated in a `Vec`
//! while the result is provably unobservable — ArraySpeciesCreate took the default route, so
//! the fresh array is not reachable from JS until returned — and materialized in one go.

use super::*;
#[cfg(feature = "compiler")]
use crate::bytecode::walk::Walk;
use crate::bytecode::PreparedCall;
use crate::value::PackedValue;
use lumen_bind::{Passed, This};

/// The receiver's elements live in `props` with ordinary semantics.
#[inline(always)]
fn plain_elems(b: &Object) -> bool {
    b.is_plain(Kinds::PLAIN)
}

/// Own plain data element `k` of an ordinary object, read by index (no key string, no chain
/// walk). `None` = not provably such an element: the caller runs the generic step.
#[inline]
pub(super) fn own_elem(o: &Gc, k: u64) -> Option<Value> {
    let n = u32::try_from(k).ok()?;
    let b = o.borrow();
    if !plain_elems(&b) {
        // A split view's elements are own plain data elements sliced out of its source.
        if b.exotic == Exotic::SplitView {
            if let Callable::SplitView(v) = &b.call {
                return v.get(n as usize);
            }
        }
        return None;
    }
    let p = b.props.get_index(n)?;
    if p.accessor() { None } else { Some(p.value()) }
}

/// Scan the packed plain elements `from..to` of `o` under one borrow for the first `hit` (the last
/// with `from_end`): `Some(found)` when it was found, or the whole range read, natively (no holes or
/// accessors, which need the generic per-index steps), `None` to fall back. Reading them runs no user code.
fn dense_find(
    o: &Gc,
    from: u64,
    to: u64,
    from_end: bool,
    mut hit: impl FnMut(&Value) -> bool,
) -> Option<Option<u64>> {
    let (from, to) = (usize::try_from(from).ok()?, usize::try_from(to).ok()?);
    let b = o.borrow();
    if !plain_elems(&b) {
        return None;
    }
    let run = b.props.packed_elements()?.get(from..to)?;
    for step in 0..run.len() {
        let k = if from_end { run.len() - 1 - step } else { step };
        if run[k].is_hole() {
            return None;
        }
        if hit(&run[k].unpack()) {
            return Some(Some((from + k) as u64));
        }
    }
    Some(None)
}

/// The elements `from..to` of `o` when all are own plain data elements in packed storage (which are
/// writable): a whole operation may then read, and overwrite, them under one borrow.
#[inline]
fn packed_run(b: &Object, from: u64, to: u64) -> Option<&[PackedValue]> {
    if !plain_elems(b) {
        return None;
    }
    let (from, to) = (usize::try_from(from).ok()?, usize::try_from(to).ok()?);
    b.props.packed_elements()?.get(from..to).filter(|run| !run.iter().any(|p| p.is_hole()))
}

/// Element `k` of a [`packed_run`] from 0 on.
#[inline]
fn packed_at(b: &Object, k: u32) -> Value {
    b.props.packed_elements().map_or(Value::Undefined, |all| all[k as usize].unpack())
}

/// HasProperty(O, k) and, when present, Get(O, k).
#[inline]
pub(super) fn has_get(
    i: &mut Interp,
    o: &Gc,
    ov: &Value,
    k: u64,
) -> Result<Option<Value>, Value> {
    if let Some(v) = own_elem(o, k) {
        return Ok(Some(v));
    }
    ab(i.poll_native(k as usize))?;
    if let Some(found) = u32::try_from(k).ok().and_then(|n| i.plain_index(o, n)) {
        return Ok(found);
    }
    let key = k.to_string();
    if !ab(i.js_has_property(ov, &key))? {
        return Ok(None);
    }
    Ok(Some(ab(i.get_member(ov, &key))?))
}

/// Get(O, k).
#[inline]
pub(super) fn get_elem(i: &mut Interp, o: &Gc, ov: &Value, k: u64) -> Result<Value, Value> {
    if let Some(v) = own_elem(o, k) {
        return Ok(v);
    }
    ab(i.poll_native(k as usize))?;
    if let Some(found) = u32::try_from(k).ok().and_then(|n| i.plain_index(o, n)) {
        return Ok(found.unwrap_or_default());
    }
    ab(i.get_member(ov, &k.to_string()))
}

/// Get(O, k) for each `k` in `range`, onto `to`.
pub(super) fn get_elems(i: &mut Interp, o: &Gc, ov: &Value, range: std::ops::Range<u64>, to: &mut Vec<Value>) -> Result<(), Value> {
    let copied = {
        let b = o.borrow();
        match (u32::try_from(range.start), u32::try_from(range.end)) {
            (Ok(from), Ok(end)) if plain_elems(&b) => b.props.copy_dense_run(from, end, to),
            _ => 0,
        }
    };
    for k in range.start + u64::from(copied)..range.end {
        to.push(get_elem(i, o, ov, k)?);
    }
    Ok(())
}

/// Set(O, k, v, true). The fast route overwrites an existing own writable data element — the
/// OrdinarySet outcome whatever the prototype chain holds — or, as an indexed store does, fills
/// a hole of an ordinary Array whose prototypes hold no elements.
#[inline]
pub(super) fn set_elem(
    i: &mut Interp,
    o: &Gc,
    ov: &Value,
    k: u64,
    v: Value,
) -> Result<(), Value> {
    let v = match u32::try_from(k) {
        Ok(n) => {
            let (v, plain) = {
                let mut b = o.borrow_mut();
                if plain_elems(&b) {
                    match b.props.set_index_value(n, v) {
                        Ok(()) => return Ok(()),
                        Err(back) => (back, true),
                    }
                } else {
                    (v, false)
                }
            };
            if plain {
                match i.fast_set_elem(o, n as f64, v) {
                    Ok(()) => return Ok(()),
                    Err(v) => v,
                }
            } else {
                v
            }
        }
        Err(_) => v,
    };
    ab(i.poll_native(k as usize))?;
    set_throw(i, ov, &k.to_string(), v)
}

/// DeletePropertyOrThrow(O, k). The fast route pops a configurable tail element of an ordinary
/// Array (which is exactly what [[Delete]] does to it; `length` is untouched).
#[inline]
pub(super) fn delete_elem(i: &mut Interp, o: &Gc, ov: &Value, k: u64) -> Result<(), Value> {
    if let Ok(n) = u32::try_from(k) {
        let popped = {
            let mut b = o.borrow_mut();
            if b.ic_plain.get() && matches!(b.exotic, Exotic::Array) {
                b.props.pop_last_element(n)
            } else {
                None
            }
        };
        if popped.is_some() {
            return Ok(());
        }
    }
    ab(i.poll_native(k as usize))?;
    delete_or_throw(i, ov, &k.to_string())
}

/// LengthOfArrayLike(O) (ToLength of `length`). An ordinary Array's own `length` is always a
/// valid uint32 data property, so no coercion can be observed.
#[inline]
pub(super) fn len_of(i: &mut Interp, o: &Gc) -> Result<u64, Value> {
    {
        let b = o.borrow();
        // (A split view's `length` is the same kind of own data property.)
        if (b.ic_plain.get() && matches!(b.exotic, Exotic::Array)) || b.exotic == Exotic::SplitView
        {
            if let Some(p) = b.props.length_property() {
                if !p.accessor() {
                    if let Value::Num(n) = p.value() {
                        return Ok(n as u64);
                    }
                }
            }
        }
    }
    ab(i.to_length(o))
}

/// [`len_of`] bounded by the engine's materialization cap (as `Interp::checked_array_len`).
#[inline]
pub(super) fn checked_len_of(i: &mut Interp, o: &Gc) -> Result<usize, Value> {
    let len = len_of(i, o)?;
    if len > MAX_ARRAY_OP_LEN as u64 {
        return Err(i.make_error("RangeError", "array length exceeds engine limit"));
    }
    Ok(len as usize)
}

/// Set(O, "length", n, true). The fast route covers an ordinary Array with a writable `length`
/// when no element at or past `n` exists (growing, or shrinking over an already-emptied tail):
/// ArraySetLength then deletes nothing and just stores the value.
pub(super) fn set_len(i: &mut Interp, o: &Gc, ov: &Value, n: f64) -> Result<(), Value> {
    if n.fract() == 0.0 && (0.0..=4294967295.0).contains(&n) {
        let mut b = o.borrow_mut();
        if b.ic_plain.get() && matches!(b.exotic, Exotic::Array) {
            let cur = match b.props.length_property() {
                Some(p) if !p.accessor() && p.writable() => match p.value() {
                    Value::Num(c) => Some(c),
                    _ => None,
                },
                _ => None,
            };
            if let Some(cur) = cur {
                let tail_empty = n >= cur
                    || (cur - n <= 8.0
                        && (n as u64..cur as u64).all(|k| b.props.get(&k.to_string()).is_none()));
                if tail_empty {
                    if let Some(slot) = b.props.slot_of("length") {
                        if let Some(mut p) = b.props.entry_at_mut(slot) {
                            p.set_value(Value::Num(n));
                            return Ok(());
                        }
                    }
                }
            }
        }
    }
    set_throw(i, ov, "length", Value::Num(n))
}

/// Whether `ctor` is an unmodified realm `Array` constructor whose `@@species` is still the
/// intrinsic getter (so `Get(C, @@species)` returns `C` with no observable effect).
fn species_is_default_array(i: &Interp, ctor: &Gc) -> bool {
    let array_ctor = match i.global.borrow().props.get("Array").map(|p| p.value()) {
        Some(Value::Obj(ac)) => ac,
        _ => return false,
    };
    if !Gc::ptr_eq(&array_ctor, ctor) {
        return false;
    }
    let Some(key) = well_known_key(i, "species") else {
        return false;
    };
    let b = ctor.borrow();
    if !b.ic_plain.get() {
        return false;
    }
    let Some(p) = b.props.get(&key) else {
        return false;
    };
    if !p.accessor() {
        return false;
    }
    let Some(Value::Obj(g)) = p.getter() else {
        return false;
    };
    let gb = g.borrow();
    matches!(gb.call, Callable::Native(f) if f as usize == nf_species_getter as NativeFn as usize)
}

/// Fast proof that ArraySpeciesCreate of `o` makes an ordinary Array without running any user code:
/// an ordinary Array with no own `constructor`, whose prototype is the realm's Array.prototype
/// holding the unmodified Array constructor as a data property.
pub(crate) fn makes_arrays(i: &Interp, o: &Gc) -> bool {
    #[cfg(feature = "jit")]
    if super::quick::is_usual_array(i, o) {
        return true;
    }
    finds_arrays(i, o)
}

/// [`makes_arrays`] by looking at every object that says so.
pub(super) fn finds_arrays(i: &Interp, o: &Gc) -> bool {
    {
        let b = o.borrow();
        // (A split view's property map holds only `length`.)
        let array = b.ic_plain.get() && matches!(b.exotic, Exotic::Array) || b.exotic == Exotic::SplitView;
        if !array || !b.proto.as_ref().is_some_and(|p| Gc::ptr_eq(p, &i.array_proto)) || b.props.get("constructor").is_some() {
            return false;
        }
    }
    let c = match i.array_proto.borrow().props.get("constructor") {
        Some(p) if !p.accessor() => p.value(),
        _ => return false,
    };
    matches!(&c, Value::Obj(c) if species_is_default_array(i, c))
}

/// ArraySpeciesCreate(original, len), except that the default outcome (a fresh ordinary Array,
/// unreachable from JS until the caller returns it) is reported as `None` so the caller can
/// accumulate elements natively. `Some(a)` is the (possibly species-constructed) result the
/// caller must fill with the generic CreateDataPropertyOrThrow steps.
pub(super) fn species(
    i: &mut Interp,
    original: &Value,
    len: u64,
) -> Result<Option<Value>, Value> {
    if matches!(original, Value::Obj(o) if makes_arrays(i, o)) {
        if len > 4294967295 {
            return Err(i.make_error("RangeError", "Invalid array length"));
        }
        return Ok(None);
    }
    let (v, default) = array_species_create_ex(i, original, len)?;
    Ok(if default { None } else { Some(v) })
}

/// A result array under construction (see the module docs).
pub(super) struct Out {
    fast: Vec<Value>,
    /// The materialized result (species-constructed, or after a hole forced the sparse form).
    slow: Option<Value>,
    /// The length ArraySpeciesCreate gave the result.
    init_len: u64,
}

impl Out {
    /// For a [`species`] outcome.
    pub(super) fn new(custom: Option<Value>, init_len: u64) -> Out {
        Out {
            fast: Vec::with_capacity(init_len.min(4096) as usize),
            slow: custom,
            init_len,
        }
    }

    /// CreateDataPropertyOrThrow(A, k, v).
    #[inline]
    pub(super) fn put(&mut self, i: &mut Interp, k: u64, v: Value) -> Result<(), Value> {
        if self.slow.is_none() && k == self.fast.len() as u64 {
            ab(i.check_grow(&self.fast))?;
            crate::value::push_value(&mut self.fast, v);
            return Ok(());
        }
        if self.slow.is_none() {
            // A gap: materialize the array built so far, then continue generically.
            let r = make_sparse_array(i, self.init_len)?;
            for (j, x) in std::mem::take(&mut self.fast).into_iter().enumerate() {
                cdp_or_throw(i, &r, &j.to_string(), x)?;
            }
            self.slow = Some(r);
        }
        let r = self.slow.clone().unwrap();
        cdp_or_throw(i, &r, &k.to_string(), v)
    }

    /// Bulk CreateDataPropertyOrThrow(A, k.., source[from..end]) for the leading run of the
    /// source's own plain data elements (see `Props::copy_dense_run`), while the result is
    /// still the unobservable fast vector and `k` its frontier. Returns how many elements were
    /// copied; the caller continues per index from there.
    #[inline]
    pub(super) fn put_run(&mut self, k: u64, o: &Gc, from: u64, end: u64) -> u64 {
        if self.slow.is_some() || k != self.fast.len() as u64 {
            return 0;
        }
        let (Ok(from), Ok(end)) = (u32::try_from(from), u32::try_from(end)) else {
            return 0;
        };
        let b = o.borrow();
        if !plain_elems(&b) {
            return 0;
        }
        b.props.copy_dense_run(from, end, &mut self.fast) as u64
    }

    /// Append the elements of `list` from `k` on, if it is an ordinary array without holes, and give
    /// how many it has.
    #[inline]
    fn put_list(&mut self, k: u64, list: &Value) -> Option<u64> {
        if self.slow.is_some() || k != self.fast.len() as u64 {
            return None;
        }
        put_list(&mut self.fast, list).map(|n| n as u64)
    }

    /// The finished array; `explicit_len` is a trailing Set(A, "length", n, true).
    pub(super) fn finish(
        self,
        i: &mut Interp,
        explicit_len: Option<u64>,
    ) -> Result<Value, Value> {
        match self.slow {
            Some(r) => {
                if let Some(n) = explicit_len {
                    set_length_throw(i, &r, n as f64)?;
                }
                Ok(r)
            }
            None => {
                let count = self.fast.len() as u64;
                let n = explicit_len.unwrap_or(self.init_len.max(count));
                let arr = i.make_array(self.fast);
                if n != count {
                    set_length_throw(i, &arr, n as f64)?;
                }
                Ok(arr)
            }
        }
    }
}

/// Append the elements of `list` to `to`, if it is an ordinary array without holes, and give how many
/// it has.
#[inline]
fn put_list(to: &mut Vec<Value>, list: &Value) -> Option<usize> {
    let Value::Obj(o) = list else { return None };
    let b = o.borrow();
    if !b.ic_plain.get() || !matches!(b.exotic, Exotic::Array) {
        return None;
    }
    let p = b.props.length_property().filter(|p| !p.accessor())?;
    let Value::Num(n) = p.value() else { return None };
    let (n, had) = (n as u32, to.len());
    if n > 0 && b.props.copy_dense_run(0, n, to) != n {
        to.truncate(had);
        return None;
    }
    Some(n as usize)
}

fn callback(i: &mut Interp, args: &[Value], what: &str) -> Result<(Value, Value), Value> {
    let cb = arg(args, 0);
    if !cb.is_callable() {
        return Err(i.make_error("TypeError", format!("{what} callback is not callable")));
    }
    Ok((cb, arg(args, 1)))
}

pub(super) fn array_for_each(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    let (cb, cb_this) = callback(i, args, "Array.prototype.forEach")?;
    let ov = Value::Obj(o.clone());
    let mut f = PreparedCall::new(i, cb, cb_this);
    for k in 0..len {
        #[cfg(feature = "compiler")]
        if f.walks(i, Walk::ForEach, Some(&o), len - k) {
            return f.walk(i, &ov, k, len, Value::Undefined, Value::Undefined);
        }
        if let Some(v) = has_get(i, &o, &ov, k)? {
            f.call3(i, v, Value::Num(k as f64), &ov)?;
        }
    }
    f.finish(i);
    Ok(Value::Undefined)
}


pub(super) fn array_map(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    let (cb, cb_this) = callback(i, args, "Array.prototype.map")?;
    let ov = Value::Obj(o.clone());
    let custom = species(i, &this, len)?;
    let mut out = Out::new(custom, len);
    let mut f = PreparedCall::new(i, cb, cb_this);
    let mut k = 0;
    while k < len {
        #[cfg(feature = "compiler")]
        if out.slow.is_none() && f.walks(i, Walk::Map, Some(&o), len - k) {
            // The length may be far more than the elements there are.
            out.slow = Some(i.make_array_with_room(std::mem::take(&mut out.fast), len.min(1 << 16) as usize));
            return f.walk(i, &ov, k, len, out.slow.take().unwrap_or_default(), Value::Undefined);
        }
        if let Some(v) = has_get(i, &o, &ov, k)? {
            let mapped = f.call3(i, v, Value::Num(k as f64), &ov)?;
            out.put(i, k, mapped)?;
        }
        k += 1;
    }
    f.finish(i);
    out.finish(i, None)
}

pub(super) fn array_filter(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    let (cb, cb_this) = callback(i, args, "Array.prototype.filter")?;
    let ov = Value::Obj(o.clone());
    let custom = species(i, &this, 0)?;
    if custom.is_none() {
        if let Some(snap) = crate::split_view::view_of(&o) {
            return filter_view(i, &o, snap, len, cb, cb_this);
        }
    }
    let mut out = Out::new(custom, 0);
    let mut to = 0u64;
    let mut f = PreparedCall::new(i, cb, cb_this);
    let mut k = 0;
    while k < len {
        #[cfg(feature = "compiler")]
        if out.slow.is_none() && f.walks(i, Walk::Filter, Some(&o), len - k) {
            let kept = i.make_array(std::mem::take(&mut out.fast));
            return f.walk(i, &ov, k, len, kept, Value::Num(to as f64));
        }
        if let Some(v) = has_get(i, &o, &ov, k)? {
            let keep = f.call3(i, v.clone(), Value::Num(k as f64), &ov)?;
            if i.to_boolean(&keep) {
                out.put(i, to, v)?;
                to += 1;
            }
        }
        k += 1;
    }
    f.finish(i);
    out.finish(i, None)
}

/// `filter` over a split view with the default species: the kept pieces become a view of the
/// same source (one offset pair each). If the callback materializes the receiver, the rest of
/// the walk is the generic one and the result an ordinary Array.
fn filter_view(
    i: &mut Interp,
    o: &Gc,
    snap: std::rc::Rc<crate::split_view::SplitView>,
    len: u64,
    cb: Value,
    cb_this: Value,
) -> Result<Value, Value> {
    let ov = Value::Obj(o.clone());
    let mut kept: Vec<u32> = Vec::new();
    let mut eager: Option<Vec<Value>> = None;
    let mut f = PreparedCall::new(i, cb, cb_this);
    for k in 0..len {
        let lazy = eager.is_none() && crate::split_view::is_same_view(o, &snap);
        let v = if lazy {
            Value::Str(snap.piece(k as usize))
        } else {
            match has_get(i, o, &ov, k)? {
                Some(v) => v,
                None => continue,
            }
        };
        let keep = f.call3(i, v.clone(), Value::Num(k as f64), &ov)?;
        if i.to_boolean(&keep) {
            if lazy {
                kept.push(k as u32);
            } else {
                eager
                    .get_or_insert_with(|| {
                        kept.iter()
                            .map(|&j| Value::Str(snap.piece(j as usize)))
                            .collect()
                    })
                    .push(v);
            }
        } else if !lazy && eager.is_none() {
            eager = Some(
                kept.iter()
                    .map(|&j| Value::Str(snap.piece(j as usize)))
                    .collect(),
            );
        }
    }
    f.finish(i);
    Ok(match eager {
        Some(vals) => i.make_array(vals),
        None if !kept.is_empty() && kept.len() >= crate::split_view::min_pieces() => {
            crate::split_view::make_view(&i.array_proto, snap.subset(&kept))
        }
        None => i.make_array(
            kept.iter()
                .map(|&j| Value::Str(snap.piece(j as usize)))
                .collect(),
        ),
    })
}

pub(super) fn array_reduce(
    i: &mut Interp,
    this: Value,
    args: &[Value],
    right: bool,
) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    let cb = arg(args, 0);
    if !cb.is_callable() {
        let name = if right { "reduceRight" } else { "reduce" };
        return Err(i.make_error(
            "TypeError",
            format!("Array.prototype.{name} callback is not callable"),
        ));
    }
    let ov = Value::Obj(o.clone());
    // Visit order as indices; `step` walks it in the method's direction.
    let at = |s: u64| if right { len - 1 - s } else { s };
    let mut s = 0u64;
    let mut acc = if args.len() >= 2 {
        arg(args, 1)
    } else {
        // Seed with the first present element in visit order (holes are skipped).
        loop {
            if s >= len {
                return Err(
                    i.make_error("TypeError", "Reduce of empty array with no initial value")
                );
            }
            let k = at(s);
            s += 1;
            if let Some(v) = has_get(i, &o, &ov, k)? {
                break v;
            }
        }
    };
    let mut f = PreparedCall::new(i, cb, Value::Undefined);
    while s < len {
        #[cfg(feature = "compiler")]
        if f.walks(i, if right { Walk::ReduceRight } else { Walk::Reduce }, Some(&o), len - s) {
            return f.walk(i, &ov, s, len, acc, Value::Undefined);
        }
        let k = at(s);
        s += 1;
        if let Some(v) = has_get(i, &o, &ov, k)? {
            acc = f.reduce(i, acc, v, k, &ov)?;
        }
    }
    f.finish(i);
    Ok(acc)
}

pub(super) fn array_find_impl(
    i: &mut Interp,
    this: Value,
    args: &[Value],
    want_value: bool,
    from_last: bool,
) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let ov = Value::Obj(o.clone());
    let len = len_of(i, &o)?;
    let cb = arg(args, 0);
    if !cb.is_callable() {
        return Err(i.make_error("TypeError", "predicate is not callable"));
    }
    let cb_this = arg(args, 1);
    let mut f = PreparedCall::new(i, cb, cb_this);
    #[cfg(feature = "compiler")]
    let walk = match (want_value, from_last) {
        (true, false) => Walk::Find,
        (false, false) => Walk::FindIndex,
        (true, true) => Walk::FindLast,
        (false, true) => Walk::FindLastIndex,
    };
    for step in 0..len {
        #[cfg(feature = "compiler")]
        if f.walks(i, walk, Some(&o), len - step) {
            return f.walk(i, &ov, step, len, Value::Undefined, Value::Undefined);
        }
        let k = if from_last { len - 1 - step } else { step };
        let v = get_elem(i, &o, &ov, k)?;
        let r = f.call3(i, v.clone(), Value::Num(k as f64), &ov)?;
        if i.to_boolean(&r) {
            f.finish(i);
            return Ok(if want_value { v } else { Value::Num(k as f64) });
        }
    }
    f.finish(i);
    Ok(if want_value {
        Value::Undefined
    } else {
        Value::Num(-1.0)
    })
}

pub(super) fn array_some_every_impl(
    i: &mut Interp,
    this: Value,
    args: &[Value],
    every: bool,
) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    let cb = arg(args, 0);
    if !cb.is_callable() {
        return Err(i.make_error("TypeError", "predicate is not callable"));
    }
    let cb_this = arg(args, 1);
    let ov = Value::Obj(o.clone());
    let mut f = PreparedCall::new(i, cb, cb_this);
    for k in 0..len {
        #[cfg(feature = "compiler")]
        if f.walks(i, if every { Walk::Every } else { Walk::Some }, Some(&o), len - k) {
            return f.walk(i, &ov, k, len, Value::Undefined, Value::Undefined);
        }
        let Some(v) = has_get(i, &o, &ov, k)? else {
            continue;
        };
        let r = f.call3(i, v, Value::Num(k as f64), &ov)?;
        let b = i.to_boolean(&r);
        if every != b {
            f.finish(i);
            return Ok(Value::Bool(b));
        }
    }
    f.finish(i);
    Ok(Value::Bool(every))
}

/// Strict equality with no side effects (no coercion exists for `===`).
#[inline]
fn strict_eq(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Num(x), Value::Num(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => {
            crate::lstr::LStr::ptr_eq(x, y) || x.as_str() == y.as_str()
        }
        (Value::Obj(x), Value::Obj(y)) => Gc::ptr_eq(x, y),
        (Value::Undefined, Value::Undefined) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        _ => false,
    }
}

pub(super) fn array_index_of(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    if len == 0 {
        // The length check precedes the fromIndex coercion.
        return Ok(Value::Num(-1.0));
    }
    let target = arg(args, 0);
    let from = match arg(args, 1) {
        Value::Undefined => 0u64,
        v => {
            let n = ab(i.to_number(&v))?;
            if n == f64::INFINITY {
                return Ok(Value::Num(-1.0));
            }
            let n = if n.is_nan() { 0.0 } else { n.trunc() };
            if n >= 0.0 {
                n.min(len as f64) as u64
            } else {
                (len as f64 + n).max(0.0) as u64
            }
        }
    };
    if let Some(result) = crate::embed_convert::indexed_index_of(i, &Value::Obj(o.clone()), &target, from, len)? {
        return Ok(result);
    }
    let simple = matches!(
        target,
        Value::Num(_)
            | Value::Str(_)
            | Value::Obj(_)
            | Value::Undefined
            | Value::Null
            | Value::Bool(_)
    );
    if simple {
        if let Some(r) = dense_find(&o, from, len, false, |v| strict_eq(v, &target)) {
            return Ok(Value::Num(r.map_or(-1.0, |k| k as f64)));
        }
    }
    let ov = Value::Obj(o.clone());
    for k in from..len {
        let v = match own_elem(&o, k) {
            Some(v) => v,
            None => match has_get(i, &o, &ov, k)? {
                Some(v) => v,
                None => continue, // indexOf skips holes
            },
        };
        if if simple {
            strict_eq(&v, &target)
        } else {
            i.strict_equals(&v, &target)
        } {
            return Ok(Value::Num(k as f64));
        }
    }
    Ok(Value::Num(-1.0))
}

pub(super) fn array_includes(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)? as i64;
    if len == 0 {
        // The length check precedes the fromIndex coercion.
        return Ok(Value::Bool(false));
    }
    let target = arg(args, 0);
    let mut k = match arg(args, 1) {
        Value::Undefined => 0i64,
        v => {
            let n = ab(i.to_number(&v))?;
            if n == f64::INFINITY {
                return Ok(Value::Bool(false));
            }
            if n == f64::NEG_INFINITY || n.is_nan() {
                0
            } else if n >= 0.0 {
                n.trunc().min(len as f64) as i64
            } else {
                (len + n.trunc() as i64).max(0)
            }
        }
    };
    if let Some(r) = dense_find(&o, k as u64, len as u64, false, |v| {
        same_value_zero(v, &target)
    }) {
        return Ok(Value::Bool(r.is_some()));
    }
    let ov = Value::Obj(o.clone());
    while k < len {
        let v = get_elem(i, &o, &ov, k as u64)?;
        if same_value_zero(&v, &target) {
            return Ok(Value::Bool(true));
        }
        k += 1;
    }
    Ok(Value::Bool(false))
}

/// Append ToString(v) of a join element (undefined/null contribute nothing).
fn push_join_part(i: &mut Interp, out: &mut String, v: &Value) -> Result<(), Value> {
    match v {
        Value::Undefined | Value::Null => {}
        Value::Str(s) => out.push_str(s),
        Value::Num(n) => i.push_number(out, *n),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        other => out.push_str(&ab(i.to_string(other))?),
    }
    Ok(())
}

thread_local! {
    /// Objects whose `join`/`toLocaleString` is in progress; a revisit yields "" (as V8/SpiderMonkey
    /// do) instead of recursing forever on cyclic arrays.
    static JOIN_STACK: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Runs `f` unless `o` is already being joined, in which case the result is the empty string.
pub(super) fn with_join_guard(
    o: &Gc,
    f: impl FnOnce() -> Result<Value, Value>,
) -> Result<Value, Value> {
    let id = Gc::as_ptr(o) as usize;
    if JOIN_STACK.with(|s| s.borrow().contains(&id)) {
        return Ok(Value::from_string(String::new()));
    }
    JOIN_STACK.with(|s| s.borrow_mut().push(id));
    let r = f();
    JOIN_STACK.with(|s| s.borrow_mut().pop());
    r
}

pub(super) fn array_join(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    with_join_guard(&o.clone(), || array_join_inner(i, o, args))
}

fn array_join_inner(i: &mut Interp, o: Gc, args: &[Value]) -> Result<Value, Value> {
    let ov = Value::Obj(o.clone());
    let len = checked_len_of(i, &o)?;
    let sep = match arg(args, 0) {
        Value::Undefined => crate::lstr::LStr::from(","),
        v => ab(i.to_string(&v))?,
    };
    let mut out = String::new();
    for k in 0..len {
        if k > 0 {
            out.push_str(&sep);
        }
        let v = get_elem(i, &o, &ov, k as u64)?;
        push_join_part(i, &mut out, &v)?;
        if out.len() > MAX_STR_LEN {
            return Err(i.make_error("RangeError", "Invalid string length"));
        }
    }
    if !out.is_ascii() {
        if let Some(fixed) = crate::jstr::canonicalize(&out) {
            out = fixed;
        }
    }
    Ok(Value::from_string(out))
}

pub(super) fn array_slice(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    // The total length may be near 2^53 for an array-like; only the copied span (end-start) is
    // bounded by the engine's materialization cap.
    let len = len_of(i, &o)? as i64;
    let start = norm_index(ab(i.to_number(&arg(args, 0)))?, len);
    let end = match arg(args, 1) {
        Value::Undefined => len,
        v => norm_index(ab(i.to_number(&v))?, len),
    };
    let count = (end - start).max(0) as u64;
    let custom = species(i, &this, count)?;
    // A split view's slice is a view of the same source (the offsets of the sliced run).
    if custom.is_none() && count > 0 && count >= crate::split_view::min_pieces() as u64 {
        if let Some(v) = crate::split_view::view_of(&o) {
            return Ok(crate::split_view::make_view(
                &i.array_proto,
                v.slice(start as usize, end as usize),
            ));
        }
    }
    // Even a short packed run can go straight into the result's own slots. An
    // array-like may have indices wider than the target's pointers.
    if custom.is_none() && count > 0 && crate::interpreter::compact_arrays() {
        let (plain, from, to) = (plain_elems(&o.borrow()), usize::try_from(start), usize::try_from(end));
        let copy = match (from, to) {
            (Ok(from), Ok(to)) if plain => {
                Object::lending(&o, to - from).and_then(|b| Object::slice_packed(&b, from, to, i.array_proto.clone()))
            }
            _ => None,
        };
        if let Some(a) = copy {
            return Ok(Value::Obj(a));
        }
    }
    let mut out = Out::new(custom, count);
    let ov = Value::Obj(o.clone());
    let mut k = start;
    let mut to = 0u64;
    while k < end {
        let run = out.put_run(to, &o, k as u64, end as u64);
        if run != 0 {
            k += run as i64;
            to += run;
            continue;
        }
        // Preserve holes: only copy indices the source actually has (HasProperty).
        if let Some(v) = has_get(i, &o, &ov, k as u64)? {
            out.put(i, to, v)?;
        }
        k += 1;
        to += 1;
    }
    out.finish(i, Some(to))
}

pub(super) fn array_concat(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    // Ordinary calls can use the same guarded runs as calls on words.
    #[cfg(feature = "jit")]
    if crate::interpreter::compact_arrays() {
        if let Some(result) = super::quick::concat(i, &this, args) {
            return Ok(result);
        }
    }
    // ToObject(this): a primitive receiver is boxed (and spread/appended as its wrapper).
    let recv = Value::Obj(arr_to_object(i, &this)?);
    let custom = species(i, &recv, 0)?;
    let mut out = Out::new(custom, 0);
    let mut n = 0u64;
    let spread_key = well_known_key(i, "isConcatSpreadable");
    for v in std::iter::once(&recv).chain(args.iter()) {
        // IsConcatSpreadable: @@isConcatSpreadable if defined, else IsArray.
        let spreadable = if let Value::Obj(_) = v {
            let flag = match &spread_key {
                Some(k) => ab(i.get_member(v, k))?,
                None => Value::Undefined,
            };
            match flag {
                Value::Undefined => json_is_array(i, v)?,
                other => i.to_boolean(&other),
            }
        } else {
            false
        };
        if spreadable {
            let Value::Obj(eo) = v else { unreachable!() };
            let len = len_of(i, eo)?;
            if n + len > 9007199254740991 {
                return Err(i.make_error("TypeError", "concat result is too long"));
            }
            let mut k = 0;
            while k < len {
                let run = out.put_run(n + k, eo, k, len);
                if run != 0 {
                    k += run;
                    continue;
                }
                if let Some(elem) = has_get(i, eo, v, k)? {
                    out.put(i, n + k, elem)?;
                }
                k += 1;
            }
            n += len; // holes keep their positions
        } else {
            if n >= 9007199254740991 {
                return Err(i.make_error("TypeError", "concat result is too long"));
            }
            out.put(i, n, v.clone())?;
            n += 1;
        }
    }
    out.finish(i, Some(n))
}

pub(super) fn array_splice_impl(
    i: &mut Interp,
    this: Value,
    args: &[Value],
) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    // A mutator: a split view receiver becomes an ordinary Array first (unobservable), so
    // the dense paths below apply.
    i.materialize(&o);
    let ov = Value::Obj(o.clone());
    let len = len_of(i, &o)? as i64;
    let start = norm_index(ab(i.to_number(&arg(args, 0)))?, len);
    let delete_count = if args.is_empty() {
        0
    } else if args.len() < 2 {
        len - start
    } else {
        let d = ab(i.to_number(&arg(args, 1)))?;
        let d = if d.is_nan() { 0.0 } else { d.trunc() };
        (d.max(0.0).min((len - start) as f64)) as i64
    };
    let items: &[Value] = if args.len() > 2 { &args[2..] } else { &[] };
    // A result length past 2^53-1 is a TypeError (before any mutation or species construction).
    if (len - delete_count + items.len() as i64) as u64 > 9007199254740991 {
        return Err(i.make_error("TypeError", "splice result is too long"));
    }
    // The removed array (ArraySpeciesCreate) preserves holes via HasProperty.
    let custom = species(i, &this, delete_count.max(0) as u64)?;
    // Dense fast path: a packed array of plain elements splices its buffer directly (when it
    // grows, the new indices must not reach a prototype setter).
    let item_count = items.len() as i64;
    if custom.is_none()
        && matches!(o.borrow().exotic, Exotic::Array)
        && i.ordinary_get_ptr(Gc::as_ptr(&o) as usize)
        && (item_count <= delete_count || (o.borrow().extensible && i.array_append_unshadowed(&o)))
    {
        let mut b = o.borrow_mut();
        let new_len = len - delete_count + item_count;
        if plain_len(&b) == Some(len as u32) && new_len <= u32::MAX as i64 {
            let (start, del) = (start as usize, delete_count as usize);
            if let Some(source) = b.props.for_splice(len as u32, start, del) {
                let removed = i.make_splice(source, start, del, items);
                store_len(&mut b, new_len as u32);
                return Ok(removed);
            }
        }
    }
    let mut removed = Out::new(custom, delete_count.max(0) as u64);
    for k in 0..delete_count {
        if let Some(v) = has_get(i, &o, &ov, (start + k) as u64)? {
            removed.put(i, k as u64, v)?;
        }
    }
    let removed = removed.finish(i, Some(delete_count as u64))?;
    // Shift the trailing elements (preserving holes) to open or close the gap.
    if item_count < delete_count {
        for k in start..(len - delete_count) {
            let from = (k + delete_count) as u64;
            let to = (k + item_count) as u64;
            match has_get(i, &o, &ov, from)? {
                Some(v) => set_elem(i, &o, &ov, to, v)?,
                None => delete_elem(i, &o, &ov, to)?,
            }
        }
        for k in ((len - delete_count + item_count)..len).rev() {
            delete_elem(i, &o, &ov, k as u64)?;
        }
    } else if item_count > delete_count {
        for k in ((start + 1)..=(len - delete_count)).rev() {
            let from = (k + delete_count - 1) as u64;
            let to = (k + item_count - 1) as u64;
            match has_get(i, &o, &ov, from)? {
                Some(v) => set_elem(i, &o, &ov, to, v)?,
                None => delete_elem(i, &o, &ov, to)?,
            }
        }
    }
    for (off, v) in items.iter().enumerate() {
        set_elem(i, &o, &ov, (start + off as i64) as u64, v.clone())?;
    }
    set_len(i, &o, &ov, (len - delete_count + item_count) as f64)?;
    Ok(removed)
}

/// The array's own writable data `length` as a `u32`, for the dense fast paths.
pub(super) fn plain_len(o: &crate::value::Object) -> Option<u32> {
    match o.props.length_property() {
        Some(p) if !p.accessor() && p.writable() => match p.value() {
            Value::Num(n) if n.trunc() == n && (0.0..=u32::MAX as f64).contains(&n) => {
                Some(n as u32)
            }
            _ => None,
        },
        _ => None,
    }
}

pub(super) fn store_len(o: &mut crate::value::Object, n: u32) {
    let s = o.props.slot_of("length").unwrap();
    o.props
        .entry_at_mut(s)
        .unwrap()
        .set_value(Value::Num(n as f64));
}

/// `shift` of a packed array of plain elements, which drops its first slot in O(1); `None`, nothing changed,
/// for anything else.
pub(super) fn shift_dense(i: &mut Interp, this: &Value) -> Option<Value> {
    let Value::Obj(o) = this else { return None };
    i.materialize(o);
    if !matches!(o.borrow().exotic, Exotic::Array) || !i.ordinary_get_ptr(Gc::as_ptr(o) as usize) {
        return None;
    }
    let mut b = o.try_borrow_mut().ok()?;
    let len = plain_len(&b)?;
    let Some(less) = len.checked_sub(1) else { return Some(Value::Undefined) };
    let v = b.props.shift_packed(len)?;
    store_len(&mut b, less);
    Some(v)
}

pub(super) fn array_shift(i: &mut Interp, this: Value, _args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let ov = Value::Obj(o.clone());
    if let Some(v) = shift_dense(i, &ov) {
        return Ok(v);
    }
    let len = checked_len_of(i, &o)? as u64;
    if len == 0 {
        set_len(i, &o, &ov, 0.0)?;
        return Ok(Value::Undefined);
    }
    let first = get_elem(i, &o, &ov, 0)?;
    for k in 1..len {
        match has_get(i, &o, &ov, k)? {
            Some(v) => set_elem(i, &o, &ov, k - 1, v)?,
            None => delete_elem(i, &o, &ov, k - 1)?,
        }
    }
    delete_elem(i, &o, &ov, len - 1)?;
    set_len(i, &o, &ov, (len - 1) as f64)?;
    Ok(first)
}

pub(super) fn array_unshift(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    i.materialize(&o);
    // Dense fast path: the new indices can't reach a setter (no elements on the array
    // prototypes), so prepending into front slack is the whole effect.
    if !args.is_empty()
        && matches!(o.borrow().exotic, Exotic::Array)
        && o.borrow().extensible
        && i.ordinary_get_ptr(Gc::as_ptr(&o) as usize)
        && i.array_append_unshadowed(&o)
    {
        let mut b = o.borrow_mut();
        if let Some(len) = plain_len(&b) {
            let n = len as u64 + args.len() as u64;
            if n <= u32::MAX as u64 && b.props.unshift_packed(len, args) {
                store_len(&mut b, n as u32);
                return Ok(Value::Num(n as f64));
            }
        }
    }
    let ov = Value::Obj(o.clone());
    let len = len_of(i, &o)?;
    let n = args.len() as u64;
    if n > 0 {
        if len + n > 9007199254740991 {
            return Err(i.make_error("TypeError", "unshift result is too long"));
        }
        for k in (0..len).rev() {
            let (from, to) = (k, k + n);
            match has_get(i, &o, &ov, from)? {
                Some(v) => set_elem(i, &o, &ov, to, v)?,
                None => delete_elem(i, &o, &ov, to)?,
            }
        }
        for (idx, a) in args.iter().enumerate() {
            set_elem(i, &o, &ov, idx as u64, a.clone())?;
        }
    }
    set_len(i, &o, &ov, (len + n) as f64)?;
    Ok(Value::Num((len + n) as f64))
}

/// The methods declared with `lumen_bind`. The `atomic` ones change nothing before
/// [`Interp::needs_frame`], or do the whole operation at once.
#[lumen_bind::module(name = "Array")]
pub(super) mod ops {
    use super::*;

    #[op(atomic, hint(js(builtin)))]
    pub fn reverse(i: &mut Interp, this: This<Value>) -> Result<Value, Value> {
        let o = arr_to_object(i, &this)?;
        i.materialize(&o);
        let ov = Value::Obj(o.clone());
        let len = len_of(i, &o)?;
        if len < 2 {
            return Ok(ov);
        }
        {
            let mut b = o.borrow_mut();
            if packed_run(&b, 0, len).is_some() {
                let len = len as u32;
                for lower in 0..len / 2 {
                    let upper = len - 1 - lower;
                    let (lv, uv) = (packed_at(&b, lower), packed_at(&b, upper));
                    let _ = b.props.set_index_value(lower, uv);
                    let _ = b.props.set_index_value(upper, lv);
                }
                return Ok(ov);
            }
        }
        i.needs_frame()?;
        for lower in 0..len / 2 {
            let upper = len - 1 - lower;
            // HasProperty/Get the two ends, then swap — preserving holes (a hole moves as a
            // DeletePropertyOrThrow).
            let lower_val = has_get(i, &o, &ov, lower)?;
            let upper_val = has_get(i, &o, &ov, upper)?;
            match (lower_val, upper_val) {
                (Some(lv), Some(uv)) => {
                    set_elem(i, &o, &ov, lower, uv)?;
                    set_elem(i, &o, &ov, upper, lv)?;
                }
                (None, Some(uv)) => {
                    set_elem(i, &o, &ov, lower, uv)?;
                    delete_elem(i, &o, &ov, upper)?;
                }
                (Some(lv), None) => {
                    delete_elem(i, &o, &ov, lower)?;
                    set_elem(i, &o, &ov, upper, lv)?;
                }
                (None, None) => {}
            }
        }
        Ok(ov)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn fill(i: &mut Interp, this: This<Value>, value: &Value, start: Passed<&Value>, end: Passed<&Value>) -> Result<Value, Value> {
        let o = arr_to_object(i, &this)?;
        i.materialize(&o);
        let len = len_of(i, &o)? as i64;
        let start = match start.0 {
            Some(v) => norm_index(ab(i.to_number(v))?, len),
            None => 0,
        };
        let end = match end.0 {
            Some(v) if !matches!(v, Value::Undefined) => norm_index(ab(i.to_number(v))?, len),
            _ => len,
        };
        // A real Array's filled span is bounded by the engine cap (it materializes one property
        // per index); a generic array-like iterates lazily — its accessors typically throw or
        // the per-op caps stop runaway growth.
        if matches!(o.borrow().exotic, Exotic::Array) && (end - start).max(0) > MAX_ARRAY_OP_LEN as i64 {
            return Err(i.make_error("RangeError", "array length exceeds engine limit"));
        }
        let ov = Value::Obj(o.clone());
        let filled = match (u32::try_from(start), u32::try_from(end)) {
            (Ok(from), Ok(to)) => i64::from(i.fill_plain(&o, from, to, value)),
            _ => start,
        };
        if filled < end {
            i.needs_frame()?;
            for k in filled..end {
                set_elem(i, &o, &ov, k as u64, value.clone())?;
            }
        }
        Ok(ov)
    }

    #[op(pure, hint(js(builtin)))]
    pub fn last_index_of(i: &mut Interp, this: This<Value>, search: &Value, from: Passed<&Value>) -> Result<f64, Value> {
        let o = arr_to_object(i, &this)?;
        let len = len_of(i, &o)? as i64;
        if len == 0 {
            return Ok(-1.0);
        }
        // fromIndex (default len-1): the highest index to search from, going backward.
        let mut k = match from.0 {
            Some(v) => {
                let n = ab(i.to_number(v))?;
                if n == f64::NEG_INFINITY {
                    return Ok(-1.0);
                }
                let n = if n.is_nan() { 0 } else { n.trunc() as i64 };
                if n >= 0 { n.min(len - 1) } else { len + n }
            }
            None => len - 1,
        };
        if k < 0 {
            return Ok(-1.0);
        }
        if let Some(found) = dense_find(&o, 0, k as u64 + 1, true, |v| i.strict_equals(v, search)) {
            return Ok(found.map_or(-1.0, |k| k as f64));
        }
        let ov = Value::Obj(o.clone());
        while k >= 0 {
            if let Some(v) = has_get(i, &o, &ov, k as u64)? {
                if i.strict_equals(&v, search) {
                    return Ok(k as f64);
                }
            }
            k -= 1;
        }
        Ok(-1.0)
    }

    #[op(pure, hint(js(builtin)))]
    pub fn to_reversed(i: &mut Interp, this: This<Value>) -> Result<Value, Value> {
        let o = arr_to_object(i, &this)?;
        let len = checked_len_of(i, &o)?;
        if let Some(run) = packed_run(&o.borrow(), 0, len as u64) {
            return Ok(i.make_array_iter(run.iter().rev().map(|p| p.unpack())));
        }
        let ov = Value::Obj(o.clone());
        // Elements are read from the end down (from = len - k - 1) into ascending targets.
        let mut items = ab(i.value_list_with_capacity(len))?;
        for k in (0..len as u64).rev() {
            items.push(get_elem(i, &o, &ov, k)?);
        }
        Ok(i.make_array(items))
    }

    #[op(name = "with", pure, hint(js(builtin)))]
    pub fn replaced(i: &mut Interp, this: This<Value>, index: &Value, value: &Value) -> Result<Value, Value> {
        let o = arr_to_object(i, &this)?;
        let len = checked_len_of(i, &o)? as i64;
        // ToIntegerOrInfinity truncates first (so -0.5 → 0), then negatives count from the end.
        let rel = ab(i.to_number(index))?;
        let rel = if rel.is_nan() { 0.0 } else { rel.trunc() };
        let idx = if rel < 0.0 {
            len + rel as i64
        } else {
            rel as i64
        };
        if idx < 0 || idx >= len {
            return Err(i.make_error("RangeError", "invalid index"));
        }
        let idx = idx as usize;
        if let Some(run) = packed_run(&o.borrow(), 0, len as u64) {
            return Ok(i.make_array_iter((0..run.len()).map(|k| if k == idx { value.clone() } else { run[k].unpack() })));
        }
        let ov = Value::Obj(o.clone());
        // The replaced index is never read.
        let mut items = ab(i.value_list_with_capacity(len as usize))?;
        get_elems(i, &o, &ov, 0..idx as u64, &mut items)?;
        items.push(value.clone());
        get_elems(i, &o, &ov, idx as u64 + 1..len as u64, &mut items)?;
        Ok(i.make_array(items))
    }

    #[op(pure, hint(js(builtin, length = "2")))]
    pub fn to_spliced(
        i: &mut Interp, this: This<Value>, start: Passed<&Value>, delete_count: Passed<&Value>, #[varargs] inserts: &[Value],
    ) -> Result<Value, Value> {
        let o = arr_to_object(i, &this)?;
        let len = len_of(i, &o)?;
        let has_start = start.0.is_some();
        let start = match start.0 {
            Some(v) => norm_index(ab(i.to_number(v))?, len as i64) as u64,
            None => 0,
        };
        // No start → skip 0; start but no deleteCount → delete through the end.
        let del = match delete_count.0 {
            _ if !has_start => 0,
            None => len - start,
            Some(v) => {
                let d = ab(i.to_number(v))?;
                let d = if d.is_nan() { 0.0 } else { d.trunc().max(0.0) };
                (d.min((len - start) as f64)) as u64
            }
        };
        let new_len = len - del + inserts.len() as u64;
        if new_len > 9007199254740991 {
            return Err(i.make_error("TypeError", "toSpliced result is too long"));
        }
        if new_len > MAX_ARRAY_OP_LEN as u64 {
            return Err(i.make_error("RangeError", "array length exceeds engine limit"));
        }
        if let Some(run) = packed_run(&o.borrow(), 0, len) {
            let (start, del) = (start as usize, del as usize);
            let resume = start + inserts.len();
            return Ok(i.make_array_iter((0..new_len as usize).map(|k| {
                if k < start {
                    run[k].unpack()
                } else if k < resume {
                    inserts[k - start].clone()
                } else {
                    run[k - resume + start + del].unpack()
                }
            })));
        }
        let ov = Value::Obj(o.clone());
        // The discarded span is never read.
        let mut items = ab(i.value_list_with_capacity(new_len as usize))?;
        get_elems(i, &o, &ov, 0..start, &mut items)?;
        items.extend_from_slice(inserts);
        get_elems(i, &o, &ov, start + del..len, &mut items)?;
        Ok(i.make_array(items))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn copy_within(i: &mut Interp, this: This<Value>, target: &Value, start: &Value, end: Passed<&Value>) -> Result<Value, Value> {
        let o = arr_to_object(i, &this)?;
        i.materialize(&o);
        let ov = Value::Obj(o.clone());
        let len = len_of(i, &o)? as i64;
        let target = norm_index(ab(i.to_number(target))?, len);
        let start = norm_index(ab(i.to_number(start))?, len);
        let end = match end.0 {
            Some(v) if !matches!(v, Value::Undefined) => norm_index(ab(i.to_number(v))?, len),
            _ => len,
        };
        // Copy element by element (backwards when the ranges overlap that way), with live
        // HasProperty/Get/Set and DeletePropertyOrThrow for source holes.
        let mut count = (end - start).min(len - target).max(0);
        if count == 0 {
            return Ok(ov);
        }
        let (mut from, mut to, dir) = if start < target && target < start + count {
            (start + count - 1, target + count - 1, -1i64)
        } else {
            (start, target, 1i64)
        };
        {
            let mut b = o.borrow_mut();
            if packed_run(&b, 0, len as u64).is_some() {
                for _ in 0..count {
                    let v = packed_at(&b, from as u32);
                    let _ = b.props.set_index_value(to as u32, v);
                    from += dir;
                    to += dir;
                }
                return Ok(ov);
            }
        }
        i.needs_frame()?;
        while count > 0 {
            match has_get(i, &o, &ov, from as u64)? {
                Some(v) => set_elem(i, &o, &ov, to as u64, v)?,
                None => delete_elem(i, &o, &ov, to as u64)?,
            }
            from += dir;
            to += dir;
            count -= 1;
        }
        Ok(ov)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn from(i: &mut Interp, this: This<Value>, items: &Value, mapfn: Passed<&Value>, this_arg: Passed<&Value>) -> Result<Value, Value> {
        let mapfn = mapfn.0.cloned().unwrap_or_default();
        // `Array.from(pristineArrayMapOrSet)` into this realm's %Array%, unmapped: GetMethod,
        // the iteration and the element defines run no user code — one bulk copy (see
        // `bytecode::iter_fast`).
        if matches!(mapfn, Value::Undefined) && makes_ordinary_arrays(i, &this) {
            if let Some(copy) = crate::bytecode::iter_fast::copied(i, items) {
                return Ok(copy);
            }
            if let Some(out) = crate::bytecode::iter_fast::values(i, items) {
                return Ok(i.make_array(out));
            }
        }
        i.needs_frame()?;
        array_from(i, (*this).clone(), items.clone(), mapfn, this_arg.0.cloned().unwrap_or_default())
    }
}

pub(super) fn array_at(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = checked_len_of(i, &o)? as i64;
    let rel = ab(i.to_number(&arg(args, 0)))?;
    let rel = if rel.is_nan() { 0.0 } else { rel.trunc() };
    let idx = if rel < 0.0 { len as f64 + rel } else { rel };
    if idx < 0.0 || idx >= len as f64 {
        return Ok(Value::Undefined);
    }
    let ov = Value::Obj(o.clone());
    get_elem(i, &o, &ov, idx as u64)
}

pub(super) fn array_sort(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let cmp = arg(args, 0);
    if !matches!(cmp, Value::Undefined) && !cmp.is_callable() {
        return Err(i.make_error(
            "TypeError",
            "the comparator must be a function or undefined",
        ));
    }
    let o = arr_to_object(i, &this)?;
    i.materialize(&o);
    let ov = Value::Obj(o.clone());
    let len = checked_len_of(i, &o)?;
    // SortIndexedProperties: read only the present indices (holes are skipped, not read).
    let mut items = Vec::with_capacity(len);
    let read = {
        let b = o.borrow();
        if plain_elems(&b) { b.props.copy_dense_run(0, u32::try_from(len).unwrap_or(u32::MAX), &mut items) } else { 0 }
    };
    for k in read as usize..len {
        if let Some(v) = has_get(i, &o, &ov, k as u64)? {
            items.push(v);
        }
    }
    let item_count = items.len();
    sort_values(i, &mut items, &cmp)?;
    // Set(O, k, v, true): a failed write (non-writable element) always throws.
    let mut items = items.into_iter();
    let written = {
        let mut b = o.borrow_mut();
        if plain_elems(&b) { b.props.replace_packed(&mut items) } else { 0 }
    };
    for (k, v) in (written..).zip(items) {
        set_elem(i, &o, &ov, k as u64, v)?;
    }
    // Vacated trailing indices (originally holes, or beyond the present count) are deleted
    // in ascending order through [[Delete]] (a proxy's deleteProperty trap observes each).
    for k in item_count..len {
        delete_or_throw(i, &ov, &k.to_string())?;
    }
    Ok(ov)
}

/// The spec's code-unit order of two strings.
#[inline]
pub(super) fn cmp_str_units(a: &crate::lstr::LStr, b: &crate::lstr::LStr) -> Ordering {
    // UTF-8 byte order equals UTF-16 unit order unless a supplementary-plane character (or a
    // smuggled surrogate) meets U+E000..U+FFFF; all-ASCII strings can't contain either.
    if a.ascii_hint() && b.ascii_hint() {
        return a.as_bytes().cmp(b.as_bytes());
    }
    crate::jstr::cmp_units(a, b)
}

/// SortIndexedProperties' sort: stable, `undefined`s last, comparator `cmp` (or the default
/// string order). An abrupt comparator (or ToString) aborts the sort with that error; an
/// inconsistent comparator yields an implementation-defined order (never a panic).
pub(super) fn sort_values(
    i: &mut Interp,
    items: &mut Vec<Value>,
    cmp: &Value,
) -> Result<(), Value> {
    use lumen_common::float::IntegerBuffer;
    // `undefined` always sorts to the end, without being passed to the comparator.
    let undefs = items
        .iter()
        .filter(|v| matches!(v, Value::Undefined))
        .count();
    if undefs > 0 {
        items.retain(|v| !matches!(v, Value::Undefined));
    }
    if cmp.is_callable() {
        sort_by_callback(i, items, cmp)?;
    } else if items.iter().all(|v| matches!(v, Value::Str(_))) {
        items.sort_by(|a, b| {
            let (Value::Str(a), Value::Str(b)) = (a, b) else { unreachable!() };
            cmp_str_units(a, b)
        });
    } else if items.iter().all(|v| v.as_num_opt().and_then(IntegerBuffer::exact_value).is_some()) {
        items.sort_by_cached_key(|v| lumen_common::sort::digits_order(v.as_num_opt().unwrap() as i64));
    } else if items.iter().all(|v| {
        matches!(
            v,
            Value::Str(_) | Value::Num(_) | Value::Bool(_) | Value::Null
        )
    }) {
        // ToString of these primitives is unobservable: compute each key once.
        let mut keyed: Vec<(crate::lstr::LStr, Value)> = Vec::with_capacity(items.len());
        for v in items.drain(..) {
            let k = match &v {
                Value::Str(s) => s.clone(),
                other => ab(i.to_string(other))?,
            };
            keyed.push((k, v));
        }
        // Total order on keys: std's stable sort is exact here.
        keyed.sort_by(|a, b| cmp_str_units(&a.0, &b.0));
        items.extend(keyed.into_iter().map(|(_, v)| v));
    } else {
        lumen_common::sort::try_sort_by(items, |a, b| -> Result<bool, Value> {
            let sa = ab(i.to_string(a))?;
            let sb = ab(i.to_string(b))?;
            Ok(cmp_str_units(&sa, &sb) == Ordering::Greater)
        })?;
    }
    items.extend(std::iter::repeat_n(Value::Undefined, undefs));
    Ok(())
}

/// The comparator branch of [`sort_values`], for values the comparator is called with.
pub(super) fn sort_by_callback(i: &mut Interp, items: &mut Vec<Value>, cmp: &Value) -> Result<(), Value> {
    let mut f = PreparedCall::new(i, cmp.clone(), Value::Undefined);
    #[cfg(feature = "compiler")]
    if items.len() >= 6 {
        let n = items.len();
        let numbers = items.iter().all(|v| matches!(v, Value::Num(_)));
        let op = if numbers { Walk::SortNumbers } else { Walk::Sort };
        if f.walks(i, op, None, n as u64) {
            // Both buffers have own writable elements, even if a callback
            // installs an indexed setter on the array prototype.
            let to = i.make_array_iter(std::iter::repeat_n(Value::Num(0.0), n));
            let (list, from) = if numbers {
                (Value::Undefined, i.make_array_iter(items.drain(..)))
            } else {
                (i.make_array_iter(items.iter().cloned()), i.make_array_iter((0..n).map(|k| Value::Num(k as f64))))
            };
            let sorted = f.walk(i, &list, 0, n as u64, from, to)?;
            let Value::Obj(o) = sorted else { unreachable!("the sort walk returns a run") };
            if numbers {
                o.borrow().props.copy_dense_run(0, n as u32, items);
            } else {
                // Only the private walk writes these indices. The callback
                // sees the values and may change the original receiver.
                let run = o.borrow();
                let mut order: Vec<usize> = match run.props.full_packed() {
                    Some(words) => words.iter().map(|w| w.as_num().expect("sort index") as usize).collect(),
                    None => (0..n as u32).map(|k| {
                        run.props.find_index(k).and_then(|p| p.num_value()).expect("sort index") as usize
                    }).collect(),
                };
                lumen_common::sort::apply_order(items, &mut order);
            }
            return Ok(());
        }
    }
    // The function gets the later of two elements first, which shows when what it gives is no number.
    lumen_common::sort::try_sort_by(items, |a, b| ab(f.less(i, b, a)))?;
    f.finish(i);
    Ok(())
}

/// FlattenIntoArray over [`Out`]: write `source`'s (mapped, one-level-per-depth flattened)
/// elements starting at `start`. Returns the next target index.
#[allow(clippy::too_many_arguments)]
pub(super) fn flatten_into_out(
    i: &mut Interp,
    target: &mut Out,
    source: &Value,
    source_len: u64,
    start: u64,
    depth: i64,
    mut mapper: Option<&mut PreparedCall>,
) -> Result<u64, Value> {
    ab(i.check_native_stack())?;
    let mut target_index = start;
    let so = match source {
        Value::Obj(o) => o.clone(),
        _ => return Ok(target_index),
    };
    for k in 0..source_len {
        #[cfg(feature = "compiler")]
        if target.slow.is_none() && mapper.as_deref_mut().is_some_and(|m| m.walks(i, Walk::FlatMap, Some(&so), source_len - k)) {
            let Some(m) = mapper else { break };
            let (made, append) = (i.make_array(std::mem::take(&mut target.fast)), crate::bytecode::walk::Walks::append(i));
            target.slow = Some(m.walk(i, source, k, source_len, made, append)?);
            break;
        }
        let Some(mut element) = has_get(i, &so, source, k)? else {
            continue; // FlattenIntoArray skips holes
        };
        if let Some(m) = mapper.as_deref_mut() {
            element = m.call3(i, element, Value::Num(k as f64), source)?;
        }
        target_index = flatten_element(i, target, element, target_index, depth)?;
    }
    Ok(target_index)
}

/// The step of FlattenIntoArray for one element. Returns the next target index.
fn flatten_element(i: &mut Interp, target: &mut Out, element: Value, at: u64, depth: i64) -> Result<u64, Value> {
    if depth == 1 {
        if let Some(n) = target.put_list(at, &element) {
            return Ok(at + n);
        }
    }
    if depth > 0 && json_is_array(i, &element)? {
        let el_len = match &element {
            Value::Obj(eo) if !proxy_pair(i, &element).is_some() => len_of(i, eo)?,
            _ => {
                let len_val = ab(i.get_member(&element, "length"))?;
                to_length_val(i, &len_val)?
            }
        };
        return flatten_into_out(i, target, &element, el_len, at, depth - 1, None);
    }
    if at >= 9_007_199_254_740_991 {
        return Err(i.make_error("TypeError", "flattened array length exceeds 2^53 - 1"));
    }
    target.put(i, at, element)?;
    Ok(at + 1)
}

/// [`flat_append`] when that runs no code; false, nothing having changed, otherwise.
#[inline]
pub(super) fn append_plain(i: &mut Interp, to: &Value, element: &Value) -> bool {
    if !matches!(element, Value::Obj(_)) {
        return push_dense(i, to, element).is_some();
    }
    let mut list = Vec::new();
    put_list(&mut list, element).is_some() && list.iter().all(|v| push_dense(i, to, v).is_some())
}

/// Append `args[1]`, or the elements of the list it is, to the array `args[0]`.
pub(crate) fn flat_append(i: &mut Interp, _this: Value, args: &[Value]) -> Result<Value, Value> {
    let [to, element, ..] = args else { return Ok(Value::Undefined) };
    if !append_plain(i, to, element) {
        let Value::Obj(o) = to else { return Ok(Value::Undefined) };
        let at = len_of(i, o)?;
        flatten_element(i, &mut Out::new(Some(to.clone()), 0), element.clone(), at, 1)?;
    }
    Ok(Value::Undefined)
}

pub(super) fn array_flat(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let source_len = len_of(i, &o)?;
    // ToIntegerOrInfinity(depth); undefined defaults to 1.
    let depth = match arg(args, 0) {
        Value::Undefined => 1i64,
        v => {
            let n = ab(i.to_number(&v))?;
            if n.is_nan() || n <= 0.0 {
                0
            } else if n == f64::INFINITY {
                i64::MAX
            } else {
                n as i64
            }
        }
    };
    let custom = species(i, &this, 0)?;
    let mut out = Out::new(custom, 0);
    let ov = Value::Obj(o.clone());
    flatten_into_out(i, &mut out, &ov, source_len, 0, depth, None)?;
    out.finish(i, None)
}

pub(super) fn array_flat_map(i: &mut Interp, this: Value, args: &[Value]) -> Result<Value, Value> {
    let o = arr_to_object(i, &this)?;
    let len = len_of(i, &o)?;
    let cb = arg(args, 0);
    if !cb.is_callable() {
        return Err(i.make_error(
            "TypeError",
            "Array.prototype.flatMap mapper is not callable",
        ));
    }
    let cb_this = arg(args, 1);
    let custom = species(i, &this, 0)?;
    let mut out = Out::new(custom, 0);
    let ov = Value::Obj(o.clone());
    let mut f = PreparedCall::new(i, cb, cb_this);
    flatten_into_out(i, &mut out, &ov, len, 0, 1, Some(&mut f))?;
    f.finish(i);
    out.finish(i, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The quick ways ask by address whether a method is still the language's own. A second copy of one would only make
    /// them slow, which nothing else notices.
    #[test]
    fn a_new_realm_has_the_methods_of_the_language() {
        let mut i = Interp::new();
        let Value::Obj(list) = i.make_array(vec![Value::Num(1.0)]) else { panic!("an array is an object") };
        assert!(finds_arrays(&i, &list));
        #[cfg(feature = "jit")]
        {
            assert!(crate::builtins::quick::is_usual_array(&i, &list));
            assert!(crate::builtins::quick::usual_cursors(&i).is_some());
        }
    }
}
