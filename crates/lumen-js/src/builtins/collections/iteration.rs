//! Live Map and Set iteration across mutation.

use crate::builtins::collection_data::{CollectionData, CollectionKind};
use crate::builtins::{arg, coll_ptr, coll_ptr_kind, iter_result};
use crate::interpreter::Interp;
use crate::value::{Callable, Gc, Object, PackedValue, Value};

/// Build a live iterator over a Map/Set. `kind`: 0 = values, 1 = keys, 2 = [key,value].
/// Like [`collection_iter`] but brand-checks the exact collection kind ("Set" / "Map").
pub(super) fn collection_iter_kind(
    i: &mut Interp,
    this: &Value,
    kind: u8,
    want: &str,
) -> Result<Value, Value> {
    coll_ptr_kind(i, this, Some(want))?;
    collection_iter(i, this, kind)
}

/// forEach shared by Map/Set, brand-checking the exact kind.
pub(super) fn collection_for_each(
    i: &mut Interp,
    this: Value,
    a: &[Value],
    want: Option<&str>,
) -> Result<Value, Value> {
    coll_ptr_kind(i, &this, want)?;
    let Some(over) = this.as_obj() else { return Ok(Value::Undefined) };
    let cb = arg(a, 0);
    if !cb.is_callable() {
        return Err(i.make_error("TypeError", "forEach callback is not callable"));
    }
    let cb_this = arg(a, 1);
    // Iterate the LIVE backing list by index (positions are stable — deletes leave tombstones), so
    // entries appended during the callback are visited and deleted entries are skipped.
    let mut idx = 0u64;
    let mut f = crate::bytecode::PreparedCall::new(i, cb, cb_this);
    #[cfg(feature = "compiler")]
    if let Some(n) = crate::bytecode::iter_fast::plain_count(i, over) {
        use crate::bytecode::walk::Walk;
        let set = i.entries_of(over).is_some_and(|e| e.kind() == CollectionKind::Set);
        if f.walks(i, if set { Walk::Values } else { Walk::Entries }, None, n) {
            return f.walk(i, &this, 0, n, Value::Undefined, Value::Undefined);
        }
    }
    loop {
        let entry = i
            .entries_of(over)
            .and_then(|e| e.next(&mut idx).map(|(k, v)| (k.unpack(), v.unpack())));
        let (k, v) = match entry {
            Some(kv) => kv,
            None => break,
        };
        f.call3(i, v, k, &this)?;
    }
    Ok(Value::Undefined)
}

/// How far a Map or Set iterator is ([`Callable::Cursor`]).
#[derive(Clone)]
pub(crate) struct Cursor {
    /// What it goes over, until it is done.
    pub(crate) over: Option<Gc>,
    at: u64,
    /// 0 = values, 1 = keys, 2 = [key, value].
    kind: u8,
}

#[cfg(all(feature = "compiler", feature = "embed"))]
impl Cursor {
    /// How far it is, and what it gives.
    pub(crate) fn parts(&self) -> (u64, u8) {
        (self.at, self.kind)
    }

    pub(crate) fn from_parts(over: Option<Gc>, (at, kind): (u64, u8)) -> Cursor {
        Cursor { over, at, kind }
    }
}

fn collection_iter(i: &mut Interp, this: &Value, kind: u8) -> Result<Value, Value> {
    coll_ptr(i, this)?;
    this.as_obj().map(|over| new_cursor(i, over, kind)).ok_or(Value::Undefined)
}

fn new_cursor(i: &Interp, over: &Gc, kind: u8) -> Value {
    let key = match i.entries_of(over).map(|data| data.kind()) {
        Some(CollectionKind::Set) => "%SetIteratorPrototype%",
        _ => "%MapIteratorPrototype%",
    };
    let proto = i
        .extra_protos
        .get(key)
        .cloned()
        .or_else(|| i.extra_protos.get("%IteratorPrototype%").cloned());
    let obj = Object::new_bare(proto);
    obj.borrow_mut().call = Callable::Cursor(Box::new(Cursor { over: Some(over.clone()), at: 0, kind }));
    Value::Obj(obj)
}

