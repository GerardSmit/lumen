//! Conversions between text and numbers, and the formatting of values.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Builder, Compare, Const, Narrow, Op, Operand};

use crate::ir::emit::*;
use crate::ir::VARTYPES;

pub(super) fn format_text(o: &mut Builder, end: usize) -> Result<(), String> {
    let values = o.reg();
    o.library(values, Intrinsic::ToTuple, [1]);
    let formatted = o.reg();
    o.library(formatted, Intrinsic::TextFormatDirectives, [0, values]);
    let one = int(o, 1);
    let message = o.reg();
    o.library(message, Intrinsic::TextFormatDirectives, [0, values, one]);
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let ok = o.reg();
    o.emit(Op::Compare { dst: ok, op: Compare::Same, lhs: formatted, rhs: nil });
    o.emit(Op::Truth { dst: ok, src: ok, negate: true });
    o.copy(0, formatted);
    require(o, ok, message, end);
    Ok(())
}

pub(super) fn format_float(o: &mut Builder, _end: usize) -> Result<(), String> {
    let kind = int(o, 1 << 13);
    o.library(0, Intrinsic::NumberFormatPicture, [1, 0, kind]);
    Ok(())
}
pub(super) fn bool_parse(o: &mut Builder) -> (usize, usize) {
    let trimmed = o.reg();
    o.library(trimmed, Intrinsic::TextTrim, [0]);
    let lower = o.reg();
    o.library(lower, Intrinsic::TextLower, [trimmed]);
    let (yes, no) = (o.reg(), o.reg());
    let literal = o.reg();
    o.constant(literal, Const::text("true"));
    o.emit(Op::Compare { dst: yes, op: Compare::Eq, lhs: lower, rhs: literal });
    o.constant(literal, Const::text("false"));
    o.emit(Op::Compare { dst: no, op: Compare::Eq, lhs: lower, rhs: literal });
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let number = o.reg();
    o.library(number, Intrinsic::ParseNumber, [trimmed, nil]);
    let numeric = o.reg();
    o.emit(Op::Compare { dst: numeric, op: Compare::Same, lhs: number, rhs: nil });
    o.emit(Op::Truth { dst: numeric, src: numeric, negate: true });
    let zero = int(o, 0);
    let known = or_default(o, number, zero);
    let nonzero = o.reg();
    o.emit(Op::Compare { dst: nonzero, op: Compare::Ne, lhs: known, rhs: zero });
    let value = o.reg();
    o.emit(Op::Binary { dst: value, op: Arith::Or, lhs: yes, rhs: Operand::Reg(nonzero), in_place: false });
    let matched = o.reg();
    o.emit(Op::Binary { dst: matched, op: Arith::Or, lhs: yes, rhs: Operand::Reg(no), in_place: false });
    o.emit(Op::Binary { dst: matched, op: Arith::Or, lhs: matched, rhs: Operand::Reg(numeric), in_place: false });
    (value, matched)
}

pub(super) fn str_to_bool(o: &mut Builder, end: usize) -> Result<(), String> {
    let original = o.reg();
    o.copy(original, 0);
    let (value, matched) = bool_parse(o);
    let parts = o.regs(2);
    let quoted = quote(o, original);
    o.copy(parts, quoted);
    o.constant(parts + 1, Const::text(" is not a valid boolean value"));
    let message = o.reg();
    o.emit(Op::Concat { dst: message, parts: vec![parts, parts + 1] });
    o.copy(0, value);
    require(o, matched, message, end);
    Ok(())
}

pub(super) fn str_to_bool_def(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (value, matched) = bool_parse(o);
    let pair = o.regs(2);
    o.copy(pair, 1);
    o.copy(pair + 1, value);
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
    let at = as_int(o, matched);
    o.emit(Op::GetIndex { dst: 0, on: list, key: at });
    Ok(())
}
pub(super) fn parse_integer_or(o: &mut Builder, _end: usize) -> Result<(), String> {
    let args = o.regs(4);
    o.copy(args, 0);
    o.constant(args + 1, Const::Nil);
    o.constant(args + 2, Const::Nil);
    o.copy(args + 3, 1);
    o.library(0, Intrinsic::ParseInteger, [args, args + 1, args + 2, args + 3]);
    Ok(())
}

