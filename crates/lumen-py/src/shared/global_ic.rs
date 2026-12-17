//! Inline caches of `GetGlobal` sites, read by the interpreter's fast hook and inline by native
//! code (`Lang::JIT_SLOT_GLOBAL`). Way 0 holds the globals dict the site looked in (its box),
//! way 1 that dict's PEP 509 version tag in the low half and, when the name came from the
//! builtins, the builtins dict's tag in the high half, way 2 the builtins dict's box (0: found
//! in the globals), way 3 the address of the value in its dict entry. A dict keeps its tag until
//! it changes and draws a fresh one from a shared counter at the next request, so equal tags
//! mean the entry still holds the value at that address. Tags past 32 bits leave the site
//! unfilled.

use std::cell::Cell;

#[cfg(feature = "jit")]
use lumen_codegen::{Block, FunctionBuilder, IntCC, MemKind, Type, Value as V};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{SlotLayout, SlotSpec};
use lumen_vm::bytecode::IC_WAYS;
use lumen_vm::exec::IcPages;
use lumen_vm::heap::GcBox;

#[cfg(feature = "jit")]
use super::jit_field::{self, eq_const, guard, OBJ, OBJ_TAG};
use super::lang::PyIc;
#[cfg(feature = "jit")]
use crate::dict::DICT_LAYOUT;
use crate::object::*;

#[inline(always)]
fn way(ic: &Cell<PyIc>, k: usize) -> &Cell<PyIc> {
    // SAFETY: the loop passes a site's first way; k < IC_WAYS.
    unsafe { IcPages::<PyIc, IC_WAYS>::way(ic, k) }
}

fn box_of(o: &Obj) -> u64 {
    o.gc_box() as *const GcBox<Object> as u64
}

/// The version tag dict `d` holds (0: none assigned since its last change).
#[inline(always)]
fn tag_of(d: &Obj) -> Option<u64> {
    let Kind::Dict(dd) = &d.kind else { return None };
    Some(dd.try_borrow().ok()?.version_tag())
}

/// The value the site cached for globals dict `g`, while neither dict changed.
#[inline(always)]
pub fn hit(g: &Obj, builtins: &Obj, ic: &Cell<PyIc>) -> Option<Value> {
    if ic.get().0 != box_of(g) {
        return None;
    }
    let tags = way(ic, 1).get().0;
    let gt = tag_of(g)?;
    if gt == 0 || gt != tags & 0xffff_ffff {
        return None;
    }
    if way(ic, 2).get().0 != 0 {
        let bt = tag_of(builtins)?;
        if bt == 0 || bt != tags >> 32 {
            return None;
        }
    }
    // SAFETY: both tags are unchanged, so the entry still holds the value at the address.
    Some(unsafe { (*(way(ic, 3).get().0 as *const Value)).clone() })
}

/// Look `n` up in `g`, then in `builtins`, and fill the site.
pub fn fill(g: &Obj, builtins: &Obj, n: &Obj, ic: &Cell<PyIc>) -> Option<Value> {
    let (Kind::Dict(gd), Kind::Str(s)) = (&g.kind, &n.kind) else { return None };
    let gd = gd.borrow();
    #[cfg(feature = "jit")]
    jit_field::note_dict(g);
    let set = |tags: u64, b: u64, at: &Value| {
        ic.set(PyIc(box_of(g)));
        way(ic, 1).set(PyIc(tags));
        way(ic, 2).set(PyIc(b));
        way(ic, 3).set(PyIc(at as *const Value as u64));
    };
    if let Some(i) = gd.find_str(s.hash(), &s.s) {
        let e = gd.get(i)?;
        let gt = gd.version();
        if gt <= u32::MAX as u64 {
            set(gt, 0, &e.val);
        }
        return Some(e.val.clone());
    }
    let Kind::Dict(bd) = &builtins.kind else { return None };
    let bd = bd.borrow();
    let e = bd.get(bd.find_str(s.hash(), &s.s)?)?;
    let (gt, bt) = (gd.version(), bd.version());
    if gt <= u32::MAX as u64 && bt <= u32::MAX as u64 {
        set(gt | bt << 32, box_of(builtins), &e.val);
    }
    Some(e.val.clone())
}

