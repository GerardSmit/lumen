//! Dates and times, as days and milliseconds since 1899-12-30.

use lumen_vm::aot_abi::dynamic::{self as abi, Intrinsic};
use lumen_vm::ir::{Arith, Builder, Compare, Const, Op, Operand};

use crate::ir::emit::*;
use super::call_library;

const UNIX_DELTA: f64 = 25_569.0;
const SECONDS_PER_DAY: f64 = 86_400.0;

pub(super) fn in_range(o: &mut Builder, x: usize, below: i64) -> usize {
    let (zero, limit) = (int(o, 0), int(o, below));
    let (low, high) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: low, op: Compare::Ge, lhs: x, rhs: zero });
    o.emit(Op::Compare { dst: high, op: Compare::Lt, lhs: x, rhs: limit });
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: low, rhs: Operand::Reg(high), in_place: false });
    low
}

pub(super) fn checked_date(o: &mut Builder) -> (usize, usize) {
    let days = o.reg();
    o.library(days, Intrinsic::DateFromParts, [0, 1, 2]);
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let real = o.reg();
    o.emit(Op::Compare { dst: real, op: Compare::Same, lhs: days, rhs: nil });
    o.emit(Op::Truth { dst: real, src: real, negate: true });
    let (one, limit) = (int(o, 1), int(o, 10_000));
    let (low, high) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: low, op: Compare::Ge, lhs: 0, rhs: one });
    o.emit(Op::Compare { dst: high, op: Compare::Lt, lhs: 0, rhs: limit });
    o.emit(Op::Binary { dst: real, op: Arith::And, lhs: real, rhs: Operand::Reg(low), in_place: false });
    o.emit(Op::Binary { dst: real, op: Arith::And, lhs: real, rhs: Operand::Reg(high), in_place: false });
    let zero = int(o, 0);
    let known = or_default(o, days, zero);
    let delta = o.reg();
    o.constant(delta, Const::Num(UNIX_DELTA));
    let value = o.reg();
    o.emit(Op::Binary { dst: value, op: Arith::Add, lhs: known, rhs: Operand::Reg(delta), in_place: false });
    (value, real)
}

pub(super) fn checked_time(o: &mut Builder) -> (usize, usize) {
    let hour = in_range(o, 0, 24);
    let minute = in_range(o, 1, 60);
    let second = in_range(o, 2, 60);
    let milli = in_range(o, 3, 1000);
    for part in [minute, second, milli] {
        o.emit(Op::Binary { dst: hour, op: Arith::And, lhs: hour, rhs: Operand::Reg(part), in_place: false });
    }
    let (hours, minutes, seconds) = (int(o, 3_600_000), int(o, 60_000), int(o, 1000));
    let total = o.reg();
    o.emit(Op::Binary { dst: total, op: Arith::Mul, lhs: 0, rhs: Operand::Reg(hours), in_place: false });
    let piece = o.reg();
    for (reg, scale) in [(1, minutes), (2, seconds)] {
        o.emit(Op::Binary { dst: piece, op: Arith::Mul, lhs: reg, rhs: Operand::Reg(scale), in_place: false });
        o.emit(Op::Binary { dst: total, op: Arith::Add, lhs: total, rhs: Operand::Reg(piece), in_place: false });
    }
    o.emit(Op::Binary { dst: total, op: Arith::Add, lhs: total, rhs: Operand::Reg(3), in_place: false });
    let day = o.reg();
    o.constant(day, Const::Num(SECONDS_PER_DAY * 1000.0));
    let value = o.reg();
    o.emit(Op::Binary { dst: value, op: Arith::Div, lhs: total, rhs: Operand::Reg(day), in_place: false });
    (value, hour)
}

pub(super) fn encode_date(o: &mut Builder, end: usize) -> Result<(), String> {
    let (value, real) = checked_date(o);
    o.copy(0, value);
    let message = o.reg();
    o.constant(message, Const::text("Invalid argument to date encode"));
    require(o, real, message, end);
    Ok(())
}

