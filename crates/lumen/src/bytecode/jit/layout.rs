//! Inline fast paths over the engine's object layouts, emitted as IR: element reads and writes
//! on dense arrays and typed arrays, `.length` of arrays / strings / typed arrays, and shape-
//! guarded property loads baked from the chunk's inline caches. Offsets are computed from the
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
//! Typed arrays are not handled by these emitters: their element kind, offset and length live
//! in `Interp::typed_arrays` and their bytes in `Interp::array_buffers`, both hash maps keyed by
//! object / buffer pointer, so nothing is reachable from the object itself. Typed arrays have
//! `ic_plain` clear, so every emitter here misses on them. The translator reaches their bytes
//! through a per-site view cache instead (`Helper::TaView`; see [`side_table_object`]).

use super::{PTR, PTR_MEM, TAG_OBJ, TAG_STR, VALUE_PAYLOAD};
use crate::bytecode::{Chunk, PROP_IC_WAYS};
use crate::value::{
    Exotic, JsPack, Object, Property, MIRROR_ALL_I32, MIRROR_HOLE, MIRROR_OK, PACK_BIGINT,
    PACK_BOOL, PACK_EMPTY, PACK_NULL, PACK_OBJ, PACK_STR, PACK_SYM, PACK_UNDEFINED,
    PROPERTY_META_OFFSET, PROPERTY_PACKED_OFFSET, PROP_ACCESSOR, PROP_PLAIN, PROP_WRITABLE,
};
use lumen_codegen::{
    BinaryOp, Block, ConvOp, FloatCC, FunctionBuilder, IntCC, MemKind, Type, Value as IrValue,
};
use std::sync::OnceLock;

// Zero-extending load of a `u32` field into a pointer-typed (`PTR`) IR value.
#[cfg(target_pointer_width = "64")]
const PTR_U32: MemKind = MemKind::I64U32;
#[cfg(target_pointer_width = "32")]
const PTR_U32: MemKind = MemKind::I32;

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
    assert!(((PACK_CANON_NAN >> 48) as i64 & 0x7fff) < TOP_UNDEFINED);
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
    /// Packed first-element pointer (null = not packed) / `u32` length, in the sidecar.
    packed_ptr: i32,
    packed_len: i32,
    /// The sidecar's nullable `Box<Classic>` word.
    classic: i32,
    /// Relative to the `Classic`: the `Vec<u32>` pointer / length words, the `Vec<f64>`
    /// mirror's, and the `u8` mirror flags.
    elems_ptr: i32,
    elems_len: i32,
    mirror_ptr: i32,
    mirror_len: i32,
    mirror_flags: i32,
    prop_size: i64,
    prop_packed: i32,
    prop_meta: i32,
    str_len: i32,
    str_cap: i32,
    str_data: i32,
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
            let (u32_ptr, u32_len) = vec_layout::<u32>(7)?;
            let (f64_ptr, f64_len) = vec_layout::<f64>(7.0)?;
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
                classic: i(p.dense_classic)?,
                elems_ptr: i(p.classic_elems + u32_ptr)?,
                elems_len: i(p.classic_elems + u32_len)?,
                mirror_ptr: i(p.classic_mirror + f64_ptr)?,
                mirror_len: i(p.classic_mirror + f64_len)?,
                mirror_flags: i(p.classic_mirror_flags)?,
                prop_size: std::mem::size_of::<Property>() as i64,
                prop_packed: i(PROPERTY_PACKED_OFFSET)?,
                prop_meta: i(PROPERTY_META_OFFSET)?,
                str_len: i(crate::lstr::LSTR_LEN_OFFSET)?,
                str_cap: i(crate::lstr::LSTR_CAP_OFFSET)?,
                str_data: i(crate::lstr::LSTR_DATA_OFFSET)?,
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
    let next = fb.create_block();
    fb.brif(ok, next, &[], miss, &[]);
    fb.seal_block(next);
    fb.switch_to_block(next);
}

fn cmp_imm(fb: &mut FunctionBuilder, cc: IntCC, ty: Type, a: IrValue, imm: i64) -> IrValue {
    let b = fb.iconst(ty, imm);
    fb.icmp(cc, a, b)
}

fn bin_imm(fb: &mut FunctionBuilder, op: BinaryOp, ty: Type, a: IrValue, imm: i64) -> IrValue {
    let b = fb.iconst(ty, imm);
    fb.binary(op, a, b)
}

/// `base + i * size` (all `PTR`).
fn scaled(fb: &mut FunctionBuilder, base: IrValue, i: IrValue, size: i64) -> IrValue {
    let off = if size > 0 && size & (size - 1) == 0 {
        bin_imm(fb, BinaryOp::Ishl, PTR, i, size.trailing_zeros() as i64)
    } else {
        bin_imm(fb, BinaryOp::Imul, PTR, i, size)
    };
    fb.binary(BinaryOp::Iadd, base, off)
}

/// The integer `x` (I32 or I64) when F64 `v` is `x` converted, so `v` is an integer.
pub(crate) fn int_source(fb: &FunctionBuilder, v: IrValue) -> Option<IrValue> {
    let f = &*fb.func;
    match f.values[f.resolve(v).index()].def {
        lumen_codegen::ValueDef::Result(inst, 0) => match f.inst(inst) {
            lumen_codegen::InstData::Convert {
                op: ConvOp::FromSint,
                arg,
                ..
            } => Some(*arg),
            _ => None,
        },
        _ => None,
    }
}

/// No layout: jump to `miss` and continue in an unreachable block (the caller keeps emitting
/// its hit path there; nothing reaches it).
fn always_miss(fb: &mut FunctionBuilder, miss: Block) {
    fb.jump(miss, &[]);
    let dead = fb.create_block();
    fb.seal_block(dead);
    fb.switch_to_block(dead);
}

/// Guard `v` holds an object whose cell is not mutably borrowed (`write`: not borrowed at all)
/// and return its `Gc` handle word.
///
/// Loads of an object's own header fields and of its element storage's are `stable` (see
/// `MemFlags`): the object's tag and the storage pointers they are reached through make them
/// valid. Loads at an index (a slot map entry, a property's meta word) are not.
fn object(fb: &mut FunctionBuilder, l: &Layout, v: IrValue, miss: Block, write: bool) -> IrValue {
    let tag = fb.load(MemKind::I32U8, v, 0);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
    guard(fb, is_obj, miss);
    let gc = fb.load(PTR_MEM, v, VALUE_PAYLOAD);
    let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj().stable());
    let free = if write {
        cmp_imm(fb, IntCC::Eq, Type::I32, flag, 0)
    } else {
        cmp_imm(
            fb,
            IntCC::Ult,
            Type::I32,
            flag,
            crate::value::BORROW_MUT as i64,
        )
    };
    guard(fb, free, miss);
    gc
}

/// The offset of `Object::ic_plain` from an object's `Gc` handle word (`None`: layout unknown).
pub(crate) fn ic_plain_offset() -> Option<i32> {
    layout().map(|l| l.ic_plain)
}

/// Guard the object's `exotic` byte is `kind` and its `ic_plain` byte is set.
fn exotic_is(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, kinds: &[Exotic], miss: Block) {
    let ex = fb.load_with(MemKind::I32U8, gc, l.exotic, super::mem::obj().stable());
    let mut ok = None;
    for &k in kinds {
        let c = cmp_imm(fb, IntCC::Eq, Type::I32, ex, k as u8 as i64);
        ok = Some(match ok {
            None => c,
            Some(prev) => fb.binary(BinaryOp::Bor, prev, c),
        });
    }
    // `ic_plain` is a bool byte: exactly 0 or 1.
    let plain = fb.load_with(MemKind::I32U8, gc, l.ic_plain, super::mem::obj().stable());
    let ok = fb.binary(BinaryOp::Band, ok.expect("at least one kind"), plain);
    guard(fb, ok, miss);
}

/// The F64 `index` as a `PTR` element number: guard it is integral (a round trip through the
/// integer reproduces it; NaN and saturated values fail). Negative values stay negative and fail
/// every unsigned bounds check later, which also caps them below 2^32 like `fast_get_elem`'s
/// range test.
fn index_ptr(fb: &mut FunctionBuilder, index: IrValue, miss: Block) -> IrValue {
    if let Some(x) = int_source(fb, index) {
        let ty = fb.func.value_type(x);
        return if ty == PTR {
            x
        } else if PTR == Type::I64 {
            fb.convert(ConvOp::Sext, PTR, x)
        } else {
            // Beyond 32 bits no element exists: such an index misses.
            let low = fb.convert(ConvOp::Wrap, PTR, x);
            let back = fb.convert(ConvOp::Sext, Type::I64, low);
            let same = fb.icmp(IntCC::Eq, back, x);
            guard(fb, same, miss);
            low
        };
    }
    let i = fb.convert(ConvOp::ToSintSat, PTR, index);
    let back = fb.convert(ConvOp::FromSint, Type::F64, i);
    let exact = fb.fcmp(FloatCC::Eq, back, index);
    guard(fb, exact, miss);
    i
}

/// I32 1 when the NaN-boxed word `bits` is a number.
pub(crate) fn is_num_bits(fb: &mut FunctionBuilder, bits: IrValue) -> IrValue {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let top = bin_imm(fb, BinaryOp::Band, Type::I64, top, 0x7fff);
    cmp_imm(fb, IntCC::Ult, Type::I64, top, TOP_UNDEFINED)
}

