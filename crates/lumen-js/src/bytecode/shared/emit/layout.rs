//! Inline fast paths over the engine's object layouts, emitted as IR for the shared JIT (see
//! `Lang::JIT_ELEM` / `JIT_FIELD` in `super::super::lang`): element reads and writes on dense
//! arrays, `.length` of arrays and strings, and shape-guarded property loads, stores and
//! creations baked from a site's inline cache. Offsets are computed from the
//! Rust types (`offset_of!` / const asserts), never hand-written.
//!
//! Every emitter takes `v`, the [`PTR`]-typed *address of a `Value`* (a slot or a `frame.stack` entry, any
//! tag), and a `miss` block. It emits guards that branch to `miss` (with no arguments) whenever
//! the fast path does not apply, and returns with the builder positioned in a fresh block where
//! the fast path succeeded. The caller owns `miss` (creates it, emits the slow path there, and
//! seals it after the emitter returned). Emitters never call helpers, never allocate, never run
//! JS, and never change refcounts; they read (or overwrite trivially-droppable) memory only.
//!
//! # Layouts relied on
//!
//! Every address is [`PTR`]-typed and loaded with [`PTR_MEM`] (pointers are 32-bit on wasm32);
//! every offset and size comes from `offset_of!` / `size_of` or a probe on this target.
//!
//! - `Value::Obj(Gc)`: the payload word is the `ObjCell` address; the `Object` sits at
//!   `GC_VALUE_OFFSET`, with a `u16` borrow state in the box header (`GC_BORROW_OFFSET`). Reads
//!   require no live mutable borrow (state below `BORROW_MUT`), writes require no borrow at all
//!   (state == 0) — a borrow held across a JIT call anywhere up the
//!   stack only costs a miss, never an aliasing violation.
//! - `Object::exotic` is `repr(u8)` with declared discriminants; `Object::ic_plain` is a
//!   `Cell<bool>` byte, cleared on every object whose behavior lives in an interpreter side
//!   table (proxies, typed arrays, module namespaces), which is what lets the element paths skip
//!   `Interp::plain_for_elems`' namespace hash lookups.
//! - `Props` (`value::props::PropsLayout`): the `EntryVec` (pointer, `u32` len, `u32` cap),
//!   the `u32` shape id, `Option<Rc<Shape>>` (one nullable word; `len_slot` at a measured
//!   distance), and the nullable, tagged sidecar `DenseBuffers` pointer: the packed elements'
//!   pointer and `u32` length (in-box slots or a heap buffer alike), and the nullable classic
//!   storage box with the `Vec<u32>` slot map, the `Vec<f64>` numeric mirror and its flags.
//!   `Vec`'s field order is private to std and measured per element type (`vec_layout`).
//! - `Property`: NaN-boxed value word (`PACK_*` tags in the top 16 bits, numbers as raw f64
//!   bits with NaN canonicalized) plus a meta word whose low bits are the descriptor flags.
//! - `LStr`: pointer to a header with a `u32` UTF-8 byte length and a `u32` capacity whose top
//!   bit is the all-ASCII hint (byte length == UTF-16 length only when it is set).
//!
//! Typed arrays keep their element kind, offset and length in `Interp::typed_arrays` and their
//! bytes in `Interp::array_buffers`, both hash maps keyed by object / buffer pointer, so nothing
//! is reachable from the object itself. They have `ic_plain` clear, so every emitter here
//! misses on them, except the typed-array element emitters at the end of this section, which
//! look the view up in the element window (`builtins::typedarray`).

use super::{PTR, PTR_MEM, TAG_OBJ, TAG_STR, VALUE_PAYLOAD};
#[cfg(feature = "jit")]
use crate::fasthash::FastMap;
use crate::value::{
    Exotic, JsPack, Object, Property, MIRROR_HOLE, PACK_BIGINT,
    PACK_BOOL, PACK_EMPTY, PACK_NULL, PACK_OBJ, PACK_STR, PACK_SYM, PACK_UNDEFINED,
    PROPERTY_META_OFFSET, PROPERTY_PACKED_OFFSET, PROP_ACCESSOR, PROP_WRITABLE,
};
use lumen_codegen::{
    BinaryOp, Block, ConvOp, FloatCC, FunctionBuilder, IntCC, MemKind, Type, Value as IrValue,
};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::Steady;
use lumen_vm::bytecode::jit::ViewKinds;
use lumen_vm::table::entry_vec::{INLINE_FLAG, RECORD_SLOTS};
use std::sync::OnceLock;

// Zero-extending load of a `u32` field into a pointer-typed (`PTR`) IR value.
#[cfg(target_pointer_width = "64")]
const PTR_U32: MemKind = MemKind::I64U32;
#[cfg(target_pointer_width = "32")]
const PTR_U32: MemKind = MemKind::I32;

/// The alias class of value words (properties, elements, iterator record parts).
/// The value words of variables' cells.
pub(crate) const CELLS: lumen_codegen::ir::AliasClass = super::mem::CELL;
/// What says of an object which kind of callable, cell or record it is.
pub(crate) const HEADERS: lumen_codegen::ir::AliasClass = super::mem::OBJ;
/// What making or refilling a record writes.
pub(crate) const RECORD_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::RECORD_WRITES;
pub(crate) const LOOP_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::LOOP_WRITES;
/// The memory entering a typed array into the element window writes.
pub(crate) const WINDOWS: &[lumen_codegen::ir::AliasClass] = &[super::mem::TAW, super::mem::TST, super::mem::RC];
pub(crate) const ELEMENT_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::ELEMENT_WRITES;
pub(crate) const PROPERTY_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::PROPERTY_WRITES;
pub(crate) const ENTRY_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::ENTRY_WRITES;
pub(crate) const KEY_MEMO: &[lumen_codegen::ir::AliasClass] = super::mem::KEY_MEMO;
pub(crate) const VIEW_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::VIEW_WRITES;

const JS_PACK: lumen_vm::value::PackLayoutInfo = <JsPack as lumen_vm::value::PackSpec>::LAYOUT;
const PACK_PAYLOAD: u64 = JS_PACK.payload_mask;
const PACK_CANON_NAN: u64 = JS_PACK.canon_nan;
const _: () = assert!(
    PACK_PAYLOAD == 0x0000_ffff_ffff_ffff
        && PACK_CANON_NAN == 0x7ff8_0000_0000_0000
        && JS_PACK.tag_shift == 48
        && JS_PACK.word_size == 8
        && JS_PACK.hole == PACK_EMPTY
);

// The NaN-box tags, as the top 16 bits of a property's value word. Numbers are every word whose
// top 16 bits, sign masked off, lie below the first tag (`PACK_UNDEFINED`); the one negative
// tag (`PACK_OBJ`) masks onto that first tag, so `(top & 0x7fff) < TOP_UNDEFINED` is "Num".
const TOP_UNDEFINED: i64 = (PACK_UNDEFINED >> 48) as i64;
const TOP_EMPTY: i64 = (PACK_EMPTY >> 48) as i64;
const TOP_NULL: i64 = (PACK_NULL >> 48) as i64;
const TOP_BOOL: i64 = (PACK_BOOL >> 48) as i64;
const TOP_BIGINT: i64 = (PACK_BIGINT >> 48) as i64;
const TOP_SYM: i64 = (PACK_SYM >> 48) as i64;
const TOP_OBJ: i64 = (PACK_OBJ >> 48) as i64;

const _: () = {
    // Every tag sits at or above the number cut-off once the sign is masked off, and the
    // refcounted tags are exactly BIGINT..=SYM plus OBJ.
    assert!(TOP_UNDEFINED == 0x7ff9);
    assert!((TOP_OBJ & 0x7fff) == TOP_UNDEFINED);
    assert!(TOP_EMPTY > TOP_UNDEFINED && TOP_NULL > TOP_UNDEFINED && TOP_BOOL > TOP_UNDEFINED);
    assert!(TOP_BIGINT + 1 == (PACK_STR >> 48) as i64 && (PACK_STR >> 48) as i64 + 1 == TOP_SYM);
    assert!(TOP_SYM == 0x7fff);
    // The canonical NaN is itself a number word.
    assert!(((PACK_CANON_NAN >> 48) as i64 & 0x7fff) + 1 == TOP_UNDEFINED);
    assert!((MIRROR_HOLE >> 48) as i64 & 0x7fff < TOP_UNDEFINED);
};

/// Every offset the emitters use, measured once. Object / props offsets are relative to the
/// `Gc` handle word, `dense_*` to the sidecar `DenseBuffers`, `shape_len_slot` to the
/// `Rc<Shape>` handle word.
struct Layout {
    borrow: i32,
    exotic: i32,
    ic_plain: i32,
    entries_ptr: i32,
    entries_len: i32,
    entries_cap: i32,
    shape: i32,
    /// The `u32` capacity's slot-count bits.
    cap_slots: u32,
    shape_rc: i32,
    shape_len_slot: i32,
    /// From the `Rc<Shape>` handle word to its strong count.
    shape_strong: i32,
    /// `Props::proto_flag` and `Object::extensible` (bool bytes).
    proto_flag: i32,
    extensible: i32,
    elems: i32,
    /// Tag bits of the sidecar word (masked off before use).
    elems_tag: i64,
    /// `Props::elem_mode` and `Props::has_far` (bool bytes).
    elem_mode: i32,
    has_far: i32,
    /// Packed first-element pointer (null = not packed) / `u32` length and capacity / `flat`
    /// (a bool byte), in the sidecar.
    packed_ptr: i32,
    packed_len: i32,
    packed_cap: i32,
    packed_flat: i32,
    prop_size: i64,
    prop_packed: i32,
    prop_meta: i32,
    str_len: i32,
    str_cap: i32,
    /// `Object::proto` (`Option<Gc>`: a nullable handle word).
    proto: i32,
}

/// `(pointer word, length word)` byte offsets inside a `Vec<T>`, measured on a vector whose
/// pointer, length (1) and capacity (>= 4) are pairwise distinct. `None` if ambiguous.
pub(crate) fn vec_layout<T>(one: T) -> Option<(usize, usize)> {
    if std::mem::size_of::<Vec<T>>() != 3 * std::mem::size_of::<usize>() {
        return None;
    }
    let mut v = Vec::with_capacity(4);
    v.push(one);
    if v.capacity() < 2 {
        return None;
    }
    let words: [usize; 3] = unsafe { std::mem::transmute_copy(&v) };
    let find = |x: usize| {
        let mut hits = (0..3).filter(|&w| words[w] == x);
        match (hits.next(), hits.next()) {
            (Some(w), None) => Some(w * std::mem::size_of::<usize>()),
            _ => None,
        }
    };
    Some((find(v.as_ptr() as usize)?, find(1)?))
}

fn layout() -> Option<&'static Layout> {
    static LAYOUT: OnceLock<Option<Layout>> = OnceLock::new();
    LAYOUT
        .get_or_init(|| {
            let (obj, borrow) = (
                crate::value::GC_VALUE_OFFSET,
                crate::value::GC_BORROW_OFFSET,
            );
            let p = crate::value::jit_props_layout()?;
            let props = obj + std::mem::offset_of!(Object, props);
            let i = |x: usize| i32::try_from(x).ok();
            Some(Layout {
                borrow: i(borrow)?,
                exotic: i(obj + std::mem::offset_of!(Object, exotic))?,
                ic_plain: i(obj + std::mem::offset_of!(Object, ic_plain))?,
                entries_ptr: i(props + p.entries_ptr)?,
                entries_len: i(props + p.entries_len)?,
                entries_cap: i(props + p.entries_cap)?,
                shape: i(props + p.shape)?,
                shape_rc: i(props + p.shape_rc)?,
                shape_len_slot: i(p.shape_len_slot)?,
                shape_strong: i(p.shape_strong)?,
                cap_slots: p.cap_slots,
                proto_flag: i(props + p.proto_flag)?,
                extensible: i(obj + std::mem::offset_of!(Object, extensible))?,
                elems: i(props + p.elems)?,
                elems_tag: p.elems_tag as i64,
                packed_ptr: i(p.packed_ptr)?,
                packed_len: i(p.packed_len)?,
                packed_cap: i(p.packed_cap)?,
                packed_flat: i(p.packed_flat)?,
                elem_mode: i(props + p.elem_mode)?,
                has_far: i(props + p.has_far)?,
                prop_size: std::mem::size_of::<Property>() as i64,
                prop_packed: i(PROPERTY_PACKED_OFFSET)?,
                prop_meta: i(PROPERTY_META_OFFSET)?,
                str_len: i(crate::lstr::LSTR_LEN_OFFSET)?,
                str_cap: i(crate::lstr::LSTR_CAP_OFFSET)?,
                proto: i(obj + std::mem::offset_of!(Object, proto))?,
            })
        })
        .as_ref()
}

// ----- IR helpers ------------------------------------------------------------------------------

/// Bytes per packed element: one NaN-boxed word.
const ELEM_SIZE: i64 = std::mem::size_of::<crate::value::PackedValue>() as i64;

/// Continue in a fresh block when `ok` (I32) is non-zero, else branch to `miss`.
pub(crate) fn guard(fb: &mut FunctionBuilder, ok: IrValue, miss: Block) {
    fb.guard(ok, miss);
}

fn cmp_imm(fb: &mut FunctionBuilder, cc: IntCC, ty: Type, a: IrValue, imm: i64) -> IrValue {
    let b = fb.iconst(ty, imm);
    fb.icmp(cc, a, b)
}

fn bin_imm(fb: &mut FunctionBuilder, op: BinaryOp, ty: Type, a: IrValue, imm: i64) -> IrValue {
    let b = fb.iconst(ty, imm);
    fb.binary(op, a, b)
}

/// No layout: jump to `miss` and continue in an unreachable block (the caller keeps emitting
/// its hit path there; nothing reaches it).
fn always_miss(fb: &mut FunctionBuilder, miss: Block) {
    fb.jump(miss, &[]);
    let dead = fb.create_block();
    fb.seal_block(dead);
    fb.switch_to_block(dead);
}