/// What the iterators of the language go over.
#[cfg(feature = "jit")]
pub(crate) const MAP: u8 = 0;
#[cfg(feature = "jit")]
pub(crate) const SET: u8 = 1;
#[cfg(feature = "jit")]
pub(crate) const LIST: u8 = 2;

/// The iterator of `this`, `of` one of [`MAP`], [`SET`] and [`LIST`], that a method of theirs makes.
#[cfg(feature = "jit")]
pub(crate) fn cursor_of(i: &Interp, this: &Value, of: u8, kind: u8) -> Option<Value> {
    let over = this.as_obj()?;
    if of == LIST {
        let list = matches!(over.try_borrow().ok()?.exotic, crate::value::Exotic::Array);
        return list.then(|| crate::builtins::make_array_iterator_pub(i, this.clone(), kind));
    }
    let is = i.entries_of(over)?.kind();
    (is == if of == SET { CollectionKind::Set } else { CollectionKind::Map }).then(|| new_cursor(i, over, kind))
}

/// Where a loop over a Map or Set itself is, without an iterator object: a negative number, which a
/// position in an array never is.
#[derive(Clone, Copy)]
pub(crate) struct LoopAt {
    at: u64,
    /// As in [`Cursor`].
    pub(crate) kind: u8,
}

/// The bits of a position below the sequence number.
#[cfg(feature = "jit")]
pub(crate) const SEQUENCE: i64 = 2;

impl LoopAt {
    /// The start of a loop over an iterator of this kind, as in [`Cursor`].
    #[cfg(feature = "jit")]
    pub(crate) fn first(kind: u8) -> LoopAt {
        LoopAt { at: 0, kind }
    }

    /// The start of a loop over a pristine collection.
    pub(crate) fn start(kind: CollectionKind) -> LoopAt {
        LoopAt { at: 0, kind: if kind == CollectionKind::Set { 0 } else { 2 } }
    }

    #[inline(always)]
    pub(crate) fn number(self) -> f64 {
        -((self.at << 2 | u64::from(self.kind)) as f64) - 1.0
    }

    #[inline(always)]
    pub(crate) fn of(position: f64) -> Option<LoopAt> {
        let n = (position < 0.0).then(|| (-position) as u64 - 1)?;
        Some(LoopAt { at: n >> 2, kind: (n & 3) as u8 })
    }

    /// The iterator that goes over the rest of `over`.
    pub(crate) fn cursor(self, i: &Interp, over: &Gc) -> Value {
        let cursor = new_cursor(i, over, self.kind);
        if let Value::Obj(o) = &cursor {
            if let Callable::Cursor(c) = &mut o.borrow_mut().call {
                c.at = self.at;
            }
        }
        cursor
    }
}

/// The next entry of `over` and where the loop goes on; none behind the last one.
#[inline(always)]
pub(crate) fn loop_entry(over: &CollectionData, mut at: LoopAt) -> Option<(&PackedValue, &PackedValue, LoopAt)> {
    let (k, v) = over.next(&mut at.at)?;
    Some((k, v, at))
}

/// The next value of a loop over the Map or Set `over` from `position`, which moves on. `None` when
/// it is at no such position.
#[inline]
pub(crate) fn loop_step(i: &Interp, over: &Gc, position: &mut f64) -> Option<Option<Value>> {
    let at = LoopAt::of(*position)?;
    Some(loop_entry(i.entries_of(over)?, at).map(|(k, v, next)| {
        *position = next.number();
        match at.kind {
            1 => k.unpack(),
            2 => i.make_array_iter([k.unpack(), v.unpack()].into_iter()),
            _ => v.unpack(),
        }
    }))
}

/// What a loop over the iterator `o` goes over, and from where, when it finds nothing there but what
/// the language made. `alone`: nothing else looks at the iterator, so the loop needs none.
#[cfg(feature = "jit")]
pub(crate) fn loop_over(i: &Interp, o: &Gc, alone: bool) -> Option<(Value, Value)> {
    let b = o.try_borrow().ok()?;
    let Callable::Cursor(cursor) = &b.call else { return alone.then(|| crate::builtins::array_iterator::loop_over(i, o))? };
    if !crate::builtins::quick::cursor_usual(i, &b) {
        return None;
    }
    Some(match &cursor.over {
        Some(over) if alone => (Value::Obj(over.clone()), Value::Num(LoopAt { at: cursor.at, kind: cursor.kind }.number())),
        _ => (Value::Obj(o.clone()), Value::Null),
    })
}