/// The sidecar `DenseBuffers` pointer, guarded non-null (no sidecar = no elements), with its
/// tag bits masked off.
fn dense(fb: &mut FunctionBuilder, l: &Layout, gc: IrValue, miss: Block) -> IrValue {
    let d = fb.load_with(PTR_MEM, gc, l.elems, super::mem::obj().stable());
    let present = cmp_imm(fb, IntCC::Ne, PTR, d, 0);
    guard(fb, present, miss);
    bin_imm(fb, BinaryOp::Band, PTR, d, !l.elems_tag)
}

/// Own dense element `i` — `Props::get_index`'s lookup: packed storage, else the classic
/// `elems` slot map into `entries`. Misses when the element is not in the dense storage (out
/// of range, a classic hole, a sparse "far" key); a packed hole is an `Empty` word. With
/// `owned`, the `entries` route also requires an owned (mutable, not copy-on-write shared)
/// entry block. Returns `(address of the NaN-boxed value word, descriptor meta word, I32 1 if
/// it lives in entries / 0 if packed)`: a packed element is a plain data property.
fn element_prop(
    fb: &mut FunctionBuilder,
    l: &Layout,
    gc: IrValue,
    d: IrValue,
    i: IrValue,
    miss: Block,
    owned: bool,
) -> (IrValue, IrValue, IrValue) {
    let join = fb.create_block();
    let word = fb.append_block_param(join, PTR);
    let meta = fb.append_block_param(join, PTR);
    let in_entries = fb.append_block_param(join, Type::I32);

    let packed = fb.create_block();
    let classic = fb.create_block();
    let base = fb.load_with(PTR_MEM, d, l.packed_ptr, super::mem::dense().stable());
    let is_packed = cmp_imm(fb, IntCC::Ne, PTR, base, 0);
    fb.brif(is_packed, packed, &[], classic, &[]);
    fb.seal_block(packed);
    fb.seal_block(classic);

    // Packed (in-box slots or a heap buffer), indexed directly.
    fb.switch_to_block(packed);
    let len = fb.load_with(PTR_U32, d, l.packed_len, super::mem::dense().stable());
    let inb = fb.icmp(IntCC::Ult, i, len);
    guard(fb, inb, miss);
    let p = scaled(fb, base, i, ELEM_SIZE);
    let plain = fb.iconst(PTR, PROP_PLAIN as i64);
    let zero = fb.iconst(Type::I32, 0);
    fb.jump(join, &[p, plain, zero]);

    // Classic: `elems[i]` is the entries slot, or `NO_SLOT` for a hole.
    fb.switch_to_block(classic);
    let c = fb.load_with(PTR_MEM, d, l.classic, super::mem::dense().stable());
    let has = cmp_imm(fb, IntCC::Ne, PTR, c, 0);
    guard(fb, has, miss);
    if owned {
        let cap = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj().stable());
        let is_owned = cmp_imm(fb, IntCC::Ne, PTR, cap, 0);
        guard(fb, is_owned, miss);
    }
    let elen = fb.load_with(PTR_MEM, c, l.elems_len, super::mem::dense().stable());
    let inb = fb.icmp(IntCC::Ult, i, elen);
    guard(fb, inb, miss);
    let eptr = fb.load_with(PTR_MEM, c, l.elems_ptr, super::mem::dense().stable());
    let at = scaled(fb, eptr, i, 4);
    let slot = fb.load_with(PTR_U32, at, 0, super::mem::dense());
    // Also rejects `NO_SLOT` (u32::MAX), which is never below a u32 entry count.
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj().stable());
    let inb = fb.icmp(IntCC::Ult, slot, nent);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj().stable());
    let p = scaled(fb, base, slot, l.prop_size);
    let m = fb.load_with(PTR_MEM, p, l.prop_meta, super::mem::obj());
    let w = bin_imm(fb, BinaryOp::Iadd, PTR, p, l.prop_packed as i64);
    let one = fb.iconst(Type::I32, 1);
    fb.jump(join, &[w, m, one]);

    fb.seal_block(join);
    fb.switch_to_block(join);
    (word, meta, in_entries)
}

/// The address of element 0's `Property` of the object in `v` when its elements are packed
/// storage holding at least `n` entries (so its `length` is at least `n`); else branch to
/// `miss`. Read the entries with [`packed_word`].
pub(crate) fn packed_prefix(
    fb: &mut FunctionBuilder,
    v: IrValue,
    n: usize,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let gc = object(fb, l, v, miss, false);
    exotic_is(fb, l, gc, &[Exotic::Array], miss);
    let d = dense(fb, l, gc, miss);
    let base = fb.load_with(PTR_MEM, d, l.packed_ptr, super::mem::dense());
    let is_packed = cmp_imm(fb, IntCC::Ne, PTR, base, 0);
    guard(fb, is_packed, miss);
    let len = fb.load_with(PTR_U32, d, l.packed_len, super::mem::dense());
    let enough = cmp_imm(fb, IntCC::Uge, PTR, len, n as i64);
    guard(fb, enough, miss);
    base
}

/// The NaN-boxed word of packed entry `j` from [`packed_prefix`]'s `base`, guarded not a hole.
pub(crate) fn packed_word(
    fb: &mut FunctionBuilder,
    base: IrValue,
    j: usize,
    miss: Block,
) -> IrValue {
    if layout().is_none() {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    }
    let bits = fb.load_with(MemKind::I64, base, (j as i64 * ELEM_SIZE) as i32, super::mem::val());
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let hole = cmp_imm(fb, IntCC::Ne, Type::I64, top, TOP_EMPTY);
    guard(fb, hole, miss);
    bits
}

/// Guard `prop` is a data property (no accessor) holding a number; return it as F64.
fn data_num(fb: &mut FunctionBuilder, l: &Layout, prop: IrValue, miss: Block) -> IrValue {
    let meta = fb.load_with(PTR_MEM, prop, l.prop_meta, super::mem::obj());
    let word = bin_imm(fb, BinaryOp::Iadd, PTR, prop, l.prop_packed as i64);
    meta_word_num(fb, word, meta, miss)
}

/// [`data_num`] for the value word at `word` with descriptor `meta` (see [`element_prop`]).
fn meta_word_num(fb: &mut FunctionBuilder, word: IrValue, meta: IrValue, miss: Block) -> IrValue {
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let num = is_num_bits(fb, bits);
    guard(fb, num, miss);
    fb.load_with(MemKind::F64, word, 0, super::mem::val())
}

// ----- emitters --------------------------------------------------------------------------------

/// Guard `v` holds an object with `ic_plain` clear (a typed array, proxy or module namespace)
/// and return its `Gc` handle word. No borrow is needed: nothing inside the cell is read.
pub(crate) fn side_table_object(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let tag = fb.load(MemKind::I32U8, v, 0);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
    guard(fb, is_obj, miss);
    let gc = fb.load(PTR_MEM, v, VALUE_PAYLOAD);
    let plain = fb.load_with(MemKind::I32U8, gc, l.ic_plain, super::mem::obj());
    let side = cmp_imm(fb, IntCC::Eq, Type::I32, plain, 0);
    guard(fb, side, miss);
    gc
}

/// `v[index]` where the element is a Number: dense `Array` elements and every numeric typed
/// array kind (converted to F64). `index` is F64; non-integral, negative or out-of-bounds
/// indices, holes, accessors and non-Number elements miss. Returns the element as F64.
///
/// Mirrors `Interp::fast_get_elem` for plain arrays and ordinary objects: the numeric mirror
/// first (one load), then `Props::get_index`. Typed arrays always miss (see the module docs).
pub(crate) fn elem_get_num(
    fb: &mut FunctionBuilder,
    v: IrValue,
    index: IrValue,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.f64const(0.0);
    };
    let gc = object(fb, l, v, miss, false);
    exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array], miss);
    let i = index_ptr(fb, index, miss);
    let d = dense(fb, l, gc, miss);

    let done = fb.create_block();
    let result = fb.append_block_param(done, Type::F64);
    let flags_b = fb.create_block();
    let mirror = fb.create_block();
    let mirror_load = fb.create_block();
    let classic = fb.create_block();

    // While `MIRROR_OK`, a non-hole `mirror[i]` IS element i's Num value (see `Props::mirror`).
    let c = fb.load_with(PTR_MEM, d, l.classic, super::mem::dense());
    let has = cmp_imm(fb, IntCC::Ne, PTR, c, 0);
    fb.brif(has, flags_b, &[], classic, &[]);
    fb.seal_block(flags_b);

    fb.switch_to_block(flags_b);
    let flags = fb.load_with(MemKind::I32U8, c, l.mirror_flags, super::mem::dense());
    let ok = bin_imm(fb, BinaryOp::Band, Type::I32, flags, MIRROR_OK as i64);
    fb.brif(ok, mirror, &[], classic, &[]);
    fb.seal_block(mirror);

    fb.switch_to_block(mirror);
    let mlen = fb.load_with(PTR_MEM, c, l.mirror_len, super::mem::dense());
    let inb = fb.icmp(IntCC::Ult, i, mlen);
    fb.brif(inb, mirror_load, &[], classic, &[]);
    fb.seal_block(mirror_load);

    fb.switch_to_block(mirror_load);
    let mptr = fb.load_with(PTR_MEM, c, l.mirror_ptr, super::mem::dense());
    let at = scaled(fb, mptr, i, 8);
    let bits = fb.load_with(MemKind::I64, at, 0, super::mem::val());
    let f = fb.convert(ConvOp::Bitcast, Type::F64, bits);
    // A hole is a NaN word: any NaN takes the property path.
    let ordered = fb.fcmp(FloatCC::Eq, f, f);
    fb.brif(ordered, done, &[f], classic, &[]);
    fb.seal_block(classic);

    // The mirror can't answer (off, short, or a hole): read the property itself.
    fb.switch_to_block(classic);
    let (word, meta, _) = element_prop(fb, l, gc, d, i, miss, false);
    let f = meta_word_num(fb, word, meta, miss);
    fb.jump(done, &[f]);

    fb.seal_block(done);
    fb.switch_to_block(done);
    result
}

