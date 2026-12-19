//! String lists (`TStringList`), the element access of variant arrays, and the search of `%find`.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{run, Arith, Builder, Compare, Const, Op, Operand};

use super::call_library;
use crate::ir::emit::*;
use crate::ops::exc;

pub(super) fn copy_array(o: &mut Builder, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let from = o.reg();
    o.library(from, Intrinsic::Max, [1, zero]);
    let count = o.reg();
    o.library(count, Intrinsic::Max, [2, zero]);
    let range = o.regs(3);
    o.copy(range, from);
    o.emit(Op::Binary { dst: range + 1, op: Arith::Add, lhs: from, rhs: Operand::Reg(count), in_place: false });
    o.constant(range + 2, Const::Nil);
    o.emit(Op::GetSlice { dst: 0, on: 0, range: [range, range + 1, range + 2] });
    Ok(())
}
pub(super) fn sort_list(o: &mut Builder, list: usize) {
    let args = o.regs(3);
    o.copy(args, list);
    o.constant(args + 1, Const::Nil);
    o.constant(args + 2, Const::Native(Intrinsic::TextUpper));
    let sorted = o.reg();
    o.library(sorted, Intrinsic::ListSort, [args, args + 1, args + 2]);
}

pub(super) fn string_list_create(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = o.reg();
    o.emit(Op::New { dst: items, kind: abi::LIST, items: vec![] });
    let pairs = o.regs(10);
    for (k, name) in ["items", "sorted", "delimiter", "quote", "strict"].into_iter().enumerate() {
        o.constant(pairs + 2 * k, Const::text(name));
    }
    o.copy(pairs + 1, items);
    o.constant(pairs + 3, Const::Bool(false));
    o.constant(pairs + 5, Const::text(","));
    o.constant(pairs + 7, Const::text("\""));
    o.constant(pairs + 9, Const::Bool(false));
    o.emit(Op::New { dst: 0, kind: abi::MAP, items: run(pairs, 10) });
    Ok(())
}

pub(super) fn string_list_add(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let sorted = field(o, 0, "sorted");
    let sorted = as_int(o, sorted);
    let count = o.reg();
    o.library(count, Intrinsic::ListPush, [items, 1]);
    let empty = scratch(o, false);
    let target = select(o, sorted, empty, items);
    sort_list(o, target);
    let source = select(o, sorted, empty, items);
    let upper = o.reg();
    let (names, key) = (o.reg(), o.reg());
    o.copy(names, source);
    o.constant(key, Const::Native(Intrinsic::TextUpper));
    o.library(upper, Intrinsic::ListMap, [names, key]);
    let wanted = o.reg();
    o.library(wanted, Intrinsic::TextUpper, [1]);
    let zero = int(o, 0);
    let anchored = o.reg();
    o.library(anchored, Intrinsic::ListInsert, [upper, zero, wanted]);
    let shifted = o.reg();
    o.library(shifted, Intrinsic::ListLastIndexOf, [upper, wanted]);
    let one = int(o, 1);
    let last = o.reg();
    o.emit(Op::Binary { dst: last, op: Arith::Sub, lhs: shifted, rhs: Operand::Reg(one), in_place: false });
    let plain = o.reg();
    o.emit(Op::Binary { dst: plain, op: Arith::Sub, lhs: count, rhs: Operand::Reg(one), in_place: false });
    let chosen = select(o, sorted, plain, last);
    o.copy(0, chosen);
    Ok(())
}

pub(super) fn string_list_count(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    o.emit(Op::Length { dst: 0, src: items });
    Ok(())
}

pub(super) fn string_list_free(_o: &mut Builder, _end: usize) -> Result<(), String> {
    Ok(())
}

pub(super) fn string_list_clear(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let cleared = o.reg();
    o.library(cleared, Intrinsic::ListClear, [items]);
    Ok(())
}

pub(super) fn string_list_sort(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    sort_list(o, items);
    Ok(())
}