pub(super) fn encode_time(o: &mut Builder, end: usize) -> Result<(), String> {
    let (value, real) = checked_time(o);
    o.copy(0, value);
    let message = o.reg();
    o.constant(message, Const::text("Invalid argument to time encode"));
    require(o, real, message, end);
    Ok(())
}

pub(super) fn encode_date_time(o: &mut Builder, _end: usize) -> Result<(), String> {
    let date = call_library(o, "encodedate", &[0, 1, 2])?;
    let time = call_library(o, "encodetime", &[3, 4, 5, 6])?;
    let (zero, one, two) = (int(o, 0), int(o, 1), int(o, 2));
    let negative = o.reg();
    o.emit(Op::Compare { dst: negative, op: Compare::Lt, lhs: date, rhs: zero });
    let negative = as_int(o, negative);
    let sign = o.reg();
    o.emit(Op::Binary { dst: sign, op: Arith::Mul, lhs: negative, rhs: Operand::Reg(two), in_place: false });
    o.emit(Op::Binary { dst: sign, op: Arith::Sub, lhs: one, rhs: Operand::Reg(sign), in_place: false });
    let signed = o.reg();
    o.emit(Op::Binary { dst: signed, op: Arith::Mul, lhs: time, rhs: Operand::Reg(sign), in_place: false });
    o.emit(Op::Binary { dst: 0, op: Arith::Add, lhs: date, rhs: Operand::Reg(signed), in_place: false });
    Ok(())
}

pub(super) fn store_if(o: &mut Builder, ok: usize, value: usize, target: usize) {
    let (key, container) = reference(o, target);
    let ok = as_int(o, ok);
    let held = scratch(o, true);
    let zero = int(o, 0);
    let chosen = select(o, ok, held, container);
    let at = select(o, ok, zero, key);
    o.emit(Op::SetIndex { on: chosen, key: at, src: value });
}

pub(super) fn try_encode_date(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (value, real) = checked_date(o);
    store_if(o, real, value, 3);
    o.copy(0, real);
    Ok(())
}

pub(super) fn try_encode_time(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (value, real) = checked_time(o);
    store_if(o, real, value, 4);
    o.copy(0, real);
    Ok(())
}

pub(super) fn date_field_of(o: &mut Builder, value: usize, field: i64) -> usize {
    let (code, origin) = (int(o, field), o.reg());
    o.constant(origin, Const::Int(-(UNIX_DELTA as i64)));
    let out = o.reg();
    o.library(out, Intrinsic::DateField, [value, code, origin]);
    out
}

macro_rules! date_part {
    ($name:ident, $field:expr) => {
        pub(super) fn $name(o: &mut Builder, _end: usize) -> Result<(), String> {
            let part = date_field_of(o, 0, $field);
            o.copy(0, part);
            Ok(())
        }
    };
}

date_part!(year_of, 0);
date_part!(month_of, 1);
date_part!(day_of, 2);
date_part!(day_of_week, 3);
date_part!(hour_of, 4);
date_part!(minute_of, 5);
date_part!(second_of, 6);

pub(super) fn decode_into(o: &mut Builder, fields: &[i64]) {
    for (k, &field) in fields.iter().enumerate() {
        let part = date_field_of(o, 0, field);
        let (key, container) = reference(o, 1 + k);
        o.emit(Op::SetIndex { on: container, key, src: part });
    }
}

pub(super) fn decode_date(o: &mut Builder, _end: usize) -> Result<(), String> {
    decode_into(o, &[0, 1, 2]);
    Ok(())
}

pub(super) fn decode_time(o: &mut Builder, _end: usize) -> Result<(), String> {
    decode_into(o, &[4, 5, 6, 7]);
    Ok(())
}

pub(super) fn date_of(o: &mut Builder, _end: usize) -> Result<(), String> {
    let days = date_field_of(o, 0, 8);
    let one = o.reg();
    o.constant(one, Const::Num(1.0));
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: days, rhs: Operand::Reg(one), in_place: false });
    Ok(())
}

