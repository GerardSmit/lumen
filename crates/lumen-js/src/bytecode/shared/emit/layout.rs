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
    Exotic, JsPack, Object, MIRROR_HOLE, PACK_BIGINT,
    PACK_BOOL, PACK_EMPTY, PACK_NULL, PACK_OBJ, PACK_STR, PACK_SYM, PACK_UNDEFINED,
    PROP_ACCESSOR, PROP_PLAIN, PROP_WRITABLE, SHAPE_ODD, SHAPE_PLACE, slot_in_box,
};
use lumen_vm::table::entry_vec::{NEAR_SHIFT, NOTED_FLAG, SHARED_FLAG};
use lumen_codegen::{
    BinaryOp, Block, ConvOp, FloatCC, FunctionBuilder, IntCC, MemKind, Type, Value as IrValue,
};
#[cfg(feature = "jit")]
use lumen_vm::bytecode::jit::{Given, Known, Steady};
use lumen_vm::bytecode::jit::ViewKinds;
use std::sync::OnceLock;

#[cfg(feature = "jit")]
mod instances;

// Zero-extending load of a `u32` field into a pointer-typed (`PTR`) IR value.
#[cfg(target_pointer_width = "64")]
const PTR_U32: MemKind = MemKind::I64U32;
#[cfg(target_pointer_width = "32")]
const PTR_U32: MemKind = MemKind::I32;

/// The value words of variables' cells.
pub(crate) const CELLS: lumen_codegen::ir::AliasClass = super::mem::CELL;
/// What says of an object which kind of callable, cell or record it is.
pub(crate) const HEADERS: lumen_codegen::ir::AliasClass = super::mem::OBJ;
/// What making or refilling a record writes.
pub(crate) const RECORD_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::RECORD_WRITES;

/// `JoinSpec::short`.
pub(crate) fn guard_short(fb: &mut FunctionBuilder, text: IrValue, miss: Block) {
    const MOST: usize = crate::interpreter::MAX_STR_LEN / (2 * lumen_vm::bytecode::jit::MOST_VALUES);
    lumen_vm::bytecode::jit::text::guard_length(fb, text, MOST as u32, super::mem::str(), miss);
}
pub(crate) const LOOP_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::LOOP_WRITES;
/// The memory entering a typed array into the element window writes.
pub(crate) const WINDOWS: &[lumen_codegen::ir::AliasClass] = &[super::mem::TAW, super::mem::TST, super::mem::RC];
pub(crate) const ELEMENT_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::ELEMENT_WRITES;
pub(crate) const PROPERTY_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::PROPERTY_WRITES;
pub(crate) const PUT_WRITES: &[lumen_codegen::ir::AliasClass] = super::mem::PUT_WRITES;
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
// top 16 bits, sign masked off, lie below the first tag (`PACK_UNDEFINED`); the tags with a
// sign mask onto that one or later ones, so `(top & 0x7fff) < TOP_UNDEFINED` is "Num".
const TOP_UNDEFINED: i64 = (PACK_UNDEFINED >> 48) as i64;
const TOP_EMPTY: i64 = (PACK_EMPTY >> 48) as i64;
const TOP_NULL: i64 = (PACK_NULL >> 48) as i64;
const TOP_BOOL: i64 = (PACK_BOOL >> 48) as i64;
const TOP_BIGINT: i64 = (PACK_BIGINT >> 48) as i64;
const TOP_OBJ: i64 = (PACK_OBJ >> 48) as i64;

const _: () = {
    // Every tag sits at or above the number cut-off once the sign is masked off, and the
    // refcounted words are exactly those from BIGINT on, objects the last of them.
    assert!(TOP_UNDEFINED == 0x7ff9);
    assert!((TOP_BIGINT & 0x7fff) == TOP_UNDEFINED);
    assert!(TOP_EMPTY > TOP_UNDEFINED && TOP_NULL > TOP_UNDEFINED && TOP_BOOL > TOP_UNDEFINED);
    assert!(PACK_BIGINT < PACK_SYM && PACK_SYM < PACK_STR && PACK_STR < PACK_OBJ);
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
    /// The property slots in the box of an object that has them there.
    slots: i32,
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
    /// `Object::proto` (`Option<Gc>`: a nullable handle word).
    proto: i32,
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
                slots: i(crate::value::GC_SLOTS_OFFSET)?,
                shape_rc: i(props + p.shape_rc)?,
                shape_len_slot: i(p.shape_len_slot)?,
                shape_strong: i(p.shape_strong)?,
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

/// Where a box says whether it is borrowed, watched or relied on (`CellSpec::relied`).
#[cfg(feature = "jit")]
pub(crate) fn borrow_offset() -> i32 {
    layout().map_or(0, |l| l.borrow)
}

/// Guard that the object at `gc` is not borrowed, and that nothing watches it or relies on it.
fn unborrowed(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) {
    let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
    let free = cmp_imm(fb, IntCC::Eq, Type::I32, flag, 0);
    guard(fb, free, miss);
}

/// Whether a match of the shape id `shape` alone proves an ordinary object whose named entries
/// are all writable data properties of its own (see [`SHAPE_ODD`]).
fn telling(shape: u32) -> bool {
    shape & SHAPE_ODD == 0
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

/// Guard the length at `prop` of an array is a number; return it as F64.
fn length_num(fb: &mut FunctionBuilder, prop: IrValue, miss: Block) -> IrValue {
    let bits = fb.load_with(MemKind::I64, prop, 0, super::mem::len());
    let num = is_num_bits(fb, bits);
    guard(fb, num, miss);
    fb.load_with(MemKind::F64, prop, 0, super::mem::len())
}

/// The capacity of the entries of the object at `gc`, with its flags.
fn entries_cap(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue) -> IrValue {
    fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj())
}

/// The attributes of the entry at `slot` of the object at `gc`, whose entries have the capacity `cap`
/// that says there are any noted.
fn noted(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, cap: IrValue, slot: IrValue) -> IrValue {
    let cells = bin_imm(fb, BinaryOp::Band, PTR, cap, i64::from(lumen_vm::table::entry_vec::CELLS));
    let from = fb.binary(BinaryOp::Isub, cells, slot);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let at = fb.scaled_addr(base, from, WORD);
    fb.load_with(PTR_MEM, at, -(WORD as i32), super::mem::obj())
}

/// Guard that of the attributes `among` the entry at `slot` of the object at `gc` has just `want`, which
/// is what those have of which nothing is noted.
fn attributes(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, slot: IrValue, (among, want): (usize, usize), miss: Block) {
    debug_assert!(PROP_PLAIN & among == want);
    let cap = entries_cap(fb, l, gc);
    let flag = bin_imm(fb, BinaryOp::Band, PTR, cap, i64::from(NOTED_FLAG));
    let any = cmp_imm(fb, IntCC::Ne, PTR, flag, 0);
    let (some, done) = (fb.create_block(), fb.create_block());
    fb.brif(any, some, &[], done, &[]);
    fb.seal_block(some);
    fb.switch_to_block(some);
    let meta = noted(fb, l, gc, cap, slot);
    let has = bin_imm(fb, BinaryOp::Band, PTR, meta, among as i64);
    let ok = cmp_imm(fb, IntCC::Eq, PTR, has, want as i64);
    guard(fb, ok, miss);
    fb.jump(done, &[]);
    fb.seal_block(done);
    fb.switch_to_block(done);
}

/// Guard that the entries of the object at `gc` are its own.
fn owned(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) {
    let cap = entries_cap(fb, l, gc);
    let shared = bin_imm(fb, BinaryOp::Band, PTR, cap, i64::from(SHARED_FLAG));
    let own = cmp_imm(fb, IntCC::Eq, PTR, shared, 0);
    guard(fb, own, miss);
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
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::elem());
    let there = cmp_imm(fb, IntCC::Ne, Type::I64, bits, crate::value::PACK_EMPTY as i64);
    guard(fb, there, miss);
    bits
}

/// [`SequenceSpec::at`](lumen_vm::bytecode::jit::SequenceSpec::at): the packed elements of a plain array.
/// Its `length` is never below their number.
#[cfg(feature = "jit")]
pub(crate) fn array_element(fb: &mut FunctionBuilder, v: IrValue, index: IrValue, past: Block, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    let gc = object(fb, l, v, miss, false);
    exotic_is(fb, l, gc, &[Exotic::Array], miss);
    let i = fb.index_from_f64(index, PTR, miss);
    let d = dense(fb, l, gc, past);
    let word = packed_element(fb, l, d, i, past);
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::elem());
    let there = cmp_imm(fb, IntCC::Ne, Type::I64, bits, crate::value::PACK_EMPTY as i64);
    guard(fb, there, miss);
    bits
}