/// `v[index]`'s NaN-boxed word for a dense element of a plain array or ordinary object that
/// is a data property holding anything but a hole (`index` F64; as [`elem_get_num`] otherwise).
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
    let i = index_ptr(fb, index, miss);
    let d = dense(fb, l, gc, miss);
    let (word, meta, _) = element_prop(fb, l, gc, d, i, miss, false);
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let hole = cmp_imm(fb, IntCC::Ne, Type::I64, top, TOP_EMPTY);
    guard(fb, hole, miss);
    bits
}

/// The offset of the strong count behind both an object's and a string's handle word, when
/// they agree (the JIT then retains / releases either inline).
pub(crate) fn rc_strong_offset() -> Option<i32> {
    (crate::value::GC_STRONG_OFFSET == crate::lstr::LSTR_STRONG_OFFSET)
        .then(|| i32::try_from(crate::value::GC_STRONG_OFFSET).ok())
        .flatten()
}

/// Whether the NaN-boxed word `bits` holds an object, and whether a string (I32 0 / 1 each),
/// and its handle word.
pub(crate) fn word_counted(fb: &mut FunctionBuilder, bits: IrValue) -> (IrValue, IrValue, IrValue) {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ & 0xffff);
    let is_str = cmp_imm(fb, IntCC::Eq, Type::I64, top, (PACK_STR >> 48) as i64);
    let payload = bin_imm(fb, BinaryOp::Band, Type::I64, bits, 0x0000_ffff_ffff_ffff);
    (is_obj, is_str, payload)
}

/// `v[index] = n` (n F64) overwriting an existing dense `Array` element that currently holds a
/// trivially-droppable value, or storing into a numeric typed array (with the typed array's
/// conversion). Misses on anything else (including appends, frozen arrays, holes).
///
/// `Props::set_index_value`'s overwrite, inline: the element must exist as a writable data
/// property holding a non-refcounted, non-`Empty` value; an `entries`-backed element also
/// updates the numeric mirror (and clears `MIRROR_ALL_I32` for a non-int32 value) while the
/// mirror is on. Every guard precedes the first store. Typed arrays always miss.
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
    let gc = object(fb, l, v, miss, true);
    exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array], miss);
    let i = index_ptr(fb, index, miss);
    let d = dense(fb, l, gc, miss);
    let (word, meta, in_entries) = element_prop(fb, l, gc, d, i, miss, true);

    // Writable data property.
    let attrs = bin_imm(
        fb,
        BinaryOp::Band,
        PTR,
        meta,
        (PROP_ACCESSOR | PROP_WRITABLE) as i64,
    );
    let writable = cmp_imm(fb, IntCC::Eq, PTR, attrs, PROP_WRITABLE as i64);
    guard(fb, writable, miss);

    // The old value needs no drop and is not a packed hole (`Empty`).
    let old = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, old, 48);
    let empty = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_EMPTY);
    let ge = cmp_imm(fb, IntCC::Uge, Type::I64, top, TOP_BIGINT);
    let le = cmp_imm(fb, IntCC::Ule, Type::I64, top, TOP_SYM);
    let rc_prim = fb.binary(BinaryOp::Band, ge, le);
    let obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    let bad = fb.binary(BinaryOp::Bor, empty, rc_prim);
    let bad = fb.binary(BinaryOp::Bor, bad, obj);
    let droppable = cmp_imm(fb, IntCC::Eq, Type::I32, bad, 0);
    guard(fb, droppable, miss);

    // Mirror maintenance applies to `entries`-backed elements (which imply classic storage)
    // while the mirror is on (packed storage has no mirror; `set_index_value` doesn't touch it
    // there either).
    let classic = fb.create_block();
    let mirror = fb.create_block();
    let store = fb.create_block();
    fb.brif(in_entries, classic, &[], store, &[]);
    fb.seal_block(classic);

    fb.switch_to_block(classic);
    let c = fb.load_with(PTR_MEM, d, l.classic, super::mem::dense());
    let flags = fb.load_with(MemKind::I32U8, c, l.mirror_flags, super::mem::dense());
    let on = bin_imm(fb, BinaryOp::Band, Type::I32, flags, MIRROR_OK as i64);
    fb.brif(on, mirror, &[], store, &[]);
    fb.seal_block(mirror);

    fb.switch_to_block(mirror);
    // The hole sentinel is never mirrored as data (the interpreter invalidates instead).
    let nbits = fb.convert(ConvOp::Bitcast, Type::I64, n);
    let hole = fb.iconst(Type::I64, MIRROR_HOLE as i64);
    let not_hole = fb.icmp(IntCC::Ne, nbits, hole);
    guard(fb, not_hole, miss);
    // Lockstep (`mirror.len() == elems.len()`) holds whenever the flag does; guard anyway.
    let mlen = fb.load_with(PTR_MEM, c, l.mirror_len, super::mem::dense());
    let inb = fb.icmp(IntCC::Ult, i, mlen);
    guard(fb, inb, miss);
    let mptr = fb.load_with(PTR_MEM, c, l.mirror_ptr, super::mem::dense());
    let at = scaled(fb, mptr, i, 8);
    fb.store_with(MemKind::F64, at, n, 0, super::mem::val());
    // `f64_exact_i32`: bit-identical through an i32 round trip (excludes -0.0 and NaN).
    let as_i32 = fb.convert(ConvOp::ToSintSat, Type::I32, n);
    let back = fb.convert(ConvOp::FromSint, Type::F64, as_i32);
    let back_bits = fb.convert(ConvOp::Bitcast, Type::I64, back);
    let exact = fb.icmp(IntCC::Eq, back_bits, nbits);
    let cleared = bin_imm(
        fb,
        BinaryOp::Band,
        Type::I32,
        flags,
        !(MIRROR_ALL_I32 as i64),
    );
    // The flag changes at most once per array: its store stays off the hot path, so a loop
    // storing numbers writes no storage bookkeeping (and keeps its array guards hoistable).
    let same = fb.icmp(IntCC::Eq, cleared, flags);
    let keep = fb.binary(BinaryOp::Bor, exact, same);
    let clear = fb.create_block();
    fb.brif(keep, store, &[], clear, &[]);
    fb.seal_block(clear);
    fb.switch_to_block(clear);
    fb.mark_cold();
    fb.store_with(MemKind::I32U8, c, cleared, l.mirror_flags, super::mem::dense());
    fb.jump(store, &[]);
    fb.seal_block(store);

    // The entry: `PackedValue::pack(Num(n))` — raw bits, NaN canonicalized.
    fb.switch_to_block(store);
    let nbits = fb.convert(ConvOp::Bitcast, Type::I64, n);
    let is_nan = fb.fcmp(FloatCC::Ne, n, n);
    let canon = fb.iconst(Type::I64, PACK_CANON_NAN as i64);
    let packed = fb.select(is_nan, canon, nbits);
    fb.store_with(MemKind::I64, word, packed, 0, super::mem::val());
}

/// `v.length` for an `Array`, a string or a typed array, as F64. Misses otherwise.
pub(crate) fn length(fb: &mut FunctionBuilder, v: IrValue, miss: Block) -> IrValue {
    array_len_i64(fb, v, miss).1
}

/// Whether `length` needs no guard beyond the value's tag for `v`'s current kind — lets the
/// translator hoist bounds facts (`i < a.length` ⇒ `a[i]` in bounds). Returns the IR I64 of the
/// element count and the F64 length. Same miss contract as [`length`]. (Used for bounds-check
/// elimination; may simply call `length` for now.)
///
/// The UTF-16 unit (I32) at F64 `index` of the string whose header is `hdr`, when the string
/// is known all-ASCII (its bytes are its units) and `index` is an integer in range; else
/// branch to `miss`.
pub(crate) fn str_ascii_unit(
    fb: &mut FunctionBuilder,
    hdr: IrValue,
    index: IrValue,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I32, 0);
    };
    let cap = fb.load_with(MemKind::I32, hdr, l.str_cap, super::mem::str());
    let ascii = bin_imm(
        fb,
        BinaryOp::Band,
        Type::I32,
        cap,
        crate::lstr::ASCII_HINT as i64,
    );
    let ascii = cmp_imm(fb, IntCC::Ne, Type::I32, ascii, 0);
    guard(fb, ascii, miss);
    let i = index_ptr(fb, index, miss);
    let n = fb.load_with(PTR_U32, hdr, l.str_len, super::mem::str());
    // Unsigned: a negative index is out of range too.
    let inb = fb.icmp(IntCC::Ult, i, n);
    guard(fb, inb, miss);
    // A view's bytes are behind its data pointer; a plain string's follow the header.
    let view = bin_imm(fb, BinaryOp::Band, Type::I32, cap, crate::lstr::VIEW as i64);
    let view = cmp_imm(fb, IntCC::Ne, Type::I32, view, 0);
    let (vb, pb, join) = (fb.create_block(), fb.create_block(), fb.create_block());
    let base = fb.append_block_param(join, PTR);
    fb.brif(view, vb, &[], pb, &[]);
    fb.seal_block(vb);
    fb.seal_block(pb);
    fb.switch_to_block(vb);
    let root = fb.load_with(PTR_MEM, hdr, crate::lstr::VIEW_ROOT_OFFSET as i32, super::mem::str());
    let off = fb.load_with(PTR_U32, hdr, crate::lstr::VIEW_OFF_OFFSET as i32, super::mem::str());
    let rd = fb.binary(BinaryOp::Iadd, root, off);
    let vd = bin_imm(fb, BinaryOp::Iadd, PTR, rd, l.str_data as i64);
    fb.jump(join, &[vd]);
    fb.switch_to_block(pb);
    let pd = bin_imm(fb, BinaryOp::Iadd, PTR, hdr, l.str_data as i64);
    fb.jump(join, &[pd]);
    fb.seal_block(join);
    fb.switch_to_block(join);
    let at = fb.binary(BinaryOp::Iadd, base, i);
    fb.load_with(MemKind::I32U8, at, 0, super::mem::str())
}

