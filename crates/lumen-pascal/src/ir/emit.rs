//! Operations that the library functions and the program's code write the same way.

use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::ir::{Arith, Builder, Compare, Const, Label, Narrow, Op, Reg};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::run;

use super::{CLASS, USER_BASE};
use crate::extops::Conv;

pub(super) fn int(o: &mut Builder, n: i64) -> Reg {
    let r = o.reg();
    o.constant(r, Const::Int(n));
    r
}

pub(super) fn global(o: &mut Builder, name: &str) -> Reg {
    let r = o.reg();
    named(o, r, name);
    r
}

/// `dst` gets what the program calls `name`: one of its own functions or tables, or something
/// of the library. A name nothing defines gives NIL.
pub(super) fn named(o: &mut Builder, dst: Reg, name: &str) {
    o.emit(Op::GetGlobal { dst, name: Const::text(name), optional: true });
}

/// A new list of start, end and step; `None` selects the default of each.
pub(super) fn range(o: &mut Builder, start: Option<Reg>, stop: Option<Reg>) -> Reg {
    let first = o.regs(3);
    for (k, bound) in [start, stop, None].into_iter().enumerate() {
        match bound {
            Some(r) => o.copy(first + k, r),
            None => o.constant(first + k, Const::Nil),
        }
    }
    first
}

pub(super) fn nonempty(o: &mut Builder, text: Reg) -> Reg {
    let zero = int(o, 0);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: text });
    let flag = o.reg();
    o.compare(flag, Compare::Gt, len, zero);
    flag
}

pub(super) fn as_int(o: &mut Builder, flag: Reg) -> Reg {
    let n = o.reg();
    o.convert(n, flag, abi::INT, Narrow::Wrap);
    n
}

/// `value`, or `default` when `value` is NIL.
pub(super) fn or_default(o: &mut Builder, value: Reg, default: Reg) -> Reg {
    let (out, given) = (o.reg(), o.label());
    o.copy(out, value);
    o.branch_nil(out, false, given);
    o.copy(out, default);
    o.bind(given);
    out
}

/// `first` when `at` is 0, else `second`.
pub(super) fn select(o: &mut Builder, at: Reg, first: Reg, second: Reg) -> Reg {
    let (out, zero, chosen) = (o.reg(), int(o, 0), o.label());
    o.copy(out, first);
    o.emit(Op::BranchCompare { op: Compare::Eq, lhs: at, rhs: zero, when: true, to: chosen });
    o.copy(out, second);
    o.bind(chosen);
    out
}

/// `a = b op c`, where a NULL operand makes the result NULL.
pub(super) fn null_arith(o: &mut Builder, a: Reg, b: Reg, c: Reg, op: Arith) {
    let null = o.reg();
    let (missing, end) = (o.label(), o.label());
    o.constant(null, Const::Null);
    for operand in [b, c] {
        o.emit(Op::BranchCompare { op: Compare::Same, lhs: operand, rhs: null, when: true, to: missing });
    }
    o.binary(a, op, b, c);
    o.jump(end);
    o.bind(missing);
    o.copy(a, null);
    o.bind(end);
}

/// Continues at `end` when `ok` holds, else raises a Pascal error of `kind` with `message`.
pub(super) fn require_kind(o: &mut Builder, ok: Reg, kind: u8, message: Reg, end: Label) {
    o.branch(ok, true, end);
    let kind = int(o, i64::from(kind));
    raise_kind(o, kind, message);
}

pub(super) fn require(o: &mut Builder, ok: Reg, message: Reg, end: Label) {
    require_kind(o, ok, crate::ops::exc::CUSTOM_ERROR, message, end);
}

/// Raises the exception `kind` (a number) with `message`.
pub(super) fn raise_kind(o: &mut Builder, kind: Reg, message: Reg) {
    let pair = o.regs(2);
    named(o, pair, CLASS);
    o.copy(pair + 1, message);
    o.emit(Op::Construct { dst: pair, class: pair, args: vec![pair + 1] });
    let base = int(o, USER_BASE);
    let code = o.reg();
    o.binary(code, Arith::Add, kind, base);
    o.set_field(pair, "code", code);
    o.set_field(pair, "message", message);
    o.emit(Op::Throw { value: pair, keeps_frames: false });
}

/// `text` in single quotes, with each quote doubled.
pub(super) fn quote(o: &mut Builder, source: Reg) -> Reg {
    let (single, double) = (o.reg(), o.reg());
    o.constant(single, Const::text("'"));
    o.constant(double, Const::text("''"));
    let escaped = o.reg();
    o.library(escaped, lumen_vm::ir::Intrinsic::TextReplace, [source, single, double]);
    let parts = o.regs(3);
    o.copy(parts, single);
    o.copy(parts + 1, escaped);
    o.copy(parts + 2, single);
    let joined = o.reg();
    o.emit(Op::Concat { dst: joined, parts: vec![parts, parts + 1, parts + 2] });
    joined
}

pub(super) fn field(o: &mut Builder, object: Reg, name: &str) -> Reg {
    let key = o.reg();
    o.constant(key, Const::text(name));
    let value = o.reg();
    o.emit(Op::GetIndex { dst: value, on: object, key });
    value
}

pub(super) fn set_field(o: &mut Builder, object: Reg, name: &str, value: Reg) {
    let key = o.reg();
    o.constant(key, Const::text(name));
    o.emit(Op::SetIndex { on: object, key, src: value });
}