/// The element `index` of the array or plain object `v` when it is packed: the address of its word,
/// and the element storage.
fn any_element(fb: &mut FunctionBuilder, l: &Layout, v: IrValue, index: IrValue, miss: Block) -> (IrValue, IrValue) {
    let gc = object(fb, l, v, miss, true);
    exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array], miss);
    let i = fb.index_from_f64(index, PTR, miss);
    let d = dense(fb, l, gc, miss);
    (packed_element(fb, l, d, i, miss), d)
}

/// [`any_element`] when its value needs no drop.
fn plain_element(fb: &mut FunctionBuilder, l: &Layout, v: IrValue, index: IrValue, miss: Block) -> (IrValue, IrValue) {
    let (word, d) = any_element(fb, l, v, index, miss);
    let old = fb.load_with(MemKind::I64, word, 0, super::mem::elem());
    let bad = needs_release(fb, old);
    let droppable = cmp_imm(fb, IntCC::Eq, Type::I32, bad, 0);
    guard(fb, droppable, miss);
    (word, d)
}

/// The packed elements of the storage `d` may hold a handle from here on: they are released and
/// copied one by one.
fn holds_handles(fb: &mut FunctionBuilder, l: &Layout, d: IrValue) {
    let no = fb.iconst(Type::I32, 0);
    fb.store_with(MemKind::I32U8, d, no, l.packed_flat, super::mem::proof());
}

/// `ElemPlainRef::at`: the word of a packed element of an array or plain object.
pub(crate) fn elem_any_at(fb: &mut FunctionBuilder, v: IrValue, index: IrValue, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let (word, d) = any_element(fb, l, v, index, miss);
    let old = fb.load_with(MemKind::I64, word, 0, super::mem::elem());
    let there = cmp_imm(fb, IntCC::Ne, Type::I64, old, crate::value::PACK_EMPTY as i64);
    guard(fb, there, miss);
    holds_handles(fb, l, d);
    word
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
    // `PackedValue::pack(Num(n))`: raw bits, NaN canonicalized.
    let packed = num_word(fb, n);
    fb.store_with(MemKind::I64, word, packed, 0, super::mem::elem());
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
    let len = fb.load_with(PTR_MEM, entry, g.len, super::mem::taw().length());
    fb.guard_in_bounds(i, len, miss);
    let store = ta_store(fb, g, entry, miss);
    (entry, i, store)
}

/// The store of the record `entry`, once it is long enough for the view and not lent.
fn ta_store(fb: &mut FunctionBuilder, g: &TaGeo, entry: IrValue, miss: Block) -> IrValue {
    let store = fb.load_with(PTR_MEM, entry, g.store, super::mem::taw());
    let end = fb.load_with(PTR_MEM, entry, g.end, super::mem::taw());
    let slen = fb.load_with(PTR_MEM, store, g.s_len, super::mem::tst());
    let long = fb.icmp(IntCC::Uge, slen, end);
    guard(fb, long, miss);
    let lends = fb.load_with(MemKind::I32, store, g.s_lends, super::mem::tst());
    let free = cmp_imm(fb, IntCC::Eq, Type::I32, lends, 0);
    guard(fb, free, miss);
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
    let len = fb.load_with(PTR_MEM, entry, g.len, super::mem::taw().length());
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

/// The memory [`lumen_vm::bytecode::jit::SequenceSpec::entry`] writes.
const CURSOR_CLASS: lumen_codegen::ir::AliasClass = lumen_vm::bytecode::jit::ROOM_CLASS;

/// The entries of the Map or Set of the word `over` and the byte that tells which of them it is.
fn entries_of(fb: &mut FunctionBuilder, over: IrValue, miss: Block) -> Option<(crate::builtins::collections::EntriesAt, IrValue, IrValue)> {
    let to = crate::builtins::collections::EntriesAt::get().filter(|_| std::mem::size_of::<usize>() == 8)?;
    let flags = super::mem::maps();
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, over, 48);
    let is_object = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_object, miss);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, over, 0xffff_ffff_ffff);
    let (at, tag, is) = crate::bytecode::shared::lang::entries_layout();
    let has = fb.load_with(MemKind::I32U8, gc, tag, flags);
    let found = cmp_imm(fb, IntCC::Eq, Type::I32, has, is as i64);
    guard(fb, found, miss);
    let data = fb.load_with(PTR_MEM, gc, at, flags);
    let which = fb.load_with(MemKind::I32U8, data, to.kind, flags);
    Some((to, data, which))
}

/// `SequenceSpec::step`: the next entry of the Map or Set `over`, which is at the next position.
pub(crate) fn step_entry(fb: &mut FunctionBuilder, over: IrValue, position: IrValue, pair: bool, on: Block, miss: Block) {
    use crate::builtins::collections::{EntriesAt, SEQUENCE};
    use lumen_vm::table::ordered_map::OrderedMap;
    type Pairs = OrderedMap<crate::value::PackedValue, crate::value::PackedValue>;
    let flags = super::mem::maps();
    let Some((EntriesAt { set, entries, first, gaps, hint, .. }, data, which)) = entries_of(fb, over, miss) else {
        fb.jump(miss, &[]);
        return;
    };
    let other = fb.load_with(MemKind::I64, data, gaps.1, flags);
    let dense = cmp_imm(fb, IntCC::Eq, Type::I64, other, 0);
    // A position is one less than the negative of four times the sequence number and the kind.
    let whole = fb.convert(ConvOp::ToSintAny, Type::I64, position);
    let n = bin_imm(fb, BinaryOp::Bxor, Type::I64, whole, -1);
    let stands = cmp_imm(fb, IntCC::Sge, Type::I64, n, 0);
    guard(fb, stands, miss);
    let number = bin_imm(fb, BinaryOp::Ushr, Type::I64, n, SEQUENCE);
    let start = fb.load_with(MemKind::I64, data, first, flags);
    let (at, uneven) = (fb.create_block(), fb.create_block());
    let k = fb.append_block_param(at, Type::I64);
    let even = fb.binary(BinaryOp::Isub, number, start);
    fb.brif(dense, at, &[even], uneven, &[]);
    fb.switch_to_block(uneven);
    let last = fb.load_with(MemKind::I64, data, hint.0, lumen_codegen::MemFlags::new(CURSOR_CLASS));
    let known = fb.icmp(IntCC::Eq, last, number);
    let place = fb.load_with(MemKind::I64, data, hint.1, lumen_codegen::MemFlags::new(CURSOR_CLASS));
    fb.brif(known, at, &[place], miss, &[]);
    fb.switch_to_block(at);
    let len = fb.load_with(MemKind::I64, data, entries.1, flags);
    let there = fb.icmp(IntCC::Ult, k, len);
    let (entry, none, end) = (fb.create_block(), fb.create_block(), fb.create_block());
    let nothing = fb.iconst(Type::I64, 0);
    fb.brif(there, entry, &[], none, &[]);
    fb.switch_to_block(none);
    let before = cmp_imm(fb, IntCC::Slt, Type::I64, k, 0);
    fb.brif(before, miss, &[], end, &[]);
    fb.switch_to_block(end);
    let done = fb.f64const(0.0);
    fb.jump(on, &[nothing, nothing, done]);
    fb.switch_to_block(entry);
    let base = fb.load_with(PTR_MEM, data, entries.0, flags);
    let is_set = cmp_imm(fb, IntCC::Eq, Type::I32, which, set as i64);
    let (narrow, wide) = (fb.iconst(Type::I64, 16), fb.iconst(Type::I64, 24));
    let size = if pair { wide } else { fb.select(is_set, narrow, wide) };
    let off = fb.binary(BinaryOp::Imul, k, size);
    let e = fb.binary(BinaryOp::Iadd, base, off);
    let hash = fb.load_with(MemKind::I64, e, 0, flags);
    let state = bin_imm(fb, BinaryOp::Band, Type::I64, hash, Pairs::STATE_BITS as i64);
    let live = cmp_imm(fb, IntCC::Eq, Type::I64, state, 0);
    guard(fb, live, miss);
    let of = bin_imm(fb, BinaryOp::Band, Type::I64, n, (1 << SEQUENCE) - 1);
    let words = if pair {
        let both = cmp_imm(fb, IntCC::Eq, Type::I64, of, 2);
        guard(fb, both, miss);
        let no_set = cmp_imm(fb, IntCC::Eq, Type::I32, is_set, 0);
        guard(fb, no_set, miss);
        [8, 16].map(|o| fb.load_with(MemKind::I64, e, o, flags))
    } else {
        let single = cmp_imm(fb, IntCC::Ne, Type::I64, of, 2);
        guard(fb, single, miss);
        let keys = cmp_imm(fb, IntCC::Eq, Type::I64, of, 1);
        let key = fb.binary(BinaryOp::Bor, keys, is_set);
        let (first, second) = (fb.iconst(Type::I64, 8), fb.iconst(Type::I64, 16));
        let o = fb.select(key, first, second);
        let at = fb.binary(BinaryOp::Iadd, e, o);
        [fb.load_with(MemKind::I64, at, 0, flags), nothing]
    };
    let (count, follow) = (fb.create_block(), fb.create_block());
    fb.brif(dense, count, &[], follow, &[]);
    fb.switch_to_block(count);
    let one = fb.f64const(f64::from(1 << SEQUENCE));
    let next = fb.binary(BinaryOp::Fsub, position, one);
    fb.jump(on, &[words[0], words[1], next]);
    fb.switch_to_block(follow);
    let numbers = fb.load_with(PTR_MEM, data, gaps.0, flags);
    let at = fb.scaled_addr(numbers, k, 4);
    let step = fb.load_with(MemKind::I64U32, at, 0, flags);
    let after = fb.binary(BinaryOp::Iadd, start, step);
    let after = bin_imm(fb, BinaryOp::Iadd, Type::I64, after, 1);
    let place = bin_imm(fb, BinaryOp::Iadd, Type::I64, k, 1);
    fb.store_with(MemKind::I64, data, after, hint.0, lumen_codegen::MemFlags::new(CURSOR_CLASS));
    fb.store_with(MemKind::I64, data, place, hint.1, lumen_codegen::MemFlags::new(CURSOR_CLASS));
    let n = bin_imm(fb, BinaryOp::Ishl, Type::I64, after, SEQUENCE);
    let n = fb.binary(BinaryOp::Bor, n, of);
    let n = bin_imm(fb, BinaryOp::Bxor, Type::I64, n, -1);
    let next = fb.convert(ConvOp::FromSint, Type::F64, n);
    fb.jump(on, &[words[0], words[1], next]);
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
            let x = fb.convert(ConvOp::ToInt32Modulo, Type::I32, n);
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
    array_len(fb, v, None, miss)
}

