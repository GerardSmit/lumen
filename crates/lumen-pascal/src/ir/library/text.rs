//! Text functions of the library.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Builder, Compare, Const, Narrow, Op, Operand};

use crate::ir::emit::*;

pub(super) fn copy_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (one, zero) = (int(o, 1), int(o, 0));
    let from = o.reg();
    o.library(from, Intrinsic::Max, [1, one]);
    let count = o.reg();
    o.library(count, Intrinsic::Max, [2, zero]);
    let range = o.regs(3);
    o.emit(Op::Binary { dst: range, op: Arith::Sub, lhs: from, rhs: Operand::Reg(one), in_place: false });
    o.emit(Op::Binary { dst: range + 1, op: Arith::Add, lhs: range, rhs: Operand::Reg(count), in_place: false });
    o.constant(range + 2, Const::Nil);
    o.emit(Op::GetSlice { dst: 0, on: 0, range: [range, range + 1, range + 2] });
    Ok(())
}
pub(super) fn left_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let count = o.reg();
    o.library(count, Intrinsic::Max, [1, zero]);
    let range = range(o, None, Some(count));
    o.emit(Op::GetSlice { dst: 0, on: 0, range: [range, range + 1, range + 2] });
    Ok(())
}
pub(super) fn right_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: 0 });
    let start = o.reg();
    o.emit(Op::Binary { dst: start, op: Arith::Sub, lhs: len, rhs: Operand::Reg(1), in_place: false });
    o.library(start, Intrinsic::Max, [start, zero]);
    let range = range(o, Some(start), None);
    o.emit(Op::GetSlice { dst: 0, on: 0, range: [range, range + 1, range + 2] });
    Ok(())
}
pub(super) fn pos(o: &mut Builder, _end: usize) -> Result<(), String> {
    let found = o.reg();
    o.library(found, Intrinsic::TextFind, [1, 0]);
    let one = int(o, 1);
    o.emit(Op::Binary { dst: found, op: Arith::Add, lhs: found, rhs: Operand::Reg(one), in_place: false });
    let present = nonempty(o, 0);
    let present = as_int(o, present);
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: found, rhs: Operand::Reg(present), in_place: false });
    Ok(())
}
pub(super) fn pos_ex(o: &mut Builder, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let offset = or_default(o, 2, one);
    let from = o.reg();
    o.library(from, Intrinsic::Max, [offset, one]);
    o.emit(Op::Binary { dst: from, op: Arith::Sub, lhs: from, rhs: Operand::Reg(one), in_place: false });
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: 1 });
    o.library(from, Intrinsic::Min, [from, len]);
    let found = o.reg();
    o.library(found, Intrinsic::TextFind, [1, 0, from]);
    o.emit(Op::Binary { dst: found, op: Arith::Add, lhs: found, rhs: Operand::Reg(one), in_place: false });
    let present = nonempty(o, 0);
    let present = as_int(o, present);
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: found, rhs: Operand::Reg(present), in_place: false });
    Ok(())
}
pub(super) fn repeat_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let count = o.reg();
    o.library(count, Intrinsic::Max, [1, zero]);
    o.library(0, Intrinsic::TextRepeat, [0, count]);
    Ok(())
}
pub(super) fn pad_zero(o: &mut Builder, _end: usize) -> Result<(), String> {
    let fill = o.reg();
    o.constant(fill, Const::text("0"));
    o.library(0, Intrinsic::TextPadStart, [0, 1, fill]);
    Ok(())
}
pub(super) fn quoted_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let quoted = quote(o, 0);
    o.copy(0, quoted);
    Ok(())
}
pub(super) fn upper_pair(o: &mut Builder) -> usize {
    let pair = o.regs(2);
    o.library(pair, Intrinsic::TextUpper, [0]);
    o.library(pair + 1, Intrinsic::TextUpper, [1]);
    pair
}
pub(super) fn compare_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let pair = upper_pair(o);
    o.library(0, Intrinsic::TextDifference, [pair, pair + 1]);
    Ok(())
}

pub(super) fn same_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let pair = upper_pair(o);
    o.emit(Op::Compare { dst: 0, op: Compare::Eq, lhs: pair, rhs: pair + 1 });
    Ok(())
}
pub(super) fn affix(o: &mut Builder, id: Intrinsic, sub: usize, whole: usize) {
    let (a, b) = (o.reg(), o.reg());
    o.library(a, Intrinsic::TextUpper, [whole]);
    o.library(b, Intrinsic::TextUpper, [sub]);
    let hit = o.reg();
    o.library(hit, id, [a, b]);
    let present = nonempty(o, sub);
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: hit, rhs: Operand::Reg(present), in_place: false });
}

pub(super) fn starts_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextStartsWith, 0, 1);
    Ok(())
}

pub(super) fn ends_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextEndsWith, 0, 1);
    Ok(())
}