/// An empty list, or one holding NIL.
pub(super) fn scratch(o: &mut Builder, filled: bool) -> Reg {
    let list = o.reg();
    if filled {
        let item = o.reg();
        o.constant(item, Const::Nil);
        o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![item] });
    } else {
        o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![] });
    }
    list
}

/// `a` gets `b` cut to `mask` bits, sign-extended from bit `sign` when given.
pub(super) fn narrow(o: &mut Builder, a: Reg, b: Reg, mask: i64, sign: Option<i64>) {
    let t = o.reg();
    o.convert(t, b, abi::INT, Narrow::Wrap);
    let m = int(o, mask);
    match sign {
        None => o.binary(a, Arith::And, t, m),
        Some(bit) => {
            let h = int(o, bit);
            o.binary(t, Arith::And, t, m);
            o.binary(t, Arith::Xor, t, h);
            o.binary(a, Arith::Sub, t, h);
        }
    }
}

/// `a` gets `b` converted as `conv` says.
pub(super) fn convert_to(o: &mut Builder, a: Reg, b: Reg, conv: Conv) {
    match conv {
        Conv::U8 => narrow(o, a, b, 0xff, None),
        Conv::I8 => narrow(o, a, b, 0xff, Some(0x80)),
        Conv::U16 => narrow(o, a, b, 0xffff, None),
        Conv::I16 => narrow(o, a, b, 0xffff, Some(0x8000)),
        Conv::U32 => narrow(o, a, b, 0xffff_ffff, None),
        Conv::I32 => narrow(o, a, b, 0xffff_ffff, Some(0x8000_0000)),
        Conv::I64 | Conv::Ord | Conv::OrdBool => o.convert(a, b, abi::INT, Narrow::Wrap),
        Conv::F64 => o.convert(a, b, abi::NUM, Narrow::Wrap),
        Conv::F32 => {
            let t = o.reg();
            o.convert(t, b, abi::FLOAT32, Narrow::Wrap);
            o.convert(a, t, abi::NUM, Narrow::Wrap);
        }
        Conv::Currency => {
            let t = o.reg();
            o.convert(t, b, abi::NUM, Narrow::Wrap);
            let scale = o.reg();
            o.constant(scale, Const::Num(10000.0));
            o.binary(t, Arith::Mul, t, scale);
            o.library(t, lumen_vm::ir::Intrinsic::RoundAway, [t]);
            o.binary(a, Arith::Div, t, scale);
        }
        Conv::Bool => o.convert(a, b, abi::BOOL, Narrow::Wrap),
        Conv::Char => o.library(a, lumen_vm::ir::Intrinsic::TextFromUnits, [b]),
        Conv::CharOf => o.copy(a, b),
        Conv::Str => o.emit(Op::Format { dst: a, src: b, quoted: false, spec: None }),
        Conv::OrdChar => {
            let zero = int(o, 0);
            o.library(a, lumen_vm::ir::Intrinsic::TextUnitAt, [b, zero]);
        }
    }
}

/// The key and the container of the reference (or cell) in `r`.
pub(super) fn reference(o: &mut Builder, r: Reg) -> (Reg, Reg) {
    let (zero, one) = (int(o, 0), int(o, 1));
    let (key, container) = (o.reg(), o.reg());
    o.emit(Op::GetIndex { dst: key, on: r, key: zero });
    o.emit(Op::GetIndex { dst: container, on: r, key: one });
    (key, container)
}

/// `dst` gets what the reference or cell `r` refers to.
pub(super) fn deref(o: &mut Builder, dst: Reg, r: Reg) {
    let (key, container) = reference(o, r);
    o.emit(Op::GetIndex { dst, on: container, key });
}

/// What the reference or cell `r` refers to becomes `value`.
pub(super) fn assign_ref(o: &mut Builder, r: Reg, value: Reg) {
    let (key, container) = reference(o, r);
    o.emit(Op::SetIndex { on: container, key, src: value });
}

/// A cell holding `src`: the pair of key 0 and a one-element list that holds the value.
pub(super) fn new_cell(o: &mut Builder, dst: Reg, src: Reg) {
    let holder = o.reg();
    o.emit(Op::New { dst: holder, kind: abi::LIST, items: vec![src] });
    let zero = int(o, 0);
    o.emit(Op::New { dst, kind: abi::LIST, items: vec![zero, holder] });
}

/// A reference to element `index` of `container`, or to field `key` of the record: `[key, container]`.
pub(super) fn make_ref(o: &mut Builder, dst: Reg, key: Reg, container: Reg) {
    let pair = o.regs(2);
    o.copy(pair, key);
    o.copy(pair + 1, container);
    o.emit(Op::New { dst, kind: abi::LIST, items: vec![pair, pair + 1] });
}

/// A global table from constant keys to constant values.
#[cfg(feature = "aot-dynamic")]
pub(super) fn table(o: &mut Builder, name: &str, pairs: Vec<(Const, Const)>) {
    let mark = o.mark();
    let count = pairs.len();
    let first = o.regs(count * 2);
    for (k, (key, value)) in pairs.into_iter().enumerate() {
        o.constant(first + 2 * k, key);
        o.constant(first + 2 * k + 1, value);
    }
    let map = o.reg();
    o.emit(Op::New { dst: map, kind: abi::MAP, items: run(first, 2 * count) });
    o.set_global(name, map);
    o.release(mark);
}