/// Guard `v` holds an object (`write`: whose cell is not borrowed) and return its `Gc` handle
/// word. The engine holds no exclusive borrow of an object while script runs.
///
/// Loads of an object's own header fields and of its element storage's are `stable` (see
/// `MemFlags`): the object's tag and the storage pointers they are reached through make them
/// valid. Loads at an index (a slot map entry, a property's meta word) are not.
fn object(fb: &mut FunctionBuilder, l: &Layout, v: IrValue, miss: Block, write: bool) -> IrValue {
    let tag = fb.load(MemKind::I32U8, v, 0);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
    guard(fb, is_obj, miss);
    let gc = fb.load(PTR_MEM, v, VALUE_PAYLOAD);
    if write {
        unborrowed(fb, l, gc, miss);
    }
    gc
}

/// Guard that the object at `gc` is not borrowed, and that nothing watches it.
fn unborrowed(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) {
    let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
    let free = cmp_imm(fb, IntCC::Eq, Type::I32, flag, 0);
    guard(fb, free, miss);
}

/// Whether a match of the shape id `shape` alone proves an ordinary object whose named entries
/// are all writable data properties of its own (see `value::props::shapes::SHAPE_ODD`).
fn telling(shape: u32) -> bool {
    shape & crate::value::JIT_SHAPE_ODD == 0
}

/// Guard the object's `exotic` byte is one of `kinds` and its `ic_plain` byte is set.
fn exotic_is(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, kinds: &[Exotic], miss: Block) {
    // Both bytes at once, without the one bit that two kinds differ in.
    let differ = match *kinds {
        [_] => Some(0),
        [a, b] => Some(a as u8 ^ b as u8).filter(|d| d.is_power_of_two()),
        _ => None,
    };
    let both = cfg!(target_endian = "little") && l.ic_plain & 1 == 0 && l.exotic == l.ic_plain + 1;
    if let Some(differ) = differ.filter(|_| both) {
        let mut word = fb.load_with(MemKind::I32U16, gc, l.ic_plain, super::mem::obj());
        if differ != 0 {
            word = bin_imm(fb, BinaryOp::Band, Type::I32, word, !(i64::from(differ) << 8));
        }
        let want = i64::from(kinds[0] as u8 & !differ) << 8 | 1;
        let ok = cmp_imm(fb, IntCC::Eq, Type::I32, word, want);
        return guard(fb, ok, miss);
    }
    let ex = fb.load_with(MemKind::I32U8, gc, l.exotic, super::mem::obj());
    let mut ok = None;
    for &k in kinds {
        let c = cmp_imm(fb, IntCC::Eq, Type::I32, ex, k as u8 as i64);
        ok = Some(match ok {
            None => c,
            Some(prev) => fb.binary(BinaryOp::Bor, prev, c),
        });
    }
    // `ic_plain` is a bool byte: exactly 0 or 1.
    let plain = fb.load_with(MemKind::I32U8, gc, l.ic_plain, super::mem::obj());
    let ok = fb.binary(BinaryOp::Band, ok.expect("at least one kind"), plain);
    guard(fb, ok, miss);
}

/// I32 1 when the NaN-boxed word `bits` is a number.
pub(crate) fn is_num_bits(fb: &mut FunctionBuilder, bits: IrValue) -> IrValue {
    JS_PACK.emit_is_number(fb, bits)
}

/// The sidecar `DenseBuffers` pointer, guarded non-null (no sidecar = no elements), with its
/// tag bits masked off.
fn dense(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) -> IrValue {
    let d = fb.load_with(PTR_MEM, gc, l.elems, super::mem::obj());
    let present = cmp_imm(fb, IntCC::Ne, PTR, d, 0);
    guard(fb, present, miss);
    bin_imm(fb, BinaryOp::Band, PTR, d, !l.elems_tag)
}

/// The address of the word of own element `i` in the packed storage `d`, a plain data property when
/// it is no hole (`Empty`). Misses when it is not there: out of range, or an array whose elements
/// need descriptors or are far apart, which keeps none packed.
fn packed_element(fb: &mut FunctionBuilder, l: &Layout, d: IrValue, i: IrValue, miss: Block) -> IrValue {
    let len = fb.load_with(PTR_U32, d, l.packed_len, super::mem::dense());
    fb.guard_in_bounds(i, len, miss);
    let base = fb.load_with(PTR_MEM, d, l.packed_ptr, super::mem::dense());
    fb.scaled_addr(base, i, ELEM_SIZE)
}

/// Guard `prop` is a data property (no accessor) holding a number; return it as F64.
fn data_num(fb: &mut FunctionBuilder, l: &Layout, prop: IrValue, miss: Block) -> IrValue {
    let meta = fb.load_with(PTR_MEM, prop, l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    let bits = fb.load_with(MemKind::I64, prop, l.prop_packed, super::mem::val());
    let num = is_num_bits(fb, bits);
    guard(fb, num, miss);
    fb.load_with(MemKind::F64, prop, l.prop_packed, super::mem::val())
}

// ----- emitters --------------------------------------------------------------------------------

/// `v[index]`'s NaN-boxed word for a dense element of a plain array or ordinary object that
/// is a data property holding anything but a hole (`index` F64, guarded integral).
/// The word is borrowed from the element: nothing is retained.
pub(crate) fn elem_get_word(
    fb: &mut FunctionBuilder,
    v: IrValue,
    index: IrValue,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    let gc = object(fb, l, v, miss, false);
    exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array], miss);
    let i = fb.index_from_f64(index, PTR, miss);
    let d = dense(fb, l, gc, miss);
    let word = packed_element(fb, l, d, i, miss);
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let hole = cmp_imm(fb, IntCC::Ne, Type::I64, top, TOP_EMPTY);
    guard(fb, hole, miss);
    bits
}

/// The element `index` of the array or plain object `v` when it is packed and its value needs no drop:
/// the address of its word, and the element storage.
fn plain_element(fb: &mut FunctionBuilder, l: &Layout, v: IrValue, index: IrValue, miss: Block) -> (IrValue, IrValue) {
    let gc = object(fb, l, v, miss, true);
    exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array], miss);
    let i = fb.index_from_f64(index, PTR, miss);
    let d = dense(fb, l, gc, miss);
    (packed_element(fb, l, d, i, miss), d)
}

/// The packed elements of the storage `d` may hold a handle from here on: they are released and
/// copied one by one.
fn holds_handles(fb: &mut FunctionBuilder, l: &Layout, d: IrValue) {
    let no = fb.iconst(Type::I32, 0);
    fb.store_with(MemKind::I32U8, d, no, l.packed_flat, super::mem::proof());
}

/// `ElemPlainRef::at`: the word [`plain_element`] finds, which is none of a hole.
pub(crate) fn elem_plain_at(fb: &mut FunctionBuilder, v: IrValue, index: IrValue, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let (word, d) = plain_element(fb, l, v, index, miss);
    let old = elem_plain_old(fb, word);
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, old, 48);
    let some = cmp_imm(fb, IntCC::Ne, Type::I64, top, TOP_EMPTY);
    guard(fb, some, miss);
    holds_handles(fb, l, d);
    word
}

/// `ElemPlainRef::old`.
pub(crate) fn elem_plain_old(fb: &mut FunctionBuilder, word: IrValue) -> IrValue {
    fb.load_with(MemKind::I64, word, 0, super::mem::val())
}

/// `v[index] = n` (n F64) overwriting an existing dense `Array` element that currently holds a
/// trivially-droppable value, or storing into a numeric typed array (with the typed array's
/// conversion). Misses on anything else (including appends, frozen arrays, holes).
///
/// `Props::set_index_value`'s overwrite of a packed element, inline.
pub(crate) fn elem_set_num(
    fb: &mut FunctionBuilder,
    v: IrValue,
    index: IrValue,
    n: IrValue,
    miss: Block,
) {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return;
    };
    let (word, _) = plain_element(fb, l, v, index, miss);
    let old = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let bad = needs_release(fb, old);
    let droppable = cmp_imm(fb, IntCC::Eq, Type::I32, bad, 0);
    guard(fb, droppable, miss);
    // `PackedValue::pack(Num(n))`: raw bits, NaN canonicalized.
    let packed = num_word(fb, n);
    fb.store_with(MemKind::I64, word, packed, 0, super::mem::val());
}

// ----- typed arrays ----------------------------------------------------------------------------
//
// The elements of a typed array are found through the record its object holds
// (`builtins::typedarray::TaWin`), made by the interpreter's element paths. AOT code never uses
// the emitters below (`ElemSpec::get_native`).

/// Offsets into a view's object, its record and the byte store that names.
struct TaGeo {
    /// The record's pointer, the byte that tells the object has one, and that byte's value.
    view: (i32, i32, u8),
    store: i32,
    off: i32,
    end: i32,
    len: i32,
    code: i32,
    proof: i32,
    s_ptr: i32,
    s_len: i32,
    s_borrow: i32,
    s_lends: i32,
    s_flags: i32,
    blocked: i64,
}

fn ta_geo() -> Option<TaGeo> {
    use crate::builtins::typedarray::TaWin;
    use std::mem::offset_of;
    let s = lumen_common::buffer::NATIVE_LAYOUT;
    let i = |x: usize| i32::try_from(x).ok();
    Some(TaGeo {
        view: crate::bytecode::shared::lang::view_layout(),
        store: i(offset_of!(TaWin, store))?,
        off: i(offset_of!(TaWin, off))?,
        end: i(offset_of!(TaWin, end))?,
        len: i(offset_of!(TaWin, len))?,
        code: i(offset_of!(TaWin, code))?,
        proof: i(offset_of!(TaWin, proof))?,
        s_ptr: i(s.ptr)?,
        s_len: i(s.len)?,
        s_borrow: i(s.borrow)?,
        s_lends: i(s.lends)?,
        s_flags: i(s.flags)?,
        blocked: s.write_blocked as i64,
    })
}

/// The element kinds of the records in the order compiled code tests them (`win_code`): the
/// code, the access, and how a number is converted for a store.
#[derive(Clone, Copy)]
enum TaElem {
    U8,
    F64,
    I32,
    I8,
    U8Clamped,
    I16,
    U16,
    U32,
    F32,
}

const TA_ELEMS: [TaElem; 9] = [
    TaElem::U8,
    TaElem::F64,
    TaElem::I32,
    TaElem::I8,
    TaElem::U8Clamped,
    TaElem::I16,
    TaElem::U16,
    TaElem::U32,
    TaElem::F32,
];

impl TaElem {
    fn size_shift(self) -> i64 {
        match self {
            TaElem::U8 | TaElem::I8 | TaElem::U8Clamped => 0,
            TaElem::I16 | TaElem::U16 => 1,
            TaElem::I32 | TaElem::U32 | TaElem::F32 => 2,
            TaElem::F64 => 3,
        }
    }
}

/// Guard that the typed array in the value at `v` has a record the number `index` is inside, and
/// that its store is long enough and not lent; returns `(record, element number, store)`. Nothing is written.
fn ta_entry(
    fb: &mut FunctionBuilder,
    g: &TaGeo,
    v: IrValue,
    index: IrValue,
    miss: Block,
) -> (IrValue, IrValue, IrValue) {
    let tag = fb.load(MemKind::I32U8, v, 0);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
    guard(fb, is_obj, miss);
    let gc = fb.load(PTR_MEM, v, VALUE_PAYLOAD);
    let i = fb.index_from_f64(index, PTR, miss);
    let entry = ta_find(fb, g, gc, miss);
    let len = fb.load_with(PTR_MEM, entry, g.len, super::mem::taw());
    fb.guard_in_bounds(i, len, miss);
    let store = ta_store(fb, g, entry, miss);
    let lends = fb.load_with(MemKind::I32, store, g.s_lends, super::mem::tst());
    let free = cmp_imm(fb, IntCC::Eq, Type::I32, lends, 0);
    guard(fb, free, miss);
    (entry, i, store)
}

/// The store of the record `entry`, once it is long enough for the view.
fn ta_store(fb: &mut FunctionBuilder, g: &TaGeo, entry: IrValue, miss: Block) -> IrValue {
    let store = fb.load_with(PTR_MEM, entry, g.store, super::mem::taw());
    let end = fb.load_with(PTR_MEM, entry, g.end, super::mem::taw());
    let slen = fb.load_with(PTR_MEM, store, g.s_len, super::mem::tst());
    let long = fb.icmp(IntCC::Uge, slen, end);
    guard(fb, long, miss);
    store
}

/// `v.length` for a typed array with a record that reads the built-in accessor (see
/// `ta_meta::LengthProof`), as F64.
fn ta_length(fb: &mut FunctionBuilder, l: &Layout, g: &TaGeo, v: IrValue, miss: Block) -> IrValue {
    use crate::interpreter::ta_meta::LengthProof;
    use std::mem::offset_of;
    let gc = object(fb, l, v, miss, false);
    let entry = ta_find(fb, g, gc, miss);
    let proof = fb.load_with(PTR_MEM, entry, g.proof, super::mem::taw());
    let want = fb.load_with(PTR_MEM, proof, offset_of!(LengthProof, proto) as i32, super::mem::taw());
    let proto = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let same = fb.icmp(IntCC::Eq, proto, want);
    guard(fb, same, miss);
    let own = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let none = cmp_imm(fb, IntCC::Eq, PTR, own, 0);
    guard(fb, none, miss);
    for k in 0..2 {
        let at = offset_of!(LengthProof, same) + k * std::mem::size_of::<usize>();
        let flag = fb.load_with(PTR_MEM, proof, at as i32, super::mem::taw());
        lumen_vm::bytecode::jit::steady_guard(fb, flag, miss);
    }
    ta_store(fb, g, entry, miss);
    let len = fb.load_with(PTR_MEM, entry, g.len, super::mem::taw());
    fb.convert(ConvOp::FromSint, Type::F64, len)
}

/// The record of the object at `gc`.
fn ta_find(fb: &mut FunctionBuilder, g: &TaGeo, gc: IrValue, miss: Block) -> IrValue {
    let (at, kind, view) = g.view;
    let has = fb.load_with(MemKind::I32U8, gc, kind, super::mem::taw());
    let found = cmp_imm(fb, IntCC::Eq, Type::I32, has, view as i64);
    guard(fb, found, miss);
    fb.load_with(PTR_MEM, gc, at, super::mem::taw())
}

/// The address of element `i` (a `PTR` element number) for the record and store from
/// [`ta_entry`], without the element size: the first byte of the view.
fn ta_base(fb: &mut FunctionBuilder, g: &TaGeo, entry: IrValue, store: IrValue) -> IrValue {
    let ptr = fb.load_with(PTR_MEM, store, g.s_ptr, super::mem::tst());
    let off = fb.load_with(PTR_MEM, entry, g.off, super::mem::taw());
    fb.binary(BinaryOp::Iadd, ptr, off)
}

