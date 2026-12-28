//! A step over the characters of a text whose cursor lies in the frame, see [`abi::FRAME_CHARACTERS`]. A character
//! takes one to four bytes and fits in a word, so a step makes nothing and asks nobody.
use super::{abi, Bin, Block, ConvOp, FunctionBuilder, IntCC, MemKind, Rules, Type, Value};
use crate::aot_abi;

/// The first byte of a character that can be half of another one, which the runtime puts together.
const HALVES: i64 = 0xf4;

/// The payload of the character that the cursor in the word at `iterator`, with the scratch words at `places`, is
/// before, and the position behind it. `mode` is how the text counts its units. Control goes to `end` behind the last
/// one, and to `miss` when the runtime has to step. Nothing has changed anywhere.
pub(super) fn character(
    b: &mut FunctionBuilder<'_>, [iterator, places]: [Value; 2], mode: Value, end: Block, miss: Block,
) -> (Value, Value) {
    let place = |n: u32| (n * abi::WORD_BYTES + abi::BITS_OFFSET) as i32;
    let tag = b.load(MemKind::I32, iterator, abi::TAG_OFFSET as i32);
    let short = b.iconst(Type::I32, i64::from(abi::SHORT));
    let short = b.icmp(IntCC::Eq, tag, short);
    let own = b.iconst(Type::I64, i64::from(abi::BITS_OFFSET));
    let own = b.binary(Bin::Iadd, iterator, own);
    let data = b.load(MemKind::I64, places, place(1));
    let data = b.select(short, own, data);
    let (at, len) = (b.load(MemKind::I64, places, place(0)), b.load(MemKind::I64, places, place(2)));
    let more = b.icmp(IntCC::Ult, at, len);
    b.guard(more, end);
    let from = b.binary(Bin::Iadd, data, at);
    let first = b.load(MemKind::I64U8, from, 0);

    let [wide, done] = std::array::from_fn(|_| b.create_block());
    let (bytes, width) = (b.append_block_param(done, Type::I64), b.append_block_param(done, Type::I64));
    let number = |b: &mut FunctionBuilder<'_>, n: i64| b.iconst(Type::I64, n);
    let (one, bytewise, limit) = (number(b, 1), number(b, i64::from(aot_abi::BYTES)), number(b, 0x80));
    let single = b.icmp(IntCC::Ult, first, limit);
    let bytewise = b.icmp(IntCC::Eq, mode, bytewise);
    let single = b.binary(Bin::Bor, single, bytewise);
    b.brif(single, done, &[first, one], wide, &[]);

    b.switch_to_block(wide);
    let (four, halves) = (number(b, 4), number(b, HALVES));
    let left = b.binary(Bin::Isub, len, at);
    let whole = b.icmp(IntCC::Uge, left, four);
    let apart = b.icmp(IntCC::Ult, first, halves);
    let readable = b.binary(Bin::Band, whole, apart);
    b.guard(readable, miss);
    let mut size = number(b, 2);
    for least in [0xe0, 0xf0] {
        let least = number(b, least);
        let wider = b.icmp(IntCC::Uge, first, least);
        let wider = b.convert(ConvOp::Uext, Type::I64, wider);
        size = b.binary(Bin::Iadd, size, wider);
    }
    let all = b.load(MemKind::I64U32, from, 0);
    let three = number(b, 3);
    let bits = b.binary(Bin::Ishl, size, three);
    let above = b.binary(Bin::Ishl, one, bits);
    let mask = b.binary(Bin::Isub, above, one);
    let own = b.binary(Bin::Band, all, mask);
    b.jump(done, &[own, size]);

    b.switch_to_block(done);
    let next = b.binary(Bin::Iadd, at, width);
    let (four, top) = (number(b, 4), number(b, 56));
    let kind = b.binary(Bin::Ishl, mode, four);
    let header = b.binary(Bin::Bor, kind, width);
    let header = b.binary(Bin::Ishl, header, top);
    (b.binary(Bin::Bor, bytes, header), next)
}

/// The aux of an iterator register with a cursor over the characters of a text in the unit mode of the rules.
pub(super) fn marker(rules: Rules) -> u32 { abi::FRAME_CHARACTERS + (rules.units() << 24) }

const _: () = assert!((abi::TEXT - abi::SHORT).is_power_of_two());

/// Whether `tag` is that of a text.
pub(super) fn is_text(b: &mut FunctionBuilder<'_>, tag: Value) -> Value {
    let (short, one, none) = (b.iconst(Type::I32, i64::from(abi::SHORT)), b.iconst(Type::I32, !i64::from(abi::TEXT - abi::SHORT)), b.iconst(Type::I32, 0));
    let above = b.binary(Bin::Isub, tag, short);
    let other = b.binary(Bin::Band, above, one);
    b.icmp(IntCC::Eq, other, none)
}

/// Put the character in the empty place `to`, and the cursor behind it.
pub(super) fn store(b: &mut FunctionBuilder<'_>, (bits, next): (Value, Value), mode: Value, to: Value, places: Value) {
    let tag = b.iconst(Type::I32, i64::from(abi::SHORT));
    b.store(MemKind::I32, to, tag, abi::TAG_OFFSET as i32);
    let aux = b.convert(ConvOp::Wrap, Type::I32, mode);
    b.store(MemKind::I32, to, aux, abi::AUX_OFFSET as i32);
    b.store(MemKind::I64, to, bits, abi::BITS_OFFSET as i32);
    b.store(MemKind::I64, places, next, abi::BITS_OFFSET as i32);
}