/// Strings: the byte length when the all-ASCII hint is set (otherwise UTF-16 length differs
/// from the UTF-8 byte count: miss). Arrays (`Exotic::Array`, ic-plain): the own `length` data
/// property, found through the shape's `len_slot` memo like `Props::length_property`. Typed
/// arrays miss.
pub(crate) fn array_len_i64(
    fb: &mut FunctionBuilder,
    v: IrValue,
    miss: Block,
) -> (IrValue, IrValue) {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        let n = fb.iconst(Type::I64, 0);
        let f = fb.f64const(0.0);
        return (n, f);
    };
    let done = fb.create_block();
    let count = fb.append_block_param(done, Type::I64);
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
    let cap = fb.load_with(MemKind::I32, hdr, l.str_cap, super::mem::str());
    let ascii = bin_imm(
        fb,
        BinaryOp::Band,
        Type::I32,
        cap,
        crate::lstr::ASCII_HINT as i64,
    );
    let ascii = cmp_imm(fb, IntCC::Ne, Type::I32, ascii, 0);
    guard(fb, ascii, miss);
    let n = fb.load_with(MemKind::I64U32, hdr, l.str_len, super::mem::str());
    let f = fb.convert(ConvOp::FromSint, Type::F64, n);
    fb.jump(done, &[n, f]);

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
    let prop = scaled(fb, base, slot, l.prop_size);
    let f = data_num(fb, l, prop, miss);
    // An array length is a uint32; guard it anyway so the I64 is exact.
    let n = fb.convert(ConvOp::ToSintSat, Type::I64, f);
    let back = fb.convert(ConvOp::FromSint, Type::F64, n);
    let exact = fb.fcmp(FloatCC::Eq, back, f);
    guard(fb, exact, miss);
    fb.jump(done, &[n, f]);

    fb.seal_block(done);
    fb.switch_to_block(done);
    (count, len_f)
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
    /// Prototype hits: `(shapes, receiver first and holder last; the holder's entry slot)`.
    proto: Vec<(Vec<u32>, u32)>,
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

/// Whether the property-access site owning IC `cache` never ran: the interpreter and the
/// runtime helpers allocate a site's page on its first access.
pub(crate) fn site_unrun(chunk: &Chunk, cache: u32) -> bool {
    chunk.caches.get_allocated(cache as usize).is_none()
}

/// Read the property IC `cache` of the chunk at compile time. `None` when the IC is not in a
/// state a native fast path can bake (uninitialized, megamorphic, accessor, prototype lookups
/// the layout cannot guard cheaply...).
///
/// `cache` must be a property-access site's cache (`GetProp`), which owns `PROP_IC_WAYS`
/// consecutive cells: a neighbouring site's cell would name a different property.
pub(crate) fn prop_ic(chunk: &Chunk, cache: u32) -> Option<PropIc> {
    let mut ic = PropIc::default();
    for k in 0..PROP_IC_WAYS {
        ic.add(&chunk.caches.peek(cache as usize + k)?);
    }
    ic.nonempty()
}

/// The [`PropIc`] of a site's cache cells.
pub(crate) fn prop_ic_cells(cells: &[std::cell::Cell<crate::bytecode::IcState>]) -> Option<PropIc> {
    let mut ic = PropIc::default();
    for c in cells {
        ic.add(&c.get());
    }
    ic.nonempty()
}

/// The NaN-boxed word of `v.<prop>` via the baked IC: a borrowed data property (the guards of
/// [`prop_get`]).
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
        // Exactly 0-3: no `IC_ARR_KEYCHK` (array holder) or `IC_GETTER`, and not EMPTY /
        // ABSENT / CREATE.
        let mids = match st.depth {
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
            if !proto.iter().any(|(c, _)| c[0] == st.recv_shape) {
                proto.push((chain, st.slot));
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

/// `v.<prop>` via the baked IC: guard `v` is an object with the IC's shape and read the data
/// property. Returns `(tag: I32, payload: I64)` of the property's value; misses when the value is
/// not trivially copyable (tag > 4) so the caller never needs a refcount.
///
/// Payload encoding: the f64 bits for `Num` (tag 4), 0 / 1 for `Bool` (tag 3) — the caller
/// stores that low byte at `VALUE_BOOL` — and 0 for `Undefined` / `Null`. `Empty` misses.
pub(crate) fn prop_get(
    fb: &mut FunctionBuilder,
    v: IrValue,
    ic: &PropIc,
    miss: Block,
    refc: Option<Block>,
) -> (IrValue, IrValue) {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        let t = fb.iconst(Type::I32, 0);
        let p = fb.iconst(Type::I64, 0);
        return (t, p);
    };
    let bits = prop_word_l(fb, l, v, ic, miss);
    // Unpack the NaN-boxed word into the `Value` tag / payload of the four copyable kinds.
    let is_num = is_num_bits(fb, bits);
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let is_undef = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_UNDEFINED);
    let is_null = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_NULL);
    let is_bool = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_BOOL);
    let ok = fb.binary(BinaryOp::Bor, is_num, is_undef);
    let ok = fb.binary(BinaryOp::Bor, ok, is_null);
    let ok = fb.binary(BinaryOp::Bor, ok, is_bool);
    match refc {
        None => guard(fb, ok, miss),
        // A refcounted value (a string, object, symbol or BigInt): its word goes to `refc`,
        // which takes the reference (reads only here).
        Some(r) => {
            let lo = cmp_imm(fb, IntCC::Uge, Type::I64, top, TOP_BIGINT);
            let hi = cmp_imm(fb, IntCC::Ule, Type::I64, top, TOP_SYM);
            let mid = fb.binary(BinaryOp::Band, lo, hi);
            let obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ & 0xffff);
            let is_ref = fb.binary(BinaryOp::Bor, mid, obj);
            let cont = fb.create_block();
            let other = fb.create_block();
            fb.brif(ok, cont, &[], other, &[]);
            fb.seal_block(other);
            fb.switch_to_block(other);
            fb.brif(is_ref, r, &[bits], miss, &[]);
            fb.seal_block(cont);
            fb.switch_to_block(cont);
        }
    }
    let t_num = fb.iconst(Type::I32, super::TAG_NUM as i64);
    let t_bool = fb.iconst(Type::I32, super::TAG_BOOL as i64);
    let t_null = fb.iconst(Type::I32, super::TAG_NULL as i64);
    let t_undef = fb.iconst(Type::I32, super::TAG_UNDEFINED as i64);
    let t = fb.select(is_null, t_null, t_undef);
    let t = fb.select(is_bool, t_bool, t);
    let tag = fb.select(is_num, t_num, t);
    let bit = bin_imm(fb, BinaryOp::Band, Type::I64, bits, 1);
    let zero = fb.iconst(Type::I64, 0);
    let p = fb.select(is_bool, bit, zero);
    let payload = fb.select(is_num, bits, p);
    (tag, payload)
}

/// The object `v.<prop>` holds via the baked IC: its `Gc` pointer, with no reference taken
/// (the property keeps it alive). Any other value, or a miss, goes to `miss`.
pub(crate) fn prop_obj(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    let bits = prop_word_l(fb, l, v, ic, miss);
    let (is_obj, _, payload) = word_counted(fb, bits);
    guard(fb, is_obj, miss);
    payload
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
    const PLAIN: &[Exotic] = &[Exotic::None];
    const NAMED: &[Exotic] = &[Exotic::None, Exotic::Array, Exotic::StrWrap];
    // An absence cached over an Array / String wrapper admits those receivers; own-slot ways
    // still demand an ordinary one.
    let relaxed = ic.absent.iter().any(|&(_, x)| x);
    let gc = object(fb, l, v, miss, false);
    exotic_is(fb, l, gc, if relaxed { NAMED } else { PLAIN }, miss);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());

    let got = fb.create_block();
    let bits = fb.append_block_param(got, Type::I64);
    for &(recv_shape, slot) in &ic.ways {
        let Some(off) = (slot as i64)
            .checked_mul(l.prop_size)
            .and_then(|o| i32::try_from(o).ok())
        else {
            continue;
        };
        let hit = fb.create_block();
        let next = fb.create_block();
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, shape, recv_shape as i32 as i64);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);

        fb.switch_to_block(hit);
        if relaxed {
            exotic_is(fb, l, gc, PLAIN, miss);
        }
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
        guard(fb, inb, miss);
        let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
        let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
        let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
        guard(fb, data, miss);
        let b = fb.load_with(MemKind::I64, base, off + l.prop_packed, super::mem::val());
        fb.jump(got, &[b]);

        fb.switch_to_block(next);
    }
    // A prototype hit: every level from the receiver to the holder still has the shape the fill
    // saw, and the holder's entry is a data property.
    for (chain, slot) in &ic.proto {
        let Some(off) = (*slot as i64)
            .checked_mul(l.prop_size)
            .and_then(|o| i32::try_from(o).ok())
        else {
            continue;
        };
        let hit = fb.create_block();
        let next = fb.create_block();
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, shape, chain[0] as i32 as i64);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);

        fb.switch_to_block(hit);
        if relaxed {
            exotic_is(fb, l, gc, PLAIN, miss);
        }
        let mut cur = gc;
        for &level in &chain[1..] {
            cur = proto_hop(fb, l, cur, level, PLAIN, miss);
        }
        let n = fb.load_with(PTR_U32, cur, l.entries_len, super::mem::obj());
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, n, *slot as i64);
        guard(fb, inb, miss);
        let base = fb.load_with(PTR_MEM, cur, l.entries_ptr, super::mem::obj());
        let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
        let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
        let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
        guard(fb, data, miss);
        let b = fb.load_with(MemKind::I64, base, off + l.prop_packed, super::mem::val());
        fb.jump(got, &[b]);

        fb.switch_to_block(next);
    }
    // A cached absence: the receiver and every prototype up to `null` still have the shapes the
    // fill saw (each proves the name is still missing there), so the read is `undefined`.
    for (chain, exotic) in &ic.absent {
        let kinds = if *exotic { NAMED } else { PLAIN };
        let hit = fb.create_block();
        let next = fb.create_block();
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, shape, chain[0] as i32 as i64);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);

        fb.switch_to_block(hit);
        if relaxed && !*exotic {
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
    fb.jump(miss, &[]);
    fb.seal_block(got);
    fb.switch_to_block(got);
    bits
}

