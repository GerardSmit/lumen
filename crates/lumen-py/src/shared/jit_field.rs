//! `Lang::JIT_RECORD_FIELD`: attribute reads and stores of plain instances and modules emitted as IR from the
//! site's attribute cache (`attr_ic`). The guards repeat what the cache's fast hook checks: the
//! receiver's type and its version tag (with the type-cache epoch), the instance dict not
//! mutably borrowed, and the dict entry at the cached position live and keyed by the site's
//! name (by identity). Stores also need a dict nobody watches; they reset its version tag.

use std::cell::{Cell, RefCell};
use std::sync::OnceLock;

use lumen_codegen::{BinaryOp, Block, FunctionBuilder, IntCC, MemKind, Type, Value as V};
use lumen_vm::bytecode::jit::{record::{Locations, Numeric, NumericPath}, vec_layout};
use lumen_vm::heap::GcBox;
use lumen_vm::table::{Entry, OrderedMap};

use super::attr_ic;
use super::lang::PyIc;
use crate::dict::{DictLayout as StorageLayout, PyDict, Row, DICT_LAYOUT};
use crate::object::*;

/// Layout facts measured from live objects (enum payload and `RefCell` field offsets are not
/// fixed by the language).
struct Layout {
    /// The `Kind::Type` payload within an `Object`.
    kind_type: usize,
    /// `Object::dict` (`RefCell<Option<Obj>>`): borrow flag and value.
    od_flag: usize,
    od_val: usize,
}

static LAYOUT: OnceLock<Option<Layout>> = OnceLock::new();

/// Where a dict object keeps its `PyDict`, measured from a live one.
#[derive(Clone, Copy)]
pub(super) struct DictLayout {
    /// The `Kind::Dict` payload (`RefCell<PyDict>`) within an `Object`.
    pub kind_dict: usize,
    /// Its borrow flag and value.
    pub pd_flag: usize,
    pub pd_val: usize,
}

static DICT_LAY: OnceLock<Option<DictLayout>> = OnceLock::new();

/// Record the dict layout from dict object `d`.
pub(super) fn note_dict(d: &Object) {
    let Kind::Dict(dd) = &d.kind else { return };
    DICT_LAY.get_or_init(|| {
        let kind_dict = dd as *const RefCell<PyDict> as usize - d as *const Object as usize;
        let (pd_flag, pd_val) = refcell(dd)?;
        Some(DictLayout { kind_dict, pd_flag, pd_val })
    });
}

/// The dict layout, once a dict was recorded.
pub(super) fn dict_layout() -> Option<DictLayout> {
    *DICT_LAY.get()?
}

/// `(flag, value)` offsets of a `RefCell<T>` (a flag word and the value).
fn refcell<T>(c: &RefCell<T>) -> Option<(usize, usize)> {
    if size_of::<usize>() != 8 {
        return None;
    }
    let base = c as *const RefCell<T> as usize;
    let val = c.as_ptr() as usize - base;

    if std::mem::size_of::<RefCell<T>>() != std::mem::size_of::<T>().next_multiple_of(8) + 8 {
        return None;
    }
    let flag = if val == 0 { std::mem::size_of::<T>().next_multiple_of(8) } else { 0 };
    if val != 0 && val != 8 {
        return None;
    }
    // A shared borrow adds one to the flag word.
    // SAFETY: inside the cell, which is live.
    let read = || unsafe { *((base + flag) as *const isize) };
    let before = read();
    let b = c.try_borrow().ok()?;
    let seen = read();
    drop(b);
    (seen == before + 1).then_some((flag, val))
}

/// Record the layout from an instance `o` of heap type `cls` whose dict is `d` (attribute
/// cache fills, before any site can be compiled with a filled cache).
pub(super) fn note_layout(o: &Object, cls: &Object, d: &Object) {
    note_dict(d);
    let Kind::Type(td) = &cls.kind else { return };
    LAYOUT.get_or_init(|| {
        let kind_type = td as *const TypeData as usize - cls as *const Object as usize;
        let (od_flag, od_val) = refcell(&o.dict)?;
        Some(Layout { kind_type, od_flag, od_val })
    });
}

pub(super) const OBJ: i32 = GcBox::<Object>::VALUE_OFFSET as i32;
const CLS: i32 = std::mem::offset_of!(Object, cls) as i32;
const DICT: i32 = std::mem::offset_of!(Object, dict) as i32;
const VERSION: i32 = std::mem::offset_of!(TypeData, version) as i32;
const ENTRY: i64 = std::mem::size_of::<Entry<Value, Value>>() as i64;
const KEY: i32 = std::mem::offset_of!(Entry<Value, Value>, key) as i32;
const VAL: i32 = std::mem::offset_of!(Entry<Value, Value>, val) as i32;
pub(super) const OBJ_TAG: i64 = 7;