pub(super) fn string_list_sorted(o: &mut Builder, _end: usize) -> Result<(), String> {
    let sorted = field(o, 0, "sorted");
    o.copy(0, sorted);
    Ok(())
}

pub(super) fn string_list_set_sorted(o: &mut Builder, _end: usize) -> Result<(), String> {
    set_field(o, 0, "sorted", 1);
    let items = field(o, 0, "items");
    let on = as_int(o, 1);
    let empty = scratch(o, false);
    let target = select(o, on, empty, items);
    sort_list(o, target);
    Ok(())
}

pub(super) fn string_list_delimiter(o: &mut Builder, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "delimiter");
    o.copy(0, value);
    Ok(())
}

pub(super) fn string_list_set_delimiter(o: &mut Builder, _end: usize) -> Result<(), String> {
    set_field(o, 0, "delimiter", 1);
    Ok(())
}

pub(super) fn string_list_quote(o: &mut Builder, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "quote");
    o.copy(0, value);
    Ok(())
}

pub(super) fn string_list_set_quote(o: &mut Builder, _end: usize) -> Result<(), String> {
    set_field(o, 0, "quote", 1);
    Ok(())
}

pub(super) fn string_list_strict(o: &mut Builder, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "strict");
    o.copy(0, value);
    Ok(())
}

pub(super) fn string_list_set_strict(o: &mut Builder, _end: usize) -> Result<(), String> {
    set_field(o, 0, "strict", 1);
    Ok(())
}

pub(super) fn list_index_ok(o: &mut Builder, index: usize, list: usize) -> usize {
    let zero = int(o, 0);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: list });
    let (low, high) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: low, op: Compare::Ge, lhs: index, rhs: zero });
    o.emit(Op::Compare { dst: high, op: Compare::Lt, lhs: index, rhs: len });
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: low, rhs: Operand::Reg(high), in_place: false });
    low
}

pub(super) fn require_list_index(o: &mut Builder, ok: usize, index: usize, end: usize) {
    let parts = o.regs(3);
    o.constant(parts, Const::text("List index out of bounds ("));
    o.emit(Op::Format { dst: parts + 1, src: index, quoted: false, spec: None });
    o.constant(parts + 2, Const::text(")"));
    let message = o.reg();
    o.emit(Op::Concat { dst: message, parts: vec![parts, parts + 1, parts + 2] });
    require_kind(o, ok, exc::EXCEPTION, message, end);
}

pub(super) fn item_at(o: &mut Builder, items: usize, index: usize) -> usize {
    let zero = int(o, 0);
    let clamped = o.reg();
    o.library(clamped, Intrinsic::Max, [index, zero]);
    let value = o.reg();
    o.library(value, Intrinsic::ListAt, [items, clamped]);
    let empty = o.reg();
    o.constant(empty, Const::text(""));
    or_default(o, value, empty)
}

pub(super) fn string_list_get(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let value = item_at(o, items, 1);
    o.copy(0, value);
    require_list_index(o, ok, 1, end);
    Ok(())
}

pub(super) fn string_list_set(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let zero = int(o, 0);
    let held = scratch(o, true);
    let ok_at = as_int(o, ok);
    let target = select(o, ok_at, held, items);
    let at = select(o, ok_at, zero, 1);
    o.emit(Op::SetIndex { on: target, key: at, src: 2 });
    require_list_index(o, ok, 1, end);
    Ok(())
}

pub(super) fn string_list_name(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let item = item_at(o, items, 1);
    let equals = o.reg();
    o.constant(equals, Const::text("="));
    let at = o.reg();
    o.library(at, Intrinsic::TextFind, [item, equals]);
    let zero = int(o, 0);
    let stop = o.reg();
    o.library(stop, Intrinsic::Max, [at, zero]);
    let range = range(o, None, Some(stop));
    o.emit(Op::GetSlice { dst: 0, on: item, range: [range, range + 1, range + 2] });
    require_list_index(o, ok, 1, end);
    Ok(())
}