/// [`length`] in code for this process only.
#[cfg(feature = "jit")]
pub(crate) fn length_here(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    array_len(fb, v, Some(Otherwise::Rare), miss)
}

/// [`length`] of a typed array.
pub(crate) fn length_view(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    match (layout(), ta_geo()) {
        (Some(l), Some(g)) => ta_length(fb, l, &g, v, miss),
        _ => length(fb, v, miss),
    }
}

/// [`length`], then typed arrays through the element window.
pub(crate) fn length_native(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    let (Some(l), Some(g)) = (layout(), ta_geo()) else {
        return length(fb, v, miss);
    };
    let view = fb.create_block();
    let n = array_len(fb, v, Some(Otherwise::Usual), view);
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

/// How often [`array_len`] is of something else than the usual array.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Otherwise {
    Rare,
    Usual,
}

/// Strings: the byte length when the all-ASCII hint is set (otherwise UTF-16 length differs
/// from the UTF-8 byte count: miss). Arrays (`Exotic::Array`, ic-plain): the own `length` data
/// property, found through the shape's `len_slot` memo like `Props::length_property`. Typed
/// arrays miss. `here`: the code is for this process only, and what it finds other than arrays
/// whose one named property is `length`.
fn array_len(fb: &mut FunctionBuilder, v: IrValue, here: Option<Otherwise>, miss: Block) -> IrValue {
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
    if let Some(otherwise) = here {
        // Nearly every array has no other named property, so that it is the first one.
        let further = fb.create_block();
        let only = crate::value::plain_array_shape();
        let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
        let is_only = cmp_imm(fb, IntCC::Eq, Type::I32, shape, i64::from(only as i32));
        guard(fb, is_only, further);
        exotic_is(fb, l, gc, &[Exotic::Array], further);
        let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        let f = length_num(fb, base, miss);
        fb.jump(done, &[f]);
        fb.seal_block(further);
        fb.switch_to_block(further);
        if otherwise == Otherwise::Rare {
            fb.mark_cold();
        }
    }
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
    let prop = fb.scaled_addr(base, slot, WORD);
    let f = length_num(fb, prop, miss);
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
    /// Nothing is relied on of the values that `ways` find (`IC_OPEN`): who writes there need not tell.
    open: bool,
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
    let mut ic = PropIc { open: true, ..PropIc::default() };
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
            self.open &= st.mid_ok == crate::bytecode::IC_OPEN;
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
            slots: self.slots,
            header: super::mem::obj(),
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
        let own: Vec<(u32, u32)> = ways().copied().filter(|&(_, slot)| entry_offset(slot).is_some()).collect();
        if odd {
            for &(recv_shape, slot) in &own {
                let next = of_shape(fb, &[recv_shape]);
                if relaxed {
                    exotic_is(fb, l, gc, PLAIN, miss);
                }
                let b = odd_word(fb, l, gc, slot, super::mem::val(), miss);
                fb.jump(got, &[b]);
                fb.switch_to_block(next);
            }
        } else if !own.is_empty() {
            let shapes: Vec<u32> = own.iter().map(|w| w.0).collect();
            let next = of_shape(fb, &shapes);
            let at = own_word(fb, l, gc, shape, &own);
            let b = fb.load_with(MemKind::I64, at, 0, super::mem::val());
            fb.jump(got, &[b]);
            fb.switch_to_block(next);
        }
        // A prototype hit: every level from the receiver to the holder still has the shape the
        // fill saw, and the holder's entry is a data property.
        for (at, (chain, slot, arrays)) in proto().enumerate() {
            let alike = |p: &&(Vec<u32>, u32, bool)| p.0[1..] == chain[1..] && (p.1, p.2) == (*slot, *arrays);
            if entry_offset(*slot).is_none() || proto().take(at).any(|p| alike(&p)) {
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
                    let at = own_word(fb, l, cur, shape, &[(s, *slot)]);
                    fb.load_with(MemKind::I64, at, 0, super::mem::val())
                }
                _ => odd_word(fb, l, cur, *slot, if *arrays { super::mem::listed() } else { super::mem::val() }, miss),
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
    let mut ways: Vec<(Vec<u32>, u32)> = Vec::new();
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
        if !ways.iter().any(|w| w.0[0] == st.recv_shape) {
            ways.push((chain, st.slot));
        }
    }
    if ways.is_empty() {
        return None;
    }
    let gc = object(fb, l, v, miss, false);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let got = fb.create_block();
    let word = fb.append_block_param(got, Type::I64);
    for (chain, slot) in ways {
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
        let at = fb.iconst(PTR, slot as i64);
        let cap = entries_cap(fb, l, cur);
        let any = bin_imm(fb, BinaryOp::Band, PTR, cap, i64::from(NOTED_FLAG));
        let any = cmp_imm(fb, IntCC::Ne, PTR, any, 0);
        guard(fb, any, miss);
        let meta = noted(fb, l, cur, cap, at);
        let flag = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
        let computed = cmp_imm(fb, IntCC::Ne, PTR, flag, 0);
        guard(fb, computed, miss);
        let pair = bin_imm(fb, BinaryOp::Band, PTR, meta, !(crate::value::PROP_FLAG_MASK as i64));
        let tag = fb.load_with(MemKind::I32U8, pair, GET, super::mem::obj());
        let is_object = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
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
fn entry_offset(slot: u32) -> Option<i32> {
    i32::try_from(i64::from(slot) * WORD).ok()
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

/// The address of the word of a data property of the object at `gc`, which has the shape `shape` of
/// one of `ways`, each telling and with the slot of the property.
fn own_word(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, shape: IrValue, ways: &[(u32, u32)]) -> IrValue {
    let in_box = |w: &(u32, u32)| slot_in_box(w.0, w.1);
    let offset = |w: &(u32, u32)| {
        let at = i64::from(w.1) * WORD;
        if in_box(w) { at + i64::from(l.slots) } else { at }
    };
    let mut seen = vec![offset(&ways[0])];
    let mut at = fb.iconst(PTR, seen[0]);
    for way in ways {
        let k = offset(way);
        if seen.contains(&k) {
            continue;
        }
        seen.push(k);
        let shapes: Vec<u32> = ways.iter().filter(|&w| offset(w) == k).map(|w| w.0).collect();
        let here = shape_among(fb, shape, &shapes);
        let k = fb.iconst(PTR, k);
        at = fb.select(here, k, at);
    }
    let here: Vec<u32> = ways.iter().filter(|w| in_box(w)).map(|w| w.0).collect();
    let base = if here.len() == ways.len() {
        gc
    } else {
        let there = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        if here.is_empty() {
            there
        } else {
            let here = shape_among(fb, shape, &here);
            fb.select(here, gc, there)
        }
    };
    fb.binary(BinaryOp::Iadd, base, at)
}

/// Bytes of the value of an entry.
const WORD: i64 = std::mem::size_of::<u64>() as i64;

/// The word of the data property at `slot` of the object at `gc`, whose shape has that slot but does
/// not tell what kind of property it is. The word is of the kind of memory `kind`.
fn odd_word(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, slot: u32, kind: lumen_codegen::MemFlags, miss: Block) -> IrValue {
    let off = entry_offset(slot).unwrap_or(0);
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
    guard(fb, inb, miss);
    let at = fb.iconst(PTR, slot as i64);
    attributes(fb, l, gc, at, (PROP_ACCESSOR, 0), miss);
    let base = l.record_tail().base(fb, gc, at);
    fb.load_with(MemKind::I64, base, off, kind)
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
    /// The shape the way records, whose object may have had to move its entries.
    holder: u32,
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
            holder: st.holder_shape,
            child: if telling(st.holder_shape) {
                st.holder_shape & !SHAPE_PLACE | st.recv_shape & SHAPE_PLACE
            } else {
                st.holder_shape
            },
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
    // The cells there are, and more than can be when it is not that alone which decides.
    let cap = bin_imm(fb, BinaryOp::Band, Type::I32, cap, i64::from(NOTED_FLAG | SHARED_FLAG | ((1 << NEAR_SHIFT) - 1)));
    // The prototype as the fill records it (`Gc::as_ptr`, 0 for none).
    let proto = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let z = fb.iconst(PTR, 0);
    let epa = fb.iconst(PTR, crate::value::proto_epoch_addr() as i64);
    let epoch = fb.load_with(MemKind::I32, epa, 0, super::mem::ics());
    let o = |x: usize| x as i32;

    let done = fb.create_block();
    for w in ways {
        let Some(off) = entry_offset(w.slot) else { continue };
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
        let ok2 = cmp_imm(fb, IntCC::Eq, Type::I32, hs, w.holder as i32 as i64);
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
        // A free entry after the named ones, and nothing noted of those.
        let ok = cmp_imm(fb, IntCC::Eq, Type::I32, len, w.slot as i64);
        let free = bin_imm(fb, BinaryOp::Isub, Type::I32, cap, w.slot as i64 + 1);
        let ok2 = cmp_imm(fb, IntCC::Ult, Type::I32, free, 1 << NEAR_SHIFT);
        let ok = fb.binary(BinaryOp::Band, ok, ok2);
        guard(fb, ok, miss);
        let (base, off) = if slot_in_box(w.recv, w.slot) {
            (gc, off + l.slots)
        } else {
            (fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj()), off)
        };
        fb.store_with(MemKind::I64, base, word, off, super::mem::val());
        let n = fb.iconst(Type::I32, w.slot as i64 + 1);
        fb.store_with(MemKind::I32, gc, n, l.entries_len, super::mem::obj());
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

/// What [`place`] writes for one more object like the one in it, found on the engine's thread.
#[cfg(feature = "jit")]
struct Placed {
    like: crate::value::Specimen,
    proto: usize,
    /// The handle of its shape, zero for none.
    shape: u64,
}

/// The shape of an object that is placed like one without properties: its handle, its id in the upper
/// half, and how many properties it has.
#[cfg(feature = "jit")]
struct Shaped {
    handle: IrValue,
    id: IrValue,
    count: usize,
}

#[cfg(feature = "jit")]
impl Placed {
    fn new(like: crate::value::Specimen) -> Option<std::rc::Rc<Placed>> {
        let l = layout().filter(|l| PTR == Type::I64 && (l.shape_rc % 8, l.shape % 8, l.entries_len % 8) == (0, 4, 0))?;
        let proto = crate::value::Gc::as_ptr(like.made.try_borrow().ok()?.proto.as_ref()?) as usize;
        let &crate::value::BoxWord::Same(shape) = like.head.get(l.shape_rc as usize / 8)? else { return None };
        Some(std::rc::Rc::new(Placed { like, proto, shape }))
    }
}

/// A new object like the one of `placed`, with `words` for its values, which are of the class `class`,
/// and of another shape if one is `shaped`.
#[cfg(feature = "jit")]
fn place(
    fb: &mut FunctionBuilder,
    pins: &mut Vec<Pin>,
    placed: &std::rc::Rc<Placed>,
    shaped: Option<Shaped>,
    words: &[IrValue],
    class: lumen_codegen::MemFlags,
    miss: Block,
) -> Option<IrValue> {
    use crate::value::BoxWord;
    let l = layout()?;
    let field = |k: usize, at: i32| k == at as usize / 8;
    let (made, proto, shape) = (&placed.like, placed.proto as i64, placed.shape);
    i32::try_from((made.head.len() + words.len()) * 8).ok()?;
    let at = lumen_vm::bytecode::jit::boxes::take_slot(fb, &made.slots, miss);
    for (k, &word) in made.head.iter().enumerate() {
        let flags = match k {
            0 => super::mem::rc(),
            k if k < made.object => super::mem::obj(),
            // Only an array has a value there that is the same in all: its length, and then what is noted
            // of that.
            k if k == made.object => super::mem::len(),
            k if k == made.object + 1 => super::mem::obj(),
            _ => super::mem::dense(),
        };
        let w = match (word, &shaped) {
            (BoxWord::Same(_), Some(s)) if field(k, l.shape_rc) => s.handle,
            (BoxWord::Same(w), Some(s)) if field(k, l.shape) => bin_imm(fb, BinaryOp::Bor, Type::I64, s.id, i64::from(w as u32)),
            (BoxWord::Same(w), Some(s)) if field(k, l.entries_len) => fb.iconst(Type::I64, (w >> 32 << 32 | s.count as u64) as i64),
            (BoxWord::Same(w), _) => fb.iconst(Type::I64, w as i64),
            (BoxWord::Within(o), _) => bin_imm(fb, BinaryOp::Iadd, Type::I64, at, o as i64),
        };
        fb.store_with(MemKind::I64, at, w, k as i32 * 8, flags);
    }
    let shape = shaped.map(|s| s.handle).or_else(|| (shape != 0).then(|| fb.iconst(PTR, shape as i64)));
    if let Some(shape) = shape {
        let n = fb.load_with(PTR_MEM, shape, l.shape_strong, super::mem::rc());
        let n = bin_imm(fb, BinaryOp::Iadd, PTR, n, 1);
        fb.store_with(PTR_MEM, shape, n, l.shape_strong, super::mem::rc());
    }
    // A count that is all ones stays so.
    let proto = fb.iconst(PTR, proto);
    let n = fb.load_with(MemKind::I32, proto, 0, super::mem::rc());
    let more = cmp_imm(fb, IntCC::Ne, Type::I32, n, -1);
    let n = fb.binary(BinaryOp::Iadd, n, more);
    fb.store_with(MemKind::I32, proto, n, 0, super::mem::rc());
    for (k, &w) in words.iter().enumerate() {
        fb.store_with(MemKind::I64, at, w, (made.head.len() + k) as i32 * 8, class);
    }
    pins.push(placed.clone());
    Some(at)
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
    let word = prop_ref_l(fb, l, v, ic, miss);
    let old = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    droppable(fb, old, miss);
    word
}

/// Guard that the word `old`, a number mostly, can be written over.
fn droppable(fb: &mut FunctionBuilder, old: IrValue, miss: Block) {
    let (other, done) = (fb.create_block(), fb.create_block());
    let num = is_num_bits(fb, old);
    fb.brif(num, done, &[], other, &[]);
    fb.seal_block(other);
    fb.switch_to_block(other);
    fb.mark_cold();
    let held = needs_release(fb, old);
    let free = cmp_imm(fb, IntCC::Eq, Type::I32, held, 0);
    guard(fb, free, miss);
    fb.jump(done, &[]);
    fb.seal_block(done);
    fb.switch_to_block(done);
}

/// I32 1 when the NaN-boxed word `bits` counts a reference or stands for no value.
fn needs_release(fb: &mut FunctionBuilder, bits: IrValue) -> IrValue {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let empty = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_EMPTY);
    let counted = cmp_imm(fb, IntCC::Uge, Type::I64, bits, PACK_BIGINT as i64);
    fb.binary(BinaryOp::Bor, empty, counted)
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
    let odd = bin_imm(fb, BinaryOp::Band, Type::I64, shape, SHAPE_ODD as i64);
    let telling = cmp_imm(fb, IntCC::Eq, Type::I64, odd, 0);
    guard(fb, telling, miss);
    (gc, shape)
}

/// The address of the value word at `slot` of the object at `gc`, whose shape has it.
#[cfg(feature = "jit")]
fn slot_word(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, slot: IrValue) -> IrValue {
    let base = l.record_tail().base(fb, gc, slot);
    fb.scaled_addr(base, slot, WORD)
}

/// The inline case of [`ElemSpec::get_key`](lumen_vm::bytecode::jit::ElemSpec::get_key): a string
/// whose slot in the object is known, or that neither it nor its one prototype has.
#[cfg(feature = "jit")]
pub(crate) fn get_key_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    given: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    keyed_word(fb, view, given, PACK_UNDEFINED, miss, |fb, l, gc, slot| {
        let at = slot_word(fb, l, gc, slot);
        fb.load_with(MemKind::I64, at, 0, lumen_codegen::MemFlags::new(super::mem::VAL))
    })
}

/// Whether the object has the key, for the keys of [`get_key_word`].
#[cfg(feature = "jit")]
pub(crate) fn has_key_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    given: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    let [no, yes] = [false, true].map(|b| crate::value::PackedValue::pack(crate::value::Value::Bool(b)).bits());
    keyed_word(fb, view, given, no, miss, |fb, _, _, _| fb.iconst(Type::I64, yes as i64))
}

/// What `own` makes of the slot that the key has in the object, or the word `none` when neither the
/// object nor its one prototype has it.
#[cfg(feature = "jit")]
fn keyed_word(
    fb: &mut FunctionBuilder,
    view: *const u8,
    [this, key, _]: [IrValue; 3],
    none_word: u64,
    miss: Block,
    own_word: impl FnOnce(&mut FunctionBuilder, &Layout, IrValue, IrValue) -> IrValue,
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
    let word = fb.iconst(Type::I64, none_word as i64);
    fb.jump(got, &[word]);
    fb.switch_to_block(own);
    let word = own_word(fb, l, gc, own_slot);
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
    unborrowed(fb, l, gc, miss);
    let key = Keyed::new(fb, view, key, miss);
    let slot = key.slot(fb, shape, miss);
    let has = cmp_imm(fb, IntCC::Ne, Type::I64, slot, crate::interpreter::StrKeyMemo::ABSENT as i64);
    guard(fb, has, miss);
    let at = slot_word(fb, l, gc, slot);
    let old = fb.load_with(MemKind::I64, at, 0, lumen_codegen::MemFlags::new(super::mem::VAL));
    droppable(fb, old, miss);
    droppable(fb, v, miss);
    prop_put_plain(fb, at, v);
    Some(fb.iconst(Type::I64, PACK_UNDEFINED as i64))
}

/// The alias class of property value words.
pub(crate) const VALUE_CLASS: lumen_codegen::ir::AliasClass = super::mem::VAL;
/// The alias class of element value words.
pub(crate) const ELEMENT_CLASS: lumen_codegen::ir::AliasClass = super::mem::ELEM;
/// The alias class of the values of variables found by name.
pub(crate) const VARIABLE_CLASS: lumen_codegen::ir::AliasClass = super::mem::SCOPE;

/// The address of the value word of `v`'s own writable data property through the baked IC.
pub(crate) fn prop_word_ref(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    prop_ref_l(fb, l, v, ic, miss)
}

/// The address of the word [`prop_word_ref`] finds.
fn prop_ref_l(
    fb: &mut FunctionBuilder,
    l: &Layout,
    v: IrValue,
    ic: &PropIc,
    miss: Block,
) -> IrValue {
    let gc = object(fb, l, v, miss, !ic.open);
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
        let at = own_word(fb, l, gc, shape, &told);
        fb.jump(got, &[at]);
        fb.switch_to_block(next);
    }
    if !odd.is_empty() {
        if ic.open {
            let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
            #[cfg(feature = "jit")]
            let flag = bin_imm(fb, BinaryOp::Band, Type::I32, flag, i64::from(!lumen_vm::heap::RELIED));
            let free = cmp_imm(fb, IntCC::Eq, Type::I32, flag, 0);
            guard(fb, free, miss);
        }
        exotic_is(fb, l, gc, &[Exotic::None], miss);
        owned(fb, l, gc, miss);
    }
    for (recv_shape, slot) in odd {
        let next = of_shape(fb, &[recv_shape]);
        let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
        guard(fb, inb, miss);
        let sl = fb.iconst(PTR, slot as i64);
        attributes(fb, l, gc, sl, (PROP_ACCESSOR | PROP_WRITABLE, PROP_WRITABLE), miss);
        let base = l.record_tail().base(fb, gc, sl);
        let at = fb.scaled_addr(base, sl, WORD);
        fb.jump(got, &[at]);
        fb.switch_to_block(next);
    }
    fb.jump(miss, &[]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    word
}

/// Store at the address returned by `prop_plain_ref`. Neither value needs a drop.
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
        owned(fb, l, gc, miss);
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
    Some(matching_entry(fb, l, gc, shape, slot, write, miss))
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
    let required = if write { PROP_WRITABLE } else { 0 };
    attributes(fb, l, gc, slot, (PROP_ACCESSOR | required, required), miss);
    let base = l.record_tail().base(fb, gc, slot);
    fb.scaled_addr(base, slot, WORD)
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
    /// By the word of a cell.
    cells: FastMap<u64, Steady>,
    /// What the unit rests on.
    given: Option<std::rc::Rc<Given<super::super::JsLang>>>,
    /// By prototype and constant.
    keys: FastMap<(usize, usize), (u64, Pin)>,
    /// The objects of the constructors that the unit calls, by their prototypes.
    families: Vec<std::rc::Rc<instances::Family>>,
    /// The names that the unit reads, and whether an object had none such.
    reads: Vec<(*const JsProto, usize, bool)>,
    /// Those that it gave objects of a prototype, by the address of that.
    stores: Vec<(usize, *const JsProto, usize)>,
    /// The tag of the receivers that the read at a pc of a prototype saw and what it reads from them.
    kinds: FastMap<(usize, usize), (u8, Steady)>,
    /// The engine.
    lang: usize,
    /// What `jit_shared_shape` gives, by id.
    shapes: FastMap<u32, (usize, u32)>,
    /// `StrKeyIc::ways`.
    key_ways: usize,
    array_proto: usize,
    array_word: u64,
    /// What shows that arrays inherit no elements.
    no_elements: Option<Watched>,
    /// The shape of arrays that loops step by index, and what shows it.
    stepped: Option<(u32, Watched)>,
    /// What shows that an Array Iterator has no `return`.
    no_return: Option<Watched>,
    /// What shows that a loop over an iterator of a Map or Set runs what the language gave that.
    cursors: Option<Watched>,
    /// By the word of a class, the prototype that `instanceof` looks for.
    classes: FastMap<u64, Steady>,
    /// How to place the objects of a literal, by its template, and lists, by their length.
    records: FastMap<usize, Option<std::rc::Rc<Placed>>>,
    /// What arrays inherit, by its name.
    arrays: FastMap<Box<str>, Steady>,
    lists: FastMap<(usize, bool), Option<std::rc::Rc<Placed>>>,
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

/// A name whose cache held (see [`crate::bytecode::NameProof`]).
#[cfg(feature = "jit")]
struct Name {
    anchor: usize,
    /// On as long as the scopes do not change, but for those whose generations `gens` has.
    flag: Option<*const u32>,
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
    pub(crate) fn new(i: &crate::interpreter::Interp, given: std::rc::Rc<Given<super::super::JsLang>>) -> View {
        use crate::bytecode::iter_fast;
        let plain = i.array_prototypes_unshadowed();
        // Finding it out makes objects, which is for this thread.
        layout();
        View {
            given: Some(given),
            lang: std::ptr::from_ref(i) as usize,
            key_ways: i.str_key_ic.ways as usize,
            array_proto: crate::value::Gc::as_ptr(&i.array_proto) as usize,
            array_word: crate::value::PackedValue::bits_of(&crate::value::Value::Obj(i.array_proto.clone())),
            no_elements: plain.then(|| Watched::new([i.array_proto.clone(), i.object_proto.clone()])).flatten(),
            stepped: iter_fast::array_proof(i).and_then(|(shape, protos)| Some((shape, Watched::new(protos)?))),
            no_return: iter_fast::no_return_proof(i).and_then(Watched::new),
            cursors: crate::builtins::quick::usual_cursors(i).and_then(Watched::new),
            ..View::default()
        }
    }

    pub(super) fn at<'a>(view: *const u8) -> &'a View {
        // SAFETY: the shared JIT passes the language's view, which outlives the building of a unit.
        unsafe { &*view.cast() }
    }

    /// Look at the object that the instruction `insn` of `p` makes, if it makes one that can be placed.
    pub(crate) fn look_made(&mut self, i: &crate::interpreter::Interp, p: &JsProto, insn: &lumen_vm::bytecode::Insn) {
        use crate::ir::runtime::code;
        use crate::value::Specimen;
        match insn.opcode() {
            code::NEW_RECORD => {
                let Some(t) = p.data.ir.as_ref().and_then(|f| f.templates.get(insn.aux as usize)) else { return };
                self.records.entry(std::ptr::from_ref(t) as usize).or_insert_with(|| {
                    let props = crate::interpreter::Interp::plain_template(&t.props, &t.keys);
                    let all = props.named_len() == t.keys.len();
                    Placed::new(all.then(|| Specimen::of_record(&i.object_proto, props))??)
                });
            }
            code::NEW_LIST => self.look_list(i, insn.c()),
            // The steps over entries make pairs.
            code::ITERATE => self.look_list(i, 2),
            _ => {}
        }
    }

    /// Look at how arrays of `len` elements are placed, and what those become that get a few more.
    fn look_list(&mut self, i: &crate::interpreter::Interp, len: usize) {
        let placed = |len, room| Placed::new(crate::value::Specimen::of_list(&i.array_proto, len, room)?);
        self.lists.entry((len, false)).or_insert_with(|| placed(len, 0));
        for more in len + 1..=super::records::grown_room(0) {
            self.lists.entry((more, true)).or_insert_with(|| placed(more, super::records::grown_room(more)));
        }
    }

    /// A new object of the literal `template` with `words` for its values.
    pub(super) fn place_record(&self, fb: &mut FunctionBuilder, pins: &mut Vec<Pin>, template: usize, words: &[IrValue], miss: Block) -> Option<IrValue> {
        place(fb, pins, self.records.get(&template)?.as_ref()?, None, words, super::mem::val(), miss)
    }

    /// A new array of the values of `words`.
    pub(super) fn place_list(&self, fb: &mut FunctionBuilder, pins: &mut Vec<Pin>, words: &[IrValue], grows: bool, miss: Block) -> Option<IrValue> {
        place(fb, pins, self.lists.get(&(words.len(), grows))?.as_ref()?, None, words, super::mem::elem(), miss)
    }

    /// Look at the name the instruction `insn` at `pc` of `p` reads or writes; the word it reads if
    /// that is expected to stay.
    pub(crate) fn look_name(&mut self, i: &crate::interpreter::Interp, p: &JsProto, pc: usize, insn: &lumen_vm::bytecode::Insn) -> Option<u64> {
        use crate::bytecode::NameHolder;
        use crate::value::{facts, PackedValue, Value};
        let given = self.given.clone()?;
        let Value::Num(op) = p.consts.get(insn.k())? else { return None };
        let chunk = p.data.chunk();
        let (name, c) = chunk.name_op(*op as usize);
        let proof = chunk.name_proof(c)?;
        let (of, word) = match proof.holder {
            NameHolder::Global { env, shape, slot } => {
                let writes = insn.op() == Some(lumen_vm::bytecode::Op::SetGlobal);
                let steady = facts::property(&i.global, chunk.name_text(name), slot as usize, writes, &given);
                let word = steady.as_ref().and_then(word_of);
                (Named::Global { env, shape, slot, steady }, word)
            }
            NameHolder::Binding { at, import } => {
                // SAFETY: the proof holds now. A binding stays initialized.
                let b = unsafe { &*at };
                if !b.initialized {
                    return None;
                }
                let word = (!b.mutable).then(|| PackedValue::bits_of(&b.value));
                if word.is_some() {
                    given.keep(b.value.clone());
                }
                (Named::Binding { at: std::ptr::from_ref(&b.value) as usize, word, assigned: b.mutable && !import }, word)
            }
        };
        let (mut flag, mut gens) = (None, Vec::new());
        for scope in &proof.scopes {
            let s = scope.try_borrow().ok()?;
            match given.flag().filter(|flag| s.vars.rely(flag)) {
                Some(on) => flag = Some(on.as_ptr().cast_const()),
                None => gens.push((s.vars.generation_ptr() as usize, s.vars.generation())),
            }
        }
        let name = Name { anchor: proof.anchor, flag, gens, pin: std::rc::Rc::new(proof.pin), of };
        self.names.insert((std::ptr::from_ref(p) as usize, pc), name);
        word
    }

    /// Look at the field that constant `k` of `p` names, of `object`; the word it holds if that is
    /// expected to stay.
    pub(crate) fn look_field(&mut self, object: u64, p: &JsProto, k: usize) -> Option<u64> {
        let given = self.given.clone()?;
        let steady = crate::value::facts::lookup(&object_of(object)?, super::super::lang::field_text(p, k)?, &given)?;
        self.fields.insert((object, std::ptr::from_ref(p) as usize, k), steady);
        word_of(&steady)
    }

    /// Look at the class in the word `class`, which `instanceof` gets.
    pub(crate) fn look_class(&mut self, i: &crate::interpreter::Interp, class: u64) {
        let (Some(given), Some(of)) = (self.given.clone(), object_of(class)) else { return };
        let key = crate::builtins::well_known_key(i, "hasInstance");
        if let Some(proto) = key.and_then(|key| crate::value::facts::class(&of, &i.function_proto, &key, &given)) {
            self.classes.insert(class, proto);
        }
    }

    /// Look at the variable in the cell of the word `cell`; the word it holds if that is expected to stay.
    pub(crate) fn look_cell(&mut self, cell: u64) -> Option<u64> {
        let given = self.given.clone()?;
        let steady = crate::value::facts::variable(&object_of(cell)?, &given)?;
        self.cells.insert(cell, steady);
        word_of(&steady)
    }

    /// The code writes the variable in that cell.
    pub(crate) fn write_cell(&mut self, cell: u64) {
        if let Some(cell) = object_of(cell) {
            crate::value::facts::varies(&cell);
        }
    }

    /// Look at the shapes of the objects that got the property that constant `k` of `p` names at the site
    /// with `ways`.
    pub(crate) fn look_shapes<'a>(&mut self, p: &JsProto, k: usize, ways: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>) {
        for st in ways.map(std::cell::Cell::get).filter(|st| st.depth == crate::bytecode::IC_CREATE) {
            self.stores.push((st.slot as usize | (st.mid2_shape as u64).checked_shl(32).unwrap_or(0) as usize, p, k));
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
        let (mut first, mut count, mut missed) = (None, 0, false);
        for way in ways.map(std::cell::Cell::get).filter(|way| way.depth != crate::bytecode::IC_EMPTY) {
            missed |= way.depth == crate::bytecode::IC_ABSENT;
            first.get_or_insert(way);
            count += 1;
        }
        self.reads.push((p, k, missed));
        let Some(given) = self.given.clone() else { return };
        let Some(first) = first.filter(|way| way.depth == 0 && count == 1) else { return };
        for (tag, proto) in [(TAG_STR, &i.string_proto), (super::TAG_NUM, &i.number_proto)] {
            let name = super::super::lang::field_text(p, k);
            let at = {
                let Ok(b) = proto.try_borrow() else { return };
                if b.props.shape() != first.recv_shape || !matches!(b.exotic, Exotic::None | Exotic::StrWrap) || !b.ic_plain.get() {
                    continue;
                }
                name.filter(|n| *n != "length" && !n.as_bytes().first().is_none_or(u8::is_ascii_digit)).and_then(|n| b.props.slot_of(n))
            };
            if let Some(read) = name.zip(at).and_then(|(name, at)| crate::value::facts::property(proto, name, at, false, &given)) {
                self.kinds.insert((std::ptr::from_ref(p) as usize, pc), (tag, read));
            }
            return;
        }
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

/// `LateFrames::count`: the tick of a call, which every so often lets the collector look.
#[cfg(feature = "jit")]
pub(crate) fn count_call(fb: &mut FunctionBuilder, lang: IrValue, due: Block) {
    use std::mem::offset_of;
    let at = (offset_of!(super::super::JsLang, 0) + offset_of!(crate::interpreter::Interp, gc_tick)) as i32;
    let flags = lumen_codegen::ir::MemFlags::DEFAULT.notrap();
    let tick = fb.load_with(MemKind::I32, lang, at, flags);
    let one = fb.iconst(Type::I32, 1);
    let next = fb.binary(BinaryOp::Iadd, tick, one);
    let mask = fb.iconst(Type::I32, crate::interpreter::GC_CALL_POLL_MASK as i64);
    let low = fb.binary(BinaryOp::Band, next, mask);
    let more = cmp_imm(fb, IntCC::Ne, Type::I32, low, 0);
    guard(fb, more, due);
    fb.store_with(MemKind::I32, lang, next, at, flags);
}

/// What the function object at `gc` keeps of its code and environment. To `miss` when it is of
/// another kind, unless that is known.
#[cfg(feature = "jit")]
fn user_callable(fb: &mut FunctionBuilder, gc: IrValue, miss: Option<Block>) -> IrValue {
    let call = crate::value::GC_VALUE_OFFSET + std::mem::offset_of!(Object, call);
    if let Some(miss) = miss {
        let kind = fb.load_with(MemKind::I32U8, gc, call as i32, super::mem::obj());
        let user = cmp_imm(fb, IntCC::Eq, Type::I32, kind, i64::from(crate::value::CALLABLE_USER));
        guard(fb, user, miss);
    }
    // `Callable` is `repr(u8)`: what a variant has comes behind its byte, as in a `repr(C)` struct.
    let at = call + std::mem::align_of::<Box<crate::value::UserCallable>>();
    fb.load_with(PTR_MEM, gc, at as i32, super::mem::obj())
}

/// `FunctionSpec::closure`: what `direct_closure` keeps in the function object at `gc`.
#[cfg(feature = "jit")]
pub(crate) fn function_closure(fb: &mut FunctionBuilder, gc: IrValue, miss: Option<Block>) -> Option<IrValue> {
    let user = user_callable(fb, gc, miss);
    let direct = std::mem::offset_of!(crate::value::UserCallable, direct);
    let closure = fb.load_with(PTR_MEM, user, direct as i32, super::mem::obj());
    if let Some(miss) = miss {
        let known = cmp_imm(fb, IntCC::Ne, PTR, closure, 0);
        guard(fb, known, miss);
    }
    Some(closure)
}

/// `FunctionSpec::scope`: the address of the environment of the function object at `gc`, one that has a
/// closure.
#[cfg(feature = "jit")]
pub(crate) fn function_scope(fb: &mut FunctionBuilder, gc: IrValue) -> IrValue {
    let user = user_callable(fb, gc, None);
    let env = fb.load_with(PTR_MEM, user, std::mem::offset_of!(crate::value::UserCallable, env) as i32, super::mem::obj());
    let past = lumen_vm::bytecode::jit::rc_value::<std::cell::RefCell<crate::interpreter::Scope>>();
    let at = bin_imm(fb, BinaryOp::Iadd, PTR, env, past);
    if PTR == Type::I64 { at } else { fb.convert(ConvOp::Uext, Type::I64, at) }
}

/// Branch to `miss` unless the cache of the name the instruction at `pc` of `p` names holds. The
/// first of `words` is the environment of the function.
#[cfg(feature = "jit")]
#[allow(clippy::too_many_arguments)]
fn name_guards<'v>(
    fb: &mut FunctionBuilder,
    view: &'v View,
    pins: &mut Vec<Pin>,
    p: &JsProto,
    pc: usize,
    words: lumen_vm::bytecode::jit::Bound,
    miss: Block,
) -> Option<&'v Named> {
    let name = view.names.get(&(std::ptr::from_ref(p) as usize, pc))?;
    use lumen_vm::bytecode::jit::Bound;
    let env = match words {
        // SAFETY: the unit being built keeps the words.
        Bound::Known(w) => {
            if unsafe { (*w)[0] } != name.anchor as u64 {
                return None;
            }
            None
        }
        Bound::At(w) => {
            let e = fb.load_with(PTR_MEM, w, 0, super::mem::scope());
            Some(cmp_imm(fb, IntCC::Eq, PTR, e, name.anchor as i64))
        }
    };
    if let Some(env) = env {
        guard(fb, env, miss);
        pins.push(name.pin.clone());
    }
    if let Some(flag) = name.flag {
        let at = fb.iconst(PTR, flag as i64);
        lumen_vm::bytecode::jit::steady_guard(fb, at, miss);
    }
    for &(addr, want) in &name.gens {
        let a = fb.iconst(PTR, addr as i64);
        let g = fb.load_with(MemKind::I32, a, 0, super::mem::scope());
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, g, want as i32 as i64);
        guard(fb, same, miss);
    }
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
    let (env, shape, slot) = match name_guards(fb, view, pins, p, pc, words?, miss)? {
        // It is of the object that the scopes end at, whichever realm runs.
        Named::Global { steady: Some(steady), .. } => {
            steady.guard(fb, miss);
            return Some(GlobalAt::Known(steady.what));
        }
        Named::Global { env, shape, slot, .. } => (*env, *shape, *slot),
        Named::Binding { word: Some(word), .. } => return Some(GlobalAt::Known(Known::Word(*word))),
        Named::Binding { at, .. } => return Some(GlobalAt::At(fb.iconst(PTR, *at as i64), 0)),
    };
    let interp = offset_of!(super::super::JsLang, 0) as i32;
    // A function of another realm reads its globals through the code path.
    let ge = fb.load_with(PTR_MEM, lang, interp + offset_of!(Interp, global_env) as i32, super::mem::own_scope());
    let realm = cmp_imm(fb, IntCC::Eq, PTR, ge, env as i64);
    guard(fb, realm, miss);
    let gc = fb.load_with(PTR_MEM, lang, interp + offset_of!(Interp, global) as i32, super::mem::own_scope());
    let ic = PropIc { ways: vec![(shape, slot)], ..PropIc::default() };
    Some(GlobalAt::Word(prop_word_gc(fb, l, gc, &ic, miss)))
}