pub(super) fn guard(fb: &mut FunctionBuilder<'_>, ok: V, miss: Block) {
    fb.guard(ok, miss);
}

pub(super) fn eq_const(fb: &mut FunctionBuilder<'_>, v: V, c: i64, miss: Block) {
    let k = fb.iconst(Type::I64, c);
    let ok = fb.icmp(IntCC::Eq, v, k);
    guard(fb, ok, miss);
}

pub(super) fn add(fb: &mut FunctionBuilder<'_>, v: V, c: i64) -> V {
    let k = fb.iconst(Type::I64, c);
    fb.binary(BinaryOp::Iadd, v, k)
}

/// Probe the internal borrow and value offsets only when numeric bindings
/// have been used. Unrelated Python programs keep the ordinary field JIT.
static ROW: OnceLock<Option<(usize, usize)>> = OnceLock::new();

pub(crate) fn note_records() {
    ROW.get_or_init(|| refcell(&RefCell::new(Row::default())));
}

fn numeric(fb: &mut FunctionBuilder, pd: V, layout: (usize, usize), miss: Block, store: bool) -> Numeric {
    let (flag, val) = layout;
    let off = DICT_LAYOUT.record;
    let flag = fb.load(MemKind::I64, pd, (off + flag) as i32);
    let zero = fb.iconst(Type::I64, 0);
    let ok = fb.icmp(if store { IntCC::Eq } else { IntCC::Sge }, flag, zero);
    guard(fb, ok, miss);
    Numeric {
        row: add(fb, pd, (off + val) as i64),
        version: store.then(|| add(fb, pd, DICT_LAYOUT.version as i64)),
    }
}

/// A common Python dict guard for attribute and subscript access.
fn dict(fb: &mut FunctionBuilder, d: V, dl: DictLayout, miss: Block, store: bool) -> V {
    let dcls = fb.load(MemKind::I64, d, OBJ + CLS);
    eq_const(fb, dcls, 0, miss);
    let dd = add(fb, d, OBJ as i64 + dl.kind_dict as i64);
    let dflag = fb.load(MemKind::I64, dd, dl.pd_flag as i32);
    let zero = fb.iconst(Type::I64, 0);
    let ok = fb.icmp(if store { IntCC::Eq } else { IntCC::Sge }, dflag, zero);
    guard(fb, ok, miss);
    let pd = add(fb, dd, dl.pd_val as i64);
    if store {
        let w = fb.load(MemKind::I64U8, pd, DICT_LAYOUT.watch as i32);
        eq_const(fb, w, 0, miss);
    }
    pd
}