pub(super) fn string_list_value_from_index(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let item = item_at(o, items, 1);
    let equals = o.reg();
    o.constant(equals, Const::text("="));
    let at = o.reg();
    o.library(at, Intrinsic::TextFind, [item, equals]);
    let zero = int(o, 0);
    let found = o.reg();
    o.emit(Op::Compare { dst: found, op: Compare::Ge, lhs: at, rhs: zero });
    let found = as_int(o, found);
    let rest = value_of(o, item);
    let empty = o.reg();
    o.constant(empty, Const::text(""));
    let chosen = select(o, found, empty, rest);
    o.copy(0, chosen);
    require_list_index(o, ok, 1, end);
    Ok(())
}

pub(super) fn string_list_set_value_from_index(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let item = item_at(o, items, 1);
    let equals = o.reg();
    o.constant(equals, Const::text("="));
    let at = o.reg();
    o.library(at, Intrinsic::TextFind, [item, equals]);
    let zero = int(o, 0);
    let stop = o.reg();
    o.library(stop, Intrinsic::Max, [at, zero]);
    let range = range(o, None, Some(stop));
    let parts = o.regs(3);
    o.emit(Op::GetSlice { dst: parts, on: item, range: [range, range + 1, range + 2] });
    o.copy(parts + 1, equals);
    o.copy(parts + 2, 2);
    let line = o.reg();
    o.emit(Op::Concat { dst: line, parts: vec![parts, parts + 1, parts + 2] });
    let ok_at = as_int(o, ok);
    let held = scratch(o, true);
    let target = select(o, ok_at, held, items);
    let index = select(o, ok_at, zero, 1);
    o.emit(Op::SetIndex { on: target, key: index, src: line });
    require_list_index(o, ok, 1, end);
    Ok(())
}

pub(super) fn value_of(o: &mut Builder, item: usize) -> usize {
    let equals = o.reg();
    o.constant(equals, Const::text("="));
    let at = o.reg();
    o.library(at, Intrinsic::TextFind, [item, equals]);
    let one = int(o, 1);
    o.emit(Op::Binary { dst: at, op: Arith::Add, lhs: at, rhs: Operand::Reg(one), in_place: false });
    let range = range(o, Some(at), None);
    let rest = o.reg();
    o.emit(Op::GetSlice { dst: rest, on: item, range: [range, range + 1, range + 2] });
    rest
}

pub(super) fn string_list_value(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let at = call_library(o, "%find", &[items, 1])?;
    let zero = int(o, 0);
    let found = o.reg();
    o.emit(Op::Compare { dst: found, op: Compare::Ge, lhs: at, rhs: zero });
    let found = as_int(o, found);
    let item = item_at(o, items, at);
    let rest = value_of(o, item);
    let empty = o.reg();
    o.constant(empty, Const::text(""));
    let chosen = select(o, found, empty, rest);
    o.copy(0, chosen);
    Ok(())
}

pub(super) fn string_list_index_of_name(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let at = call_library(o, "%find", &[items, 1])?;
    o.copy(0, at);
    Ok(())
}

