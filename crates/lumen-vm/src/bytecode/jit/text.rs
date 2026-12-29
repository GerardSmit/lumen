//! Reads of strings ([`crate::string`]) in native code.

use crate::exec::native::{PTR, PTR_MEM};
use crate::string::{ASCII_HINT, CAP_MASK, CAP_OFFSET, CONS, CONS_FLAT_OFFSET, CONS_MIN, DATA_OFFSET, HASH_MIN, HASH_OFFSET, LEN_OFFSET, STRONG_OFFSET, VIEW, VIEW_MIN, VIEW_OFF_OFFSET, VIEW_ROOT_OFFSET};
use lumen_codegen::{BinaryOp, Block, ConvOp, FunctionBuilder, IntCC, MemFlags, MemKind, Type, Value};

/// The length (`I64`) of the string whose header is at `text`, which counts characters too: anything
/// not known to be ASCII goes to `miss`.
pub fn ascii_len(fb: &mut FunctionBuilder<'_>, text: Value, flags: MemFlags, miss: Block) -> Value {
    let cap = fb.load_with(MemKind::I32, text, CAP_OFFSET as i32, flags);
    let zero = fb.iconst(Type::I32, 0);
    const { assert!(ASCII_HINT == 1 << 31) };
    let ascii = fb.icmp(IntCC::Slt, cap, zero);
    fb.guard(ascii, miss);
    fb.load_with(MemKind::I64U32, text, LEN_OFFSET as i32, flags)
}

/// Guard that the string whose header is at `text` has at most `most` bytes.
pub fn guard_length(fb: &mut FunctionBuilder<'_>, text: Value, most: u32, flags: MemFlags, miss: Block) {
    let len = fb.load_with(MemKind::I64U32, text, LEN_OFFSET as i32, flags);
    let most = fb.iconst(Type::I64, i64::from(most));
    let short = fb.icmp(IntCC::Ule, len, most);
    fb.guard(short, miss);
}

/// The character `at` (an integer as wide as an address) of the string whose header is at `text`, as
/// `I64`. To `past` when there is none, and to `miss` when the string is not known to be ASCII and when its
/// bytes are not in one place yet.
pub fn ascii_at(fb: &mut FunctionBuilder<'_>, text: Value, at: Value, flags: MemFlags, past: Block, miss: Block) -> Value {
    let kind = if PTR == Type::I64 { MemKind::I64U32 } else { MemKind::I32 };
    let len = fb.load_with(kind, text, LEN_OFFSET as i32, flags);
    fb.guard_in_bounds(at, len, past);
    let from = bytes_from(fb, text, flags, miss);
    let byte = fb.scaled_addr(from, at, 1);
    let unit = fb.load_with(MemKind::I32U8, byte, DATA_OFFSET as i32, flags);
    fb.convert(ConvOp::Uext, Type::I64, unit)
}

/// Whether the string whose header is at `text` begins (or if not `front`, ends) with the one at `part`, as `I32`.
/// To `miss` when `text` is not known to be ASCII, `part` has more than eight bytes, or those of either are not in
/// one place yet.
pub fn has_edge(fb: &mut FunctionBuilder<'_>, [text, part]: [Value; 2], front: bool, flags: MemFlags, miss: Block) -> Value {
    let len = ascii_len(fb, text, flags, miss);
    let n = fb.load_with(MemKind::I64U32, part, LEN_OFFSET as i32, flags);
    let [fits, done] = std::array::from_fn(|_| fb.create_block());
    let has = fb.append_block_param(done, Type::I32);
    let shorter = fb.icmp(IntCC::Ule, n, len);
    let no = fb.iconst(Type::I32, 0);
    fb.brif(shorter, fits, &[], done, &[no]);

    fb.switch_to_block(fits);
    let most = fb.iconst(Type::I64, i64::from(WORD));
    let short = fb.icmp(IntCC::Ule, n, most);
    fb.guard(short, miss);
    let mine = bytes_from(fb, text, flags, miss);
    let wanted = bytes_from(fb, part, flags, miss);
    let other = difference(fb, (mine, if front { n } else { len }), (wanted, n), flags);
    let same = none_of_last(fb, other, n);
    fb.jump(done, &[same]);
    fb.switch_to_block(done);
    has
}