/// `Lang::JIT_GLOBAL_SET`: the variable or the property of the global object that the `SetGlobal` at `pc`
/// of `p` assigns, by its cache.
#[cfg(feature = "jit")]
pub(crate) fn global_set(
    fb: &mut FunctionBuilder,
    view: &View,
    pins: &mut Vec<Pin>,
    p: &JsProto,
    pc: usize,
    _: IrValue,
    words: lumen_vm::bytecode::jit::Bound,
    miss: Block,
) -> Option<lumen_vm::bytecode::jit::GlobalPlace> {
    use lumen_vm::bytecode::jit::GlobalPlace;
    match name_guards(fb, view, pins, p, pc, words, miss)? {
        Named::Binding { at, assigned: true, .. } => Some(GlobalPlace::Value(fb.iconst(PTR, *at as i64), 0)),
        Named::Global { steady: Some(steady), .. } => {
            let Known::Place(at) = steady.what else { return None };
            steady.guard(fb, miss);
            Some(GlobalPlace::Word(fb.iconst(PTR, at as i64)))
        }
        _ => None,
    }
}

/// The word that code will know for the value of `steady`.
#[cfg(feature = "jit")]
fn word_of(steady: &Steady) -> Option<u64> {
    if let Known::Word(word) = steady.what { Some(word) } else { None }
}

