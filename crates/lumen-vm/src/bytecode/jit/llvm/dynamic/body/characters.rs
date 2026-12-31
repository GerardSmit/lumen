//! A step over the characters of a text whose cursor lies in the frame, see [`abi::FRAME_CHARACTERS`]. A character
//! takes one to four bytes and fits in a word, so a step makes nothing and asks nobody.
use super::{abi, Bin, Block, ConvOp, FunctionBuilder, IntCC, MemKind, Rules, Type, Value};
use lumen_codegen::{Holds, MemFlags};
use crate::aot_abi;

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
    let (at, len) = (b.load(MemKind::I64, places, place(0)), b.load(MemKind::I64, places, place(2)));
    let more = b.icmp(IntCC::Ult, at, len);
    b.guard(more, end);
    let [inline, long, known, wide, load, masked, done] = std::array::from_fn(|_| b.create_block());
    // The first byte, and for a text in its word also those behind it.
    let (first, own) = (b.append_block_param(known, Type::I64), b.append_block_param(known, Type::I64));
    let from = b.append_block_param(known, Type::I64);
    let all = b.append_block_param(masked, Type::I64);
    let (bytes, width) = (b.append_block_param(done, Type::I64), b.append_block_param(done, Type::I64));
    let number = |b: &mut FunctionBuilder<'_>, n: i64| b.iconst(Type::I64, n);
    let zero = number(b, 0);
    b.brif(short, inline, &[], long, &[]);
    b.switch_to_block(inline);
    let word = b.load(MemKind::I64, iterator, abi::BITS_OFFSET as i32);
    let (three, byte) = (number(b, 3), number(b, 0xff));
    let skip = b.binary(Bin::Ishl, at, three);
    let word = b.binary(Bin::Ushr, word, skip);
    let first_own = b.binary(Bin::Band, word, byte);
    b.jump(known, &[first_own, word, zero]);
    b.switch_to_block(long);
    let data = b.load(MemKind::I64, places, place(1));
    let there = b.binary(Bin::Iadd, data, at);
    let first_there = b.load(MemKind::I64U8, there, 0);
    b.jump(known, &[first_there, zero, there]);

    b.switch_to_block(known);
    let (one, bytewise, limit) = (number(b, 1), number(b, i64::from(aot_abi::BYTES)), number(b, 0x80));
    let single = b.icmp(IntCC::Ult, first, limit);
    let bytewise = b.icmp(IntCC::Eq, mode, bytewise);
    let single = b.binary(Bin::Bor, single, bytewise);
    b.brif(single, done, &[first, one], wide, &[]);

    b.switch_to_block(wide);
    // A character that can be half of another one the runtime puts together.
    let (four, halves) = (number(b, 4), number(b, i64::from(lumen_common::smuggle::LEAD)));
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
    b.brif(short, masked, &[own], load, &[]);
    b.switch_to_block(load);
    let four_bytes = b.load_with(MemKind::I64U32, from, 0, MemFlags::DEFAULT.holds(Holds::Bytes));
    b.jump(masked, &[four_bytes]);
    b.switch_to_block(masked);
    let three = number(b, 3);
    let bits = b.binary(Bin::Ishl, size, three);
    let above = b.binary(Bin::Ishl, one, bits);
    let mask = b.binary(Bin::Isub, above, one);
    let kept = b.binary(Bin::Band, all, mask);
    b.jump(done, &[kept, size]);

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