pub(super) fn time_of(o: &mut Builder, _end: usize) -> Result<(), String> {
    let ms = date_field_of(o, 0, 9);
    let day = o.reg();
    o.constant(day, Const::Num(SECONDS_PER_DAY * 1000.0));
    o.emit(Op::Binary { dst: 0, op: Arith::Div, lhs: ms, rhs: Operand::Reg(day), in_place: false });
    Ok(())
}

pub(super) fn is_leap_year(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (zero, four, hundred, quad) = (int(o, 0), int(o, 4), int(o, 100), int(o, 400));
    let (a, b, c) = (o.reg(), o.reg(), o.reg());
    o.emit(Op::Binary { dst: a, op: Arith::Mod, lhs: 0, rhs: Operand::Reg(four), in_place: false });
    o.emit(Op::Compare { dst: a, op: Compare::Eq, lhs: a, rhs: zero });
    o.emit(Op::Binary { dst: b, op: Arith::Mod, lhs: 0, rhs: Operand::Reg(hundred), in_place: false });
    o.emit(Op::Compare { dst: b, op: Compare::Ne, lhs: b, rhs: zero });
    o.emit(Op::Binary { dst: c, op: Arith::Mod, lhs: 0, rhs: Operand::Reg(quad), in_place: false });
    o.emit(Op::Compare { dst: c, op: Compare::Eq, lhs: c, rhs: zero });
    o.emit(Op::Binary { dst: b, op: Arith::Or, lhs: b, rhs: Operand::Reg(c), in_place: false });
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: a, rhs: Operand::Reg(b), in_place: false });
    Ok(())
}

pub(super) fn shift_by(o: &mut Builder, unit: i64) {
    let one = int(o, 1);
    let amount = or_default(o, 1, one);
    let unit = int(o, unit);
    o.library(0, Intrinsic::DateShift, [0, amount, unit]);
}

pub(super) fn inc_day(o: &mut Builder, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let amount = or_default(o, 1, one);
    o.emit(Op::Binary { dst: 0, op: Arith::Add, lhs: 0, rhs: Operand::Reg(amount), in_place: false });
    Ok(())
}

pub(super) fn inc_hour(o: &mut Builder, _end: usize) -> Result<(), String> {
    shift_by(o, 3_600_000);
    Ok(())
}

pub(super) fn inc_minute(o: &mut Builder, _end: usize) -> Result<(), String> {
    shift_by(o, 60_000);
    Ok(())
}

pub(super) fn inc_second(o: &mut Builder, _end: usize) -> Result<(), String> {
    shift_by(o, 1000);
    Ok(())
}

pub(super) fn inc_milli_second(o: &mut Builder, _end: usize) -> Result<(), String> {
    shift_by(o, 1);
    Ok(())
}

pub(super) fn inc_month(o: &mut Builder, end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let amount = or_default(o, 1, one);
    let origin = o.reg();
    o.constant(origin, Const::Int(-(UNIX_DELTA as i64)));
    let moved = o.reg();
    o.library(moved, Intrinsic::DateShiftMonths, [0, amount, origin]);
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let ok = o.reg();
    o.emit(Op::Compare { dst: ok, op: Compare::Same, lhs: moved, rhs: nil });
    o.emit(Op::Truth { dst: ok, src: ok, negate: true });
    o.copy(0, moved);
    let message = o.reg();
    o.constant(message, Const::text("Invalid argument to date encode"));
    require(o, ok, message, end);
    Ok(())
}

pub(super) fn between(o: &mut Builder, unit: i64) {
    let unit = int(o, unit);
    o.library(0, Intrinsic::DateBetween, [0, 1, unit]);
}

pub(super) fn days_between(o: &mut Builder, _end: usize) -> Result<(), String> {
    between(o, 86_400_000);
    Ok(())
}

pub(super) fn hours_between(o: &mut Builder, _end: usize) -> Result<(), String> {
    between(o, 3_600_000);
    Ok(())
}

pub(super) fn minutes_between(o: &mut Builder, _end: usize) -> Result<(), String> {
    between(o, 60_000);
    Ok(())
}