pub(super) fn string_list_set_value(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let sorted = field(o, 0, "sorted");
    let sorted = as_int(o, sorted);
    let at = call_library(o, "%find", &[items, 1])?;
    let (zero, one) = (int(o, 0), int(o, 1));
    let found = o.reg();
    o.emit(Op::Compare { dst: found, op: Compare::Ge, lhs: at, rhs: zero });
    let found = as_int(o, found);
    let blank = o.reg();
    o.emit(Op::Length { dst: blank, src: 2 });
    o.emit(Op::Compare { dst: blank, op: Compare::Eq, lhs: blank, rhs: zero });
    let blank = as_int(o, blank);
    let (missing, kept) = (o.reg(), o.reg());
    o.emit(Op::Binary { dst: missing, op: Arith::Sub, lhs: one, rhs: Operand::Reg(found), in_place: false });
    o.emit(Op::Binary { dst: kept, op: Arith::Sub, lhs: one, rhs: Operand::Reg(blank), in_place: false });
    let parts = o.regs(3);
    o.copy(parts, 1);
    o.constant(parts + 1, Const::text("="));
    o.copy(parts + 2, 2);
    let line = o.reg();
    o.emit(Op::Concat { dst: line, parts: vec![parts, parts + 1, parts + 2] });
    let (remove, replace, append) = (o.reg(), o.reg(), o.reg());
    o.emit(Op::Binary { dst: remove, op: Arith::Mul, lhs: found, rhs: Operand::Reg(blank), in_place: false });
    o.emit(Op::Binary { dst: replace, op: Arith::Mul, lhs: found, rhs: Operand::Reg(kept), in_place: false });
    o.emit(Op::Binary { dst: append, op: Arith::Mul, lhs: missing, rhs: Operand::Reg(kept), in_place: false });
    let held = scratch(o, true);
    let target = select(o, remove, held, items);
    let index = select(o, remove, zero, at);
    let removed = o.reg();
    o.library(removed, Intrinsic::ListRemoveAt, [target, index]);
    let held = scratch(o, true);
    let target = select(o, replace, held, items);
    let index = select(o, replace, zero, at);
    o.emit(Op::SetIndex { on: target, key: index, src: line });
    let held = scratch(o, false);
    let target = select(o, append, held, items);
    let pushed = o.reg();
    o.library(pushed, Intrinsic::ListPush, [target, line]);
    let both = o.reg();
    o.emit(Op::Binary { dst: both, op: Arith::Mul, lhs: append, rhs: Operand::Reg(sorted), in_place: false });
    let held = scratch(o, false);
    let target = select(o, both, held, items);
    sort_list(o, target);
    Ok(())
}

pub(super) fn string_list_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let (lines, one) = (o.reg(), int(o, 1));
    o.constant(lines, Const::text("\r\n"));
    let joined = o.reg();
    o.library(joined, Intrinsic::TextJoin, [items, lines]);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: items });
    o.library(len, Intrinsic::Min, [len, one]);
    let parts = o.regs(2);
    o.copy(parts, joined);
    o.library(parts + 1, Intrinsic::TextRepeat, [lines, len]);
    o.emit(Op::Concat { dst: 0, parts: vec![parts, parts + 1] });
    Ok(())
}

pub(super) fn string_list_set_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (crlf, lf, cr) = (o.reg(), o.reg(), o.reg());
    o.constant(crlf, Const::text("\r\n"));
    o.constant(lf, Const::text("\n"));
    o.constant(cr, Const::text("\r"));
    let unified = o.reg();
    o.library(unified, Intrinsic::TextReplace, [1, crlf, lf]);
    o.library(unified, Intrinsic::TextReplace, [unified, cr, lf]);
    let parts = o.reg();
    o.library(parts, Intrinsic::TextSplit, [unified, lf]);
    let (zero, one) = (int(o, 0), int(o, 1));
    let count = o.reg();
    o.emit(Op::Length { dst: count, src: parts });
    let last = o.reg();
    o.emit(Op::Binary { dst: last, op: Arith::Sub, lhs: count, rhs: Operand::Reg(one), in_place: false });
    let tail = o.reg();
    o.library(tail, Intrinsic::ListAt, [parts, last]);
    let width = o.reg();
    o.emit(Op::Length { dst: width, src: tail });
    let blank = o.reg();
    o.emit(Op::Compare { dst: blank, op: Compare::Eq, lhs: width, rhs: zero });
    let blank = as_int(o, blank);
    let held = scratch(o, true);
    let target = select(o, blank, held, parts);
    let at = select(o, blank, zero, last);
    let removed = o.reg();
    o.library(removed, Intrinsic::ListRemoveAt, [target, at]);
    set_field(o, 0, "items", parts);
    let sorted = field(o, 0, "sorted");
    let on = as_int(o, sorted);
    let empty = scratch(o, false);
    let sortable = select(o, on, empty, parts);
    sort_list(o, sortable);
    Ok(())
}