/// The prototype of the object at `gc`: present, not mutably borrowed, one of `kinds`, ic-plain
/// and of shape `shape`; misses otherwise.
fn proto_hop(
    fb: &mut FunctionBuilder,
    l: &Layout,
    gc: IrValue,
    shape: u32,
    kinds: &[Exotic],
    miss: Block,
) -> IrValue {
    let p = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
    let some = cmp_imm(fb, IntCC::Ne, PTR, p, 0);
    guard(fb, some, miss);
    let flag = fb.load_with(MemKind::I32U16, p, l.borrow, super::mem::obj());
    let free = cmp_imm(
        fb,
        IntCC::Ult,
        Type::I32,
        flag,
        crate::value::BORROW_MUT as i64,
    );
    guard(fb, free, miss);
    exotic_is(fb, l, p, kinds, miss);
    let sh = fb.load_with(MemKind::I32, p, l.shape, super::mem::obj());
    let ok = cmp_imm(fb, IntCC::Eq, Type::I32, sh, shape as i32 as i64);
    guard(fb, ok, miss);
    p
}

/// `v.<prop>` via the baked IC as a Number (F64): misses unless it is a data property holding
/// one.
pub(crate) fn prop_get_num(
    fb: &mut FunctionBuilder,
    v: IrValue,
    ic: &PropIc,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.f64const(0.0);
    };
    let bits = prop_word_l(fb, l, v, ic, miss);
    word_num(fb, bits, miss)
}

/// The element storage `v`'s own elements can be read from directly, for bounds-check
/// elimination: `(kind: I32, base: PTR, count: PTR)`. Never misses — `kind` 0 means "no view".
///
/// - kind 2: the numeric mirror while `MIRROR_OK` (`base` = the `f64` array, `count` = its
///   length; a `MIRROR_HOLE` word is a hole, see [`view_elem_num`]);
/// - kind 1: packed storage, boxed or inline (`base` = the first `Property`, `count` = the
///   packed length).
///
/// Only `Exotic::None` / `Exotic::Array` ic-plain objects not mutably borrowed have a view.
/// The view is a snapshot: it stays valid while no JS and no helper runs (only the interpreter
/// reallocates or restructures element storage; the inline element stores only overwrite).
pub(crate) fn array_view(fb: &mut FunctionBuilder, v: IrValue) -> (IrValue, IrValue, IrValue) {
    let join = fb.create_block();
    let kind = fb.append_block_param(join, Type::I32);
    let base = fb.append_block_param(join, PTR);
    let count = fb.append_block_param(join, PTR);
    let none = fb.create_block();
    if let Some(l) = layout() {
        let gc = object(fb, l, v, none, false);
        exotic_is(fb, l, gc, &[Exotic::None, Exotic::Array], none);
        let d = dense(fb, l, gc, none);

        let flags_b = fb.create_block();
        let mirror = fb.create_block();
        let mirror_ok = fb.create_block();
        let packed_b = fb.create_block();
        let c = fb.load_with(PTR_MEM, d, l.classic, super::mem::dense());
        let has = cmp_imm(fb, IntCC::Ne, PTR, c, 0);
        fb.brif(has, flags_b, &[], packed_b, &[]);
        fb.seal_block(flags_b);

        fb.switch_to_block(flags_b);
        let flags = fb.load_with(MemKind::I32U8, c, l.mirror_flags, super::mem::dense());
        let ok = bin_imm(fb, BinaryOp::Band, Type::I32, flags, MIRROR_OK as i64);
        fb.brif(ok, mirror, &[], packed_b, &[]);
        fb.seal_block(mirror);

        fb.switch_to_block(mirror);
        let mlen = fb.load_with(PTR_MEM, c, l.mirror_len, super::mem::dense());
        let some = cmp_imm(fb, IntCC::Ne, PTR, mlen, 0);
        fb.brif(some, mirror_ok, &[], packed_b, &[]);
        fb.seal_block(mirror_ok);
        fb.seal_block(packed_b);

        fb.switch_to_block(mirror_ok);
        let mptr = fb.load_with(PTR_MEM, c, l.mirror_ptr, super::mem::dense());
        let two = fb.iconst(Type::I32, 2);
        fb.jump(join, &[two, mptr, mlen]);

        // Packed storage (in-box slots or a heap buffer); a null pointer: no packed view.
        fb.switch_to_block(packed_b);
        let packed = fb.create_block();
        let ptr = fb.load_with(PTR_MEM, d, l.packed_ptr, super::mem::dense());
        let is_packed = cmp_imm(fb, IntCC::Ne, PTR, ptr, 0);
        fb.brif(is_packed, packed, &[], none, &[]);
        fb.seal_block(packed);

        fb.switch_to_block(packed);
        let len = fb.load_with(PTR_U32, d, l.packed_len, super::mem::dense());
        let one = fb.iconst(Type::I32, 1);
        fb.jump(join, &[one, ptr, len]);
    } else {
        fb.jump(none, &[]);
    }

    fb.seal_block(none);
    fb.switch_to_block(none);
    let z = fb.iconst(Type::I32, 0);
    let zp = fb.iconst(PTR, 0);
    fb.jump(join, &[z, zp, zp]);
    fb.seal_block(join);
    fb.switch_to_block(join);
    (kind, base, count)
}

/// Element `ii` (`PTR`, known `< count`) of a non-empty [`array_view`] `(kind, base)`, as F64.
/// Misses on a hole, an accessor or a non-Number element.
pub(crate) fn view_elem_num(
    fb: &mut FunctionBuilder,
    kind: IrValue,
    base: IrValue,
    ii: IrValue,
    miss: Block,
) -> IrValue {
    if layout().is_none() {
        always_miss(fb, miss);
        return fb.f64const(0.0);
    }
    let done = fb.create_block();
    let result = fb.append_block_param(done, Type::F64);
    let mirror = fb.create_block();
    let packed = fb.create_block();
    let is_mirror = cmp_imm(fb, IntCC::Eq, Type::I32, kind, 2);
    fb.brif(is_mirror, mirror, &[], packed, &[]);
    fb.seal_block(mirror);
    fb.seal_block(packed);

    // A hole is a NaN word: any NaN (the hole, or a real NaN element) leaves to `miss`.
    fb.switch_to_block(mirror);
    let at = scaled(fb, base, ii, 8);
    let bits = fb.load_with(MemKind::I64, at, 0, super::mem::val());
    let f = fb.convert(ConvOp::Bitcast, Type::F64, bits);
    let ordered = fb.fcmp(FloatCC::Eq, f, f);
    guard(fb, ordered, miss);
    fb.jump(done, &[f]);

    fb.switch_to_block(packed);
    let word = scaled(fb, base, ii, ELEM_SIZE);
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let num = is_num_bits(fb, bits);
    guard(fb, num, miss);
    // A second load straight into a float register: moving `bits` across register files would
    // sit on the dependency chain of whatever consumes the number.
    let f = fb.load_with(MemKind::F64, word, 0, super::mem::val());
    fb.jump(done, &[f]);

    fb.seal_block(done);
    fb.switch_to_block(done);
    result
}