/// Branch on the record's element code: calls `arm` once per kind of `kinds`, in a block of its own, and
/// leaves the builder where the arms rejoin (an arm falls through by returning; it must end its
/// block with a jump to the `done` block it is given). The last kind needs no test when it may be any.
fn ta_dispatch(
    fb: &mut FunctionBuilder,
    g: &TaGeo,
    entry: IrValue,
    done: Block,
    kinds: ViewKinds,
    miss: Block,
    mut arm: impl FnMut(&mut FunctionBuilder, TaElem),
) {
    let code = fb.load_with(MemKind::I32U8, entry, g.code, super::mem::taw());
    let last = (0..TA_ELEMS.len()).rfind(|&c| kinds.has(c as u8)).unwrap_or(0);
    for (c, kind) in TA_ELEMS.iter().enumerate().filter(|&(c, _)| kinds.has(c as u8)) {
        if c == last {
            if kinds != ViewKinds::ANY {
                let is = cmp_imm(fb, IntCC::Eq, Type::I32, code, c as i64);
                guard(fb, is, miss);
            }
            arm(fb, *kind);
            break;
        }
        let hit = fb.create_block();
        let next = fb.create_block();
        let is = cmp_imm(fb, IntCC::Eq, Type::I32, code, c as i64);
        fb.brif(is, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);
        fb.switch_to_block(hit);
        arm(fb, *kind);
        fb.switch_to_block(next);
    }
    fb.seal_block(done);
    fb.switch_to_block(done);
}

/// The NaN-boxed word of element `i` of the typed array at `v` (see [`ta_entry`]). Misses on
/// anything without a record, an index outside the view, a store that is lent or being
/// written, or a non-number `index`.
fn ta_get_word(
    fb: &mut FunctionBuilder,
    g: &TaGeo,
    v: IrValue,
    index: IrValue,
    kinds: ViewKinds,
    miss: Block,
) -> IrValue {
    let (entry, i, store) = ta_entry(fb, g, v, index, miss);
    let borrow = fb.load_with(MemKind::I32, store, g.s_borrow, super::mem::tst());
    let readable = cmp_imm(fb, IntCC::Sge, Type::I32, borrow, 0);
    guard(fb, readable, miss);
    let base = ta_base(fb, g, entry, store);
    let done = fb.create_block();
    let word = fb.append_block_param(done, Type::I64);
    ta_dispatch(fb, g, entry, done, kinds, miss, |fb, kind| {
        let at = fb.scaled_addr(base, i, 1i64 << kind.size_shift());
        let flags = super::mem::tab();
        let w = match kind {
            TaElem::F64 => {
                let f = fb.load_with(MemKind::F64, at, 0, flags);
                num_word(fb, f)
            }
            TaElem::F32 => {
                let f = fb.load_with(MemKind::F32, at, 0, flags);
                let f = fb.convert(ConvOp::Promote, Type::F64, f);
                num_word(fb, f)
            }
            TaElem::U32 => {
                let x = fb.load_with(MemKind::I64U32, at, 0, flags);
                let f = fb.convert(ConvOp::FromSint, Type::F64, x);
                fb.convert(ConvOp::Bitcast, Type::I64, f)
            }
            _ => {
                let k = match kind {
                    TaElem::U8 | TaElem::U8Clamped => MemKind::I32U8,
                    TaElem::I8 => MemKind::I32S8,
                    TaElem::I16 => MemKind::I32S16,
                    TaElem::U16 => MemKind::I32U16,
                    _ => MemKind::I32,
                };
                let x = fb.load_with(k, at, 0, flags);
                let f = fb.convert(ConvOp::FromSint, Type::F64, x);
                fb.convert(ConvOp::Bitcast, Type::I64, f)
            }
        };
        fb.jump(done, &[w]);
    });
    word
}

/// `v[index] = n` (n F64) for a typed array with a record: the number converted as the element
/// kind does (`ToInt32` wrapping, clamping, rounding to single precision) and stored in place.
/// Misses unless the store is quiet and writable (see `ByteStore::quiet_for_write`); every
/// guard precedes the store.
fn ta_set_num(fb: &mut FunctionBuilder, g: &TaGeo, v: IrValue, index: IrValue, n: IrValue, kinds: ViewKinds, miss: Block) {
    let (entry, i, base) = ta_writable(fb, g, v, index, miss);
    let done = fb.create_block();
    ta_dispatch(fb, g, entry, done, kinds, miss, |fb, kind| {
        let at = fb.scaled_addr(base, i, 1i64 << kind.size_shift());
        ta_put(fb, kind, at, n);
        fb.jump(done, &[]);
    });
}

/// The record of the typed array at `v`, `index` as an element number and the first byte of
/// the view, once its store may be written.
fn ta_writable(fb: &mut FunctionBuilder, g: &TaGeo, v: IrValue, index: IrValue, miss: Block) -> (IrValue, IrValue, IrValue) {
    let (entry, i, store) = ta_entry(fb, g, v, index, miss);
    let borrow = fb.load_with(MemKind::I32, store, g.s_borrow, super::mem::tst());
    let idle = cmp_imm(fb, IntCC::Eq, Type::I32, borrow, 0);
    guard(fb, idle, miss);
    let flags = fb.load_with(MemKind::I32U8, store, g.s_flags, super::mem::tst());
    let blocked = bin_imm(fb, BinaryOp::Band, Type::I32, flags, g.blocked);
    let open = cmp_imm(fb, IntCC::Eq, Type::I32, blocked, 0);
    guard(fb, open, miss);
    let base = ta_base(fb, g, entry, store);
    (entry, i, base)
}

/// Store the number `n` into the element of kind `kind` at `at`.
fn ta_put(fb: &mut FunctionBuilder, kind: TaElem, at: IrValue, n: IrValue) {
    let flags = super::mem::tab();
    match kind {
        TaElem::F64 => fb.store_with(MemKind::F64, at, n, 0, flags),
        TaElem::F32 => {
            let f = fb.convert(ConvOp::Demote, Type::F32, n);
            fb.store_with(MemKind::F32, at, f, 0, flags);
        }
        TaElem::U8Clamped => {
            let zero = fb.f64const(0.0);
            let positive = fb.fcmp(FloatCC::Gt, n, zero);
            let x = fb.select(positive, n, zero);
            let top = fb.f64const(255.0);
            let below = fb.fcmp(FloatCC::Lt, x, top);
            let x = fb.select(below, x, top);
            let x = fb.unary(lumen_codegen::UnaryOp::Nearest, x);
            let x = fb.convert(ConvOp::ToSintSat, Type::I32, x);
            fb.store_with(MemKind::I32U8, at, x, 0, flags);
        }
        _ => {
            let k = match kind {
                TaElem::U8 | TaElem::I8 => MemKind::I32U8,
                TaElem::I16 | TaElem::U16 => MemKind::I32U16,
                _ => MemKind::I32,
            };
            let x = fb.convert(ConvOp::ToJsInt32, Type::I32, n);
            fb.store_with(k, at, x, 0, flags);
        }
    }
}

/// [`elem_get_word`], then typed arrays through their records when the object is not a
/// plain array or object.
pub(crate) fn elem_get_word_native(
    fb: &mut FunctionBuilder,
    v: IrValue,
    index: IrValue,
    miss: Block,
) -> IrValue {
    let Some(g) = ta_geo() else {
        return elem_get_word(fb, v, index, miss);
    };
    let ta = fb.create_block();
    let bits = elem_get_word(fb, v, index, ta);
    let join = fb.create_block();
    let out = fb.append_block_param(join, Type::I64);
    fb.jump(join, &[bits]);
    fb.seal_block(ta);
    fb.switch_to_block(ta);
    let t = ta_get_word(fb, &g, v, index, ViewKinds::ANY, miss);
    fb.jump(join, &[t]);
    fb.seal_block(join);
    fb.switch_to_block(join);
    out
}

/// [`elem_set_num`], then typed arrays through their records.
pub(crate) fn elem_set_num_native(
    fb: &mut FunctionBuilder,
    v: IrValue,
    index: IrValue,
    n: IrValue,
    miss: Block,
) {
    let Some(g) = ta_geo() else {
        return elem_set_num(fb, v, index, n, miss);
    };
    let ta = fb.create_block();
    elem_set_num(fb, v, index, n, ta);
    let join = fb.create_block();
    fb.jump(join, &[]);
    fb.seal_block(ta);
    fb.switch_to_block(ta);
    ta_set_num(fb, &g, v, index, n, ViewKinds::ANY, miss);
    fb.jump(join, &[]);
    fb.seal_block(join);
    fb.switch_to_block(join);
}

/// Typed arrays alone through their records, of the element codes `kinds`.
pub(crate) fn elem_get_word_view(fb: &mut FunctionBuilder, v: IrValue, index: IrValue, kinds: ViewKinds, miss: Block) -> IrValue {
    let Some(g) = ta_geo() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    ta_get_word(fb, &g, v, index, kinds, miss)
}

/// [`elem_get_word_view`]'s store.
pub(crate) fn elem_set_num_view(fb: &mut FunctionBuilder, v: IrValue, index: IrValue, n: IrValue, kinds: ViewKinds, miss: Block) {
    let Some(g) = ta_geo() else {
        always_miss(fb, miss);
        return;
    };
    ta_set_num(fb, &g, v, index, n, kinds, miss);
}

/// The address of the element [`elem_set_num_view`] stores, of element code `kind`.
pub(crate) fn elem_view_at(fb: &mut FunctionBuilder, v: IrValue, index: IrValue, kind: u8, miss: Block) -> IrValue {
    let (Some(g), Some(elem)) = (ta_geo(), TA_ELEMS.get(kind as usize)) else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let (entry, i, base) = ta_writable(fb, &g, v, index, miss);
    let code = fb.load_with(MemKind::I32U8, entry, g.code, super::mem::taw());
    let is = cmp_imm(fb, IntCC::Eq, Type::I32, code, kind as i64);
    guard(fb, is, miss);
    fb.scaled_addr(base, i, 1i64 << elem.size_shift())
}

/// The store into the element at [`elem_view_at`]'s address.
pub(crate) fn elem_view_put(fb: &mut FunctionBuilder, at: IrValue, n: IrValue, kind: u8) {
    if let Some(&elem) = TA_ELEMS.get(kind as usize) {
        ta_put(fb, elem, at, n);
    }
}

/// `v.length` for an `Array` or an all-ASCII string, as F64. Misses otherwise.
pub(crate) fn length(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    array_len(fb, v, miss)
}

/// [`length`], then typed arrays through the element window.
pub(crate) fn length_native(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    let (Some(l), Some(g)) = (layout(), ta_geo()) else {
        return length(fb, v, miss);
    };
    let view = fb.create_block();
    let n = array_len(fb, v, view);
    let join = fb.create_block();
    let out = fb.append_block_param(join, Type::F64);
    fb.jump(join, &[n]);
    fb.seal_block(view);
    fb.switch_to_block(view);
    let n = ta_length(fb, l, &g, v, miss);
    fb.jump(join, &[n]);
    fb.seal_block(join);
    fb.switch_to_block(join);
    out
}

/// Strings: the byte length when the all-ASCII hint is set (otherwise UTF-16 length differs
/// from the UTF-8 byte count: miss). Arrays (`Exotic::Array`, ic-plain): the own `length` data
/// property, found through the shape's `len_slot` memo like `Props::length_property`. Typed
/// arrays miss.
fn array_len(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.f64const(0.0);
    };
    let done = fb.create_block();
    let len_f = fb.append_block_param(done, Type::F64);
    let string = fb.create_block();
    let other = fb.create_block();
    let tag = fb.load(MemKind::I32U8, v, 0);
    let is_str = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_STR as i64);
    fb.brif(is_str, string, &[], other, &[]);
    fb.seal_block(string);
    fb.seal_block(other);

    fb.switch_to_block(string);
    let hdr = fb.load(PTR_MEM, v, VALUE_PAYLOAD);
    let n = lumen_vm::bytecode::jit::text::ascii_len(fb, hdr, super::mem::str(), miss);
    let f = fb.convert(ConvOp::FromSint, Type::F64, n);
    fb.jump(done, &[f]);

    fb.switch_to_block(other);
    let gc = object(fb, l, v, miss, false);
    // An ic-plain Array, or a split view (not ic-plain, but its map is an array map holding
    // the own `length` data property the same way; its elements are never read inline).
    let ex = fb.load_with(MemKind::I32U8, gc, l.exotic, super::mem::obj());
    let is_arr = cmp_imm(fb, IntCC::Eq, Type::I32, ex, Exotic::Array as u8 as i64);
    let plain = fb.load_with(MemKind::I32U8, gc, l.ic_plain, super::mem::obj());
    let arr_ok = fb.binary(BinaryOp::Band, is_arr, plain);
    let is_view = cmp_imm(fb, IntCC::Eq, Type::I32, ex, Exotic::SplitView as u8 as i64);
    let ok = fb.binary(BinaryOp::Bor, arr_ok, is_view);
    guard(fb, ok, miss);
    let shape = fb.load_with(PTR_MEM, gc, l.shape_rc, super::mem::obj());
    let has_shape = cmp_imm(fb, IntCC::Ne, PTR, shape, 0);
    guard(fb, has_shape, miss);
    // `NO_SLOT` (u32::MAX) is never below a u32 entry count.
    let slot = fb.load_with(PTR_U32, shape, l.shape_len_slot, super::mem::obj());
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = fb.icmp(IntCC::Ult, slot, nent);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let prop = fb.scaled_addr(base, slot, l.prop_size);
    let f = data_num(fb, l, prop, miss);
    fb.jump(done, &[f]);

    fb.seal_block(done);
    fb.switch_to_block(done);
    len_f
}