/// The object of a word, of one that something keeps.
#[cfg(feature = "jit")]
fn object_of(word: u64) -> Option<crate::value::Gc> {
    // SAFETY: no reference is taken over.
    let v = std::mem::ManuallyDrop::new(unsafe { crate::value::PackedValue::from_bits(word) });
    if let crate::value::Value::Obj(o) = v.unpack() { Some(o) } else { None }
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

/// [`SequenceSpec::usual_entries`](lumen_vm::bytecode::jit::SequenceSpec::usual_entries).
#[cfg(feature = "jit")]
pub(crate) fn usual_cursors(fb: &mut FunctionBuilder, view: &View, pins: &mut Vec<Pin>, miss: Block) -> Option<()> {
    view.cursors.as_ref()?.guard(fb, pins, miss);
    Some(())
}

/// [`WordMakes::guard`](lumen_vm::bytecode::jit::WordMakes::guard) of the iterators of Maps, or with `SET`
/// of Sets.
#[cfg(feature = "jit")]
pub(crate) fn is_collection<const SET: bool>(fb: &mut FunctionBuilder, [this, ..]: [IrValue; 3], miss: Block) {
    use crate::builtins::collection_data::{CollectionData, CollectionKind};
    let flags = super::mem::maps();
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, this, 48);
    let is_object = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_object, miss);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, this, PACK_PAYLOAD as i64);
    let gc = if PTR == Type::I64 { gc } else { fb.convert(ConvOp::Wrap, PTR, gc) };
    let (at, tag, is) = crate::bytecode::shared::lang::entries_layout();
    let has = fb.load_with(MemKind::I32U8, gc, tag, flags);
    let found = cmp_imm(fb, IntCC::Eq, Type::I32, has, is.into());
    guard(fb, found, miss);
    let data = fb.load_with(PTR_MEM, gc, at, flags);
    let kind = fb.load_with(MemKind::I32U8, data, CollectionData::KIND_OFFSET, flags);
    let want = if SET { CollectionKind::Set } else { CollectionKind::Map };
    let same = cmp_imm(fb, IntCC::Eq, Type::I32, kind, want as i64);
    guard(fb, same, miss);
}