/// The object element `ii` (`PTR`, known `< count`) of a non-empty [`array_view`] `(kind,
/// base)` holds: its `Gc` handle word, borrowed from the element (no reference taken). Misses
/// on the numeric mirror (never an object), a hole or any non-object element.
pub(crate) fn view_elem_obj(
    fb: &mut FunctionBuilder,
    kind: IrValue,
    base: IrValue,
    ii: IrValue,
    miss: Block,
) -> IrValue {
    if layout().is_none() {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    }
    let packed = cmp_imm(fb, IntCC::Eq, Type::I32, kind, 1);
    guard(fb, packed, miss);
    let word = scaled(fb, base, ii, ELEM_SIZE);
    let bits = fb.load_with(MemKind::I64, word, 0, super::mem::val());
    let (is_obj, _, gc) = word_counted(fb, bits);
    guard(fb, is_obj, miss);
    gc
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

/// The creation ways of set IC `cache` at compile time (see [`CreateWay`]).
pub(crate) fn create_ic(chunk: &Chunk, cache: u32) -> Vec<CreateWay> {
    create_ways((0..PROP_IC_WAYS).map_while(|k| chunk.caches.get_allocated(cache as usize + k)))
}

/// The creation ways (see [`CreateWay`]) of a set site's cache cells.
pub(crate) fn create_ways<'a>(
    cells: impl Iterator<Item = &'a std::cell::Cell<crate::bytecode::IcState>>,
) -> Vec<CreateWay> {
    let mut ways: Vec<CreateWay> = Vec::new();
    for cell in cells {
        let st = cell.get();
        if st.depth != crate::bytecode::IC_CREATE || ways.iter().any(|w| w.recv == st.recv_shape) {
            continue;
        }
        let (Some((_, n)), Some((child_rc, m))) = (
            crate::value::jit_shared_shape(st.recv_shape),
            crate::value::jit_shared_shape(st.holder_shape),
        ) else {
            continue;
        };
        if m != n + 1 {
            continue;
        }
        ways.push(CreateWay {
            cell: cell as *const _ as usize,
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
    let gc = object(fb, l, v, miss, true);
    exotic_is(fb, l, gc, &[Exotic::None], miss);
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
        // No element entries after the named prefix, and room for one more.
        let ok = cmp_imm(fb, IntCC::Eq, Type::I32, len, w.slot as i64);
        let ok2 = cmp_imm(fb, IntCC::Ugt, Type::I32, cap, w.slot as i64);
        let ok = fb.binary(BinaryOp::Band, ok, ok2);
        guard(fb, ok, miss);

        let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        fb.store_with(MemKind::I64, base, word, off + l.prop_packed, super::mem::val());
        let meta = fb.iconst(PTR, plain_meta as i64);
        fb.store_with(PTR_MEM, base, meta, off + l.prop_meta, super::mem::obj());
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

/// `v.<prop> = n` (n F64) through the baked IC: overwrite an existing own writable data
/// property of an ordinary object holding a trivially-droppable value. Misses otherwise
/// (setters, frozen / non-writable, shared copy-on-write entries, new properties...). Every
/// guard precedes the store.
pub(crate) fn prop_set_num(
    fb: &mut FunctionBuilder,
    v: IrValue,
    ic: &PropIc,
    n: IrValue,
    miss: Block,
) {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return;
    };
    let prop = prop_ref_l(fb, l, v, ic, miss);
    let old = fb.load_with(MemKind::I64, prop, l.prop_packed, super::mem::val());
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, old, 48);
    let empty = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_EMPTY);
    let ge = cmp_imm(fb, IntCC::Uge, Type::I64, top, TOP_BIGINT);
    let le = cmp_imm(fb, IntCC::Ule, Type::I64, top, TOP_SYM);
    let rc_prim = fb.binary(BinaryOp::Band, ge, le);
    let obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    let bad = fb.binary(BinaryOp::Bor, empty, rc_prim);
    let bad = fb.binary(BinaryOp::Bor, bad, obj);
    let droppable = cmp_imm(fb, IntCC::Eq, Type::I32, bad, 0);
    guard(fb, droppable, miss);
    prop_put_num(fb, prop, n);
}

/// How a binding's value is read: environment memory, valid once the cache that names the
/// binding was checked against its scope.
pub(crate) fn binding_flags() -> lumen_codegen::ir::MemFlags {
    super::mem::scope().stable()
}

/// The alias class of property and element value words.
pub(crate) const VALUE_CLASS: lumen_codegen::ir::AliasClass = super::mem::VAL;

/// The address of the value word of `v`'s own writable data property through the baked IC
/// (the guards of [`prop_ref`]).
pub(crate) fn prop_word_ref(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let prop = prop_ref_l(fb, l, v, ic, miss);
    let o = fb.iconst(PTR, l.prop_packed as i64);
    fb.binary(BinaryOp::Iadd, prop, o)
}
/// The `Property` of `v`'s own writable data property through the baked IC, with every guard
/// a store to it needs except on the old value (see [`prop_set_num`]); misses otherwise.
pub(crate) fn prop_ref(fb: &mut FunctionBuilder, v: IrValue, ic: &PropIc, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    prop_ref_l(fb, l, v, ic, miss)
}

fn prop_ref_l(
    fb: &mut FunctionBuilder,
    l: &Layout,
    v: IrValue,
    ic: &PropIc,
    miss: Block,
) -> IrValue {
    let gc = object(fb, l, v, miss, true);
    exotic_is(fb, l, gc, &[Exotic::None], miss);
    let cap = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj());
    let owned = cmp_imm(fb, IntCC::Ne, PTR, cap, 0);
    guard(fb, owned, miss);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());

    let got = fb.create_block();
    let prop = fb.append_block_param(got, PTR);
    for &(recv_shape, slot) in &ic.ways {
        let hit = fb.create_block();
        let next = fb.create_block();
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, shape, recv_shape as i32 as i64);
        fb.brif(same, hit, &[], next, &[]);
        fb.seal_block(hit);
        fb.seal_block(next);

        fb.switch_to_block(hit);
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
        guard(fb, inb, miss);
        let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
        let sl = fb.iconst(PTR, slot as i64);
        let p = scaled(fb, base, sl, l.prop_size);
        fb.jump(got, &[p]);

        fb.switch_to_block(next);
    }
    fb.jump(miss, &[]);
    fb.seal_block(got);

    fb.switch_to_block(got);
    let meta = fb.load_with(PTR_MEM, prop, l.prop_meta, super::mem::obj());
    let attrs = bin_imm(
        fb,
        BinaryOp::Band,
        PTR,
        meta,
        (PROP_ACCESSOR | PROP_WRITABLE) as i64,
    );
    let writable = cmp_imm(fb, IntCC::Eq, PTR, attrs, PROP_WRITABLE as i64);
    guard(fb, writable, miss);
    prop
}

/// The Number held by the `Property` at `prop` (from [`prop_ref`]); misses on any other value.
/// A Number needs no drop, so [`prop_put_num`] may overwrite it.
pub(crate) fn prop_num_at(fb: &mut FunctionBuilder, prop: IrValue, miss: Block) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.f64const(0.0);
    };
    let bits = fb.load_with(MemKind::I64, prop, l.prop_packed, super::mem::val());
    word_num(fb, bits, miss)
}

/// Store the Number `n` (F64) into the `Property` at `prop`, whose old value needs no drop.
pub(crate) fn prop_put_num(fb: &mut FunctionBuilder, prop: IrValue, n: IrValue) {
    let Some(l) = layout() else {
        return;
    };
    let packed = num_word(fb, n);
    fb.store_with(MemKind::I64, prop, packed, l.prop_packed, super::mem::val());
}

/// A method lookup `v.<name>` validated like the interpreter's shape IC (`ic_shape_probe`):
/// `shapes` are the receiver's and each prototype's shape ids down to the holder (at most 4
/// levels), all ordinary plain objects, followed through the live `proto` links; the holder's
/// entry `slot` must be a data property whose NaN-boxed word is `want` (the expected function).
/// Misses on anything else. Reads only.
pub(crate) fn method_probe(
    fb: &mut FunctionBuilder,
    v: IrValue,
    shapes: &[u32],
    slot: u32,
    want: u64,
    miss: Block,
) {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return;
    };
    let Some(off) = (slot as i64)
        .checked_mul(l.prop_size)
        .and_then(|o| i32::try_from(o).ok())
    else {
        always_miss(fb, miss);
        return;
    };
    let gc = object(fb, l, v, miss, false);
    probe_chain(fb, l, gc, shapes, off, want, slot, miss);
}

/// [`method_probe`] on the object at `gc` (a live `Gc` box address the caller pins): its
/// borrow flag, then the same chain / entry checks.
pub(crate) fn gc_probe(
    fb: &mut FunctionBuilder,
    gc: IrValue,
    shapes: &[u32],
    slot: u32,
    want: u64,
    miss: Block,
) {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return;
    };
    let Some(off) = (slot as i64)
        .checked_mul(l.prop_size)
        .and_then(|o| i32::try_from(o).ok())
    else {
        always_miss(fb, miss);
        return;
    };
    let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
    let free = cmp_imm(
        fb,
        IntCC::Ult,
        Type::I32,
        flag,
        crate::value::BORROW_MUT as i64,
    );
    guard(fb, free, miss);
    probe_chain(fb, l, gc, shapes, off, want, slot, miss);
}

/// [`gc_probe`] on the object a property's NaN-boxed `bits` word (I64) refers to: misses unless
/// it is an object, then checks it like `gc_probe` (one shape level, no prototype hops).
pub(crate) fn word_probe(
    fb: &mut FunctionBuilder,
    bits: IrValue,
    shape: u32,
    slot: u32,
    want: u64,
    miss: Block,
) {
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    guard(fb, is_obj, miss);
    let gc = bin_imm(fb, BinaryOp::Band, Type::I64, bits, PACK_PAYLOAD as i64);
    gc_probe(fb, gc, &[shape], slot, want, miss);
}

