//! Attribute inline caches of `GetField` and `Method` sites. Way 0 holds the receiver's type
//! (its address), way 1 the cache kind and, for a heap type, the version tag the type had when
//! the site was filled (`tp_version_tag`: changed by any change to the type or its bases), way 2
//! a `Method` site's function or a `GetField` / `SetField` site's position of the attribute in
//! the instance dict (a hint: the entry there must hold the attribute's name). A hit needs the
//! same type with the same tag, so everything read from the type when the site was filled
//! still holds.

use std::cell::Cell;

use lumen_vm::bytecode::IC_WAYS;
use lumen_vm::exec::IcPages;
use lumen_vm::heap::{Gc, GcBox};

use super::lang::PyIc;
use crate::object::*;
use crate::vm::Interp;
use crate::watch;

/// The attribute lives in the instance dict; the type has nothing by that name.
pub const DICT: u64 = 1;
/// A function or method descriptor on the type, called with the receiver.
pub const METHOD: u64 = 2;
/// A store into the instance dict: the type has nothing by that name (no descriptor, no
/// `__setattr__`).
pub const SET_DICT: u64 = 3;

#[inline(always)]
fn way(ic: &Cell<PyIc>, k: usize) -> &Cell<PyIc> {
    // SAFETY: the loop passes a site's first way; k < IC_WAYS.
    unsafe { IcPages::<PyIc, IC_WAYS>::way(ic, k) }
}

#[inline(always)]
pub fn kind(ic: &Cell<PyIc>) -> u64 {
    way(ic, 1).get().0 >> 32
}

/// The receiver `o` has the site's type, at the tag it was filled with.
#[inline(always)]
pub fn type_matches(it: &Interp, o: &Obj, ic: &Cell<PyIc>) -> bool {
    let want = ic.get().0;
    match &*o.cls {
        Some(c) => {
            if Obj::as_ptr(c) as u64 != want {
                return false;
            }
            let Kind::Type(td) = &c.kind else { return false };
            watch::version_of(td) as u64 == way(ic, 1).get().0 & 0xffff_ffff
        }
        // Built-in types are immutable: the type alone decides.
        None => Obj::as_ptr(&it.kind_type(&o.kind)) as u64 == want,
    }
}

/// A `Method` site's function (a counted reference).
#[inline(always)]
pub fn descr(ic: &Cell<PyIc>) -> Obj {
    let p = way(ic, 2).get().0 as *const GcBox<Object>;
    // SAFETY: filled from a function the type's dict holds; the type matched at the filled
    // tag, so the dict still holds it.
    unsafe {
        Gc::increment_strong_count(p);
        Obj::from_gc(Gc::from_raw(p))
    }
}

#[cfg(feature = "jit")]
/// The version tag the site was filled with.
#[inline(always)]
pub fn tag(ic: &Cell<PyIc>) -> u64 {
    way(ic, 1).get().0 & 0xffff_ffff
}

/// A `GetField` / `SetField` site's dict position hint.
#[inline(always)]
pub fn hint(ic: &Cell<PyIc>) -> usize {
    way(ic, 2).get().0 as usize
}

/// Whether dict key `k` is the attribute name `n` (the same object, or an equal exact `str`).
#[inline(always)]
pub fn key_is(k: &Value, n: &Obj) -> bool {
    match k {
        Value::Obj(ko) => {
            Obj::ptr_eq(ko, n)
                || matches!((&ko.kind, &n.kind), (Kind::Str(a), Kind::Str(b)) if ko.cls.is_none() && a.s == b.s)
        }
        _ => false,
    }
}

/// The position of attribute `n` in dict `d`, by the site's hint or a lookup (which refreshes
/// the hint).
#[inline(always)]
pub fn dict_pos(d: &crate::dict::PyDict, n: &Obj, ic: &Cell<PyIc>) -> Option<usize> {
    let h = hint(ic);
    if let Some(row) = d.row() {
        if row.key(h).is_some_and(|k| Obj::ptr_eq(k, n) || k.as_str_kind() == n.as_str_kind()) {
            return Some(h);
        }
    } else if d.get(h).is_some_and(|e| key_is(&e.key, n)) {
        return Some(h);
    }
    let Kind::Str(s) = &n.kind else { return None };
    let i = d.find_str(s.hash(), &s.s)?;
    way(ic, 2).set(PyIc(i as u64));
    Some(i)
}

/// The site's type key and tag for receiver `o`, if `o`'s type can be cached.
fn key(it: &Interp, o: &Obj) -> Option<(u64, u64)> {
    match &*o.cls {
        Some(c) => {
            let Kind::Type(td) = &c.kind else { return None };
            Some((Obj::as_ptr(c) as u64, watch::assign_version(td) as u64))
        }
        None => Some((Obj::as_ptr(&it.kind_type(&o.kind)) as u64, 0)),
    }
}

fn fill(ic: &Cell<PyIc>, ty: u64, kind: u64, tag: u64, descr: u64) {
    ic.set(PyIc(ty));
    way(ic, 1).set(PyIc(kind << 32 | tag));
    way(ic, 2).set(PyIc(descr));
}

/// After `obj.name` was read (`kind` [`DICT`]) or stored ([`SET_DICT`]): cache it when it
/// lives in a plain instance's dict and the type has nothing by that name.
pub fn fill_dict(it: &mut Interp, obj: &Value, name: &Obj, ic: &Cell<PyIc>, kind: u64) {
    let Value::Obj(o) = obj else { return };
    if !matches!(o.kind, Kind::Instance) || name.as_str_kind().is_none_or(|n| n.starts_with("__")) {
        return;
    }
    let Some(cls) = o.cls.clone() else { return };
    if it.hooks_of(&cls) != 0 || it.lookup_mro_name(&cls, name).is_some() {
        return;
    }
    let pos = {
        let d = o.dict.borrow();
        let Some(Value::Obj(d)) = d.as_ref().map(|d| Value::Obj(d.clone())) else { return };
        let Kind::Dict(dd) = &d.kind else { return };
        if d.cls.is_some() {
            return;
        }
        #[cfg(feature = "jit")]
        super::jit_field::note_layout(o, &cls, &d);
        let Kind::Str(s) = &name.kind else { return };
        let dd = dd.borrow();
        match dd.find_str(s.hash(), &s.s) {
            Some(i) => i,
            None => return,
        }
    };
    if let Some((ty, tag)) = key(it, o) {
        fill(ic, ty, kind, tag, pos as u64);
    }
}

/// After `obj.name` was found to be method `m` (see [`Interp::method_descr`]).
pub fn fill_method(it: &mut Interp, obj: &Value, m: &Obj, ic: &Cell<PyIc>) {
    let Value::Obj(o) = obj else { return };
    if let Some((ty, tag)) = key(it, o) {
        fill(ic, ty, METHOD, tag, m.gc_box() as *const GcBox<Object> as u64);
    }
}