/// Guards that dict box `d` is not mutably borrowed and holds version tag `tag`.
#[cfg(feature = "jit")]
fn dict_guard(fb: &mut FunctionBuilder<'_>, d: u64, tag: u64, dl: jit_field::DictLayout, miss: Block) {
    let cell = d as i64 + OBJ as i64 + dl.kind_dict as i64;
    let fa = fb.iconst(Type::I64, cell + dl.pd_flag as i64);
    let flag = fb.load(MemKind::I64, fa, 0);
    let zero = fb.iconst(Type::I64, 0);
    let ok = fb.icmp(IntCC::Sge, flag, zero);
    guard(fb, ok, miss);
    let va = fb.iconst(Type::I64, cell + dl.pd_val as i64 + DICT_LAYOUT.version as i64);
    let v = fb.load(MemKind::I64, va, 0);
    eq_const(fb, v, tag as i64, miss);
}

/// `JIT_SLOT_GLOBAL`'s read: the cached value's address, behind guards that the closure's
/// globals are the cached dict and both tags are unchanged (`upvals`: the closure's upvalues,
/// the globals dict first).
#[cfg(feature = "jit")]
fn get(fb: &mut FunctionBuilder<'_>, cells: *const Cell<PyIc>, _name: *const u8, upvals: V, miss: Block) -> Option<V> {
    // SAFETY: the JIT passes the site's first cell.
    let ic = unsafe { &*cells };
    let g = ic.get().0;
    let dl = jit_field::dict_layout()?;
    if g == 0 {
        return None;
    }
    let (tags, b, at) = (way(ic, 1).get().0, way(ic, 2).get().0, way(ic, 3).get().0);
    let t = fb.load(MemKind::I64U8, upvals, 0);
    eq_const(fb, t, OBJ_TAG, miss);
    let h = fb.load(MemKind::I64, upvals, 8);
    eq_const(fb, h, g as i64, miss);
    dict_guard(fb, g, tags & 0xffff_ffff, dl, miss);
    if b != 0 {
        dict_guard(fb, b, tags >> 32, dl, miss);
    }
    Some(fb.iconst(Type::I64, at as i64))
}

#[cfg(feature = "jit")]
pub(super) const SPEC: SlotSpec<PyIc> = SlotSpec { layout: SlotLayout::Value, class: lumen_codegen::ir::AliasClass::HEAP, get: Some(get), set: None };

#[test]
fn record_training_preserves_a_cached_global_address() {
    use crate::dict::PyDict;
    use lumen_vm::table::record::Hints;
    use std::cell::RefCell;

    let mut table = PyDict::new();
    let Value::Obj(name) = Value::str("x") else { unreachable!() };
    table.insert_new(hash_str("x"), Value::Obj(name.clone()), Value::Int(3));
    table.insert_new(hash_str("y"), Value::str("y"), Value::Float(2.));
    let g = Object::new(Kind::Dict(RefCell::new(table)));
    let Kind::Dict(data) = &g.kind else { unreachable!() };
    let pages = IcPages::<PyIc, IC_WAYS>::new(IC_WAYS);
    let ic = pages.at(0);
    assert!(matches!(fill(&g, &g, &name, ic), Some(Value::Int(3))));
    let hints = Hints::default();
    {
        let mut d = data.borrow_mut();
        let tag = d.version_tag();
        assert_ne!(tag, 0);
        let row = d.candidate().unwrap();
        d.promote(&hints, row);
        assert!(d.row().is_none());
        assert_eq!(d.version_tag(), tag);
        let current = &d.get(0).unwrap().val as *const Value as u64;
        assert_eq!(way(ic, 3).get().0, current);
    }
    assert!(matches!(hit(&g, &g, ic), Some(Value::Int(3))));
    {
        let mut d = data.borrow_mut();
        d.set_val(0, Value::Int(4));
        let row = d.candidate().unwrap();
        d.promote(&hints, row);
        assert!(d.row().is_some());
    }
    assert!(hit(&g, &g, ic).is_none());
}