const WORD: i32 = 8;

/// The bits in which the [`WORD`] bytes before two ends differ, each a number of bytes behind the header of a string.
/// Before a shorter string there are bytes of its header.
fn difference(fb: &mut FunctionBuilder<'_>, a: (Value, Value), b: (Value, Value), flags: MemFlags) -> Value {
    const { assert!(DATA_OFFSET as i32 >= WORD && cfg!(target_endian = "little")) };
    let [a, b] = [a, b].map(|(text, end)| {
        let end = fb.scaled_addr(text, end, 1);
        fb.load_with(MemKind::I64, end, DATA_OFFSET as i32 - WORD, flags)
    });
    fb.binary(BinaryOp::Bxor, a, b)
}

/// Whether the last `n` bytes of a word are zero, of which there are at most [`WORD`].
fn none_of_last(fb: &mut FunctionBuilder<'_>, word: Value, n: Value) -> Value {
    // Twice half of what is too much, which without any bytes is the whole word.
    let bits = fb.iconst(Type::I64, 2);
    let half = fb.binary(BinaryOp::Ishl, n, bits);
    let all = fb.iconst(Type::I64, i64::from(WORD) * 4);
    let half = fb.binary(BinaryOp::Isub, all, half);
    let word = fb.binary(BinaryOp::Ushr, word, half);
    let word = fb.binary(BinaryOp::Ushr, word, half);
    let zero = fb.iconst(Type::I64, 0);
    fb.icmp(IntCC::Eq, word, zero)
}

/// Whether the strings whose headers are at `a` and `b` have the same bytes, as `I32`. To `miss` when `a` has more
/// than sixteen of them, or those of either are elsewhere.
pub fn is_same(fb: &mut FunctionBuilder<'_>, [a, b]: [Value; 2], flags: MemFlags, miss: Block) -> Value {
    let kinds = [a, b].map(|text| fb.load_with(MemKind::I32, text, CAP_OFFSET as i32, flags));
    let kinds = fb.binary(BinaryOp::Bor, kinds[0], kinds[1]);
    let elsewhere = fb.iconst(Type::I32, i64::from(VIEW | CONS));
    let elsewhere = fb.binary(BinaryOp::Band, kinds, elsewhere);
    let zero = fb.iconst(Type::I32, 0);
    let here = fb.icmp(IntCC::Eq, elsewhere, zero);
    fb.guard(here, miss);
    let [n, other] = [a, b].map(|text| fb.load_with(MemKind::I64U32, text, LEN_OFFSET as i32, flags));
    let most = fb.iconst(Type::I64, 2 * i64::from(WORD));
    let short = fb.icmp(IntCC::Ule, n, most);
    fb.guard(short, miss);
    let as_long = fb.icmp(IntCC::Eq, n, other);
    let [fits, done] = std::array::from_fn(|_| fb.create_block());
    let same = fb.append_block_param(done, Type::I32);
    fb.brif(as_long, fits, &[], done, &[zero]);
    fb.switch_to_block(fits);
    let word = fb.iconst(Type::I64, i64::from(WORD));
    let shorter = fb.icmp(IntCC::Ult, n, word);
    let front = fb.select(shorter, n, word);
    let first = difference(fb, (a, front), (b, front), flags);
    let last = difference(fb, (a, n), (b, n), flags);
    let any = fb.binary(BinaryOp::Bor, first, last);
    let none = none_of_last(fb, any, front);
    fb.jump(done, &[none]);
    fb.switch_to_block(done);
    same
}

/// The hash of the string whose header is at `text`, once something asked for it.
pub fn hash_of(fb: &mut FunctionBuilder<'_>, text: Value, flags: MemFlags, miss: Block) -> Value {
    let hash = fb.load_with(MemKind::I64U32, text, HASH_OFFSET as i32, flags);
    let least = fb.iconst(Type::I64, i64::from(HASH_MIN));
    let made = fb.icmp(IntCC::Uge, hash, least);
    fb.guard(made, miss);
    hash
}