pub(super) fn contains_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextContains, 1, 0);
    Ok(())
}
pub(super) fn string_replace(o: &mut Builder, end: usize) -> Result<(), String> {
    let (zero, one) = (int(o, 0), int(o, 1));
    let all = o.reg();
    o.emit(Op::Contains { dst: all, item: zero, on: 3 });
    let all = as_int(o, all);
    let two = int(o, 2);
    let limit = o.reg();
    o.emit(Op::Binary { dst: limit, op: Arith::Mul, lhs: all, rhs: Operand::Reg(two), in_place: false });
    o.emit(Op::Binary { dst: limit, op: Arith::Sub, lhs: one, rhs: Operand::Reg(limit), in_place: false });
    let replaced = o.reg();
    o.library(replaced, Intrinsic::TextReplace, [0, 1, 2, limit]);
    let pair = o.regs(2);
    o.copy(pair, 0);
    o.copy(pair + 1, replaced);
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
    let present = nonempty(o, 1);
    let present = as_int(o, present);
    let ignoring = o.reg();
    o.emit(Op::Contains { dst: ignoring, item: one, on: 3 });
    o.emit(Op::GetIndex { dst: 0, on: list, key: present });
    o.emit(Op::Truth { dst: ignoring, src: ignoring, negate: true });
    let message = o.reg();
    o.constant(message, Const::text("StringReplace with rfIgnoreCase is not available in a standalone program"));
    require(o, ignoring, message, end);
    Ok(())
}
pub(super) fn delete(o: &mut Builder, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let (key, container) = reference(o, 0);
    let s = o.reg();
    o.emit(Op::GetIndex { dst: s, on: container, key });
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: s });
    let (from_ok, within, count_ok) = (o.reg(), o.reg(), o.reg());
    o.emit(Op::Compare { dst: from_ok, op: Compare::Ge, lhs: 1, rhs: one });
    o.emit(Op::Compare { dst: within, op: Compare::Le, lhs: 1, rhs: len });
    o.emit(Op::Compare { dst: count_ok, op: Compare::Ge, lhs: 2, rhs: one });
    o.emit(Op::Binary { dst: from_ok, op: Arith::And, lhs: from_ok, rhs: Operand::Reg(within), in_place: false });
    o.emit(Op::Binary { dst: from_ok, op: Arith::And, lhs: from_ok, rhs: Operand::Reg(count_ok), in_place: false });
    let valid = o.reg();
    o.emit(Op::Convert { dst: valid, src: from_ok, to: abi::INT, narrow: Narrow::Wrap });
    let start = o.reg();
    o.emit(Op::Binary { dst: start, op: Arith::Sub, lhs: 1, rhs: Operand::Reg(one), in_place: false });
    o.emit(Op::Binary { dst: start, op: Arith::Sub, lhs: start, rhs: Operand::Reg(len), in_place: false });
    o.emit(Op::Binary { dst: start, op: Arith::Mul, lhs: start, rhs: Operand::Reg(valid), in_place: false });
    o.emit(Op::Binary { dst: start, op: Arith::Add, lhs: len, rhs: Operand::Reg(start), in_place: false });
    let count = o.reg();
    o.emit(Op::Binary { dst: count, op: Arith::Mul, lhs: 2, rhs: Operand::Reg(valid), in_place: false });
    o.emit(Op::Binary { dst: count, op: Arith::Add, lhs: start, rhs: Operand::Reg(count), in_place: false });
    let parts = o.regs(2);
    let head = range(o, None, Some(start));
    o.emit(Op::GetSlice { dst: parts, on: s, range: [head, head + 1, head + 2] });
    let tail = range(o, Some(count), None);
    o.emit(Op::GetSlice { dst: parts + 1, on: s, range: [tail, tail + 1, tail + 2] });
    let joined = o.reg();
    o.emit(Op::Concat { dst: joined, parts: vec![parts, parts + 1] });
    o.emit(Op::SetIndex { on: container, key, src: joined });
    Ok(())
}

pub(super) fn insert(o: &mut Builder, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let (key, container) = reference(o, 1);
    let s = o.reg();
    o.emit(Op::GetIndex { dst: s, on: container, key });
    let limit = o.reg();
    o.emit(Op::Length { dst: limit, src: s });
    o.emit(Op::Binary { dst: limit, op: Arith::Add, lhs: limit, rhs: Operand::Reg(one), in_place: false });
    let at = o.reg();
    o.library(at, Intrinsic::Max, [2, one]);
    o.library(at, Intrinsic::Min, [at, limit]);
    o.emit(Op::Binary { dst: at, op: Arith::Sub, lhs: at, rhs: Operand::Reg(one), in_place: false });
    let parts = o.regs(3);
    let head = range(o, None, Some(at));
    o.emit(Op::GetSlice { dst: parts, on: s, range: [head, head + 1, head + 2] });
    o.copy(parts + 1, 0);
    let tail = range(o, Some(at), None);
    o.emit(Op::GetSlice { dst: parts + 2, on: s, range: [tail, tail + 1, tail + 2] });
    let joined = o.reg();
    o.emit(Op::Concat { dst: joined, parts: vec![parts, parts + 1, parts + 2] });
    o.emit(Op::SetIndex { on: container, key, src: joined });
    Ok(())
}