pub(super) fn delimited_join(o: &mut Builder, delimiter: usize, quote: usize, strict: usize) {
    let items = field(o, 0, "items");
    o.library(0, Intrinsic::TextJoinDelimited, [items, delimiter, quote, strict]);
}

pub(super) fn string_list_comma_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (o.reg(), o.reg(), o.reg());
    o.constant(delimiter, Const::text(","));
    o.constant(quote, Const::text("\""));
    o.constant(strict, Const::Bool(false));
    delimited_join(o, delimiter, quote, strict);
    Ok(())
}

pub(super) fn string_list_delimited_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (field(o, 0, "delimiter"), field(o, 0, "quote"), field(o, 0, "strict"));
    delimited_join(o, delimiter, quote, strict);
    Ok(())
}

pub(super) fn replace_items(o: &mut Builder, items: usize) {
    set_field(o, 0, "items", items);
    let sorted = field(o, 0, "sorted");
    let on = as_int(o, sorted);
    let empty = scratch(o, false);
    let sortable = select(o, on, empty, items);
    sort_list(o, sortable);
}

pub(super) fn string_list_set_comma_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (o.reg(), o.reg(), o.reg());
    o.constant(delimiter, Const::text(","));
    o.constant(quote, Const::text("\""));
    o.constant(strict, Const::Bool(false));
    let items = o.reg();
    o.library(items, Intrinsic::TextParseDelimited, [1, delimiter, quote, strict]);
    replace_items(o, items);
    Ok(())
}

pub(super) fn string_list_set_delimited_text(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (field(o, 0, "delimiter"), field(o, 0, "quote"), field(o, 0, "strict"));
    let items = o.reg();
    o.library(items, Intrinsic::TextParseDelimited, [1, delimiter, quote, strict]);
    replace_items(o, items);
    Ok(())
}

pub(super) fn string_list_case_sensitive(o: &mut Builder, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Bool(false));
    Ok(())
}

pub(super) fn string_list_set_case_sensitive(o: &mut Builder, end: usize) -> Result<(), String> {
    let keep = o.reg();
    o.emit(Op::Truth { dst: keep, src: 1, negate: true });
    let message = o.reg();
    o.constant(message, Const::text("TStringList.CaseSensitive is not available in a standalone program"));
    require(o, keep, message, end);
    Ok(())
}

pub(super) fn string_list_index_of(o: &mut Builder, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let (names, key) = (o.reg(), o.reg());
    o.copy(names, items);
    o.constant(key, Const::Native(Intrinsic::TextUpper));
    let upper = o.reg();
    o.library(upper, Intrinsic::ListMap, [names, key]);
    let wanted = o.reg();
    o.library(wanted, Intrinsic::TextUpper, [1]);
    let pushed = o.reg();
    o.library(pushed, Intrinsic::ListPush, [upper, wanted]);
    let first = o.reg();
    o.library(first, Intrinsic::ListIndexOf, [upper, wanted]);
    let one = int(o, 1);
    let sentinel = o.reg();
    o.emit(Op::Binary { dst: sentinel, op: Arith::Sub, lhs: pushed, rhs: Operand::Reg(one), in_place: false });
    let hit = o.reg();
    o.emit(Op::Compare { dst: hit, op: Compare::Lt, lhs: first, rhs: sentinel });
    let hit = as_int(o, hit);
    let none = int(o, -1);
    let chosen = select(o, hit, none, first);
    o.copy(0, chosen);
    Ok(())
}

