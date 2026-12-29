//! Lookups in the index of a map (see [`Places`]) in native code.

use crate::table::ordered_map::{OrderedMap, Places};
use lumen_codegen::{BinaryOp, Block, FunctionBuilder, IntCC, MemFlags, MemKind, Type, UnaryOp, Value};

const LOWS: u64 = 0x0101_0101_0101_0101;
const TOPS: u64 = LOWS << 7;

/// The control bytes of a group whose entries all have the hash `hash`.
fn marks_of(b: &mut FunctionBuilder<'_>, hash: Value) -> Value {
    let (above, byte, lows) = (b.iconst(Type::I64, 55), b.iconst(Type::I64, 0x7f), b.iconst(Type::I64, LOWS as i64));
    let mark = b.binary(BinaryOp::Ushr, hash, above);
    let mark = b.binary(BinaryOp::Band, mark, byte);
    b.binary(BinaryOp::Imul, mark, lows)
}

/// The high bit of each byte of the control bytes `held` that is as in `wanted`, and perhaps of one above it.
fn matching(b: &mut FunctionBuilder<'_>, held: Value, wanted: Value) -> Value {
    let (lows, tops, ones) = (b.iconst(Type::I64, LOWS as i64), b.iconst(Type::I64, TOPS as i64), b.iconst(Type::I64, -1));
    let other = b.binary(BinaryOp::Bxor, held, wanted);
    let less = b.binary(BinaryOp::Isub, other, lows);
    let inverse = b.binary(BinaryOp::Bxor, other, ones);
    let hits = b.binary(BinaryOp::Band, less, inverse);
    b.binary(BinaryOp::Band, hits, tops)
}

/// Whether the group with the control bytes `held` ends the probe.
fn is_last(b: &mut FunctionBuilder<'_>, held: Value) -> Value {
    let (zero, one, tops) = (b.iconst(Type::I64, 0), b.iconst(Type::I64, 1), b.iconst(Type::I64, TOPS as i64));
    let shifted = b.binary(BinaryOp::Ishl, held, one);
    let free = b.binary(BinaryOp::Band, held, shifted);
    let free = b.binary(BinaryOp::Band, free, tops);
    b.icmp(IntCC::Ne, free, zero)
}

/// The position that the lowest of the `hits` ([`matching`]) in the group at `base` is for.
fn position(b: &mut FunctionBuilder<'_>, base: Value, hits: Value, flags: MemFlags) -> Value {
    let bit = b.unary(UnaryOp::Ctz, hits);
    // Eight bits for each position, which has four bytes.
    let (seven, one) = (b.iconst(Type::I64, 7), b.iconst(Type::I64, 1));
    let bit = b.binary(BinaryOp::Bxor, bit, seven);
    let offset = b.binary(BinaryOp::Ushr, bit, one);
    let place = b.binary(BinaryOp::Iadd, base, offset);
    b.load_with(MemKind::I64U32, place, 0, flags)
}

/// What [`lumen_common::fasthash::hash_word`] gives for `word` in this process.
#[cfg(target_pointer_width = "64")]
pub fn hash_word(b: &mut FunctionBuilder<'_>, word: Value) -> Value {
    let (seed, fold) = lumen_common::fasthash::seeds();
    let (seed, fold) = (b.iconst(Type::I64, seed as i64), b.iconst(Type::I64, fold as i64));
    let word = b.binary(BinaryOp::Bxor, word, seed);
    let low = b.binary(BinaryOp::Imul, word, fold);
    let high = b.binary(BinaryOp::UmulHigh, word, fold);
    b.binary(BinaryOp::Bxor, low, high)
}

/// Where native code finds a map.
pub struct Table {
    /// The address of its [`Places`].
    pub places: Value,
    /// The address of the number of its entries, with those that are gone.
    pub count: Value,
    /// How many bytes an entry has.
    pub size: i64,
    pub flags: MemFlags,
}