pub(super) fn seconds_between(o: &mut Builder, _end: usize) -> Result<(), String> {
    between(o, 1000);
    Ok(())
}

pub(super) fn date_time_to_unix(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    let seconds = o.reg();
    o.emit(Op::Binary { dst: seconds, op: Arith::Sub, lhs: 0, rhs: Operand::Reg(delta), in_place: false });
    o.emit(Op::Binary { dst: seconds, op: Arith::Mul, lhs: seconds, rhs: Operand::Reg(day), in_place: false });
    o.library(0, Intrinsic::RoundAway, [seconds]);
    Ok(())
}

pub(super) fn unix_to_date_time(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    let days = o.reg();
    o.emit(Op::Binary { dst: days, op: Arith::Div, lhs: 0, rhs: Operand::Reg(day), in_place: false });
    o.emit(Op::Binary { dst: 0, op: Arith::Add, lhs: days, rhs: Operand::Reg(delta), in_place: false });
    Ok(())
}

pub(super) fn render_pattern(o: &mut Builder, pattern: &str, value: usize) -> usize {
    let (delta, day, shape) = (o.reg(), o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    o.constant(shape, Const::text(pattern));
    let seconds = o.reg();
    o.emit(Op::Binary { dst: seconds, op: Arith::Sub, lhs: value, rhs: Operand::Reg(delta), in_place: false });
    o.emit(Op::Binary { dst: seconds, op: Arith::Mul, lhs: seconds, rhs: Operand::Reg(day), in_place: false });
    let out = o.reg();
    o.library(out, Intrinsic::DateFormat, [shape, seconds]);
    out
}

pub(super) fn date_to_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let shown = render_pattern(o, "yyyy-mm-dd", 0);
    o.copy(0, shown);
    Ok(())
}

pub(super) fn time_to_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let shown = render_pattern(o, "hh:nn:ss", 0);
    o.copy(0, shown);
    Ok(())
}

pub(super) fn date_time_to_str(o: &mut Builder, _end: usize) -> Result<(), String> {
    let date = render_pattern(o, "yyyy-mm-dd", 0);
    let time = render_pattern(o, "hh:nn:ss", 0);
    let parts = o.regs(3);
    o.copy(parts, date);
    o.constant(parts + 1, Const::text(" "));
    o.copy(parts + 2, time);
    let both = o.reg();
    o.emit(Op::Concat { dst: both, parts: vec![parts, parts + 1, parts + 2] });
    let (ms, days) = (date_field_of(o, 0, 9), date_field_of(o, 0, 8));
    let zero = int(o, 0);
    let (has_time, has_date) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: has_time, op: Compare::Ne, lhs: ms, rhs: zero });
    o.emit(Op::Compare { dst: has_date, op: Compare::Ne, lhs: days, rhs: zero });
    let (has_time, has_date) = (as_int(o, has_time), as_int(o, has_date));
    let one = int(o, 1);
    let kind = o.reg();
    o.emit(Op::Binary { dst: kind, op: Arith::Add, lhs: has_date, rhs: Operand::Reg(one), in_place: false });
    o.emit(Op::Binary { dst: kind, op: Arith::Mul, lhs: kind, rhs: Operand::Reg(has_time), in_place: false });
    let choices = o.regs(3);
    o.copy(choices, date);
    o.copy(choices + 1, time);
    o.copy(choices + 2, both);
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![choices, choices + 1, choices + 2] });
    o.emit(Op::GetIndex { dst: 0, on: list, key: kind });
    Ok(())
}

pub(super) fn format_date_time(o: &mut Builder, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    let seconds = o.reg();
    o.emit(Op::Binary { dst: seconds, op: Arith::Sub, lhs: 1, rhs: Operand::Reg(delta), in_place: false });
    o.emit(Op::Binary { dst: seconds, op: Arith::Mul, lhs: seconds, rhs: Operand::Reg(day), in_place: false });
    o.library(0, Intrinsic::DateFormat, [0, seconds]);
    Ok(())
}