/// [`WordFn::inline`](lumen_vm::bytecode::jit::WordFn::inline) of `instanceof`, for a class that the code
/// knows and an object with few prototypes.
#[cfg(feature = "jit")]
pub(crate) fn instance_word(
    fb: &mut FunctionBuilder, view: *const u8, _: &mut Vec<Pin>, [v, class, _]: [IrValue; 3], miss: Block,
) -> Option<IrValue> {
    use crate::value::PackedValue;
    const MOST: usize = 4;
    let l = layout()?;
    let steady = View::at(view).classes.get(&fb.func.const_bits(class)?)?;
    let Known::Word(proto) = steady.what else { return None };
    steady.guard(fb, miss);
    let [no, yes] = [false, true].map(|b| fb.iconst(Type::I64, PackedValue::bits_of(&crate::value::Value::Bool(b)) as i64));
    let done = fb.create_block();
    let found = fb.append_block_param(done, Type::I64);
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, v, 48);
    let is_object = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    let object = fb.create_block();
    fb.brif(is_object, object, &[], done, &[no]);
    fb.switch_to_block(object);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, v, PACK_PAYLOAD as i64);
    let mut gc = if PTR == Type::I64 { gc } else { fb.convert(ConvOp::Wrap, PTR, gc) };
    for _ in 0..MOST {
        let plain = fb.load_with(MemKind::I32U8, gc, l.ic_plain, super::mem::obj());
        let plain = cmp_imm(fb, IntCC::Ne, Type::I32, plain, 0);
        guard(fb, plain, miss);
        let above = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
        let is = cmp_imm(fb, IntCC::Eq, PTR, above, (proto & PACK_PAYLOAD) as i64);
        let (other, more) = (fb.create_block(), fb.create_block());
        fb.brif(is, done, &[yes], other, &[]);
        fb.switch_to_block(other);
        let some = cmp_imm(fb, IntCC::Ne, PTR, above, 0);
        fb.brif(some, more, &[], done, &[no]);
        fb.switch_to_block(more);
        gc = above;
    }
    fb.jump(miss, &[]);
    fb.switch_to_block(done);
    Some(found)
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