pub(super) fn str_to_unsigned_def(o: &mut Builder, _end: usize) -> Result<(), String> {
    let args = o.regs(4);
    o.copy(args, 0);
    for k in 1..4 {
        o.constant(args + k, Const::Nil);
    }
    let value = o.reg();
    o.library(value, Intrinsic::ParseInteger, [args, args + 1, args + 2, args + 3]);
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let ok = o.reg();
    o.emit(Op::Compare { dst: ok, op: Compare::Same, lhs: value, rhs: nil });
    o.emit(Op::Truth { dst: ok, src: ok, negate: true });
    let zero = int(o, 0);
    let known = or_default(o, value, zero);
    let positive = o.reg();
    o.emit(Op::Compare { dst: positive, op: Compare::Ge, lhs: known, rhs: zero });
    o.emit(Op::Binary { dst: ok, op: Arith::And, lhs: ok, rhs: Operand::Reg(positive), in_place: false });
    let at = as_int(o, ok);
    let chosen = select(o, at, 1, known);
    o.copy(0, chosen);
    Ok(())
}

pub(super) fn int_to_hex(o: &mut Builder, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let lowest = int(o, i64::from(i32::MIN));
    let (below, fits) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: below, op: Compare::Lt, lhs: 0, rhs: zero });
    o.emit(Op::Compare { dst: fits, op: Compare::Ge, lhs: 0, rhs: lowest });
    o.emit(Op::Binary { dst: below, op: Arith::And, lhs: below, rhs: Operand::Reg(fits), in_place: false });
    let wraps = as_int(o, below);
    let span = int(o, 1 << 32);
    o.emit(Op::Binary { dst: wraps, op: Arith::Mul, lhs: wraps, rhs: Operand::Reg(span), in_place: false });
    let adjusted = o.reg();
    o.emit(Op::Binary { dst: adjusted, op: Arith::Add, lhs: 0, rhs: Operand::Reg(wraps), in_place: false });
    let negative = o.reg();
    o.emit(Op::Compare { dst: negative, op: Compare::Lt, lhs: adjusted, rhs: zero });
    let wide = as_int(o, negative);
    let one = int(o, 1);
    let narrow = o.reg();
    o.emit(Op::Binary { dst: narrow, op: Arith::Sub, lhs: one, rhs: Operand::Reg(wide), in_place: false });
    let (four, mask, sixteen) = (int(o, 4), int(o, 15), int(o, 16));
    let high = o.reg();
    o.emit(Op::Binary { dst: high, op: Arith::UShr, lhs: adjusted, rhs: Operand::Reg(four), in_place: false });
    let low = o.reg();
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: adjusted, rhs: Operand::Reg(mask), in_place: false });
    let parts = o.regs(3);
    o.library(parts, Intrinsic::NumberToRadix, [adjusted, sixteen]);
    o.library(parts, Intrinsic::TextRepeat, [parts, narrow]);
    o.library(parts + 1, Intrinsic::NumberToRadix, [high, sixteen]);
    o.library(parts + 1, Intrinsic::TextRepeat, [parts + 1, wide]);
    o.library(parts + 2, Intrinsic::NumberToRadix, [low, sixteen]);
    o.library(parts + 2, Intrinsic::TextRepeat, [parts + 2, wide]);
    let joined = o.reg();
    o.emit(Op::Concat { dst: joined, parts: vec![parts, parts + 1, parts + 2] });
    o.library(joined, Intrinsic::TextUpper, [joined]);
    let fill = o.reg();
    o.constant(fill, Const::text("0"));
    o.library(0, Intrinsic::TextPadStart, [joined, 1, fill]);
    Ok(())
}
pub(super) fn uint_to_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (zero, one, five, ten) = (int(o, 0), int(o, 1), int(o, 5), int(o, 10));
    let negative = o.reg();
    o.emit(Op::Compare { dst: negative, op: Compare::Lt, lhs: 0, rhs: zero });
    let wide = as_int(o, negative);
    let narrow = o.reg();
    o.emit(Op::Binary { dst: narrow, op: Arith::Sub, lhs: one, rhs: Operand::Reg(wide), in_place: false });
    let half = o.reg();
    o.emit(Op::Binary { dst: half, op: Arith::UShr, lhs: 0, rhs: Operand::Reg(one), in_place: false });
    let quotient = o.reg();
    o.emit(Op::Binary { dst: quotient, op: Arith::IDiv, lhs: half, rhs: Operand::Reg(five), in_place: false });
    let product = o.reg();
    o.emit(Op::Binary { dst: product, op: Arith::Mul, lhs: quotient, rhs: Operand::Reg(ten), in_place: false });
    let rest = o.reg();
    o.emit(Op::Binary { dst: rest, op: Arith::Sub, lhs: 0, rhs: Operand::Reg(product), in_place: false });
    let digits = o.regs(2);
    o.emit(Op::Format { dst: digits, src: quotient, quoted: false, spec: None });
    o.emit(Op::Format { dst: digits + 1, src: rest, quoted: false, spec: None });
    let big = o.reg();
    o.emit(Op::Concat { dst: big, parts: vec![digits, digits + 1] });
    let results = o.regs(2);
    o.library(results, Intrinsic::TextRepeat, [big, wide]);
    o.emit(Op::Format { dst: results + 1, src: 0, quoted: false, spec: None });
    o.library(results + 1, Intrinsic::TextRepeat, [results + 1, narrow]);
    o.emit(Op::Concat { dst: 0, parts: vec![results, results + 1] });
    Ok(())
}
pub(super) fn parse_checked(o: &mut Builder, end: usize, integer: bool, unsigned: bool) -> Result<(), String> {
    let original = o.reg();
    o.copy(original, 0);
    let value = o.reg();
    if integer {
        let args = o.regs(4);
        o.copy(args, 0);
        for k in 1..4 {
            o.constant(args + k, Const::Nil);
        }
        o.library(value, Intrinsic::ParseInteger, [args, args + 1, args + 2, args + 3]);
    } else {
        let nil = o.reg();
        o.constant(nil, Const::Nil);
        o.library(value, Intrinsic::ParseNumber, [0, nil]);
    }
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let ok = o.reg();
    o.emit(Op::Compare { dst: ok, op: Compare::Same, lhs: value, rhs: nil });
    o.emit(Op::Truth { dst: ok, src: ok, negate: true });
    let zero = int(o, 0);
    let known = or_default(o, value, zero);
    if unsigned {
        let positive = o.reg();
        o.emit(Op::Compare { dst: positive, op: Compare::Ge, lhs: known, rhs: zero });
        o.emit(Op::Binary { dst: ok, op: Arith::And, lhs: ok, rhs: Operand::Reg(positive), in_place: false });
    }
    o.copy(0, known);
    let parts = o.regs(3);
    o.constant(parts, Const::text("'"));
    o.copy(parts + 1, original);
    o.constant(parts + 2, Const::text(if integer { "' is not a valid integer value" } else { "' is not a valid floating point value" }));
    let message = o.reg();
    o.emit(Op::Concat { dst: message, parts: vec![parts, parts + 1, parts + 2] });
    require(o, ok, message, end);
    Ok(())
}