/// The address of the entry in `table` whose key has the hash `hash`, or to `none` without one. `same` gets the address
/// of the entry with that hash, and goes on if its key is the right one. It leaves if not, as it is rare.
pub fn find(b: &mut FunctionBuilder<'_>, table: &Table, hash: Value, none: Block, same: impl FnOnce(&mut FunctionBuilder<'_>, Value)) -> Value {
    use Type::I64;
    let Table { flags, .. } = *table;
    let [groups, mask, entries] = [core::mem::offset_of!(Places, groups), core::mem::offset_of!(Places, mask), core::mem::offset_of!(Places, entries)]
        .map(|at| b.load_with(MemKind::I64, table.places, at as i32, flags));
    // The hash of an entry that is gone has another state.
    let kept = b.iconst(I64, !OrderedMap::<u64, ()>::STATE_BITS as i64);
    let wanted = b.binary(BinaryOp::Band, hash, kept);
    let [indexed, group, marks, candidate, wrong, last, further, few, each, on, found] = std::array::from_fn(|_| b.create_block());
    let entry = b.append_block_param(found, I64);
    let (zero, one) = (b.iconst(I64, 0), b.iconst(I64, 1));
    let is_same_hash = |b: &mut FunctionBuilder<'_>, entry: Value| {
        let held = b.load_with(MemKind::I64, entry, 0, flags);
        b.icmp(IntCC::Eq, held, wanted)
    };
    let has_index = b.icmp(IntCC::Ne, groups, zero);
    b.brif(has_index, indexed, &[], few, &[]);

    b.switch_to_block(indexed);
    let eighth = b.iconst(I64, 3);
    let first = b.binary(BinaryOp::Ushr, hash, eighth);
    let first = b.binary(BinaryOp::Band, first, mask);
    let wanted_marks = marks_of(b, hash);
    let (n, stride) = (b.append_block_param(group, I64), b.append_block_param(group, I64));
    b.jump(group, &[first, zero]);
    b.head_block(group);
    b.switch_to_block(group);
    let base = b.scaled_addr(groups, n, Places::GROUP_BYTES as i64);
    let held = b.load_with(MemKind::I64, base, Places::CONTROL as i32, flags);
    let hits = matching(b, held, wanted_marks);
    let left = b.append_block_param(marks, I64);
    b.jump(marks, &[hits]);
    b.head_block(marks);
    b.switch_to_block(marks);
    let any = b.icmp(IntCC::Ne, left, zero);
    b.brif(any, candidate, &[], last, &[]);
    b.switch_to_block(candidate);
    let at = position(b, base, left, flags);
    let place = b.scaled_addr(entries, at, table.size);
    let right = is_same_hash(b, place);
    b.brif(right, found, &[place], wrong, &[]);
    b.switch_to_block(wrong);
    let less = b.binary(BinaryOp::Isub, left, one);
    let rest = b.binary(BinaryOp::Band, left, less);
    b.jump(marks, &[rest]);
    b.switch_to_block(last);
    let ends = is_last(b, held);
    b.brif(ends, none, &[], further, &[]);
    b.switch_to_block(further);
    let stride = b.binary(BinaryOp::Iadd, stride, one);
    let next = b.binary(BinaryOp::Iadd, n, stride);
    let next = b.binary(BinaryOp::Band, next, mask);
    b.jump(group, &[next, stride]);

    // At most `ordered_map::LINEAR_MAX`.
    b.switch_to_block(few);
    let count = b.load_with(MemKind::I64, table.count, 0, flags);
    let end = b.scaled_addr(entries, count, table.size);
    let place = b.append_block_param(each, I64);
    b.jump(each, &[entries]);
    b.head_block(each);
    b.switch_to_block(each);
    let more = b.icmp(IntCC::Ne, place, end);
    b.brif(more, on, &[], none, &[]);
    b.switch_to_block(on);
    let right = is_same_hash(b, place);
    let size = b.iconst(I64, table.size);
    let next = b.binary(BinaryOp::Iadd, place, size);
    b.brif(right, found, &[place], each, &[next]);

    b.switch_to_block(found);
    same(b, entry);
    entry
}