/// `WordMany::adds`: what is set behind the last element of an array becomes one of its elements.
#[cfg(feature = "jit")]
pub(crate) fn inherits_no_elements(fb: &mut FunctionBuilder, view: *const u8, pins: &mut Vec<Pin>, miss: Block) -> Option<()> {
    View::at(view).no_elements.as_ref()?.guard(fb, pins, miss);
    Some(())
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

/// The packed elements of an array whose own writable `length` counts them.
#[cfg(feature = "jit")]
struct Counted {
    /// The storage, the first element and how many there are, also as a number.
    store: IrValue,
    first: IrValue,
    len: IrValue,
    count: IrValue,
    /// Where the value of `length` is.
    length: IrValue,
}

/// The elements of the object at `gc`, an array that is free.
#[cfg(feature = "jit")]
fn counted(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) -> Counted {
    unborrowed(fb, l, gc, miss);
    exotic_is(fb, l, gc, &[Exotic::Array], miss);
    for (at, want) in [(l.elem_mode, 1), (l.proto_flag, 0), (l.has_far, 0)] {
        let b = fb.load_with(MemKind::I32U8, gc, at, super::mem::obj());
        let ok = cmp_imm(fb, IntCC::Eq, Type::I32, b, want);
        guard(fb, ok, miss);
    }
    let shape = fb.load_with(PTR_MEM, gc, l.shape_rc, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Ne, PTR, shape, 0);
    guard(fb, ok, miss);
    let slot = fb.load_with(PTR_U32, shape, l.shape_len_slot, super::mem::obj());
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let ok = fb.icmp(IntCC::Ult, slot, nent);
    guard(fb, ok, miss);
    owned(fb, l, gc, miss);
    attributes(fb, l, gc, slot, (PROP_ACCESSOR | PROP_WRITABLE, PROP_WRITABLE), miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let length = fb.scaled_addr(base, slot, WORD);
    let store = dense(fb, l, gc, miss);
    let first = fb.load_with(PTR_MEM, store, l.packed_ptr, super::mem::dense());
    let ok = cmp_imm(fb, IntCC::Ne, PTR, first, 0);
    guard(fb, ok, miss);
    let len = fb.load_with(PTR_U32, store, l.packed_len, super::mem::dense());
    let count = fb.convert(ConvOp::FromSint, Type::F64, len);
    let bits = fb.convert(ConvOp::Bitcast, Type::I64, count);
    let known = fb.load_with(MemKind::I64, length, 0, super::mem::len());
    let ok = fb.icmp(IntCC::Eq, bits, known);
    guard(fb, ok, miss);
    Counted { store, first, len, count, length }
}

/// The array that `all` are the elements of has `len` of them from here on, the number `count`, whose word
/// it is.
#[cfg(feature = "jit")]
fn count_is(fb: &mut FunctionBuilder, l: &Layout, all: &Counted, len: IrValue, count: IrValue) -> IrValue {
    fb.store_with(PTR_U32, all.store, len, l.packed_len, super::mem::dense());
    let bits = fb.convert(ConvOp::Bitcast, Type::I64, count);
    fb.store_with(MemKind::I64, all.length, bits, 0, super::mem::len());
    bits
}

/// The address of the object that the word `this` is; anything else to `miss`.
#[cfg(feature = "jit")]
fn word_object(fb: &mut FunctionBuilder, this: IrValue, miss: Block) -> IrValue {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, this, 48);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_obj, miss);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, this, PACK_PAYLOAD as i64);
    if PTR == Type::I64 { gc } else { fb.convert(ConvOp::Wrap, PTR, gc) }
}