pub(super) fn str_to_integer(o: &mut Builder, end: usize) -> Result<(), String> {
    parse_checked(o, end, true, false)
}

pub(super) fn str_to_unsigned(o: &mut Builder, end: usize) -> Result<(), String> {
    parse_checked(o, end, true, true)
}

pub(super) fn str_to_float(o: &mut Builder, end: usize) -> Result<(), String> {
    parse_checked(o, end, false, false)
}

pub(super) fn var_type(o: &mut Builder, _end: usize) -> Result<(), String> {
    let tag = o.reg();
    o.library(tag, Intrinsic::TypeCode, [0]);
    let table = global(o, VARTYPES);
    let other = int(o, 13);
    let code = o.reg();
    o.library(code, Intrinsic::MapGetOr, [table, tag, other]);
    let (integer, wide) = (int(o, i64::from(abi::INT)), int(o, 20));
    let (is_integer, low, high) = (o.reg(), o.reg(), o.reg());
    o.emit(Op::Compare { dst: is_integer, op: Compare::Eq, lhs: tag, rhs: integer });
    let (lowest, highest) = (int(o, i64::from(i32::MIN)), int(o, i64::from(i32::MAX)));
    o.emit(Op::Compare { dst: low, op: Compare::Lt, lhs: 0, rhs: lowest });
    o.emit(Op::Compare { dst: high, op: Compare::Gt, lhs: 0, rhs: highest });
    o.emit(Op::Binary { dst: low, op: Arith::Or, lhs: low, rhs: Operand::Reg(high), in_place: false });
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: low, rhs: Operand::Reg(is_integer), in_place: false });
    let at = as_int(o, low);
    let chosen = select(o, at, code, wide);
    o.copy(0, chosen);
    Ok(())
}
pub(super) fn bool_to_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let spellings = o.regs(4);
    for (k, spelling) in ["0", "-1", "False", "True"].into_iter().enumerate() {
        o.constant(spellings + k, Const::text(spelling));
    }
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![spellings, spellings + 1, spellings + 2, spellings + 3] });
    let (flag, named) = (o.reg(), o.reg());
    o.emit(Op::Truth { dst: flag, src: 0, negate: false });
    o.emit(Op::Convert { dst: flag, src: flag, to: abi::INT, narrow: Narrow::Wrap });
    o.emit(Op::Truth { dst: named, src: 1, negate: false });
    o.emit(Op::Convert { dst: named, src: named, to: abi::INT, narrow: Narrow::Wrap });
    let two = int(o, 2);
    o.emit(Op::Binary { dst: named, op: Arith::Mul, lhs: named, rhs: Operand::Reg(two), in_place: false });
    o.emit(Op::Binary { dst: flag, op: Arith::Add, lhs: flag, rhs: Operand::Reg(named), in_place: false });
    o.emit(Op::GetIndex { dst: 0, on: list, key: flag });
    Ok(())
}