/// A snapshot of a property inline cache, taken at compile time from `chunk.caches[cache]`.
///
/// Own-property (`depth == 0`) states on ordinary receivers are baked as one `(receiver shape
/// id, entries slot)` pair per IC way. A shape id pins the ordered named-key list of an
/// `Exotic::None` map, so the slot is valid on every object of that shape (the interpreter's
/// `ic_shape_probe` relies on the same fact). Prototype hits (`depth` 1-3) are baked for reads
/// only, as the shapes of every level from the receiver to the holder: a match of each
/// intermediate level proves it still lacks the name.
#[derive(Default)]
pub(crate) struct PropIc {
    ways: Vec<(u32, u32)>,
    /// Prototype hits: `(shapes, receiver first and holder last; the holder's entry slot; the
    /// holder may be an Array, and so may the receiver)` (`IC_ARR_KEYCHK`: the name is no index).
    proto: Vec<(Vec<u32>, u32, bool)>,
    /// Cached absences (`IC_ABSENT`): the shapes of every level of a prototype chain (receiver
    /// first, ending in `null`) on which the name is missing — the read is `undefined`. Only
    /// reads use these.
    absent: Vec<(Vec<u32>, bool)>,
}

impl PropIc {
    /// Whether some way resolves to an own data property (what writers and lenders use).
    pub(crate) fn has_own(&self) -> bool {
        !self.ways.is_empty()
    }
}

/// The [`PropIc`] of a site's cache cells.
pub(crate) fn prop_ic_cells<'a>(cells: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>) -> Option<PropIc> {
    let mut ic = PropIc::default();
    for c in cells {
        ic.add(&c.get());
    }
    ic.nonempty()
}

/// The NaN-boxed word of `v.<prop>` via the baked IC: a borrowed data property.
pub(crate) fn prop_word(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    prop_word_l(fb, l, v, ic, miss)
}

impl PropIc {
    fn nonempty(self) -> Option<PropIc> {
        (!self.ways.is_empty() || !self.proto.is_empty() || !self.absent.is_empty()).then_some(self)
    }

    fn add(&mut self, st: &crate::bytecode::IcState) {
        let (ways, proto, absent) = (&mut self.ways, &mut self.proto, &mut self.absent);
        // Exactly 0-3, an array holder allowed past the receiver (`IC_ARR_KEYCHK`); no
        // `IC_GETTER`, and not EMPTY / ABSENT / CREATE.
        let keychk = st.depth < 0x80 && st.depth & crate::bytecode::IC_ARR_KEYCHK != 0;
        let depth = if keychk { st.depth & !crate::bytecode::IC_ARR_KEYCHK } else { st.depth };
        let mids = match depth {
            1 => Some(0),
            2 if st.mid_ok & 1 != 0 => Some(1),
            3 if st.mid_ok & 3 == 3 => Some(2),
            _ => None,
        };
        if st.depth == 0 && !ways.iter().any(|&(s, _)| s == st.recv_shape) {
            ways.push((st.recv_shape, st.slot));
        } else if let Some(m) = mids {
            let mut chain = vec![st.recv_shape];
            chain.extend_from_slice(&[st.mid_shape, st.mid2_shape][..m]);
            chain.push(st.holder_shape);
            if !proto.iter().any(|(c, _, _)| c[0] == st.recv_shape) {
                proto.push((chain, st.slot, keychk));
            }
        } else if st.depth == crate::bytecode::IC_ABSENT && (1..=4).contains(&st.slot) {
            let levels = [st.recv_shape, st.mid_shape, st.mid2_shape, st.holder_shape];
            let exotic = st.mid_ok & crate::bytecode::IC_ABSENT_EXOTIC != 0;
            let chain = (levels[..st.slot as usize].to_vec(), exotic);
            if !absent.contains(&chain) {
                absent.push(chain);
            }
        }
    }
}

impl Layout {
    fn record_tail(&self) -> lumen_vm::bytecode::jit::record::Tail {
        lumen_vm::bytecode::jit::record::Tail {
            capacity: self.entries_cap,
            pointer: self.entries_ptr,
            header: super::mem::obj(),
            values: super::mem::val(),
        }
    }
}

/// The NaN-boxed word of `v.<prop>` via the baked IC: guard `v` is an object with one of the
/// IC's shapes and the entry a data property.
fn prop_word_l(
    fb: &mut FunctionBuilder,
    l: &Layout,
    v: IrValue,
    ic: &PropIc,
    miss: Block,
) -> IrValue {
    let gc = object(fb, l, v, miss, false);
    prop_word_gc(fb, l, gc, ic, miss)
}

/// [`prop_word_l`] of the object at `gc`.
fn prop_word_gc(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    const PLAIN: &[Exotic] = &[Exotic::None];
    const NAMED: &[Exotic] = &[Exotic::None, Exotic::Array, Exotic::StrWrap];
    const ARRAY: &[Exotic] = &[Exotic::None, Exotic::Array];
    // An absence cached over an Array / String wrapper, or a method an Array holder has,
    // admits those receivers; own-slot ways still demand an ordinary one.
    let relaxed = ic.absent.iter().any(|&(_, x)| x) || ic.proto.iter().any(|p| p.2);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let got = fb.create_block();
    let bits = fb.append_block_param(got, Type::I64);
    // Goes on where the receiver has one of the shapes `want`, which `next` does not.
    let of_shape = |fb: &mut FunctionBuilder, want: &[u32]| {
        let (hit, next) = (fb.create_block(), fb.create_block());
        let same = shape_among(fb, shape, want);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);
        fb.switch_to_block(hit);
        next
    };
    for odd in [false, true] {
        let ways = || ic.ways.iter().filter(|w| telling(w.0) != odd);
        let proto = || ic.proto.iter().filter(|p| telling(p.0[0]) != odd);
        let absent = || ic.absent.iter().filter(|a| telling(a.0[0]) != odd);
        if ways().next().is_none() && proto().next().is_none() && absent().next().is_none() {
            continue;
        }
        if odd {
            exotic_is(fb, l, gc, if relaxed { NAMED } else { PLAIN }, miss);
        }
        let own: Vec<(u32, u32)> = ways().copied().filter(|&(_, slot)| entry_offset(l, slot).is_some()).collect();
        if odd {
            for &(recv_shape, slot) in &own {
                let next = of_shape(fb, &[recv_shape]);
                if relaxed {
                    exotic_is(fb, l, gc, PLAIN, miss);
                }
                let b = odd_word(fb, l, gc, slot, miss);
                fb.jump(got, &[b]);
                fb.switch_to_block(next);
            }
        } else if !own.is_empty() {
            let shapes: Vec<u32> = own.iter().map(|w| w.0).collect();
            let next = of_shape(fb, &shapes);
            let at = own_word(fb, l, gc, shape, &own, cfg!(feature = "embed"));
            let b = fb.load_with(MemKind::I64, at, 0, super::mem::val());
            fb.jump(got, &[b]);
            fb.switch_to_block(next);
        }
        // A prototype hit: every level from the receiver to the holder still has the shape the
        // fill saw, and the holder's entry is a data property.
        for (at, (chain, slot, arrays)) in proto().enumerate() {
            let alike = |p: &&(Vec<u32>, u32, bool)| p.0[1..] == chain[1..] && (p.1, p.2) == (*slot, *arrays);
            if entry_offset(l, *slot).is_none() || proto().take(at).any(|p| alike(&p)) {
                continue;
            }
            let shapes: Vec<u32> = proto().filter(alike).map(|p| p.0[0]).collect();
            let next = of_shape(fb, &shapes);
            if odd && relaxed {
                exotic_is(fb, l, gc, if *arrays { ARRAY } else { PLAIN }, miss);
            }
            let mut cur = gc;
            for (k, &level) in chain[1..].iter().enumerate() {
                let holder = k + 2 == chain.len();
                cur = proto_hop(fb, l, cur, level, if holder && *arrays { ARRAY } else { PLAIN }, miss);
            }
            let b = match chain.last() {
                Some(&s) if telling(s) => {
                    // A holder that is a small record has its functions elsewhere.
                    if cfg!(feature = "embed") && may_be_record(&(s, *slot)) {
                        let nent = fb.load_with(PTR_U32, cur, l.entries_len, super::mem::obj());
                        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, *slot as i64);
                        guard(fb, inb, miss);
                    }
                    let at = own_word(fb, l, cur, shape, &[(s, *slot)], false);
                    fb.load_with(MemKind::I64, at, 0, super::mem::val())
                }
                _ => odd_word(fb, l, cur, *slot, miss),
            };
            fb.jump(got, &[b]);
            fb.switch_to_block(next);
        }
        // A cached absence: the receiver and every prototype up to `null` still have the shapes
        // the fill saw (each proves the name is still missing there), so the read is `undefined`.
        for (at, (chain, exotic)) in absent().enumerate() {
            let alike = |p: &&(Vec<u32>, bool)| p.0[1..] == chain[1..] && p.1 == *exotic;
            if absent().take(at).any(|p| alike(&p)) {
                continue;
            }
            let kinds = if *exotic { NAMED } else { PLAIN };
            let shapes: Vec<u32> = absent().filter(alike).map(|p| p.0[0]).collect();
            let next = of_shape(fb, &shapes);
            if odd && relaxed && !*exotic {
                exotic_is(fb, l, gc, PLAIN, miss);
            }
            let mut cur = gc;
            for &level in &chain[1..] {
                cur = proto_hop(fb, l, cur, level, kinds, miss);
            }
            let end = fb.load_with(PTR_MEM, cur, l.proto, super::mem::obj());
            let none = cmp_imm(fb, IntCC::Eq, PTR, end, 0);
            guard(fb, none, miss);
            let undef = fb.iconst(Type::I64, PACK_UNDEFINED as i64);
            fb.jump(got, &[undef]);
            fb.switch_to_block(next);
        }
    }
    fb.jump(miss, &[]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    bits
}

/// The word of the function that reading `v.<prop>` calls, by the ways of a site that found a getter:
/// guard `v` is an object with one of their shapes and what is there a getter.
pub(crate) fn getter_word<'a>(
    fb: &mut FunctionBuilder, v: IrValue, cells: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>, miss: Block,
) -> Option<IrValue> {
    use crate::bytecode::{IC_ARR_KEYCHK, IC_GETTER};
    const GET: i32 = std::mem::offset_of!(crate::value::Accessors, get) as i32;
    const PLAIN: &[Exotic] = &[Exotic::None];
    let l = layout().filter(|_| std::mem::size_of::<usize>() == 8)?;
    let mut ways: Vec<(Vec<u32>, u32, i32)> = Vec::new();
    for st in cells.map(|c| c.get()) {
        if st.depth >= 0x80 || st.depth & IC_GETTER == 0 || st.depth & IC_ARR_KEYCHK != 0 {
            continue;
        }
        let mids = match st.depth & !IC_GETTER {
            0 | 1 => 0,
            2 if st.mid_ok & 1 != 0 => 1,
            3 if st.mid_ok & 3 == 3 => 2,
            _ => continue,
        };
        let mut chain = vec![st.recv_shape];
        chain.extend_from_slice(&[st.mid_shape, st.mid2_shape][..mids]);
        if st.depth & !IC_GETTER != 0 {
            chain.push(st.holder_shape);
        }
        if let Some(off) = entry_offset(l, st.slot).filter(|_| !ways.iter().any(|w| w.0[0] == st.recv_shape)) {
            ways.push((chain, st.slot, off));
        }
    }
    if ways.is_empty() {
        return None;
    }
    let gc = object(fb, l, v, miss, false);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let got = fb.create_block();
    let word = fb.append_block_param(got, Type::I64);
    for (chain, slot, off) in ways {
        let (hit, next) = (fb.create_block(), fb.create_block());
        let same = shape_among(fb, shape, &chain[..1]);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);
        fb.switch_to_block(hit);
        if !telling(chain[0]) {
            exotic_is(fb, l, gc, PLAIN, miss);
        }
        let mut cur = gc;
        for &level in &chain[1..] {
            cur = proto_hop(fb, l, cur, level, PLAIN, miss);
        }
        let nent = fb.load_with(PTR_U32, cur, l.entries_len, super::mem::obj());
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
        guard(fb, inb, miss);
        let base = fb.load_with(PTR_MEM, cur, l.entries_ptr, super::mem::obj());
        let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
        let flag = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
        let computed = cmp_imm(fb, IntCC::Ne, PTR, flag, 0);
        guard(fb, computed, miss);
        let pair = bin_imm(fb, BinaryOp::Band, PTR, meta, !(crate::value::PROP_FLAG_MASK as i64));
        let tag = fb.load_with(MemKind::I32U8, pair, GET, super::mem::obj());
        let is_object = cmp_imm(fb, IntCC::Eq, Type::I32, tag, 8);
        guard(fb, is_object, miss);
        let f = fb.load_with(PTR_MEM, pair, GET + 8, super::mem::obj());
        let f = bin_imm(fb, BinaryOp::Bor, Type::I64, f, PACK_OBJ as i64);
        fb.jump(got, &[f]);
        fb.switch_to_block(next);
    }
    fb.jump(miss, &[]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    Some(word)
}

/// The offset of entry `slot` in an object's entries.
fn entry_offset(l: &Layout, slot: u32) -> Option<i32> {
    (slot as i64).checked_mul(l.prop_size).and_then(|o| i32::try_from(o).ok())
}

/// Whether `shape` is one of `want`.
fn shape_among(fb: &mut FunctionBuilder, shape: IrValue, want: &[u32]) -> IrValue {
    let is = |fb: &mut FunctionBuilder, s: u32| cmp_imm(fb, IntCC::Eq, Type::I32, shape, s as i32 as i64);
    let first = is(fb, want[0]);
    want[1..].iter().fold(first, |any, &s| {
        let one = is(fb, s);
        fb.binary(BinaryOp::Bor, any, one)
    })
}

/// Whether an object of this shape may have the value at the slot in a record.
fn may_be_record(&(shape, slot): &(u32, u32)) -> bool {
    (slot as usize) < RECORD_SLOTS && !lumen_vm::table::shapes::is_long(shape)
}

/// The address of the word of a data property of the object at `gc`, which has the shape `shape` of
/// one of `ways`, each telling and with the slot of the property. `records`: a small object may keep
/// its words alone, one after another, instead of entries with descriptors.
fn own_word(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, shape: IrValue, ways: &[(u32, u32)], records: bool) -> IrValue {
    const WORD: i64 = std::mem::size_of::<u64>() as i64;
    let full = |slot: u32| i64::from(slot) * l.prop_size + i64::from(l.prop_packed);
    // Where the word is in entries, and where in a record.
    let mut at = [fb.iconst(PTR, full(ways[0].1)), fb.iconst(PTR, i64::from(ways[0].1) * WORD)];
    let mut slots = vec![ways[0].1];
    for &(_, slot) in ways {
        if slots.contains(&slot) {
            continue;
        }
        slots.push(slot);
        let shapes: Vec<u32> = ways.iter().filter(|w| w.1 == slot).map(|w| w.0).collect();
        let here = shape_among(fb, shape, &shapes);
        for (at, k) in at.iter_mut().zip([full(slot), i64::from(slot) * WORD]) {
            let k = fb.iconst(PTR, k);
            *at = fb.select(here, k, *at);
        }
    }
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let same = slots == [0] && l.prop_packed == 0;
    let at = if records && !same && ways.iter().any(may_be_record) {
        let cap = fb.load_with(MemKind::I32, gc, l.entries_cap, super::mem::obj());
        let record = cmp_imm(fb, IntCC::Eq, Type::I32, cap, INLINE_FLAG as i32 as i64);
        fb.select(record, at[1], at[0])
    } else {
        at[0]
    };
    fb.binary(BinaryOp::Iadd, base, at)
}