pub(super) fn string_list_delete(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let zero = int(o, 0);
    let held = scratch(o, true);
    let ok_at = as_int(o, ok);
    let target = select(o, ok_at, held, items);
    let at = select(o, ok_at, zero, 1);
    let removed = o.reg();
    o.library(removed, Intrinsic::ListRemoveAt, [target, at]);
    require_list_index(o, ok, 1, end);
    Ok(())
}

pub(super) fn string_list_insert(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let zero = int(o, 0);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: items });
    let (low, high) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: low, op: Compare::Ge, lhs: 1, rhs: zero });
    o.emit(Op::Compare { dst: high, op: Compare::Le, lhs: 1, rhs: len });
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: low, rhs: Operand::Reg(high), in_place: false });
    let held = scratch(o, false);
    let ok_at = as_int(o, low);
    let target = select(o, ok_at, held, items);
    let at = select(o, ok_at, zero, 1);
    o.library(len, Intrinsic::ListInsert, [target, at, 2]);
    require_list_index(o, low, 1, end);
    Ok(())
}

pub(super) fn string_list_exchange(o: &mut Builder, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let (first, second) = (list_index_ok(o, 1, items), list_index_ok(o, 2, items));
    let ok = o.reg();
    o.emit(Op::Binary { dst: ok, op: Arith::And, lhs: first, rhs: Operand::Reg(second), in_place: false });
    let (a, b) = (item_at(o, items, 1), item_at(o, items, 2));
    let zero = int(o, 0);
    let held = scratch(o, true);
    let ok_at = as_int(o, ok);
    let target = select(o, ok_at, held, items);
    let (at_a, at_b) = (select(o, ok_at, zero, 1), select(o, ok_at, zero, 2));
    o.emit(Op::SetIndex { on: target, key: at_a, src: b });
    o.emit(Op::SetIndex { on: target, key: at_b, src: a });
    let first_at = as_int(o, first);
    let bad = select(o, first_at, 1, 2);
    require_list_index(o, ok, bad, end);
    Ok(())
}
pub(super) fn array_index_ok(o: &mut Builder, index: usize, array: usize) -> usize {
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let present = o.reg();
    o.emit(Op::Compare { dst: present, op: Compare::Same, lhs: array, rhs: nil });
    o.emit(Op::Truth { dst: present, src: present, negate: true });
    let present = as_int(o, present);
    let empty = scratch(o, false);
    let source = select(o, present, empty, array);
    list_index_ok(o, index, source)
}

pub(super) fn require_array_index(o: &mut Builder, ok: usize, end: usize) {
    let message = o.reg();
    o.constant(message, Const::text("Out of range"));
    require_kind(o, ok, exc::OUT_OF_RANGE, message, end);
}

pub(super) fn var_array_get(o: &mut Builder, end: usize) -> Result<(), String> {
    let (key, container) = reference(o, 0);
    let array = o.reg();
    o.emit(Op::GetIndex { dst: array, on: container, key });
    let ok = array_index_ok(o, 1, array);
    let ok_at = as_int(o, ok);
    let held = scratch(o, true);
    let source = select(o, ok_at, held, array);
    let zero = int(o, 0);
    let at = select(o, ok_at, zero, 1);
    o.library(0, Intrinsic::ListAt, [source, at]);
    require_array_index(o, ok, end);
    Ok(())
}

pub(super) fn var_array_set(o: &mut Builder, end: usize) -> Result<(), String> {
    let (key, container) = reference(o, 2);
    let array = o.reg();
    o.emit(Op::GetIndex { dst: array, on: container, key });
    let ok = array_index_ok(o, 1, array);
    let ok_at = as_int(o, ok);
    let held = scratch(o, true);
    let target = select(o, ok_at, held, array);
    let zero = int(o, 0);
    let at = select(o, ok_at, zero, 1);
    o.emit(Op::SetIndex { on: target, key: at, src: 0 });
    require_array_index(o, ok, end);
    Ok(())
}
