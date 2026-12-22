//! Inline records in native code. A host validates the receiver, borrow state,
//! key and any language-level write restrictions. The VM routes the access by
//! the *current* storage, including when a previously seen shape has expanded.
//! No address is kept across a call or across a failed guard.

use crate::exec::native::{PTR, PTR_MEM};
use crate::table::entry_vec::{NEAR_BIAS, NEAR_SHIFT};
use crate::table::record::{NumericRecord, RECORD_SLOTS};
use lumen_codegen::ir::MemFlags;
use lumen_codegen::{BinaryOp, Block, FunctionBuilder, IntCC, MemKind, Type, Value as V};
use std::cell::Cell;

fn require(fb: &mut FunctionBuilder, ok: V, miss: Block) {
    let cont = fb.create_block();
    fb.brif(ok, cont, &[], miss, &[]);
    fb.seal_block(cont);
    fb.switch_to_block(cont);
}

fn offset(fb: &mut FunctionBuilder, base: V, bytes: usize) -> V {
    let k = fb.iconst(PTR, bytes as i64);
    fb.binary(BinaryOp::Iadd, base, k)
}

/// A successful packed arm must end with a jump. Continue emitting the ordinary
/// arm, or go straight to the helper if the slot could never fit in a record.
fn split<T>(
    fb: &mut FunctionBuilder,
    ordinary: V,
    slot: usize,
    miss: Block,
    packed: impl FnOnce(&mut FunctionBuilder) -> T,
) -> Option<T> {
    if slot >= RECORD_SLOTS {
        require(fb, ordinary, miss);
        return None;
    }
    let full = fb.create_block();
    let small = fb.create_block();
    fb.brif(ordinary, full, &[], small, &[]);
    fb.seal_block(full);
    fb.seal_block(small);
    fb.switch_to_block(small);
    let result = packed(fb);
    fb.switch_to_block(full);
    Some(result)
}

/// Layout of an `EntryVec` relative to a shape-checked owner.
#[derive(Clone, Copy)]
pub struct Tail {
    pub capacity: i32,
    pub pointer: i32,
    /// The slots in the owner's box.
    pub slots: i32,
    pub header: MemFlags,
}

impl Tail {
    /// What entry `slot` is counted from: the slots in the box or a buffer, by the capacity.
    pub fn base(self, fb: &mut FunctionBuilder, owner: V, slot: V) -> V {
        let cap = fb.load_with(if PTR == Type::I64 { MemKind::I64U32 } else { MemKind::I32 }, owner, self.capacity, self.header);
        let shift = fb.iconst(PTR, NEAR_SHIFT as i64);
        let near = fb.binary(BinaryOp::Ushr, cap, shift);
        let slot = offset(fb, slot, NEAR_BIAS as usize);
        let inside = fb.icmp(IntCC::Ult, slot, near);
        let here = offset(fb, owner, self.slots as usize);
        let there = fb.load_with(PTR_MEM, owner, self.pointer, self.header);
        fb.select(inside, here, there)
    }
}

/// A language with separate integer/float tags can expose its ordinary field
/// and its inline numeric alternative together. The host checks class versions,
/// descriptors, borrows and watchers once, before the VM selects a storage arm.
/// Both emitters must decline before emitting anything, or guard every miss
/// before any observable change. The VM owns boxing and the actual memory ops.
pub type Field<I> = for<'f> fn(
    &mut FunctionBuilder<'f>,
    *const Cell<I>,
    *const u8,
    V,
    Block,
    bool,
) -> Option<Locations>;

/// Subscript access with a dynamic key. Arguments are the receiver and key slot
/// addresses, miss block and whether this is a store. A miss runs the usual op.
pub type Index = for<'f> fn(&mut FunctionBuilder<'f>, V, V, Block, bool) -> Option<NumericPath>;

pub struct Locations {
    /// Address of a standard tagged VM value on the current (ordinary) arm.
    pub ordinary: V,
    pub packed: Option<NumericPath>,
}

/// A read or write of one numeric slot, following all structural guards.
pub struct NumericPath {
    pub(super) ready: Block,
    pub(super) word: V,
    pub(super) mask: V,
    pub(super) bit: V,
    pub(super) version: Option<V>,
}

/// Location of a [`NumericRecord`] and its host-defined key identities.
/// The caller proves this layout, object identity, and exclusive access
/// for stores. The optional version is the address of a u64 invalidated by zero.
#[derive(Clone, Copy)]
pub struct Numeric {
    pub row: V,
    pub version: Option<V>,
}