/// The word of the data property at `slot` of the object at `gc`, whose shape has that slot but does
/// not tell what kind of property it is.
fn odd_word(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, slot: u32, miss: Block) -> IrValue {
    let off = entry_offset(l, slot).unwrap_or(0);
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    fb.load_with(MemKind::I64, base, off + l.prop_packed, super::mem::val())
}

/// The prototype of the object at `gc`: present, one of `kinds`, ic-plain and of shape `shape`;
/// misses otherwise.
fn proto_hop(
    fb: &mut FunctionBuilder,
    l: &Layout,
    gc: IrValue,
    shape: u32,
    kinds: &[Exotic],
    miss: Block,
) -> IrValue {
    let p = some_proto(fb, l, gc, miss);
    if !telling(shape) {
        exotic_is(fb, l, p, kinds, miss);
    }
    let sh = fb.load_with(MemKind::I32, p, l.shape, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, Type::I32, sh, shape as i32 as i64);
    guard(fb, ok, miss);
    p
}

fn some_proto(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) -> IrValue {
    let p = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let some = cmp_imm(fb, IntCC::Ne, PTR, p, 0);
    guard(fb, some, miss);
    p
}

/// A property-creation way of a set IC (`IC_CREATE`), baked for an inline append: objects of
/// shared shape `recv` gain the name at entry `slot` (the shape's key count) and move to the
/// shared child shape `child` (`child_rc`: its `Rc` handle word, held by the shape table
/// forever). The rest of the fill's proof (the receiver's prototype and the proto epoch) is
/// re-read from the way's cache cell `cell` on every use, so a refill keeps the code valid.
pub(crate) struct CreateWay {
    cell: usize,
    recv: u32,
    child: u32,
    slot: u32,
    child_rc: usize,
}

/// The creation ways (see [`CreateWay`]) of a set site's cache cells.
pub(crate) fn create_ways<'a>(
    view: *const u8,
    first: *const std::cell::Cell<crate::bytecode::IcState>,
    cells: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>,
) -> Vec<CreateWay> {
    let shapes = &View::at(view).shapes;
    let mut ways: Vec<CreateWay> = Vec::new();
    for (k, cell) in cells.enumerate() {
        let st = cell.get();
        if st.depth != crate::bytecode::IC_CREATE || ways.iter().any(|w| w.recv == st.recv_shape) {
            continue;
        }
        let (Some((_, n)), Some((child_rc, m))) = (
            shapes.get(&st.recv_shape).copied(),
            shapes.get(&st.holder_shape).copied(),
        ) else {
            continue;
        };
        if m != n + 1 {
            continue;
        }
        ways.push(CreateWay {
            // SAFETY: the shared JIT passes the copy of a live site.
            cell: unsafe { lumen_vm::exec::IcCopies::<_, { lumen_vm::bytecode::IC_WAYS }>::original(first, k) } as usize,
            recv: st.recv_shape,
            child: st.holder_shape,
            slot: n,
            child_rc,
        });
    }
    ways
}

/// `v.<prop> = word` creating the property through one of the baked creation `ways`
/// (`Interp::try_ic_set`'s creation hit and `Props::append_new`, inline): `v` an unborrowed,
/// extensible, ic-plain ordinary object that is no prototype, of a way's receiver shape, whose
/// prototype and the proto epoch are the way's, with no element entries and a free entry slot.
/// The entry is appended as a plain data property holding `word` (the NaN-boxed value, whose
/// reference moves in) and the object moves to the child shape. Every guard precedes the first
/// store.
pub(crate) fn prop_create(
    fb: &mut FunctionBuilder,
    v: IrValue,
    ways: &[CreateWay],
    word: IrValue,
    miss: Block,
) {
    use crate::bytecode::IcState;
    use std::mem::offset_of;
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return;
    };
    let plain_meta = {
        let p = Property::plain(crate::value::Value::Undefined);
        let at = (&p as *const Property as *const u8).wrapping_add(PROPERTY_META_OFFSET);
        unsafe { (at as *const usize).read_unaligned() }
    };
    let odd = ways.iter().any(|w| !telling(w.recv));
    let gc = object(fb, l, v, miss, odd);
    if odd {
        exotic_is(fb, l, gc, &[Exotic::None], miss);
    }
    let ext = fb.load_with(MemKind::I32U8, gc, l.extensible, super::mem::obj());
    let pf = fb.load_with(MemKind::I32U8, gc, l.proto_flag, super::mem::obj());
    let not_proto = cmp_imm(fb, IntCC::Eq, Type::I32, pf, 0);
    let ok = fb.binary(BinaryOp::Band, not_proto, ext);
    guard(fb, ok, miss);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let len = fb.load_with(MemKind::I32, gc, l.entries_len, super::mem::obj());
    let cap = fb.load_with(MemKind::I32, gc, l.entries_cap, super::mem::obj());
    let cap = bin_imm(
        fb,
        BinaryOp::Band,
        Type::I32,
        cap,
        l.cap_slots as i32 as i64,
    );
    // The prototype as the fill records it (`Gc::as_ptr`, 0 for none).
    let proto = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let z = fb.iconst(PTR, 0);
    let epa = fb.iconst(PTR, crate::value::proto_epoch_addr() as i64);
    let epoch = fb.load_with(MemKind::I32, epa, 0, super::mem::ics());
    let o = |x: usize| x as i32;

    let done = fb.create_block();
    for w in ways {
        let Some(off) = (w.slot as i64)
            .checked_mul(l.prop_size)
            .and_then(|o| i32::try_from(o).ok())
        else {
            continue;
        };
        let hit = fb.create_block();
        let next = fb.create_block();
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, shape, w.recv as i32 as i64);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);

        fb.switch_to_block(hit);
        // The way still records this creation, for this prototype, at this epoch.
        let c = fb.iconst(PTR, w.cell as i64);
        let depth = fb.load_with(MemKind::I32U8, c, o(offset_of!(IcState, depth)), super::mem::ics());
        let ok = cmp_imm(
            fb,
            IntCC::Eq,
            Type::I32,
            depth,
            crate::bytecode::IC_CREATE as i64,
        );
        let rs = fb.load_with(MemKind::I32, c, o(offset_of!(IcState, recv_shape)), super::mem::ics());
        let ok2 = cmp_imm(fb, IntCC::Eq, Type::I32, rs, w.recv as i32 as i64);
        let ok = fb.binary(BinaryOp::Band, ok, ok2);
        let hs = fb.load_with(MemKind::I32, c, o(offset_of!(IcState, holder_shape)), super::mem::ics());
        let ok2 = cmp_imm(fb, IntCC::Eq, Type::I32, hs, w.child as i32 as i64);
        let ok = fb.binary(BinaryOp::Band, ok, ok2);
        let ce = fb.load_with(MemKind::I32, c, o(offset_of!(IcState, mid_shape)), super::mem::ics());
        let ok2 = fb.icmp(IntCC::Eq, ce, epoch);
        let ok = fb.binary(BinaryOp::Band, ok, ok2);
        guard(fb, ok, miss);
        // The prototype pointer, split into `slot` (low half) and `mid2_shape` (high half,
        // 0 with 4-byte pointers): compared at pointer width.
        let pp = if PTR == Type::I64 {
            let lo = fb.load_with(MemKind::I64U32, c, o(offset_of!(IcState, slot)), super::mem::ics());
            let hi = fb.load_with(MemKind::I64U32, c, o(offset_of!(IcState, mid2_shape)), super::mem::ics());
            let hi = bin_imm(fb, BinaryOp::Ishl, Type::I64, hi, 32);
            fb.binary(BinaryOp::Bor, hi, lo)
        } else {
            fb.load_with(MemKind::I32, c, o(offset_of!(IcState, slot)), super::mem::ics())
        };
        let ok = fb.icmp(IntCC::Eq, pp, proto);
        guard(fb, ok, miss);
        // A descriptor vector needs a free entry after the named prefix. A packed
        // record has zero entries and grows by changing only the word and shape.
        let ok = cmp_imm(fb, IntCC::Eq, Type::I32, len, w.slot as i64);
        let ok2 = cmp_imm(fb, IntCC::Ugt, Type::I32, cap, w.slot as i64);
        let ok = fb.binary(BinaryOp::Band, ok, ok2);
        let publish = if crate::value::Props::jit_record_append(w.child, w.slot) {
            l.record_tail().append(fb, gc, ok, w.slot, miss, word, is_num_bits)
        } else {
            guard(fb, ok, miss);
            None
        };

        let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        fb.store_with(MemKind::I64, base, word, off + l.prop_packed, super::mem::val());
        let meta = fb.iconst(PTR, plain_meta as i64);
        fb.store_with(PTR_MEM, base, meta, off + l.prop_meta, super::mem::obj());
        let n = fb.iconst(Type::I32, w.slot as i64 + 1);
        fb.store_with(MemKind::I32, gc, n, l.entries_len, super::mem::obj());
        if let Some(publish) = publish {
            fb.jump(publish, &[]);
            fb.seal_block(publish);
            fb.switch_to_block(publish);
        }
        let id = fb.iconst(Type::I32, w.child as i32 as i64);
        fb.store_with(MemKind::I32, gc, id, l.shape, super::mem::obj());
        // Release the old shape (a shared one: the table keeps it alive), take the child.
        let old = fb.load_with(PTR_MEM, gc, l.shape_rc, super::mem::obj());
        let some = fb.icmp(IntCC::Ne, old, z);
        let rel = fb.create_block();
        let set = fb.create_block();
        fb.brif(some, rel, &[], set, &[]);
        fb.seal_block(rel);
        fb.switch_to_block(rel);
        let s = fb.load_with(PTR_MEM, old, l.shape_strong, super::mem::rc());
        let s = bin_imm(fb, BinaryOp::Isub, PTR, s, 1);
        fb.store_with(PTR_MEM, old, s, l.shape_strong, super::mem::rc());
        fb.jump(set, &[]);
        fb.seal_block(set);
        fb.switch_to_block(set);
        let child = fb.iconst(PTR, w.child_rc as i64);
        let s = fb.load_with(PTR_MEM, child, l.shape_strong, super::mem::rc());
        let s = bin_imm(fb, BinaryOp::Iadd, PTR, s, 1);
        fb.store_with(PTR_MEM, child, s, l.shape_strong, super::mem::rc());
        fb.store_with(PTR_MEM, gc, child, l.shape_rc, super::mem::obj());
        fb.jump(done, &[]);

        fb.switch_to_block(next);
    }
    fb.jump(miss, &[]);
    fb.seal_block(done);
    fb.switch_to_block(done);
}

/// The value word a store `v.<prop> = x` of a number, a boolean or nil through the baked IC
/// overwrites ([`prop_put_plain`]): an existing own writable data property of an ordinary object holding a
/// trivially-droppable value. Misses otherwise (setters, frozen / non-writable, shared
/// copy-on-write entries, new properties...).
pub(crate) fn prop_plain_ref(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let word = prop_ref_l(fb, l, v, ic, miss, true);
    let old = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let bad = needs_release(fb, old);
    let droppable = cmp_imm(fb, IntCC::Eq, Type::I32, bad, 0);
    guard(fb, droppable, miss);
    word
}

/// I32 1 when the NaN-boxed word `bits` counts a reference or stands for no value.
fn needs_release(fb: &mut FunctionBuilder, bits: IrValue) -> IrValue {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let empty = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_EMPTY);
    let from = bin_imm(fb, BinaryOp::Isub, Type::I64, top, TOP_BIGINT);
    let rc_prim = cmp_imm(fb, IntCC::Ule, Type::I64, from, TOP_SYM - TOP_BIGINT);
    let obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    let bad = fb.binary(BinaryOp::Bor, empty, rc_prim);
    fb.binary(BinaryOp::Bor, bad, obj)
}

/// A key in native code: the header address of its string and the memo of its slots.
#[cfg(feature = "jit")]
#[derive(Clone, Copy)]
struct Keyed {
    ways: IrValue,
    text: IrValue,
}

#[cfg(feature = "jit")]
impl Keyed {
    fn new(fb: &mut FunctionBuilder, view: *const u8, key: IrValue, miss: Block) -> Keyed {
        let ways = View::at(view).key_ways;
        let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, key, 48);
        let is_str = cmp_imm(fb, IntCC::Eq, Type::I64, top, (PACK_STR >> 48) as i64);
        guard(fb, is_str, miss);
        let text = bin_imm(fb, BinaryOp::Band, Type::I64, key, PACK_PAYLOAD as i64);
        Keyed { ways: fb.iconst(PTR, ways as i64), text }
    }

    /// The slot of the key in objects of `shape` (zero-extended) by the memo, which must know it.
    fn slot(self, fb: &mut FunctionBuilder, shape: IrValue, miss: Block) -> IrValue {
        use crate::interpreter::{StrKeyMemo, STR_KEY_IC_LEN, STR_KEY_MIX};
        use std::mem::offset_of;
        let memo = lumen_codegen::MemFlags::new(super::mem::ICS);
        let mixed = bin_imm(fb, BinaryOp::Imul, Type::I64, shape, STR_KEY_MIX as i64);
        let mixed = bin_imm(fb, BinaryOp::Ushr, Type::I64, mixed, 48);
        let low = bin_imm(fb, BinaryOp::Ushr, Type::I64, self.text, 4);
        let at = fb.binary(BinaryOp::Bxor, mixed, low);
        let at = bin_imm(fb, BinaryOp::Band, Type::I64, at, STR_KEY_IC_LEN as i64 - 1);
        let way = fb.scaled_addr(self.ways, at, std::mem::size_of::<StrKeyMemo>() as i64);
        let key = fb.load_with(MemKind::I64, way, offset_of!(StrKeyMemo, key) as i32, memo);
        let ok = fb.icmp(IntCC::Eq, key, self.text);
        guard(fb, ok, miss);
        let of = fb.load_with(MemKind::I64U32, way, offset_of!(StrKeyMemo, shape) as i32, memo);
        let ok = fb.icmp(IntCC::Eq, of, shape);
        guard(fb, ok, miss);
        fb.load_with(MemKind::I64U32, way, offset_of!(StrKeyMemo, slot) as i32, memo)
    }
}