/// The address of data entry `slot` (a `PTR` entry number) of the object at `gc` (a live `Gc`
/// box address), validated like `Chunk::name_global_slot`: not borrowed at all (the address is
/// written through), an ordinary plain object whose shape id is `shape` (I32), the entry in
/// bounds and not an accessor. Misses on anything else.
pub(crate) fn gc_data_entry(
    fb: &mut FunctionBuilder,
    gc: IrValue,
    shape: IrValue,
    slot: IrValue,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
    let free = cmp_imm(fb, IntCC::Eq, Type::I32, flag, 0);
    guard(fb, free, miss);
    exotic_is(fb, l, gc, &[Exotic::None], miss);
    let sh = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let same = fb.icmp(IntCC::Eq, sh, shape);
    guard(fb, same, miss);
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = fb.icmp(IntCC::Ugt, nent, slot);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let p = scaled(fb, base, slot, l.prop_size);
    let meta = fb.load_with(PTR_MEM, p, l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    p
}

#[allow(clippy::too_many_arguments)]
fn probe_chain(
    fb: &mut FunctionBuilder,
    l: &Layout,
    mut gc: IrValue,
    shapes: &[u32],
    off: i32,
    want: u64,
    slot: u32,
    miss: Block,
) {
    for (k, &shape) in shapes.iter().enumerate() {
        if k > 0 {
            let p = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
            let some = cmp_imm(fb, IntCC::Ne, PTR, p, 0);
            guard(fb, some, miss);
            let flag = fb.load_with(MemKind::I32U16, p, l.borrow, super::mem::obj());
            let free = cmp_imm(
                fb,
                IntCC::Ult,
                Type::I32,
                flag,
                crate::value::BORROW_MUT as i64,
            );
            guard(fb, free, miss);
            gc = p;
        }
        exotic_is(fb, l, gc, &[Exotic::None], miss);
        let sh = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, sh, shape as i32 as i64);
        guard(fb, same, miss);
    }
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    let b = fb.load_with(MemKind::I64, base, off + l.prop_packed, super::mem::val());
    let same = cmp_imm(fb, IntCC::Eq, Type::I64, b, want as i64);
    guard(fb, same, miss);
}

// ----- shape-resolved own properties (inlined `this` bodies) ---------------------------------

/// The byte offset of entry `slot`, when representable.
fn entry_off(l: &Layout, slot: u32) -> Option<i32> {
    (slot as i64)
        .checked_mul(l.prop_size)
        .and_then(|o| i32::try_from(o).ok())
}

/// Guard `v` (a `Value` address) holds an ordinary plain object of shape `shape` with more than
/// `min_len` entries (any number for `None`) — for `write` also unborrowed with entries of its own (not a shared
/// copy-on-write map) — and return its entries base pointer. A shape id pins the ordered key
/// list, so every entry slot resolved against an object of that shape is valid on it.
pub(crate) fn shaped_entries(
    fb: &mut FunctionBuilder,
    v: IrValue,
    shape: u32,
    min_len: Option<u32>,
    write: bool,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let gc = object(fb, l, v, miss, write);
    exotic_is(fb, l, gc, &[Exotic::None], miss);
    let sh = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let same = cmp_imm(fb, IntCC::Eq, Type::I32, sh, shape as i32 as i64);
    guard(fb, same, miss);
    if write {
        let cap = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj());
        let owned = cmp_imm(fb, IntCC::Ne, PTR, cap, 0);
        guard(fb, owned, miss);
    }
    if let Some(min_len) = min_len {
        let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, min_len as i64);
        guard(fb, inb, miss);
    }
    fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj())
}

/// The NaN-boxed word of entry `slot` (of [`shaped_entries`] `base`); misses on an accessor.
pub(crate) fn entry_word(
    fb: &mut FunctionBuilder,
    base: IrValue,
    slot: u32,
    miss: Block,
) -> IrValue {
    let Some((l, off)) = layout().and_then(|l| Some((l, entry_off(l, slot)?))) else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    fb.load_with(MemKind::I64, base, off + l.prop_packed, super::mem::val())
}

/// Guard entry `slot` is a writable data property whose value is trivially droppable (an
/// overwrite needs no release). Reads only.
pub(crate) fn entry_writable(fb: &mut FunctionBuilder, base: IrValue, slot: u32, miss: Block) {
    let Some((l, off)) = layout().and_then(|l| Some((l, entry_off(l, slot)?))) else {
        always_miss(fb, miss);
        return;
    };
    let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
    let attrs = bin_imm(
        fb,
        BinaryOp::Band,
        PTR,
        meta,
        (PROP_ACCESSOR | PROP_WRITABLE) as i64,
    );
    let writable = cmp_imm(fb, IntCC::Eq, PTR, attrs, PROP_WRITABLE as i64);
    guard(fb, writable, miss);
    let old = fb.load_with(MemKind::I64, base, off + l.prop_packed, super::mem::val());
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, old, 48);
    let empty = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_EMPTY);
    let ge = cmp_imm(fb, IntCC::Uge, Type::I64, top, TOP_BIGINT);
    let le = cmp_imm(fb, IntCC::Ule, Type::I64, top, TOP_SYM);
    let rc_prim = fb.binary(BinaryOp::Band, ge, le);
    let obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ);
    let bad = fb.binary(BinaryOp::Bor, empty, rc_prim);
    let bad = fb.binary(BinaryOp::Bor, bad, obj);
    let droppable = cmp_imm(fb, IntCC::Eq, Type::I32, bad, 0);
    guard(fb, droppable, miss);
}

/// Overwrite entry `slot`'s value word with `word` (checked by [`entry_writable`]).
pub(crate) fn entry_store(fb: &mut FunctionBuilder, base: IrValue, slot: u32, word: IrValue) {
    if let Some((l, off)) = layout().and_then(|l| Some((l, entry_off(l, slot)?))) {
        fb.store_with(MemKind::I64, base, word, off + l.prop_packed, super::mem::val());
    }
}

/// The number a NaN-boxed word holds, as F64; misses on any other kind.
pub(crate) fn word_num(fb: &mut FunctionBuilder, bits: IrValue, miss: Block) -> IrValue {
    let num = is_num_bits(fb, bits);
    guard(fb, num, miss);
    fb.convert(ConvOp::Bitcast, Type::F64, bits)
}

/// `obj[key]`'s NaN-boxed word for a String `key` through the interpreter's own-property memo
/// (`Interp::str_key_ic`), exactly when [`Interp::fast_get_str`]'s memo hit applies: `obj` is
/// an `Exotic::None` ic-plain object not mutably borrowed, the way for (its shape, the key's
/// identity) is filled, and that entry is a data property. A memoized key is never an index.
/// `interp` is the `*mut Interp`; the word is borrowed from the entry. Misses otherwise.
///
/// [`Interp::fast_get_str`]: crate::interpreter::Interp::fast_get_str
pub(crate) fn str_key_word(
    fb: &mut FunctionBuilder,
    interp: IrValue,
    obj: IrValue,
    key: IrValue,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    let tag = fb.load(MemKind::I32U8, obj, 0);
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
    guard(fb, is_obj, miss);
    let gc = fb.load(PTR_MEM, obj, VALUE_PAYLOAD);
    str_key_word_l(fb, l, interp, gc, key, miss)
}

/// [`str_key_word`] for the object whose `Gc` handle word is `gc`.
pub(crate) fn str_key_word_gc(
    fb: &mut FunctionBuilder,
    interp: IrValue,
    gc: IrValue,
    key: IrValue,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(Type::I64, 0);
    };
    str_key_word_l(fb, l, interp, gc, key, miss)
}