impl Numeric {
    fn path<K>(self, fb: &mut FunctionBuilder, word: V, bit: V) -> NumericPath {
        let mask = offset(fb, self.row, NumericRecord::<K>::INT_MASK_OFFSET);
        let ready = fb.create_block();
        fb.jump(ready, &[]);
        fb.seal_block(ready);
        NumericPath {
            ready,
            word,
            mask,
            bit,
            version: self.version,
        }
    }

    /// Take the ordinary arm if its storage tag matches. Otherwise check the
    /// record marker *before* entering its payload. The cached position is a
    /// hint: guard both presence and the key identity on every hit.
    pub fn field<K>(
        fb: &mut FunctionBuilder,
        ordinary: V,
        slot: usize,
        key: V,
        miss: Block,
        verified: impl FnOnce(&mut FunctionBuilder) -> Numeric,
    ) -> Option<NumericPath> {
        split(fb, ordinary, slot, miss, |fb| {
            let at = verified(fb);
            let len = fb.load(
                MemKind::I32U8,
                at.row,
                NumericRecord::<K>::LEN_OFFSET as i32,
            );
            let i = fb.iconst(Type::I32, slot as i64);
            let present = fb.icmp(IntCC::Ult, i, len);
            require(fb, present, miss);
            let off = NumericRecord::<K>::IDENTITIES_OFFSET + slot * size_of::<usize>();
            let stored = fb.load(PTR_MEM, at.row, off as i32);
            let same = fb.icmp(IntCC::Eq, stored, key);
            require(fb, same, miss);
            let word = offset(
                fb,
                at.row,
                NumericRecord::<K>::WORDS_OFFSET + slot * size_of::<u64>(),
            );
            let bit = fb.iconst(Type::I32, 1 << slot);
            at.path::<K>(fb, word, bit)
        })
    }

    /// Resolve a live identity. Unused slots and the slots of a materialized
    /// record are zero. A miss goes through ordinary language equality.
    pub fn index<K>(self, fb: &mut FunctionBuilder, key: V, miss: Block) -> NumericPath {
        let zero = fb.iconst(PTR, 0);
        let valid = fb.icmp(IntCC::Ne, key, zero);
        require(fb, valid, miss);
        let found = fb.create_block();
        let word = fb.append_block_param(found, PTR);
        let bit = fb.append_block_param(found, Type::I32);
        for slot in 0..RECORD_SLOTS {
            let off = NumericRecord::<K>::IDENTITIES_OFFSET + slot * size_of::<usize>();
            let stored = fb.load(PTR_MEM, self.row, off as i32);
            let same = fb.icmp(IntCC::Eq, stored, key);
            let addr = offset(
                fb,
                self.row,
                NumericRecord::<K>::WORDS_OFFSET + slot * size_of::<u64>(),
            );
            let flag = fb.iconst(Type::I32, 1 << slot);
            let next = fb.create_block();
            fb.brif(same, found, &[addr, flag], next, &[]);
            fb.seal_block(next);
            fb.switch_to_block(next);
        }
        fb.jump(miss, &[]);
        fb.seal_block(found);
        fb.switch_to_block(found);
        self.path::<K>(fb, word, bit)
    }
}

/// Match the one-byte string encoding used by [`crate::table::record::byte_key`].
/// The host has verified an exact string, an aligned handle and a live
/// [`crate::string::StrCore`] header. A one-byte string must have flat storage.
pub fn string_identity(fb: &mut FunctionBuilder, handle: V, header: V) -> V {
    use crate::string::{CONS_MIN, DATA_OFFSET, LEN_OFFSET, VIEW_MIN};
    const _: () = assert!(CONS_MIN > 1 && VIEW_MIN > 1);
    let len = fb.load(MemKind::I32, header, LEN_OFFSET as i32);
    let one = fb.iconst(Type::I32, 1);
    let short = fb.icmp(IntCC::Eq, len, one);
    let byte = fb.create_block();
    let done = fb.create_block();
    let id = fb.append_block_param(done, PTR);
    fb.brif(short, byte, &[], done, &[handle]);
    fb.seal_block(byte);
    fb.switch_to_block(byte);
    let kind = if PTR == Type::I64 {
        MemKind::I64U8
    } else {
        MemKind::I32U8
    };
    let value = fb.load(kind, header, DATA_OFFSET as i32);
    let twice = fb.binary(BinaryOp::Iadd, value, value);
    let encoded = offset(fb, twice, 1);
    fb.jump(done, &[encoded]);
    fb.seal_block(done);
    fb.switch_to_block(done);
    id
}