/// The object in the word `this`, whose shape (zero-extended) tells that its named entries are all
/// writable data properties of its own.
#[cfg(feature = "jit")]
fn plain_object(fb: &mut FunctionBuilder, l: &Layout, this: IrValue, miss: Block) -> (IrValue, IrValue) {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, this, 48);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_obj, miss);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, this, PACK_PAYLOAD as i64);
    let shape = fb.load_with(MemKind::I64U32, gc, l.shape, super::mem::obj());
    let odd = bin_imm(fb, BinaryOp::Band, Type::I64, shape, crate::value::JIT_SHAPE_ODD as i64);
    let telling = cmp_imm(fb, IntCC::Eq, Type::I64, odd, 0);
    guard(fb, telling, miss);
    (gc, shape)
}

/// The address of the value word at `slot` of the object at `gc`, whose shape has it.
#[cfg(feature = "jit")]
fn slot_word(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, slot: IrValue, miss: Block) -> IrValue {
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let there = fb.icmp(IntCC::Ult, slot, nent);
    l.record_tail().word_at(fb, gc, there, slot, (l.prop_size, l.prop_packed), miss)
}

/// The inline case of [`ElemSpec::get_key`](lumen_vm::bytecode::jit::ElemSpec::get_key): a string
/// whose slot in the object is known, or that neither it nor its one prototype has.
#[cfg(feature = "jit")]
pub(crate) fn get_key_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, key, _]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    const ABSENT: i64 = crate::interpreter::StrKeyMemo::ABSENT as i64;
    let l = layout().filter(|_| PTR == Type::I64)?;
    let (gc, shape) = plain_object(fb, l, this, miss);
    let key = Keyed::new(fb, view, key, miss);
    let own_slot = key.slot(fb, shape, miss);
    let (own, none, got) = (fb.create_block(), fb.create_block(), fb.create_block());
    let out = fb.append_block_param(got, Type::I64);
    let has = cmp_imm(fb, IntCC::Ne, Type::I64, own_slot, ABSENT);
    fb.brif(has, own, &[], none, &[]);
    fb.switch_to_block(none);
    let proto = some_proto(fb, l, gc, miss);
    exotic_is(fb, l, proto, &[Exotic::None], miss);
    let shape = fb.load_with(MemKind::I64U32, proto, l.shape, super::mem::obj());
    let slot = key.slot(fb, shape, miss);
    let absent = cmp_imm(fb, IntCC::Eq, Type::I64, slot, ABSENT);
    guard(fb, absent, miss);
    let end = fb.load_with(PTR_MEM, proto, l.proto, super::mem::obj());
    let last = cmp_imm(fb, IntCC::Eq, PTR, end, 0);
    guard(fb, last, miss);
    let undef = fb.iconst(Type::I64, PACK_UNDEFINED as i64);
    fb.jump(got, &[undef]);
    fb.switch_to_block(own);
    let at = slot_word(fb, l, gc, own_slot, miss);
    let word = fb.load_with(MemKind::I64, at, 0, lumen_codegen::MemFlags::new(super::mem::VAL));
    fb.jump(got, &[word]);
    fb.switch_to_block(got);
    Some(out)
}

/// The inline case of [`ElemSpec::set_key`](lumen_vm::bytecode::jit::ElemSpec::set_key): a value
/// without a handle over another such one, at a string whose slot in the object is known.
#[cfg(feature = "jit")]
pub(crate) fn set_key_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, v, key]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    let l = layout().filter(|_| PTR == Type::I64)?;
    let (gc, shape) = plain_object(fb, l, this, miss);
    let key = Keyed::new(fb, view, key, miss);
    let slot = key.slot(fb, shape, miss);
    let has = cmp_imm(fb, IntCC::Ne, Type::I64, slot, crate::interpreter::StrKeyMemo::ABSENT as i64);
    guard(fb, has, miss);
    let at = slot_word(fb, l, gc, slot, miss);
    let old = fb.load_with(MemKind::I64, at, 0, lumen_codegen::MemFlags::new(super::mem::VAL));
    for word in [old, v] {
        let held = needs_release(fb, word);
        let free = cmp_imm(fb, IntCC::Eq, Type::I32, held, 0);
        guard(fb, free, miss);
    }
    prop_put_plain(fb, at, v);
    Some(fb.iconst(Type::I64, PACK_UNDEFINED as i64))
}

/// The alias class of property and element value words.
pub(crate) const VALUE_CLASS: lumen_codegen::ir::AliasClass = super::mem::VAL;

/// The address of the value word of `v`'s own writable data property through the baked IC.
pub(crate) fn prop_word_ref(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    // This store can install a handle, so an inline record must expand first.
    prop_ref_l(fb, l, v, ic, miss, false)
}

/// The address of the word [`prop_word_ref`] finds, which may be one of a record with `records`.
fn prop_ref_l(
    fb: &mut FunctionBuilder,
    l: &Layout,
    v: IrValue,
    ic: &PropIc,
    miss: Block,
    records: bool,
) -> IrValue {
    let gc = object(fb, l, v, miss, false);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let got = fb.create_block();
    let word = fb.append_block_param(got, PTR);
    let (told, odd): (Vec<_>, Vec<_>) = ic.ways.iter().copied().partition(|w| telling(w.0));
    let of_shape = |fb: &mut FunctionBuilder, want: &[u32]| {
        let (hit, next) = (fb.create_block(), fb.create_block());
        let same = shape_among(fb, shape, want);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);
        fb.switch_to_block(hit);
        next
    };
    if !told.is_empty() {
        let shapes: Vec<u32> = told.iter().map(|w| w.0).collect();
        let next = of_shape(fb, &shapes);
        let embed = cfg!(feature = "embed");
        if embed && !records && told.iter().any(may_be_record) {
            let cap = fb.load_with(MemKind::I32, gc, l.entries_cap, super::mem::obj());
            let entries = cmp_imm(fb, IntCC::Ne, Type::I32, cap, INLINE_FLAG as i32 as i64);
            guard(fb, entries, miss);
        }
        let at = own_word(fb, l, gc, shape, &told, embed && records);
        fb.jump(got, &[at]);
        fb.switch_to_block(next);
    }
    if !odd.is_empty() {
        unborrowed(fb, l, gc, miss);
        exotic_is(fb, l, gc, &[Exotic::None], miss);
        let cap = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj());
        let owned = cmp_imm(fb, IntCC::Ne, PTR, cap, 0);
        guard(fb, owned, miss);
    }
    for (recv_shape, slot) in odd {
        let next = of_shape(fb, &[recv_shape]);
        let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
        guard(fb, inb, miss);
        let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        let sl = fb.iconst(PTR, slot as i64);
        let p = fb.scaled_addr(base, sl, l.prop_size);
        let meta = fb.load_with(PTR_MEM, p, l.prop_meta, super::mem::obj());
        let attrs = bin_imm(fb, BinaryOp::Band, PTR, meta, (PROP_ACCESSOR | PROP_WRITABLE) as i64);
        let writable = cmp_imm(fb, IntCC::Eq, PTR, attrs, PROP_WRITABLE as i64);
        guard(fb, writable, miss);
        let at = bin_imm(fb, BinaryOp::Iadd, PTR, p, l.prop_packed as i64);
        fb.jump(got, &[at]);
        fb.switch_to_block(next);
    }
    fb.jump(miss, &[]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    word
}

/// Store at the address of a property or an element. What was there is released apart from this.
pub(crate) fn prop_put_plain(fb: &mut FunctionBuilder, addr: IrValue, word: IrValue) {
    fb.store_with(MemKind::I64, addr, word, 0, super::mem::val());
}

/// AOT lookup through the first live way. Try a single prototype hop
/// for likely method calls. Both paths validate the live data descriptor.
/// Cold cells, accessors and polymorphic misses use the ordinary helper.
pub(crate) fn live_field(
    fb: &mut FunctionBuilder,
    cells: IrValue,
    v: IrValue,
    access: lumen_vm::bytecode::jit::SlotAccess,
    miss: Block,
) -> Option<IrValue> {
    use crate::bytecode::IcState;
    use lumen_vm::bytecode::jit::SlotAccess;
    use std::mem::offset_of;

    let l = layout()?;
    let depth = fb.load(MemKind::I32U8, cells, offset_of!(IcState, depth) as i32);
    let own = cmp_imm(fb, IntCC::Eq, Type::I32, depth, 0);
    let write = access == SlotAccess::Write;
    if access != SlotAccess::ReadCallee {
        guard(fb, own, miss);
    }
    let gc = object(fb, l, v, miss, write);
    if write {
        // Capacity zero with nonempty entries means shared copy-on-write storage.
        let cap = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj());
        let owned = cmp_imm(fb, IntCC::Ne, PTR, cap, 0);
        guard(fb, owned, miss);
    }
    let shape = fb.load(MemKind::I32, cells, offset_of!(IcState, recv_shape) as i32);
    let (gc, shape) = if access == SlotAccess::ReadCallee {
        let join = fb.create_block();
        let holder = fb.append_block_param(join, PTR);
        let expected = fb.append_block_param(join, Type::I32);
        let inherited = fb.create_block();
        fb.brif(own, join, &[gc, shape], inherited, &[]);
        fb.seal_block(inherited);
        fb.switch_to_block(inherited);
        let one = cmp_imm(fb, IntCC::Eq, Type::I32, depth, 1);
        guard(fb, one, miss);
        exotic_is(fb, l, gc, &[Exotic::None], miss);
        let current = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
        let same = fb.icmp(IntCC::Eq, current, shape);
        guard(fb, same, miss);
        let proto = some_proto(fb, l, gc, miss);
        let want = fb.load(
            MemKind::I32,
            cells,
            offset_of!(IcState, holder_shape) as i32,
        );
        fb.jump(join, &[proto, want]);
        fb.seal_block(join);
        fb.switch_to_block(join);
        (holder, expected)
    } else {
        (gc, shape)
    };
    let slot = fb.load(PTR_U32, cells, offset_of!(IcState, slot) as i32);
    let prop = matching_entry(fb, l, gc, shape, slot, write, miss);
    Some(bin_imm(fb, BinaryOp::Iadd, PTR, prop, l.prop_packed as i64))
}

/// Both a cached global and an own field must still name a plain data
/// property. The caller has checked the object and its borrow state.
fn matching_entry(
    fb: &mut FunctionBuilder,
    l: &Layout,
    gc: IrValue,
    shape: IrValue,
    slot: IrValue,
    write: bool,
    miss: Block,
) -> IrValue {
    exotic_is(fb, l, gc, &[Exotic::None], miss);
    let sh = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let same = fb.icmp(IntCC::Eq, sh, shape);
    guard(fb, same, miss);
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = fb.icmp(IntCC::Ugt, nent, slot);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let p = fb.scaled_addr(base, slot, l.prop_size);
    let meta = fb.load_with(PTR_MEM, p, l.prop_meta, super::mem::obj());
    let required = if write { PROP_WRITABLE } else { 0 };
    let attrs = bin_imm(fb, BinaryOp::Band, PTR, meta, (PROP_ACCESSOR | required) as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, attrs, required as i64);
    guard(fb, data, miss);
    p
}

// ----- entries ---------------------------------------------------------------------------------

/// The NaN-boxed word of the number `n` (F64; NaN canonicalized as `PackedValue` stores it).
pub(crate) fn num_word(fb: &mut FunctionBuilder, n: IrValue) -> IrValue {
    JS_PACK.emit_number(fb, n)
}

/// What the emitters read of the engine's state, as it was when a compile was asked for
/// (`Lang::JitView`).
#[cfg(feature = "jit")]
#[derive(Default)]
pub struct View {
    /// By prototype and pc.
    names: FastMap<(usize, usize), Name>,
    /// By object, prototype and constant.
    fields: FastMap<(u64, usize, usize), Steady>,
    /// By prototype and constant.
    keys: FastMap<(usize, usize), (u64, Pin)>,
    /// The tag of the receivers that the read at a pc of a prototype saw and what it reads from them.
    kinds: FastMap<(usize, usize), (u8, Steady)>,
    /// What the reads at a pc of a prototype find in what their receivers inherit from; whether they
    /// call it.
    inherited: FastMap<(usize, usize), (bool, Vec<Inherited>)>,
    /// The engine.
    lang: usize,
    /// What `jit_shared_shape` gives, by id.
    shapes: FastMap<u32, (usize, u32)>,
    /// `StrKeyIc::ways`.
    key_ways: usize,
    array_proto: usize,
    /// What shows that arrays inherit no elements.
    no_elements: Option<Watched>,
    /// The shape of arrays that loops step by index, and what shows it.
    stepped: Option<(u32, Watched)>,
    /// What shows that an Array Iterator has no `return`.
    no_return: Option<Watched>,
}

#[cfg(feature = "jit")]
type Pin = std::rc::Rc<dyn std::any::Any>;

/// Objects that have not changed while the words at `flags` read 1.
#[cfg(feature = "jit")]
struct Watched {
    flags: Vec<usize>,
    pin: Pin,
}

#[cfg(feature = "jit")]
impl Watched {
    fn new(all: impl IntoIterator<Item = crate::value::Gc>) -> Option<Watched> {
        let held: Vec<_> = all.into_iter().map(|o| Some((o.watch()?, o))).collect::<Option<_>>()?;
        Some(Watched { flags: held.iter().map(|(flag, _)| flag.as_ptr() as usize).collect(), pin: std::rc::Rc::new(held) })
    }

    fn guard(&self, fb: &mut FunctionBuilder, pins: &mut Vec<Pin>, miss: Block) {
        for &flag in &self.flags {
            let at = fb.iconst(PTR, flag as i64);
            lumen_vm::bytecode::jit::steady_guard(fb, at, miss);
        }
        pins.push(self.pin.clone());
    }
}