/// The ordinary entry address and optional packed arm under one set of type guards.
pub(super) fn entry(fb: &mut FunctionBuilder<'_>, cells: *const Cell<PyIc>, name: *const u8, obj: V, miss: Block, store: bool) -> Option<Locations> {
    // SAFETY: the JIT passes the site's first cell and the address of its name constant.
    let (ic, name) = unsafe { (&*cells, &*(name as *const Value)) };
    let want = if store { attr_ic::SET_DICT } else { attr_ic::DICT };

    if attr_ic::kind(ic) != want {
        return None;
    }

    let lay = LAYOUT.get()?.as_ref()?;
    let dl = dict_layout()?;
    let Value::Obj(n) = name else { return None };
    if n.cls.is_some() || !matches!(n.kind, Kind::Str(_)) {
        return None;
    }
    // The cache keys the type by its payload address; `cls` holds the handle (box) word.
    let ty = PyIc::word(ic, 0).get() as i64 - OBJ as i64;
    let epoch = crate::watch::current_epoch();
    let version = ((epoch as u64) << 32 | attr_ic::tag(ic)) as i64;
    let pos = attr_ic::hint(ic) as i64;
    let (vec_ptr, vec_len) = vec_layout();

    let t = fb.load(MemKind::I64U8, obj, 0);
    eq_const(fb, t, OBJ_TAG, miss);
    let h = fb.load(MemKind::I64, obj, 8);
    let cls = fb.load(MemKind::I64, h, OBJ + CLS);
    if attr_ic::tag(ic) == 0 {
        // The built-in type that has sites is that of modules.
        eq_const(fb, cls, 0, miss);
        let kind = fb.load(MemKind::I64U8, h, OBJ + std::mem::offset_of!(Object, kind) as i32);
        eq_const(fb, kind, MODULE_KIND as i64, miss);
    } else {
        eq_const(fb, cls, ty, miss);
        let v = fb.load(MemKind::I64, cls, OBJ + lay.kind_type as i32 + VERSION);
        eq_const(fb, v, version, miss);
        let ea = fb.iconst(Type::I64, &crate::watch::JIT_EPOCH as *const _ as i64);
        let e = fb.load(MemKind::I64U32, ea, 0);
        eq_const(fb, e, epoch as i64, miss);
    }

    let flag = fb.load(MemKind::I64, h, OBJ + DICT + lay.od_flag as i32);
    let zero = fb.iconst(Type::I64, 0);
    let ok = fb.icmp(IntCC::Sge, flag, zero);
    guard(fb, ok, miss);
    let d = fb.load(MemKind::I64, h, OBJ + DICT + lay.od_val as i32);
    let ok = fb.icmp(IntCC::Ne, d, zero);
    guard(fb, ok, miss);
    let pd = dict(fb, d, dl, miss, store);
    let storage = fb.load(MemKind::I64U8, pd, DICT_LAYOUT.kind as i32);
    let key = fb.iconst(Type::I64, n.gc_box() as *const GcBox<Object> as i64);
    let packed = if let Some(&Some(layout)) = ROW.get() {
        let table = fb.iconst(Type::I64, i64::from(StorageLayout::TABLE));
        let ordinary = fb.icmp(IntCC::Eq, storage, table);
        let identity = fb.iconst(Type::I64, crate::dict::key_id(n) as i64);
        Numeric::field::<Obj>(fb, ordinary, pos as usize, identity, miss, |fb| {
            eq_const(fb, storage, i64::from(StorageLayout::RECORD), miss);
            numeric(fb, pd, layout, miss, store)
        })
    } else {
        eq_const(fb, storage, i64::from(StorageLayout::TABLE), miss);
        None
    };
    let ents = fb.load(MemKind::I64, pd, DICT_LAYOUT.entries as i32 + vec_ptr);
    let len = fb.load(MemKind::I64, pd, DICT_LAYOUT.entries as i32 + vec_len);
    let p = fb.iconst(Type::I64, pos);
    let ok = fb.icmp(IntCC::Ult, p, len);
    guard(fb, ok, miss);
    let at = add(fb, ents, pos * ENTRY);
    let meta = fb.load(MemKind::I64, at, 0);
    let bits = fb.iconst(Type::I64, OrderedMap::<Value, Value>::STATE_BITS as i64);
    let state = fb.binary(BinaryOp::Band, meta, bits);
    eq_const(fb, state, 0, miss);
    let kt = fb.load(MemKind::I64U8, at, KEY);
    eq_const(fb, kt, OBJ_TAG, miss);
    let kp = fb.load(MemKind::I64, at, KEY + 8);
    let same = fb.icmp(IntCC::Eq, kp, key);
    guard(fb, same, miss);
    if store {
        fb.store(MemKind::I64, pd, zero, DICT_LAYOUT.version as i32);
    }
    Some(Locations { ordinary: add(fb, at, VAL as i64), packed })
}

/// Only an exact builtin dict and a proven equal exact string key qualify.
pub(super) fn index(fb: &mut FunctionBuilder<'_>, obj: V, key: V, miss: Block, store: bool) -> Option<NumericPath> {
    let layout = (*ROW.get()?)?;
    let dl = dict_layout()?;
    let kt = fb.load(MemKind::I64U8, key, 0);
    eq_const(fb, kt, OBJ_TAG, miss);
    let tag = fb.load(MemKind::I64U8, obj, 0);
    eq_const(fb, tag, OBJ_TAG, miss);
    let d = fb.load(MemKind::I64, obj, 8);
    let kind = fb.load(MemKind::I64U8, d, OBJ + std::mem::offset_of!(Object, kind) as i32);
    eq_const(fb, kind, DICT_KIND as i64, miss);
    let pd = dict(fb, d, dl, miss, store);
    let storage = fb.load(MemKind::I64U8, pd, DICT_LAYOUT.kind as i32);
    eq_const(fb, storage, i64::from(StorageLayout::RECORD), miss);
    let k = fb.load(MemKind::I64, key, 8);
    let cls = fb.load(MemKind::I64, k, OBJ + CLS);
    eq_const(fb, cls, 0, miss);
    let offset = OBJ + std::mem::offset_of!(Object, kind) as i32;
    let kind = fb.load(MemKind::I64U8, k, offset);
    eq_const(fb, kind, STR_KIND as i64, miss);
    let header = fb.load(MemKind::I64, k, offset + STR_CORE as i32);
    let id = lumen_vm::bytecode::jit::record::string_identity(fb, k, header);
    Some(numeric(fb, pd, layout, miss, store).index::<Obj>(fb, id, miss))
}

const _: () = assert!(std::mem::size_of::<Value>() == 16);
