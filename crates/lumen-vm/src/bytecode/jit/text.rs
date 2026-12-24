//! Reads of strings ([`crate::string`]) in native code.

use crate::exec::native::{PTR, PTR_MEM};
use crate::string::{ASCII_HINT, CAP_OFFSET, CONS, CONS_FLAT_OFFSET, DATA_OFFSET, LEN_OFFSET, VIEW, VIEW_OFF_OFFSET, VIEW_ROOT_OFFSET};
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
    let cap = fb.load_with(MemKind::I32, text, CAP_OFFSET as i32, flags);
    let test = |fb: &mut FunctionBuilder<'_>, bits: u32, want: u32| {
        let bits = fb.iconst(Type::I32, i64::from(bits as i32));
        let got = fb.binary(BinaryOp::Band, cap, bits);
        let want = fb.iconst(Type::I32, i64::from(want as i32));
        fb.icmp(IntCC::Eq, got, want)
    };
    let kind = if PTR == Type::I64 { MemKind::I64U32 } else { MemKind::I32 };
    let len = fb.load_with(kind, text, LEN_OFFSET as i32, flags);
    fb.guard_in_bounds(at, len, past);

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
    let byte = fb.scaled_addr(from, at, 1);
    let unit = fb.load_with(MemKind::I32U8, byte, DATA_OFFSET as i32, flags);
    fb.convert(ConvOp::Uext, Type::I64, unit)
}