/// What a name is on the prototype `parent` and those above it for as long as none of them changes.
#[cfg(feature = "jit")]
struct Inherited {
    /// The shapes of the receivers, which tell that they do not have the name themselves.
    shapes: Vec<u32>,
    parent: usize,
    watched: Watched,
    word: u64,
}

#[cfg(feature = "jit")]
impl Inherited {
    /// `name` as objects with the prototype `parent` inherit it; whether it is a getter.
    fn find(parent: crate::value::Gc, name: &str) -> Option<(Inherited, bool)> {
        use crate::value::Value;
        const MOST: usize = 4;
        let at = crate::value::Gc::as_ptr(&parent) as usize;
        let (mut chain, mut next) = (Vec::new(), Some(parent));
        let (mut value, mut getter) = (Value::Undefined, false);
        while let Some(o) = next {
            let b = o.try_borrow().ok()?;
            let named = matches!(b.exotic, Exotic::None | Exotic::Array | Exotic::StrWrap) && b.ic_plain.get();
            if !named || chain.len() == MOST {
                return None;
            }
            if let Some(p) = b.props.slot_of(name).and_then(|slot| b.props.entry_at(slot)) {
                getter = p.accessor();
                value = if getter { p.getter().filter(|g| matches!(g, Value::Obj(_)))?.clone() } else { p.value() };
                drop(b);
                chain.push(o);
                break;
            }
            next = b.proto.clone();
            drop(b);
            chain.push(o);
        }
        let value = crate::value::PackedValue::pack(value);
        let word = value.bits();
        let Watched { flags, pin } = Watched::new(chain)?;
        let watched = Watched { flags, pin: std::rc::Rc::new((pin, value)) };
        Some((Inherited { shapes: Vec::new(), parent: at, watched, word }, getter))
    }

    /// The word, for a receiver at `gc` of one of the shapes.
    fn read(&self, fb: &mut FunctionBuilder, l: &Layout, pins: &mut Vec<Pin>, gc: IrValue, miss: Block) -> IrValue {
        if !self.shapes.iter().all(|&s| telling(s)) {
            exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array, Exotic::StrWrap], miss);
        }
        let p = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
        let same = cmp_imm(fb, IntCC::Eq, PTR, p, self.parent as i64);
        guard(fb, same, miss);
        self.watched.guard(fb, pins, miss);
        fb.iconst(Type::I64, self.word as i64)
    }
}

/// A name whose cache held (see [`crate::bytecode::NameProof`]).
#[cfg(feature = "jit")]
struct Name {
    anchor: usize,
    anchor_ptr: usize,
    gens: Vec<(usize, u32)>,
    pin: Pin,
    of: Named,
}

#[cfg(feature = "jit")]
enum Named {
    Global { env: usize, shape: u32, slot: u32, steady: Option<Steady> },
    /// The value at `at`; `word` when it never changes and owns nothing.
    Binding { at: usize, word: Option<u64>, assigned: bool },
}

#[cfg(feature = "jit")]
impl View {
    pub(crate) fn new(i: &crate::interpreter::Interp) -> View {
        use crate::bytecode::iter_fast;
        let plain = i.array_prototypes_unshadowed();
        // Finding it out makes objects, which is for this thread.
        layout();
        View {
            lang: std::ptr::from_ref(i) as usize,
            key_ways: i.str_key_ic.ways as usize,
            array_proto: crate::value::Gc::as_ptr(&i.array_proto) as usize,
            no_elements: plain.then(|| Watched::new([i.array_proto.clone(), i.object_proto.clone()])).flatten(),
            stepped: iter_fast::array_proof(i).and_then(|(shape, protos)| Some((shape, Watched::new(protos)?))),
            no_return: iter_fast::no_return_proof(i).and_then(Watched::new),
            ..View::default()
        }
    }

    fn at<'a>(view: *const u8) -> &'a View {
        // SAFETY: the shared JIT passes the language's view, which outlives the building of a unit.
        unsafe { &*view.cast() }
    }

    /// Look at the name the instruction `insn` at `pc` of `p` reads or writes; the word it reads if
    /// that is expected to stay.
    pub(crate) fn look_name(&mut self, i: &crate::interpreter::Interp, p: &JsProto, pc: usize, insn: &lumen_vm::bytecode::Insn) -> Option<u64> {
        use crate::bytecode::NameHolder;
        use crate::value::{PackedValue, Value};
        let Value::Num(op) = p.consts.get(insn.k())? else { return None };
        let chunk = p.data.chunk();
        let (_, c) = chunk.name_op(*op as usize);
        let proof = chunk.name_proof(c)?;
        let (of, word) = match proof.holder {
            NameHolder::Global { env, shape, slot } => {
                let steady = steady(&i.global, |p| (p.shape() == shape).then_some(slot as usize));
                let word = steady.as_ref().map(|s| s.word);
                (Named::Global { env, shape, slot, steady }, word)
            }
            NameHolder::Binding { at, import } => {
                // SAFETY: the proof holds now. A binding stays initialized.
                let b = unsafe { &*at };
                if !b.initialized {
                    return None;
                }
                let fixed = !b.mutable && matches!(b.value, Value::Num(_) | Value::Bool(_) | Value::Undefined | Value::Null);
                let word = fixed.then(|| PackedValue::bits_of(&b.value));
                (Named::Binding { at: std::ptr::from_ref(&b.value) as usize, word, assigned: b.mutable && !import }, None)
            }
        };
        let name = Name { anchor: proof.anchor, anchor_ptr: proof.anchor_ptr, gens: proof.gens, pin: std::rc::Rc::new(proof.pin), of };
        self.names.insert((std::ptr::from_ref(p) as usize, pc), name);
        word
    }

    /// Look at the field that constant `k` of `p` names, of `object`; the word it holds if that is
    /// expected to stay.
    pub(crate) fn look_field(&mut self, object: u64, p: &JsProto, k: usize) -> Option<u64> {
        use crate::value::Value;
        // SAFETY: the word is of a value the view keeps; no reference is taken over.
        let object_value = std::mem::ManuallyDrop::new(unsafe { crate::value::PackedValue::from_bits(object) });
        let Value::Obj(o) = object_value.unpack() else { return None };
        let name = super::super::lang::field_text(p, k)?;
        let steady = steady(&o, |props| props.slot_of(name))?;
        let word = steady.word;
        self.fields.insert((object, std::ptr::from_ref(p) as usize, k), steady);
        Some(word)
    }

    /// Look at the shapes of the objects that got a property at the site with `ways`.
    pub(crate) fn look_shapes<'a>(&mut self, ways: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>) {
        for st in ways.map(std::cell::Cell::get).filter(|st| st.depth == crate::bytecode::IC_CREATE) {
            for id in [st.recv_shape, st.holder_shape] {
                if let Some(shape) = crate::value::jit_shared_shape(id) {
                    self.shapes.insert(id, shape);
                }
            }
        }
    }

    pub(crate) fn look_key(&mut self, p: &JsProto, k: usize, key: Option<(u64, Pin)>) {
        if let Some((word, pin)) = key {
            self.keys.insert((std::ptr::from_ref(p) as usize, k), (word, std::rc::Rc::new(pin)));
        }
    }

    /// Look at the read of field `k` at `pc` of `p`, whose cache has `ways`.
    pub(crate) fn look_kind<'a>(
        &mut self,
        i: &crate::interpreter::Interp,
        p: &JsProto,
        (pc, k): (usize, usize),
        ways: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>,
    ) {
        let mut seen = ways.map(std::cell::Cell::get).filter(|way| way.depth != crate::bytecode::IC_EMPTY);
        let Some(first) = seen.next().filter(|way| way.depth == 0 && seen.next().is_none()) else { return };
        for (tag, proto) in [(TAG_STR, &i.string_proto), (super::TAG_NUM, &i.number_proto)] {
            let at = {
                let Ok(b) = proto.try_borrow() else { return };
                if b.props.shape() != first.recv_shape || !matches!(b.exotic, Exotic::None | Exotic::StrWrap) || !b.ic_plain.get() {
                    continue;
                }
                let name = super::super::lang::field_text(p, k);
                name.filter(|n| *n != "length" && !n.as_bytes().first().is_none_or(u8::is_ascii_digit)).and_then(|n| b.props.slot_of(n))
            };
            if let Some(read) = at.and_then(|at| held(proto, at)) {
                self.kinds.insert((std::ptr::from_ref(p) as usize, pc), (tag, read));
            }
            return;
        }
    }

    /// Look at the read of field `k` at `pc` of `p`, whose cache has `ways`: the word it gives, when
    /// all receivers inherit the same.
    pub(crate) fn look_inherited<'a>(
        &mut self,
        i: &crate::interpreter::Interp,
        p: &JsProto,
        (pc, k): (usize, usize),
        ways: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>,
    ) -> Option<u64> {
        use crate::bytecode::{IC_ABSENT, IC_ARR_KEYCHK, IC_EMPTY, IC_GETTER};
        let name = super::super::lang::field_text(p, k)?;
        if name == "length" || name.as_bytes().first().is_none_or(u8::is_ascii_digit) {
            return None;
        }
        let mut found: Vec<Inherited> = Vec::new();
        let mut computed = None;
        for st in ways.map(std::cell::Cell::get).filter(|st| st.depth != IC_EMPTY) {
            let inherits = st.depth == IC_ABSENT || st.depth < 0x80 && st.depth & !(IC_GETTER | IC_ARR_KEYCHK) != 0;
            let parent = i.parent_of(st.recv_shape).filter(|_| inherits)?;
            let at = crate::value::Gc::as_ptr(&parent) as usize;
            if let Some(known) = found.iter_mut().find(|f| f.parent == at) {
                known.shapes.push(st.recv_shape);
                continue;
            }
            let (mut one, getter) = Inherited::find(parent, name)?;
            if *computed.get_or_insert(getter) != getter {
                return None;
            }
            one.shapes.push(st.recv_shape);
            found.push(one);
        }
        let getter = computed?;
        let word = found.iter().all(|f| f.word == found[0].word).then_some(found[0].word);
        self.inherited.insert((std::ptr::from_ref(p) as usize, pc), (getter, found));
        word.filter(|_| !getter)
    }

    pub(crate) fn has_key(&self, p: &JsProto, k: usize) -> bool {
        self.keys.contains_key(&(std::ptr::from_ref(p) as usize, k))
    }

    /// `IcFieldSpec::key`.
    pub(crate) fn key(&self, p: *const u8, k: usize) -> Option<(u64, Pin)> {
        self.keys.get(&(p as usize, k)).cloned()
    }
}

#[cfg(feature = "jit")]
type JsProto = lumen_vm::bytecode::Proto<super::super::JsLang>;

/// Branch to `miss` unless the cache of the name the instruction at `pc` of `p` names holds. The
/// running environment is the innermost frame's (`State::cur_env`), or the one a callee run in
/// place was bound to (its first word).
#[cfg(feature = "jit")]
#[allow(clippy::too_many_arguments)]
fn name_guards<'v>(
    fb: &mut FunctionBuilder,
    view: &'v View,
    pins: &mut Vec<Pin>,
    p: &JsProto,
    pc: usize,
    lang: IrValue,
    words: Option<lumen_vm::bytecode::jit::Bound>,
    miss: Block,
) -> Option<&'v Named> {
    use crate::interpreter::Interp;
    use std::mem::offset_of;
    let name = view.names.get(&(std::ptr::from_ref(p) as usize, pc))?;
    let interp = offset_of!(super::super::JsLang, 0) as i32;
    use lumen_vm::bytecode::jit::Bound;
    let env = match words {
        // SAFETY: the unit being built keeps the words.
        Some(Bound::Known(w)) => {
            if unsafe { (*w)[0] } != name.anchor_ptr as u64 {
                return None;
            }
            None
        }
        Some(Bound::At(w)) => {
            let e = fb.load_with(PTR_MEM, w, 0, super::mem::scope());
            Some(cmp_imm(fb, IntCC::Eq, PTR, e, name.anchor_ptr as i64))
        }
        None => {
            let at = interp + (offset_of!(Interp, vm_shared) + offset_of!(super::super::State, cur_env)) as i32;
            let e = fb.load_with(PTR_MEM, lang, at, super::mem::own_scope());
            Some(cmp_imm(fb, IntCC::Eq, PTR, e, name.anchor as i64))
        }
    };
    if let Some(env) = env {
        guard(fb, env, miss);
    }
    for &(addr, want) in &name.gens {
        let a = fb.iconst(PTR, addr as i64);
        let g = fb.load_with(MemKind::I32, a, 0, super::mem::scope());
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, g, want as i32 as i64);
        guard(fb, same, miss);
    }
    pins.push(name.pin.clone());
    Some(&name.of)
}

/// `Lang::JIT_GLOBAL_GET`: the cache of the `GetGlobal` at `pc` of `p` (see
/// [`crate::bytecode::NameProof`]) checked inline.
#[cfg(feature = "jit")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn global_get(
    fb: &mut FunctionBuilder,
    view: &View,
    pins: &mut Vec<Pin>,
    p: &JsProto,
    pc: usize,
    lang: IrValue,
    words: Option<lumen_vm::bytecode::jit::Bound>,
    miss: Block,
) -> Option<lumen_vm::bytecode::jit::GlobalAt> {
    use crate::interpreter::Interp;
    use lumen_vm::bytecode::jit::GlobalAt;
    use std::mem::offset_of;
    let l = layout()?;
    let (env, shape, slot, steady) = match name_guards(fb, view, pins, p, pc, lang, words, miss)? {
        Named::Global { env, shape, slot, steady } => (*env, *shape, *slot, steady),
        Named::Binding { word: Some(word), .. } => return Some(GlobalAt::Word(fb.iconst(Type::I64, *word as i64))),
        Named::Binding { at, .. } => return Some(GlobalAt::At(fb.iconst(PTR, *at as i64), 0)),
    };
    let interp = offset_of!(super::super::JsLang, 0) as i32;
    // A function of another realm reads its globals through the code path.
    let ge = fb.load_with(PTR_MEM, lang, interp + offset_of!(Interp, global_env) as i32, super::mem::own_scope());
    let realm = cmp_imm(fb, IntCC::Eq, PTR, ge, env as i64);
    guard(fb, realm, miss);
    if let Some(s) = steady {
        s.guard(fb, miss);
        pins.push(s.pin.clone());
        return Some(GlobalAt::Word(fb.iconst(Type::I64, s.word as i64)));
    }
    let gc = fb.load_with(PTR_MEM, lang, interp + offset_of!(Interp, global) as i32, super::mem::own_scope());
    let ic = PropIc { ways: vec![(shape, slot)], ..PropIc::default() };
    Some(GlobalAt::Word(prop_word_gc(fb, l, gc, &ic, miss)))
}