/// The usual case of `Array.prototype.pop`.
#[cfg(feature = "jit")]
pub(crate) fn pop_word(
    fb: &mut FunctionBuilder,
    _: *const u8,
    _: &mut Vec<std::rc::Rc<dyn std::any::Any>>,
    [this, ..]: [IrValue; 3],
    miss: Block,
) -> Option<IrValue> {
    let l = layout()?;
    let gc = word_object(fb, this, miss);
    let all = counted(fb, l, gc, miss);
    let (some, got) = (fb.create_block(), fb.create_block());
    let out = fb.append_block_param(got, Type::I64);
    let any = cmp_imm(fb, IntCC::Ne, PTR, all.len, 0);
    let none = fb.iconst(Type::I64, PACK_UNDEFINED as i64);
    fb.brif(any, some, &[], got, &[none]);
    fb.switch_to_block(some);
    let less = bin_imm(fb, BinaryOp::Isub, PTR, all.len, 1);
    let at = fb.scaled_addr(all.first, less, ELEM_SIZE);
    let last = fb.load_with(MemKind::I64, at, 0, super::mem::elem());
    let there = cmp_imm(fb, IntCC::Ne, Type::I64, last, crate::value::PACK_EMPTY as i64);
    guard(fb, there, miss);
    let one = fb.f64const(1.0);
    let count = fb.binary(BinaryOp::Fsub, all.count, one);
    count_is(fb, l, &all, less, count);
    fb.jump(got, &[last]);
    fb.switch_to_block(got);
    Some(out)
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
    let gc = word_object(fb, this, miss);
    let extensible = fb.load_with(MemKind::I32U8, gc, l.extensible, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, Type::I32, extensible, 1);
    guard(fb, ok, miss);
    let proto = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, PTR, proto, view.array_proto as i64);
    guard(fb, ok, miss);
    watched.guard(fb, pins, miss);
    let all = counted(fb, l, gc, miss);
    let cap = fb.load_with(PTR_U32, all.store, l.packed_cap, super::mem::dense());
    let ok = fb.icmp(IntCC::Ult, all.len, cap);
    guard(fb, ok, miss);
    if let Some(index) = index {
        let bits = fb.convert(ConvOp::Bitcast, Type::I64, all.count);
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
    let is_text = cmp_imm(fb, IntCC::Eq, Type::I64, top, (PACK_STR >> 48) as i64);
    let counted = fb.binary(BinaryOp::Bor, is_obj, is_text);
    guard(fb, counted, miss);
    let o = bin_imm(fb, BinaryOp::Band, Type::I64, v, PACK_PAYLOAD as i64);
    let o = if PTR == Type::I64 { o } else { fb.convert(ConvOp::Wrap, PTR, o) };
    let rc = lumen_codegen::MemFlags::new(super::mem::RC);
    let n = fb.load_with(MemKind::I32, o, 0, rc);
    let up = bin_imm(fb, BinaryOp::Iadd, Type::I32, n, 1);
    let stuck = cmp_imm(fb, IntCC::Eq, Type::I32, up, 0);
    let up = fb.select(stuck, n, up);
    fb.store_with(MemKind::I32, o, up, 0, rc);
    holds_handles(fb, l, all.store);
    fb.jump(put, &[]);
    fb.switch_to_block(put);
    let at = fb.scaled_addr(all.first, all.len, ELEM_SIZE);
    fb.store_with(MemKind::I64, at, v, 0, super::mem::elem());
    let more = bin_imm(fb, BinaryOp::Iadd, PTR, all.len, 1);
    let one = fb.f64const(1.0);
    let count = fb.binary(BinaryOp::Fadd, all.count, one);
    Some(count_is(fb, l, &all, more, count))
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

/// `Lang::JIT_STEADY_FIELD`: what [`View::look_field`] found.
#[cfg(feature = "jit")]
pub(crate) fn steady_field(view: &View, object: u64, p: &JsProto, k: usize) -> Option<Steady> {
    view.fields.get(&(object, std::ptr::from_ref(p) as usize, k)).copied()
}

/// `Lang::JIT_STEADY_CELL`: what [`View::look_cell`] found.
#[cfg(feature = "jit")]
pub(crate) fn steady_cell(view: &View, cell: u64) -> Option<Steady> {
    view.cells.get(&cell).copied()
}