/// `SequenceSpec::entry`.
///
/// # Safety
/// `over` is the word of a live value; two words go to `to`.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn word_entry(_: *mut u8, over: u64, position: f64, pair: u32, to: *mut u64) -> f64 {
    let (Some(at), Some(o)) = (LoopAt::of(position), super::object_in(over)) else { return f64::NAN };
    let Callable::Entries(data) = &o.call else { return f64::NAN };
    if (at.kind == 2) != (pair != 0) {
        return f64::NAN;
    }
    let Some((k, v, next)) = loop_entry(data.as_ref(), at) else { return 0.0 };
    *to = if at.kind == 0 { v.bits() } else { k.bits() };
    if pair != 0 {
        *to.add(1) = v.bits();
    }
    next.number()
}

/// `next()` for a Map/Set iterator: reads the live backing entries at the current index (so entries
/// appended during iteration are observed).
pub(crate) fn map_set_iter_next(i: &mut Interp, this: Value, _a: &[Value]) -> Result<Value, Value> {
    let step = this.as_obj().and_then(|o| map_set_iter_try_step(i, o));
    Ok(match step {
        None => return Err(super::incompatible(i)),
        Some(Some(v)) => iter_result(i, v, false),
        Some(None) => iter_result(i, Value::Undefined, true),
    })
}

/// Every remaining value of a Map/Set iterator, leaving it done.
pub(crate) fn map_set_iter_drain(i: &mut Interp, obj: &Gc) -> Vec<Value> {
    std::iter::from_fn(|| map_set_iter_step(i, obj)).collect()
}

/// One `next()` of a Map/Set iterator without the iterator-result object: `Some(value)`, or `None`
/// once exhausted. Advances the iterator's state exactly as `next()` does, so a caller that would
/// immediately unpack the fresh result object may use this instead.
pub(crate) fn map_set_iter_step(i: &Interp, obj: &Gc) -> Option<Value> {
    map_set_iter_try_step(i, obj).flatten()
}

/// [`map_set_iter_step`] for an object that may not be a Map/Set iterator: `None` when it is not.
#[inline]
pub(crate) fn map_set_iter_try_step(i: &Interp, obj: &Gc) -> Option<Option<Value>> {
    let mut b = obj.try_borrow_mut().ok()?;
    let Callable::Cursor(cursor) = &mut b.call else { return None };
    let Cursor { over, at, kind } = &mut **cursor;
    let Some(coll) = over else { return Some(None) };
    let step = i.entries_of(coll).and_then(|data| data.next(at)).map(|(k, v)| match kind {
        1 => k.unpack(),
        2 => i.make_array_iter([k.unpack(), v.unpack()].into_iter()),
        _ => v.unpack(),
    });
    if step.is_none() {
        // A once-exhausted iterator stays done, even if the collection later grows.
        let over = over.take();
        drop(b);
        drop(over);
    }
    Some(step)
}

/// V8's `previewEntries` for a Map/Set iterator: its remaining entries without advancing it.
/// An entries iterator yields flat `[k0, v0, k1, v1, …]` and `true`; otherwise the values and
/// `false`. `None` when `obj` is not a Map/Set iterator.
pub(crate) fn map_set_iter_preview(i: &Interp, obj: &Gc) -> Option<(Vec<Value>, bool)> {
    let cursor = match &obj.borrow().call {
        Callable::Cursor(cursor) => (**cursor).clone(),
        _ => return None,
    };
    let (mut idx, kind) = (cursor.at, cursor.kind);
    let mut out = Vec::new();
    if let Some(data) = cursor.over.as_ref().and_then(|over| i.entries_of(over)) {
        while let Some((k, v)) = data.next(&mut idx) {
            match kind {
                1 => out.push(k.unpack()),
                2 => {
                    out.push(k.unpack());
                    out.push(v.unpack());
                }
                _ => out.push(v.unpack()),
            }
        }
    }
    Some((out, kind == 2))
}