/// `Lang::JIT_GLOBAL_SET`: the variable the `SetGlobal` at `pc` of `p` assigns, by its cache.
#[cfg(feature = "jit")]
pub(crate) fn global_set(
    fb: &mut FunctionBuilder,
    view: &View,
    pins: &mut Vec<Pin>,
    p: &JsProto,
    pc: usize,
    lang: IrValue,
    miss: Block,
) -> Option<(IrValue, i32)> {
    let Named::Binding { at, assigned: true, .. } = name_guards(fb, view, pins, p, pc, lang, None, miss)? else {
        return None;
    };
    Some((fb.iconst(PTR, *at as i64), 0))
}

/// What the entry of `o` that `slot` names holds for as long as `o` does not change, where that
/// is to be expected: a data property for-in does not show, as methods and all built-in ones are,
/// of an object whose shape does not tell its slots (reading those takes many tests).
#[cfg(feature = "jit")]
fn steady(o: &crate::value::Gc, slot: impl FnOnce(&crate::value::Props) -> Option<usize>) -> Option<Steady> {
    let at = {
        let b = o.try_borrow().ok()?;
        if telling(b.props.shape()) || !matches!(b.exotic, Exotic::None) || !b.ic_plain.get() {
            return None;
        }
        let at = slot(&b.props)?;
        if b.props.entry_at(at)?.enumerable() {
            return None;
        }
        at
    };
    held(o, at)
}

/// The data property `at` of `o`, for as long as `o` does not change.
#[cfg(feature = "jit")]
fn held(o: &crate::value::Gc, at: usize) -> Option<Steady> {
    let value = {
        let b = o.try_borrow().ok()?;
        let p = b.props.entry_at(at).filter(|p| !p.accessor())?;
        crate::value::PackedValue::pack(p.value())
    };
    let flag = o.watch()?;
    Some(Steady { word: value.bits(), flag: flag.as_ptr(), pin: std::rc::Rc::new((o.clone(), value, flag)) })
}

/// [`SequenceSpec::steps`](lumen_vm::bytecode::jit::SequenceSpec::steps): what
/// [`array_ok`](crate::bytecode::iter_fast::array_ok) tells of the array at `v`.
#[cfg(feature = "jit")]
pub(crate) fn plain_sequence(
    fb: &mut FunctionBuilder,
    view: &View,
    pins: &mut Vec<Pin>,
    v: IrValue,
    miss: Block,
) -> Option<()> {
    let l = layout()?;
    let (shape, watched) = view.stepped.as_ref()?;
    let gc = object(fb, l, v, miss, false);
    let ex = fb.load_with(MemKind::I32U8, gc, l.exotic, super::mem::obj());
    let is_arr = cmp_imm(fb, IntCC::Eq, Type::I32, ex, Exotic::Array as u8 as i64);
    let plain = fb.load_with(MemKind::I32U8, gc, l.ic_plain, super::mem::obj());
    let ok = fb.binary(BinaryOp::Band, is_arr, plain);
    guard(fb, ok, miss);
    let sh = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, Type::I32, sh, i64::from(*shape as i32));
    guard(fb, ok, miss);
    let proto = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, PTR, proto, view.array_proto as i64);
    guard(fb, ok, miss);
    watched.guard(fb, pins, miss);
    Some(())
}

/// [`SequenceSpec::usual`](lumen_vm::bytecode::jit::SequenceSpec::usual): the prototype of arrays and
/// that of their iterators are as [`array_ok`](crate::bytecode::iter_fast::array_ok) found them.
#[cfg(feature = "jit")]
pub(crate) fn usual_steps(fb: &mut FunctionBuilder, view: &View, pins: &mut Vec<Pin>, miss: Block) -> Option<()> {
    view.stepped.as_ref()?.1.guard(fb, pins, miss);
    Some(())
}

/// [`SequenceSpec::closes`](lumen_vm::bytecode::jit::SequenceSpec::closes): the iterators of arrays
/// and collections still have no `return` to call.
#[cfg(feature = "jit")]
pub(crate) fn plain_close(
    fb: &mut FunctionBuilder,
    view: &View,
    pins: &mut Vec<Pin>,
    miss: Block,
) -> Option<()> {
    view.no_return.as_ref()?.guard(fb, pins, miss);
    Some(())
}

/// [`WordFn::inline`](lumen_vm::bytecode::jit::WordFn::inline) of `Array.prototype.push`: a
/// number or an object onto packed elements with room for it.
#[cfg(feature = "jit")]
pub(crate) fn push_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    pins: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, v, _]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    append(fb, view, pins, this, v, None, miss)
}

/// The inline case of the element store that adds one: [`push_word`] where the index is the length.
#[cfg(feature = "jit")]
pub(crate) fn append_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    pins: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, v, at]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    append(fb, view, pins, this, v, Some(at), miss)
}

#[cfg(feature = "jit")]
fn append(
    fb: &mut FunctionBuilder,
    view: *const u8,
    pins: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    this: IrValue,
    v: IrValue,
    index: Option<IrValue>,
    miss: Block,
) -> Option<IrValue> {
    let l = layout()?;
    let view = View::at(view);
    let watched = view.no_elements.as_ref()?;
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, this, 48);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_obj, miss);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, this, PACK_PAYLOAD as i64);
    let gc = if PTR == Type::I64 { gc } else { fb.convert(ConvOp::Wrap, PTR, gc) };
    unborrowed(fb, l, gc, miss);
    exotic_is(fb, l, gc, &[Exotic::Array], miss);
    for (at, want) in [(l.extensible, 1), (l.elem_mode, 1), (l.proto_flag, 0), (l.has_far, 0)] {
        let b = fb.load_with(MemKind::I32U8, gc, at, super::mem::obj());
        let ok = cmp_imm(fb, IntCC::Eq, Type::I32, b, want);
        guard(fb, ok, miss);
    }
    let proto = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, PTR, proto, view.array_proto as i64);
    guard(fb, ok, miss);
    watched.guard(fb, pins, miss);

    // Its own writable `length`, which counts the elements there are.
    let shape = fb.load_with(PTR_MEM, gc, l.shape_rc, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Ne, PTR, shape, 0);
    guard(fb, ok, miss);
    let slot = fb.load_with(PTR_U32, shape, l.shape_len_slot, super::mem::obj());
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let ok = fb.icmp(IntCC::Ult, slot, nent);
    guard(fb, ok, miss);
    let owned = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Ne, PTR, owned, 0);
    guard(fb, ok, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let prop = fb.scaled_addr(base, slot, l.prop_size);
    let meta = fb.load_with(PTR_MEM, prop, l.prop_meta, super::mem::obj());
    let attrs = bin_imm(fb, BinaryOp::Band, PTR, meta, (PROP_ACCESSOR | PROP_WRITABLE) as i64);
    let ok = cmp_imm(fb, IntCC::Eq, PTR, attrs, PROP_WRITABLE as i64);
    guard(fb, ok, miss);
    let d = dense(fb, l, gc, miss);
    let first = fb.load_with(PTR_MEM, d, l.packed_ptr, super::mem::dense());
    let ok = cmp_imm(fb, IntCC::Ne, PTR, first, 0);
    guard(fb, ok, miss);
    let len = fb.load_with(PTR_U32, d, l.packed_len, super::mem::dense());
    let cap = fb.load_with(PTR_U32, d, l.packed_cap, super::mem::dense());
    let ok = fb.icmp(IntCC::Ult, len, cap);
    guard(fb, ok, miss);
    let count = fb.convert(ConvOp::FromSint, Type::F64, len);
    let bits = fb.convert(ConvOp::Bitcast, Type::I64, count);
    let known = fb.load_with(MemKind::I64, prop, l.prop_packed, super::mem::val());
    let ok = fb.icmp(IntCC::Eq, bits, known);
    guard(fb, ok, miss);
    if let Some(index) = index {
        let ok = fb.icmp(IntCC::Eq, bits, index);
        guard(fb, ok, miss);
    }

    // Only what stores a handle counts it and ends the proof that there are none.
    let (handle, put) = (fb.create_block(), fb.create_block());
    let num = is_num_bits(fb, v);
    fb.brif(num, put, &[], handle, &[]);
    fb.switch_to_block(handle);
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, v, 48);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_obj, miss);
    let o = bin_imm(fb, BinaryOp::Band, Type::I64, v, PACK_PAYLOAD as i64);
    let o = if PTR == Type::I64 { o } else { fb.convert(ConvOp::Wrap, PTR, o) };
    let rc = lumen_codegen::MemFlags::new(super::mem::RC);
    let n = fb.load_with(MemKind::I32, o, 0, rc);
    let up = bin_imm(fb, BinaryOp::Iadd, Type::I32, n, 1);
    let stuck = cmp_imm(fb, IntCC::Eq, Type::I32, up, 0);
    let up = fb.select(stuck, n, up);
    fb.store_with(MemKind::I32, o, up, 0, rc);
    holds_handles(fb, l, d);
    fb.jump(put, &[]);
    fb.switch_to_block(put);
    let at = fb.scaled_addr(first, len, ELEM_SIZE);
    fb.store_with(MemKind::I64, at, v, 0, super::mem::val());
    let more = bin_imm(fb, BinaryOp::Iadd, PTR, len, 1);
    fb.store_with(PTR_U32, d, more, l.packed_len, super::mem::dense());
    let one = fb.f64const(1.0);
    let count = fb.binary(BinaryOp::Fadd, count, one);
    let bits = fb.convert(ConvOp::Bitcast, Type::I64, count);
    fb.store_with(MemKind::I64, prop, bits, l.prop_packed, super::mem::val());
    Some(bits)
}

/// The header of the string the word `v` is; anything else to `miss`.
#[cfg(feature = "jit")]
fn text(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, v, 48);
    let is = cmp_imm(fb, IntCC::Eq, Type::I64, top, (PACK_STR >> 48) as i64);
    guard(fb, is, miss);
    bin_imm(fb, BinaryOp::Band, Type::I64, v, PACK_PAYLOAD as i64)
}

/// The unit at the number `at` (a word) of the string `this`, known to be ASCII.
#[cfg(feature = "jit")]
fn ascii_unit(fb: &mut FunctionBuilder, this: IrValue, at: IrValue, miss: Block) -> IrValue {
    let header = text(fb, this, miss);
    let num = is_num_bits(fb, at);
    guard(fb, num, miss);
    let at = fb.convert(ConvOp::Bitcast, Type::F64, at);
    let at = fb.index_from_f64(at, PTR, miss);
    lumen_vm::bytecode::jit::text::ascii_at(fb, header, at, super::mem::str(), miss)
}

/// The usual case of `String.prototype.charCodeAt` and `codePointAt`.
#[cfg(feature = "jit")]
pub(crate) fn unit_word(
    fb: &mut FunctionBuilder,
    _: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, at, _]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    if PTR != Type::I64 {
        return None;
    }
    let unit = ascii_unit(fb, this, at, miss);
    let n = fb.convert(ConvOp::FromSint, Type::F64, unit);
    Some(fb.convert(ConvOp::Bitcast, Type::I64, n))
}

/// The string of one unit at an index of a string, once it was made.
#[cfg(feature = "jit")]
pub(crate) fn character_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, at, _]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    const { assert!(std::mem::size_of::<Option<crate::lstr::LStr>>() == std::mem::size_of::<usize>()) };
    if PTR != Type::I64 {
        return None;
    }
    let unit = ascii_unit(fb, this, at, miss);
    use crate::interpreter::Interp;
    use std::mem::offset_of;
    let made = View::at(view).lang + offset_of!(Interp, unit_strs);
    let made = fb.iconst(PTR, made as i64);
    let place = fb.scaled_addr(made, unit, std::mem::size_of::<usize>() as i64);
    let header = fb.load_with(PTR_MEM, place, 0, super::mem::str());
    let is = cmp_imm(fb, IntCC::Ne, PTR, header, 0);
    guard(fb, is, miss);
    Some(bin_imm(fb, BinaryOp::Bor, Type::I64, header, PACK_STR as i64))
}

/// `Lang::JIT_KIND_FIELD`: the methods of strings and numbers.
#[cfg(feature = "jit")]
pub(crate) fn kind_field(view: &View, p: &JsProto, pc: usize) -> Option<(u8, Steady)> {
    view.kinds.get(&(std::ptr::from_ref(p) as usize, pc)).cloned()
}

/// `Lang::JIT_INHERITED_FIELD`: what prototypes that are expected to stay as they are have.
#[cfg(feature = "jit")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn inherited_field(
    fb: &mut FunctionBuilder, view: &View, pins: &mut Vec<Pin>, p: &JsProto, pc: usize, v: IrValue, getter: bool, miss: Block,
) -> Option<IrValue> {
    let l = layout()?;
    let (_, all) = view.inherited.get(&(std::ptr::from_ref(p) as usize, pc)).filter(|f| f.0 == getter)?;
    let gc = object(fb, l, v, miss, false);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let (last, others) = all.split_last()?;
    if others.is_empty() {
        let same = shape_among(fb, shape, &last.shapes);
        guard(fb, same, miss);
        return Some(last.read(fb, l, pins, gc, miss));
    }
    let got = fb.create_block();
    let word = fb.append_block_param(got, Type::I64);
    for one in others {
        let (hit, next) = (fb.create_block(), fb.create_block());
        let same = shape_among(fb, shape, &one.shapes);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);
        fb.switch_to_block(hit);
        let w = one.read(fb, l, pins, gc, miss);
        fb.jump(got, &[w]);
        fb.switch_to_block(next);
    }
    let same = shape_among(fb, shape, &last.shapes);
    guard(fb, same, miss);
    let w = last.read(fb, l, pins, gc, miss);
    fb.jump(got, &[w]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    Some(word)
}

/// `Lang::JIT_STEADY_FIELD`: [`steady`] for an own property.
#[cfg(feature = "jit")]
pub(crate) fn steady_field(view: &View, object: u64, p: &JsProto, k: usize) -> Option<Steady> {
    view.fields.get(&(object, std::ptr::from_ref(p) as usize, k)).cloned()
}