/// Where the header of the string at `text` would be if its bytes were just behind it. To `miss` when it is not
/// known to be ASCII and when they are not in one place yet.
fn bytes_from(fb: &mut FunctionBuilder<'_>, text: Value, flags: MemFlags, miss: Block) -> Value {
    let cap = fb.load_with(MemKind::I32, text, CAP_OFFSET as i32, flags);
    let test = |fb: &mut FunctionBuilder<'_>, bits: u32, want: u32| {
        let bits = fb.iconst(Type::I32, i64::from(bits as i32));
        let got = fb.binary(BinaryOp::Band, cap, bits);
        let want = fb.iconst(Type::I32, i64::from(want as i32));
        fb.icmp(IntCC::Eq, got, want)
    };
    let kind = if PTR == Type::I64 { MemKind::I64U32 } else { MemKind::I32 };
    let [near, far, view, joined, found] = std::array::from_fn(|_| fb.create_block());
    let from = fb.append_block_param(found, PTR);
    let here = test(fb, ASCII_HINT | VIEW | CONS, ASCII_HINT);
    fb.brif(here, near, &[], far, &[]);
    fb.switch_to_block(near);
    fb.jump(found, &[text]);

    fb.switch_to_block(far);
    let ascii = test(fb, ASCII_HINT, ASCII_HINT);
    fb.guard(ascii, miss);
    let part = test(fb, VIEW, VIEW);
    fb.brif(part, view, &[], joined, &[]);
    fb.switch_to_block(view);
    let root = fb.load_with(PTR_MEM, text, VIEW_ROOT_OFFSET as i32, flags);
    let off = fb.load_with(kind, text, VIEW_OFF_OFFSET as i32, flags);
    let start = fb.binary(BinaryOp::Iadd, root, off);
    fb.jump(found, &[start]);
    fb.switch_to_block(joined);
    let flat = fb.load_with(PTR_MEM, text, CONS_FLAT_OFFSET as i32, flags);
    let none = fb.iconst(PTR, 0);
    let made = fb.icmp(IntCC::Ne, flat, none);
    fb.guard(made, miss);
    fb.jump(found, &[flat]);

    fb.switch_to_block(found);
    from
}

/// Put the string of one ASCII character whose header is at `one` behind the one at `text`, in place. To `miss`,
/// nothing being done, when `one` is any other, `text` has no room, or there is another reference to it.
/// `counts` is the memory of the reference counts.
pub fn append_one(fb: &mut FunctionBuilder<'_>, text: Value, one: Value, (flags, counts): (MemFlags, MemFlags), miss: Block) {
    // One that short has its bytes behind its header, and one that has them elsewhere has no room.
    const { assert!(CONS_MIN > 1 && VIEW_MIN > 1) };
    let single = fb.iconst(Type::I64, 1);
    let n = ascii_len(fb, one, flags, miss);
    let is = fb.icmp(IntCC::Eq, n, single);
    fb.guard(is, miss);
    let strong = fb.load_with(MemKind::I32, text, STRONG_OFFSET as i32, counts);
    let alone = fb.iconst(Type::I32, 1);
    let is = fb.icmp(IntCC::Eq, strong, alone);
    fb.guard(is, miss);
    let len = fb.load_with(MemKind::I64U32, text, LEN_OFFSET as i32, flags);
    let cap = fb.load_with(MemKind::I64U32, text, CAP_OFFSET as i32, flags);
    let mask = fb.iconst(Type::I64, i64::from(CAP_MASK));
    let room = fb.binary(BinaryOp::Band, cap, mask);
    let fits = fb.icmp(IntCC::Ult, len, room);
    fb.guard(fits, miss);
    let byte = fb.load_with(MemKind::I32U8, one, DATA_OFFSET as i32, flags);
    let at = if PTR == Type::I64 { len } else { fb.convert(ConvOp::Wrap, PTR, len) };
    let to = fb.scaled_addr(text, at, 1);
    fb.store_with(MemKind::I32U8, to, byte, DATA_OFFSET as i32, flags);
    let longer = fb.binary(BinaryOp::Iadd, len, single);
    let longer = fb.convert(ConvOp::Wrap, Type::I32, longer);
    fb.store_with(MemKind::I32, text, longer, LEN_OFFSET as i32, flags);
    let unknown = fb.iconst(Type::I32, 0);
    fb.store_with(MemKind::I32, text, unknown, HASH_OFFSET as i32, flags);
}