fn str_key_word_l(
    fb: &mut FunctionBuilder,
    l: &Layout,
    interp: IrValue,
    gc: IrValue,
    key: IrValue,
    miss: Block,
) -> IrValue {
    use crate::interpreter::{Interp, StrKeyIc, StrKeyMemo, STR_KEY_IC_LEN, STR_KEY_MIX};
    use std::mem::{offset_of, size_of};
    let i = |x: usize| i32::try_from(x).expect("small offset");
    let ktag = fb.load(MemKind::I32U8, key, 0);
    let is_str = cmp_imm(fb, IntCC::Eq, Type::I32, ktag, TAG_STR as i64);
    guard(fb, is_str, miss);
    let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
    let free = cmp_imm(
        fb,
        IntCC::Ult,
        Type::I32,
        flag,
        crate::value::BORROW_MUT as i64,
    );
    guard(fb, free, miss);
    exotic_is(fb, l, gc, &[Exotic::None], miss);
    let kp = fb.load(PTR_MEM, key, VALUE_PAYLOAD);
    let shape = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
    let ways = fb.load_with(
        PTR_MEM,
        interp,
        i(offset_of!(Interp, str_key_ic) + offset_of!(StrKeyIc, ways)),
        lumen_codegen::ir::MemFlags::new(super::mem::INTERP),
    );
    let sh64 = fb.convert(ConvOp::Uext, Type::I64, shape);
    let k = fb.iconst(Type::I64, STR_KEY_MIX as i64);
    let mix = fb.binary(BinaryOp::Imul, sh64, k);
    let mix = bin_imm(fb, BinaryOp::Ushr, Type::I64, mix, 48);
    let kp64 = if PTR == Type::I64 {
        kp
    } else {
        fb.convert(ConvOp::Uext, Type::I64, kp)
    };
    let kh = bin_imm(fb, BinaryOp::Ushr, Type::I64, kp64, 4);
    let h = fb.binary(BinaryOp::Bxor, mix, kh);
    let h = bin_imm(fb, BinaryOp::Band, Type::I64, h, STR_KEY_IC_LEN as i64 - 1);
    let h = if PTR == Type::I64 {
        h
    } else {
        fb.convert(ConvOp::Wrap, PTR, h)
    };
    let way = scaled(fb, ways, h, size_of::<StrKeyMemo>() as i64);
    let wkey = fb.load_with(PTR_MEM, way, i(offset_of!(StrKeyMemo, key)), super::mem::ics());
    let same_key = fb.icmp(IntCC::Eq, wkey, kp);
    guard(fb, same_key, miss);
    let wshape = fb.load_with(MemKind::I32, way, i(offset_of!(StrKeyMemo, shape)), super::mem::ics());
    let same_shape = fb.icmp(IntCC::Eq, wshape, shape);
    guard(fb, same_shape, miss);
    let slot = fb.load_with(PTR_U32, way, i(offset_of!(StrKeyMemo, slot)), super::mem::ics());
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = fb.icmp(IntCC::Ult, slot, nent);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let prop = scaled(fb, base, slot, l.prop_size);
    let meta = fb.load_with(PTR_MEM, prop, l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let data = cmp_imm(fb, IntCC::Eq, PTR, acc, 0);
    guard(fb, data, miss);
    fb.load_with(MemKind::I64, prop, l.prop_packed, super::mem::val())
}

/// The NaN-boxed word of the number `n` (F64; NaN canonicalized as `PackedValue` stores it).
pub(crate) fn num_word(fb: &mut FunctionBuilder, n: IrValue) -> IrValue {
    let nbits = fb.convert(ConvOp::Bitcast, Type::I64, n);
    let is_nan = fb.fcmp(FloatCC::Ne, n, n);
    let canon = fb.iconst(Type::I64, PACK_CANON_NAN as i64);
    fb.select(is_nan, canon, nbits)
}

/// The NaN-boxed word of the Boolean `b` (I32 0 / 1).
pub(crate) fn bool_word(fb: &mut FunctionBuilder, b: IrValue) -> IrValue {
    let w = fb.convert(ConvOp::Uext, Type::I64, b);
    bin_imm(fb, BinaryOp::Bor, Type::I64, w, PACK_BOOL as i64)
}

/// A NaN-boxed word as a `Value`'s `(tag: I32, payload: I64)` when it is trivially copyable
/// (a number, `undefined`, `null` or a Boolean; payload as [`prop_get`] returns it), and
/// `refc` (I32 1) when it is a refcounted value instead. Misses on anything else (`Empty`).
pub(crate) fn word_value(
    fb: &mut FunctionBuilder,
    bits: IrValue,
    miss: Block,
) -> (IrValue, IrValue, IrValue) {
    let is_num = is_num_bits(fb, bits);
    let top = bin_imm(fb, BinaryOp::Ushr, Type::I64, bits, 48);
    let is_undef = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_UNDEFINED);
    let is_null = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_NULL);
    let is_bool = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_BOOL);
    let ok = fb.binary(BinaryOp::Bor, is_num, is_undef);
    let ok = fb.binary(BinaryOp::Bor, ok, is_null);
    let ok = fb.binary(BinaryOp::Bor, ok, is_bool);
    let lo = cmp_imm(fb, IntCC::Uge, Type::I64, top, TOP_BIGINT);
    let hi = cmp_imm(fb, IntCC::Ule, Type::I64, top, TOP_SYM);
    let mid = fb.binary(BinaryOp::Band, lo, hi);
    let obj = cmp_imm(fb, IntCC::Eq, Type::I64, top, TOP_OBJ & 0xffff);
    let is_ref = fb.binary(BinaryOp::Bor, mid, obj);
    let any = fb.binary(BinaryOp::Bor, ok, is_ref);
    guard(fb, any, miss);
    let t_num = fb.iconst(Type::I32, super::TAG_NUM as i64);
    let t_bool = fb.iconst(Type::I32, super::TAG_BOOL as i64);
    let t_null = fb.iconst(Type::I32, super::TAG_NULL as i64);
    let t_undef = fb.iconst(Type::I32, super::TAG_UNDEFINED as i64);
    let t = fb.select(is_null, t_null, t_undef);
    let t = fb.select(is_bool, t_bool, t);
    let tag = fb.select(is_num, t_num, t);
    let bit = bin_imm(fb, BinaryOp::Band, Type::I64, bits, 1);
    let zero = fb.iconst(Type::I64, 0);
    let p = fb.select(is_bool, bit, zero);
    let payload = fb.select(is_num, bits, p);
    (tag, payload, is_ref)
}

/// [`shaped_entries`] for a receiver `v` whose object, borrow state (for reads), kind and shape
/// were just validated (by [`method_probe`], with nothing run since): only what that probe left
/// out is checked.
pub(crate) fn probed_entries(
    fb: &mut FunctionBuilder,
    v: IrValue,
    min_len: Option<u32>,
    write: bool,
    miss: Block,
) -> IrValue {
    let Some(l) = layout() else {
        always_miss(fb, miss);
        return fb.iconst(PTR, 0);
    };
    let gc = fb.load(PTR_MEM, v, VALUE_PAYLOAD);
    if write {
        let flag = fb.load_with(MemKind::I32U16, gc, l.borrow, super::mem::obj());
        let free = cmp_imm(fb, IntCC::Eq, Type::I32, flag, 0);
        guard(fb, free, miss);
        let cap = fb.load_with(PTR_U32, gc, l.entries_cap, super::mem::obj());
        let owned = cmp_imm(fb, IntCC::Ne, PTR, cap, 0);
        guard(fb, owned, miss);
    }
    if let Some(min_len) = min_len {
        let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
        let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, min_len as i64);
        guard(fb, inb, miss);
    }
    fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj())
}

/// Like [`method_probe`], for an accessor: `shapes` lead from the receiver to the holder, whose
/// entry `slot` must be an accessor property whose getter is the function object at `getter`
/// (its `Gc` payload word). Misses on anything else. Reads only.
pub(crate) fn getter_probe(
    fb: &mut FunctionBuilder,
    v: IrValue,
    shapes: &[u32],
    slot: u32,
    getter: u64,
    miss: Block,
) {
    accessor_probe(fb, v, shapes, slot, getter, false, miss)
}

/// [`getter_probe`] for the accessor's setter (`set`) or getter.
pub(crate) fn accessor_probe(
    fb: &mut FunctionBuilder,
    v: IrValue,
    shapes: &[u32],
    slot: u32,
    getter: u64,
    set: bool,
    miss: Block,
) {
    use crate::value::{Accessors, Value};
    // `Some(v)` must be `v` bitwise (the tag's niche encodes `None`).
    let get_off = if set {
        std::mem::offset_of!(Accessors, set)
    } else {
        std::mem::offset_of!(Accessors, get)
    };
    let bits_ok = std::mem::size_of::<Option<Value>>() == std::mem::size_of::<Value>()
        && std::mem::size_of::<Value>() == 16
        && VALUE_PAYLOAD == 8
        && unsafe {
            let v = Value::Num(1.5);
            let o: Option<Value> = Some(Value::Num(1.5));
            let a = std::slice::from_raw_parts(&v as *const Value as *const u8, 16);
            let b = std::slice::from_raw_parts(&o as *const Option<Value> as *const u8, 16);
            let same = a[0] == b[0] && a[8..16] == b[8..16];
            std::mem::forget(o);
            same
        };
    let (Some(l), true, Ok(get_off)) = (layout(), bits_ok, i32::try_from(get_off)) else {
        always_miss(fb, miss);
        return;
    };
    let Some(off) = entry_off(l, slot) else {
        always_miss(fb, miss);
        return;
    };
    let mut gc = object(fb, l, v, miss, false);
    for (k, &shape) in shapes.iter().enumerate() {
        if k > 0 {
            let p = fb.load_with(PTR_MEM, gc, l.proto, super::mem::obj());
            let some = cmp_imm(fb, IntCC::Ne, PTR, p, 0);
            guard(fb, some, miss);
            let flag = fb.load_with(MemKind::I32U16, p, l.borrow, super::mem::obj());
            let free = cmp_imm(
                fb,
                IntCC::Ult,
                Type::I32,
                flag,
                crate::value::BORROW_MUT as i64,
            );
            guard(fb, free, miss);
            gc = p;
        }
        exotic_is(fb, l, gc, &[Exotic::None], miss);
        let sh = fb.load_with(MemKind::I32, gc, l.shape, super::mem::obj());
        let same = cmp_imm(fb, IntCC::Eq, Type::I32, sh, shape as i32 as i64);
        guard(fb, same, miss);
    }
    let nent = fb.load_with(PTR_U32, gc, l.entries_len, super::mem::obj());
    let inb = cmp_imm(fb, IntCC::Ugt, PTR, nent, slot as i64);
    guard(fb, inb, miss);
    let base = fb.load_with(PTR_MEM, gc, l.entries_ptr, super::mem::obj());
    let meta = fb.load_with(PTR_MEM, base, off + l.prop_meta, super::mem::obj());
    let acc = bin_imm(fb, BinaryOp::Band, PTR, meta, PROP_ACCESSOR as i64);
    let is_acc = cmp_imm(fb, IntCC::Ne, PTR, acc, 0);
    guard(fb, is_acc, miss);
    let flags = (PROP_ACCESSOR
        | PROP_WRITABLE
        | crate::value::PROP_ENUMERABLE
        | crate::value::PROP_CONFIGURABLE) as i64;
    let boxp = bin_imm(fb, BinaryOp::Band, PTR, meta, !flags);
    let some = cmp_imm(fb, IntCC::Ne, PTR, boxp, 0);
    guard(fb, some, miss);
    let tag = fb.load_with(MemKind::I32U8, boxp, get_off, super::mem::obj());
    let is_obj = cmp_imm(fb, IntCC::Eq, Type::I32, tag, TAG_OBJ as i64);
    guard(fb, is_obj, miss);
    let pl = fb.load_with(PTR_MEM, boxp, get_off + VALUE_PAYLOAD, super::mem::obj());
    let same = cmp_imm(fb, IntCC::Eq, PTR, pl, getter as i64);
    guard(fb, same, miss);
}
