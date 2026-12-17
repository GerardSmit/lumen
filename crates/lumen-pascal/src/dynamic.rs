//! A Pascal Script program as a standalone program of the dynamic tier. Global variables live in
//! one list, procedures are published globals, and the library functions a program names become
//! small wrapper functions whose bodies are operations over the shared intrinsics.
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, DisplayStyle, Intrinsic, NumberFormat, Rules};
use lumen_vm::aot_abi::{self as base, UTF16, ZERO_BASED};
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Builder, Callee, Insn, Lang, Op as Core, Proto};
use lumen_vm::ir::import::{self, Facts, Source, Unit};
use lumen_vm::ir::{run, Args, Arith, Compare, Const, Global, Library, Narrow, Op, Operand, Results};

use crate::extops::{self as ex, Bits, Conv};
use crate::lang::PasProto;
use crate::ops::{self, exc};
use crate::runtime::Runtime;
use crate::value::Value;

const GLOBALS: &str = "pas.globals";
const EXCEPTION: &str = "pas.exc";
const KINDS: &str = "pas.kinds";
const TEXTS: &str = "pas.texts";
const JOINS: &str = "pas.joins";
const VARTYPES: &str = "pas.vartypes";
const CLASS: &str = "EPascal";
const USER_BASE: i64 = 0x5041_5300;
const LIBRARY: u64 = 1 << 40;
const MARK: &str = "\u{1}";
const MAX_LITERAL: usize = 128;

const OPEN: &str = "pas.opens";
const CLOSE: &str = "pas.closes";

fn proc_name(slot: usize) -> String {
    format!("pas.p.{slot}")
}

fn library_name(index: usize) -> String {
    format!("pas.lib.{}", LIBS[index].name)
}

type Out<'a> = Unit<'a, Runtime>;

fn int(o: &mut Out<'_>, n: i64) -> usize {
    let r = o.reg();
    o.constant(r, Const::Int(n));
    r
}

fn global(o: &mut Out<'_>, name: &str) -> usize {
    let r = o.reg();
    o.get_global(r, name);
    r
}

fn range(o: &mut Out<'_>, start: Option<usize>, stop: Option<usize>) -> usize {
    let first = o.regs(3);
    for (k, bound) in [start, stop, None].into_iter().enumerate() {
        match bound {
            Some(r) => o.copy(first + k, r),
            None => o.constant(first + k, Const::Nil),
        }
    }
    first
}

enum Body {
    Intrinsic(Intrinsic),
    Rounded(Intrinsic),
    Real(Intrinsic),
    Format,
    Ops(fn(&mut Out<'_>, usize) -> Result<(), String>),
    Program(fn(&str, u8) -> Result<Rc<Proto<Runtime>>, String>),
}

struct Lib {
    name: &'static str,
    arity: u8,
    body: Body,
}

const fn lib(name: &'static str, arity: u8, body: Body) -> Lib {
    Lib { name, arity, body }
}

static LIBS: &[Lib] = &[
    lib("write", 1, Body::Intrinsic(Intrinsic::Write)),
    lib("writeln", 1, Body::Intrinsic(Intrinsic::Print)),
    lib("inttostr", 1, Body::Format),
    lib("int64tostr", 1, Body::Format),
    lib("floattostr", 1, Body::Format),
    lib("vartostr", 1, Body::Format),
    lib("format", 2, Body::Ops(format_text)),
    lib("formatfloat", 2, Body::Ops(format_float)),
    lib("!copystr", 3, Body::Ops(copy_str)),
    lib("midstr", 3, Body::Ops(copy_str)),
    lib("!copyarr", 3, Body::Ops(copy_array)),
    lib("leftstr", 2, Body::Ops(left_str)),
    lib("rightstr", 2, Body::Ops(right_str)),
    lib("pos", 2, Body::Ops(pos)),
    lib("delete", 3, Body::Ops(delete)),
    lib("insert", 3, Body::Ops(insert)),
    lib("booltostr", 2, Body::Ops(bool_to_str)),
    lib("uppercase", 1, Body::Intrinsic(Intrinsic::TextUpper)),
    lib("ansiuppercase", 1, Body::Intrinsic(Intrinsic::TextUpper)),
    lib("lowercase", 1, Body::Intrinsic(Intrinsic::TextLower)),
    lib("ansilowercase", 1, Body::Intrinsic(Intrinsic::TextLower)),
    lib("trim", 1, Body::Intrinsic(Intrinsic::TextTrim)),
    lib("trimleft", 1, Body::Intrinsic(Intrinsic::TextTrimStart)),
    lib("trimright", 1, Body::Intrinsic(Intrinsic::TextTrimEnd)),
    lib("stringofchar", 2, Body::Ops(repeat_text)),
    lib("replicate", 2, Body::Ops(repeat_text)),
    lib("dupestring", 2, Body::Ops(repeat_text)),
    lib("posex", 3, Body::Ops(pos_ex)),
    lib("padz", 2, Body::Ops(pad_zero)),
    lib("quotedstr", 1, Body::Ops(quoted_str)),
    lib("comparestr", 2, Body::Intrinsic(Intrinsic::TextDifference)),
    lib("ansicomparestr", 2, Body::Intrinsic(Intrinsic::TextDifference)),
    lib("comparetext", 2, Body::Ops(compare_text)),
    lib("ansicomparetext", 2, Body::Ops(compare_text)),
    lib("sametext", 2, Body::Ops(same_text)),
    lib("startstext", 2, Body::Ops(starts_text)),
    lib("ansistartstext", 2, Body::Ops(starts_text)),
    lib("endstext", 2, Body::Ops(ends_text)),
    lib("ansiendstext", 2, Body::Ops(ends_text)),
    lib("containstext", 2, Body::Ops(contains_text)),
    lib("ansicontainstext", 2, Body::Ops(contains_text)),
    lib("stringreplace", 4, Body::Ops(string_replace)),
    lib("strtobool", 1, Body::Ops(str_to_bool)),
    lib("strtobooldef", 2, Body::Ops(str_to_bool_def)),
    lib("strtointdef", 2, Body::Ops(parse_integer_or)),
    lib("strtoint64def", 2, Body::Ops(parse_integer_or)),
    lib("strtofloatdef", 2, Body::Intrinsic(Intrinsic::ParseNumber)),
    lib("inttohex", 2, Body::Ops(int_to_hex)),
    lib("uinttostr", 1, Body::Ops(uint_to_str)),
    lib("uint64tostr", 1, Body::Ops(uint_to_str)),
    lib("random", 0, Body::Intrinsic(Intrinsic::RandomNext)),
    lib("!randomint", 1, Body::Ops(random_int)),
    lib("randomize", 0, Body::Ops(randomize)),
    lib("sleep", 1, Body::Ops(sleep)),
    lib("hi", 1, Body::Ops(hi)),
    lib("lo", 1, Body::Ops(lo)),
    lib("logn", 2, Body::Ops(log_n)),
    lib("intpower", 2, Body::Intrinsic(Intrinsic::Pow)),
    lib("encodedate", 3, Body::Ops(encode_date)),
    lib("encodetime", 4, Body::Ops(encode_time)),
    lib("formatdatetime", 2, Body::Ops(format_date_time)),
    lib("strtouint64def", 2, Body::Ops(str_to_unsigned_def)),
    lib("encodedatetime", 7, Body::Ops(encode_date_time)),
    lib("tryencodedate", 4, Body::Ops(try_encode_date)),
    lib("tryencodetime", 5, Body::Ops(try_encode_time)),
    lib("decodedate", 4, Body::Ops(decode_date)),
    lib("decodetime", 5, Body::Ops(decode_time)),
    lib("dayofweek", 1, Body::Ops(day_of_week)),
    lib("datetimetounix", 1, Body::Ops(date_time_to_unix)),
    lib("unixtodatetime", 1, Body::Ops(unix_to_date_time)),
    lib("datetostr", 1, Body::Ops(date_to_str)),
    lib("timetostr", 1, Body::Ops(time_to_str)),
    lib("datetimetostr", 1, Body::Ops(date_time_to_str)),
    lib("incday", 2, Body::Ops(inc_day)),
    lib("inchour", 2, Body::Ops(inc_hour)),
    lib("incminute", 2, Body::Ops(inc_minute)),
    lib("incsecond", 2, Body::Ops(inc_second)),
    lib("incmillisecond", 2, Body::Ops(inc_milli_second)),
    lib("incmonth", 2, Body::Ops(inc_month)),
    lib("daysbetween", 2, Body::Ops(days_between)),
    lib("hoursbetween", 2, Body::Ops(hours_between)),
    lib("minutesbetween", 2, Body::Ops(minutes_between)),
    lib("secondsbetween", 2, Body::Ops(seconds_between)),
    lib("dayof", 1, Body::Ops(day_of)),
    lib("monthof", 1, Body::Ops(month_of)),
    lib("yearof", 1, Body::Ops(year_of)),
    lib("hourof", 1, Body::Ops(hour_of)),
    lib("minuteof", 1, Body::Ops(minute_of)),
    lib("secondof", 1, Body::Ops(second_of)),
    lib("dateof", 1, Body::Ops(date_of)),
    lib("timeof", 1, Body::Ops(time_of)),
    lib("isleapyear", 1, Body::Ops(is_leap_year)),
    lib("reversestring", 1, Body::Intrinsic(Intrinsic::TextReverse)),
    lib("padl", 2, Body::Intrinsic(Intrinsic::TextPadStart)),
    lib("padr", 2, Body::Intrinsic(Intrinsic::TextPadEnd)),
    lib("strtoint", 1, Body::Ops(str_to_integer)),
    lib("strtoint64", 1, Body::Ops(str_to_integer)),
    lib("strtouint64", 1, Body::Ops(str_to_unsigned)),
    lib("strtofloat", 1, Body::Ops(str_to_float)),
    lib("vartype", 1, Body::Ops(var_type)),
    lib("vararrayget", 2, Body::Ops(var_array_get)),
    lib("vararrayset", 3, Body::Ops(var_array_set)),
    lib("@create", 0, Body::Ops(string_list_create)),
    lib("@add", 2, Body::Ops(string_list_add)),
    lib("@count", 1, Body::Ops(string_list_count)),
    lib("@free", 1, Body::Ops(string_list_free)),
    lib("@clear", 1, Body::Ops(string_list_clear)),
    lib("@sort", 1, Body::Ops(string_list_sort)),
    lib("@sorted", 1, Body::Ops(string_list_sorted)),
    lib("@set_sorted", 2, Body::Ops(string_list_set_sorted)),
    lib("@delimiter", 1, Body::Ops(string_list_delimiter)),
    lib("@set_delimiter", 2, Body::Ops(string_list_set_delimiter)),
    lib("@quote_char", 1, Body::Ops(string_list_quote)),
    lib("@set_quote_char", 2, Body::Ops(string_list_set_quote)),
    lib("@strict_delimiter", 1, Body::Ops(string_list_strict)),
    lib("@set_strict_delimiter", 2, Body::Ops(string_list_set_strict)),
    lib("@strings", 2, Body::Ops(string_list_get)),
    lib("@set_strings", 3, Body::Ops(string_list_set)),
    lib("@names", 2, Body::Ops(string_list_name)),
    lib("@value_from_index", 2, Body::Ops(string_list_value_from_index)),
    lib("@set_value_from_index", 3, Body::Ops(string_list_set_value_from_index)),
    lib("@values", 2, Body::Ops(string_list_value)),
    lib("@set_values", 3, Body::Ops(string_list_set_value)),
    lib("@text", 1, Body::Ops(string_list_text)),
    lib("@set_text", 2, Body::Ops(string_list_set_text)),
    lib("@comma_text", 1, Body::Ops(string_list_comma_text)),
    lib("@delimited_text", 1, Body::Ops(string_list_delimited_text)),
    lib("@set_comma_text", 2, Body::Ops(string_list_set_comma_text)),
    lib("@set_delimited_text", 2, Body::Ops(string_list_set_delimited_text)),
    lib("@case_sensitive", 1, Body::Ops(string_list_case_sensitive)),
    lib("@set_case_sensitive", 2, Body::Ops(string_list_set_case_sensitive)),
    lib("@index_of", 2, Body::Ops(string_list_index_of)),
    lib("@index_of_name", 2, Body::Ops(string_list_index_of_name)),
    lib("@delete", 2, Body::Ops(string_list_delete)),
    lib("@insert", 3, Body::Ops(string_list_insert)),
    lib("@exchange", 3, Body::Ops(string_list_exchange)),
    lib("%find", 2, Body::Program(find_program)),
    lib("%find_start", 0, Body::Ops(find_start)),
    lib("%find_test", 0, Body::Ops(find_test)),
    lib("%step", 0, Body::Ops(step)),
    lib("%step_item", 0, Body::Ops(step_item)),
    lib("sin", 1, Body::Intrinsic(Intrinsic::Sin)),
    lib("cos", 1, Body::Intrinsic(Intrinsic::Cos)),
    lib("tan", 1, Body::Intrinsic(Intrinsic::Tan)),
    lib("arctan", 1, Body::Intrinsic(Intrinsic::Atan)),
    lib("arcsin", 1, Body::Intrinsic(Intrinsic::Asin)),
    lib("arccos", 1, Body::Intrinsic(Intrinsic::Acos)),
    lib("arctan2", 2, Body::Intrinsic(Intrinsic::Atan2)),
    lib("exp", 1, Body::Intrinsic(Intrinsic::Exp)),
    lib("ln", 1, Body::Intrinsic(Intrinsic::Log)),
    lib("log10", 1, Body::Intrinsic(Intrinsic::Log10)),
    lib("log2", 1, Body::Intrinsic(Intrinsic::Log2)),
    lib("power", 2, Body::Intrinsic(Intrinsic::Pow)),
    lib("sqrt", 1, Body::Intrinsic(Intrinsic::Sqrt)),
    lib("abs", 1, Body::Intrinsic(Intrinsic::Abs)),
    lib("!absint", 1, Body::Intrinsic(Intrinsic::Abs)),
    lib("max", 2, Body::Intrinsic(Intrinsic::Max)),
    lib("!maxint", 2, Body::Intrinsic(Intrinsic::Max)),
    lib("min", 2, Body::Intrinsic(Intrinsic::Min)),
    lib("!minint", 2, Body::Intrinsic(Intrinsic::Min)),
    lib("round", 1, Body::Rounded(Intrinsic::RoundEven)),
    lib("trunc", 1, Body::Rounded(Intrinsic::Truncate)),
    lib("ceil", 1, Body::Rounded(Intrinsic::Ceil)),
    lib("floor", 1, Body::Rounded(Intrinsic::Floor)),
    lib("int", 1, Body::Real(Intrinsic::Truncate)),
    lib("sqr", 1, Body::Ops(sqr)),
    lib("frac", 1, Body::Ops(frac)),
    lib("pi", 0, Body::Ops(pi)),
    lib("odd", 1, Body::Ops(odd)),
    lib("raiseexception", 2, Body::Ops(raise_exception)),
    lib("raiselastexception", 0, Body::Ops(raise_last_exception)),
    lib("exceptiontype", 0, Body::Ops(exception_type)),
    lib("exceptionparam", 0, Body::Ops(exception_param)),
    lib("exceptiontostring", 2, Body::Ops(exception_to_string)),
    lib("exceptionproc", 0, Body::Ops(exception_proc)),
    lib("varisempty", 1, Body::Ops(var_is_empty)),
    lib("varisclear", 1, Body::Ops(var_is_empty)),
    lib("varisnull", 1, Body::Ops(var_is_null)),
    lib("null", 0, Body::Ops(null)),
    lib("unassigned", 0, Body::Ops(unassigned)),
];

fn library(name: &str) -> Option<usize> {
    LIBS.iter().position(|l| l.name == name)
}

fn apply(o: &mut Out<'_>, lib: &Lib, end: usize) -> Result<(), String> {
    let count = usize::from(lib.arity);
    match lib.body {
        Body::Intrinsic(id) => o.emit(Op::library(0, id, run(0, count))),
        Body::Rounded(id) => {
            o.emit(Op::library(0, id, run(0, count)));
            o.emit(Op::Convert { dst: 0, src: 0, to: abi::INT, narrow: Narrow::Saturate });
        }
        Body::Real(id) => {
            o.emit(Op::library(0, id, run(0, count)));
            o.emit(Op::Convert { dst: 0, src: 0, to: abi::NUM, narrow: Narrow::Wrap });
        }
        Body::Format => o.emit(Op::Format { dst: 0, src: 0, quoted: false, spec: None }),
        Body::Ops(build) => build(o, end)?,
        Body::Program(_) => return Err("a program library function has no steps".into()),
    }
    Ok(())
}

fn format_text(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn format_float(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let kind = int(o, 1 << 13);
    o.library(0, Intrinsic::NumberFormatPicture, [1, 0, kind]);
    Ok(())
}

fn copy_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn copy_array(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn left_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let count = o.reg();
    o.library(count, Intrinsic::Max, [1, zero]);
    let range = range(o, None, Some(count));
    o.emit(Op::GetSlice { dst: 0, on: 0, range: [range, range + 1, range + 2] });
    Ok(())
}

fn right_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

/// Whether a string holds lone surrogates, which only a text built from units keeps canonical.
fn surrogates(v: &Value) -> bool {
    match v {
        Value::Str(s) => lumen_common::smuggle::may_contain(s.as_str()),
        Value::Char(c) => (0xD800..0xE000).contains(c),
        _ => false,
    }
}

fn unit_list(v: &Value) -> Vec<u16> {
    match v {
        Value::Char(c) => vec![*c],
        Value::Str(s) => lumen_common::smuggle::utf16_units(s.as_str()),
        _ => Vec::new(),
    }
}

fn nonempty(o: &mut Out<'_>, text: usize) -> usize {
    let zero = int(o, 0);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: text });
    let flag = o.reg();
    o.emit(Op::Compare { dst: flag, op: Compare::Gt, lhs: len, rhs: zero });
    flag
}

fn as_int(o: &mut Out<'_>, flag: usize) -> usize {
    let n = o.reg();
    o.emit(Op::Convert { dst: n, src: flag, to: abi::INT, narrow: Narrow::Wrap });
    n
}

fn or_default(o: &mut Out<'_>, value: usize, default: usize) -> usize {
    let pair = o.regs(2);
    o.copy(pair, value);
    o.copy(pair + 1, default);
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let flag = o.reg();
    o.emit(Op::Compare { dst: flag, op: Compare::Same, lhs: value, rhs: nil });
    let at = as_int(o, flag);
    let out = o.reg();
    o.emit(Op::GetIndex { dst: out, on: list, key: at });
    out
}

fn pos(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let found = o.reg();
    o.library(found, Intrinsic::TextFind, [1, 0]);
    let one = int(o, 1);
    o.emit(Op::Binary { dst: found, op: Arith::Add, lhs: found, rhs: Operand::Reg(one), in_place: false });
    let present = nonempty(o, 0);
    let present = as_int(o, present);
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: found, rhs: Operand::Reg(present), in_place: false });
    Ok(())
}

fn pos_ex(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn repeat_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let count = o.reg();
    o.library(count, Intrinsic::Max, [1, zero]);
    o.library(0, Intrinsic::TextRepeat, [0, count]);
    Ok(())
}

fn pad_zero(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let fill = o.reg();
    o.constant(fill, Const::text("0"));
    o.library(0, Intrinsic::TextPadStart, [0, 1, fill]);
    Ok(())
}

fn quote(o: &mut Out<'_>, source: usize) -> usize {
    let (single, double) = (o.reg(), o.reg());
    o.constant(single, Const::text("'"));
    o.constant(double, Const::text("''"));
    let escaped = o.reg();
    o.library(escaped, Intrinsic::TextReplace, [source, single, double]);
    let parts = o.regs(3);
    o.copy(parts, single);
    o.copy(parts + 1, escaped);
    o.copy(parts + 2, single);
    let joined = o.reg();
    o.emit(Op::Concat { dst: joined, parts: vec![parts, parts + 1, parts + 2] });
    joined
}

fn quoted_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let quoted = quote(o, 0);
    o.copy(0, quoted);
    Ok(())
}

fn upper_pair(o: &mut Out<'_>) -> usize {
    let pair = o.regs(2);
    o.library(pair, Intrinsic::TextUpper, [0]);
    o.library(pair + 1, Intrinsic::TextUpper, [1]);
    pair
}

fn compare_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let pair = upper_pair(o);
    o.library(0, Intrinsic::TextDifference, [pair, pair + 1]);
    Ok(())
}

fn same_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let pair = upper_pair(o);
    o.emit(Op::Compare { dst: 0, op: Compare::Eq, lhs: pair, rhs: pair + 1 });
    Ok(())
}

fn affix(o: &mut Out<'_>, id: Intrinsic, sub: usize, whole: usize) {
    let (a, b) = (o.reg(), o.reg());
    o.library(a, Intrinsic::TextUpper, [whole]);
    o.library(b, Intrinsic::TextUpper, [sub]);
    let hit = o.reg();
    o.library(hit, id, [a, b]);
    let present = nonempty(o, sub);
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: hit, rhs: Operand::Reg(present), in_place: false });
}

fn starts_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextStartsWith, 0, 1);
    Ok(())
}

fn ends_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextEndsWith, 0, 1);
    Ok(())
}

fn contains_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextContains, 1, 0);
    Ok(())
}

fn require(o: &mut Out<'_>, ok: usize, message: usize, end: usize) {
    require_kind(o, ok, exc::CUSTOM_ERROR, message, end);
}

fn select(o: &mut Out<'_>, at: usize, first: usize, second: usize) -> usize {
    let pair = o.regs(2);
    o.copy(pair, first);
    o.copy(pair + 1, second);
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
    let out = o.reg();
    o.emit(Op::GetIndex { dst: out, on: list, key: at });
    out
}

/// `R(a) = R(b) op R(c)`, where a Null operand makes the result Null.
fn null_arith(o: &mut Out<'_>, a: usize, b: usize, c: usize, op: Arith) {
    let null = o.reg();
    o.constant(null, Const::Null);
    let (nb, nc) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: nb, op: Compare::Same, lhs: b, rhs: null });
    o.emit(Op::Compare { dst: nc, op: Compare::Same, lhs: c, rhs: null });
    o.emit(Op::Binary { dst: nb, op: Arith::Or, lhs: nb, rhs: Operand::Reg(nc), in_place: false });
    let any = as_int(o, nb);
    let one = int(o, 1);
    let (left, right) = (select(o, any, b, one), select(o, any, c, one));
    let result = o.reg();
    o.emit(Op::Binary { dst: result, op, lhs: left, rhs: Operand::Reg(right), in_place: false });
    let chosen = select(o, any, result, null);
    o.copy(a, chosen);
}

fn require_kind(o: &mut Out<'_>, ok: usize, kind: u8, message: usize, end: usize) {
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    let pair = o.regs(2);
    o.copy(pair, message);
    o.copy(pair + 1, nil);
    let list = o.reg();
    o.emit(Op::New { dst: list, kind: abi::LIST, items: vec![pair, pair + 1] });
    let at = as_int(o, ok);
    let chosen = o.reg();
    o.emit(Op::GetIndex { dst: chosen, on: list, key: at });
    o.emit(Op::BranchNil { test: chosen, when: true, empty: false, to: end });
    let kind = int(o, i64::from(kind));
    raise_kind(o, kind, chosen);
}

fn string_replace(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn bool_parse(o: &mut Out<'_>) -> (usize, usize) {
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

fn str_to_bool(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn str_to_bool_def(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn parse_integer_or(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let args = o.regs(4);
    o.copy(args, 0);
    o.constant(args + 1, Const::Nil);
    o.constant(args + 2, Const::Nil);
    o.copy(args + 3, 1);
    o.library(0, Intrinsic::ParseInteger, [args, args + 1, args + 2, args + 3]);
    Ok(())
}

fn str_to_unsigned_def(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn int_to_hex(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn uint_to_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn random_int(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let args = o.regs(2);
    o.constant(args, Const::Int(0));
    o.library(args + 1, Intrinsic::Max, [0, one]);
    o.emit(Op::Binary { dst: args + 1, op: Arith::Sub, lhs: args + 1, rhs: Operand::Reg(one), in_place: false });
    o.library(0, Intrinsic::RandomNext, [args, args + 1]);
    Ok(())
}

fn randomize(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let now = o.reg();
    o.library(now, Intrinsic::ClockWall, []);
    o.library(0, Intrinsic::RandomSeed, [now]);
    Ok(())
}

fn sleep(_o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    Ok(())
}

fn hi(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (eight, mask) = (int(o, 8), int(o, 255));
    let shifted = o.reg();
    o.emit(Op::Binary { dst: shifted, op: Arith::UShr, lhs: 0, rhs: Operand::Reg(eight), in_place: false });
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: shifted, rhs: Operand::Reg(mask), in_place: false });
    Ok(())
}

fn lo(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let mask = int(o, 255);
    o.emit(Op::Binary { dst: 0, op: Arith::And, lhs: 0, rhs: Operand::Reg(mask), in_place: false });
    Ok(())
}

fn field(o: &mut Out<'_>, object: usize, name: &str) -> usize {
    let key = o.reg();
    o.constant(key, Const::text(name));
    let value = o.reg();
    o.emit(Op::GetIndex { dst: value, on: object, key });
    value
}

fn set_field(o: &mut Out<'_>, object: usize, name: &str, value: usize) {
    let key = o.reg();
    o.constant(key, Const::text(name));
    o.emit(Op::SetIndex { on: object, key, src: value });
}

fn scratch(o: &mut Out<'_>, filled: bool) -> usize {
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

fn library_global(name: &str) -> Result<String, String> {
    library(name).map(library_name).ok_or_else(|| format!("missing library function {name}"))
}

fn call_library(o: &mut Out<'_>, name: &str, args: &[usize]) -> Result<usize, String> {
    let frame = o.regs(args.len() + 1);
    o.emit(Op::GetGlobal { dst: frame, name: library_global(name)?.as_str().into(), optional: false });
    for (k, &arg) in args.iter().enumerate() {
        o.copy(frame + 1 + k, arg);
    }
    o.emit(Op::Call { callee: frame, receiver: None, args: Args::run(frame + 1, args.len()), results: Results::one(frame) });
    Ok(frame)
}

fn sort_list(o: &mut Out<'_>, list: usize) {
    let args = o.regs(3);
    o.copy(args, list);
    o.constant(args + 1, Const::Nil);
    o.constant(args + 2, Const::Native(Intrinsic::TextUpper));
    let sorted = o.reg();
    o.library(sorted, Intrinsic::ListSort, [args, args + 1, args + 2]);
}

fn string_list_create(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn string_list_add(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn string_list_count(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    o.emit(Op::Length { dst: 0, src: items });
    Ok(())
}

fn string_list_free(_o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    Ok(())
}

fn string_list_clear(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let cleared = o.reg();
    o.library(cleared, Intrinsic::ListClear, [items]);
    Ok(())
}

fn string_list_sort(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    sort_list(o, items);
    Ok(())
}

fn string_list_sorted(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let sorted = field(o, 0, "sorted");
    o.copy(0, sorted);
    Ok(())
}

fn string_list_set_sorted(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    set_field(o, 0, "sorted", 1);
    let items = field(o, 0, "items");
    let on = as_int(o, 1);
    let empty = scratch(o, false);
    let target = select(o, on, empty, items);
    sort_list(o, target);
    Ok(())
}

fn string_list_delimiter(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "delimiter");
    o.copy(0, value);
    Ok(())
}

fn string_list_set_delimiter(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    set_field(o, 0, "delimiter", 1);
    Ok(())
}

fn string_list_quote(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "quote");
    o.copy(0, value);
    Ok(())
}

fn string_list_set_quote(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    set_field(o, 0, "quote", 1);
    Ok(())
}

fn string_list_strict(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "strict");
    o.copy(0, value);
    Ok(())
}

fn string_list_set_strict(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    set_field(o, 0, "strict", 1);
    Ok(())
}

fn list_index_ok(o: &mut Out<'_>, index: usize, list: usize) -> usize {
    let zero = int(o, 0);
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: list });
    let (low, high) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: low, op: Compare::Ge, lhs: index, rhs: zero });
    o.emit(Op::Compare { dst: high, op: Compare::Lt, lhs: index, rhs: len });
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: low, rhs: Operand::Reg(high), in_place: false });
    low
}

fn require_list_index(o: &mut Out<'_>, ok: usize, index: usize, end: usize) {
    let parts = o.regs(3);
    o.constant(parts, Const::text("List index out of bounds ("));
    o.emit(Op::Format { dst: parts + 1, src: index, quoted: false, spec: None });
    o.constant(parts + 2, Const::text(")"));
    let message = o.reg();
    o.emit(Op::Concat { dst: message, parts: vec![parts, parts + 1, parts + 2] });
    require_kind(o, ok, exc::EXCEPTION, message, end);
}

fn item_at(o: &mut Out<'_>, items: usize, index: usize) -> usize {
    let zero = int(o, 0);
    let clamped = o.reg();
    o.library(clamped, Intrinsic::Max, [index, zero]);
    let value = o.reg();
    o.library(value, Intrinsic::ListAt, [items, clamped]);
    let empty = o.reg();
    o.constant(empty, Const::text(""));
    or_default(o, value, empty)
}

fn string_list_get(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let value = item_at(o, items, 1);
    o.copy(0, value);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn string_list_set(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn string_list_name(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn string_list_value_from_index(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn string_list_set_value_from_index(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn value_of(o: &mut Out<'_>, item: usize) -> usize {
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

fn string_list_value(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn string_list_index_of_name(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let at = call_library(o, "%find", &[items, 1])?;
    o.copy(0, at);
    Ok(())
}

fn string_list_set_value(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn string_list_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn string_list_set_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn delimited_join(o: &mut Out<'_>, delimiter: usize, quote: usize, strict: usize) {
    let items = field(o, 0, "items");
    o.library(0, Intrinsic::TextJoinDelimited, [items, delimiter, quote, strict]);
}

fn string_list_comma_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (o.reg(), o.reg(), o.reg());
    o.constant(delimiter, Const::text(","));
    o.constant(quote, Const::text("\""));
    o.constant(strict, Const::Bool(false));
    delimited_join(o, delimiter, quote, strict);
    Ok(())
}

fn string_list_delimited_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (field(o, 0, "delimiter"), field(o, 0, "quote"), field(o, 0, "strict"));
    delimited_join(o, delimiter, quote, strict);
    Ok(())
}

fn replace_items(o: &mut Out<'_>, items: usize) {
    set_field(o, 0, "items", items);
    let sorted = field(o, 0, "sorted");
    let on = as_int(o, sorted);
    let empty = scratch(o, false);
    let sortable = select(o, on, empty, items);
    sort_list(o, sortable);
}

fn string_list_set_comma_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (o.reg(), o.reg(), o.reg());
    o.constant(delimiter, Const::text(","));
    o.constant(quote, Const::text("\""));
    o.constant(strict, Const::Bool(false));
    let items = o.reg();
    o.library(items, Intrinsic::TextParseDelimited, [1, delimiter, quote, strict]);
    replace_items(o, items);
    Ok(())
}

fn string_list_set_delimited_text(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (field(o, 0, "delimiter"), field(o, 0, "quote"), field(o, 0, "strict"));
    let items = o.reg();
    o.library(items, Intrinsic::TextParseDelimited, [1, delimiter, quote, strict]);
    replace_items(o, items);
    Ok(())
}

fn string_list_case_sensitive(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Bool(false));
    Ok(())
}

fn string_list_set_case_sensitive(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    let keep = o.reg();
    o.emit(Op::Truth { dst: keep, src: 1, negate: true });
    let message = o.reg();
    o.constant(message, Const::text("TStringList.CaseSensitive is not available in a standalone program"));
    require(o, keep, message, end);
    Ok(())
}

fn string_list_index_of(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn string_list_delete(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn string_list_insert(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn string_list_exchange(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn step(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    o.emit(Op::Binary { dst: 3, op: Arith::Add, lhs: 3, rhs: Operand::Reg(one), in_place: false });
    Ok(())
}

fn step_item(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    o.emit(Op::Binary { dst: 5, op: Arith::Add, lhs: 5, rhs: Operand::Reg(one), in_place: false });
    Ok(())
}

fn find_start(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.constant(2, Const::Int(-1));
    o.constant(3, Const::Int(0));
    o.emit(Op::Length { dst: 4, src: 0 });
    o.library(6, Intrinsic::TextUpper, [1]);
    Ok(())
}

fn find_test(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let zero = int(o, 0);
    let equals = o.reg();
    o.constant(equals, Const::text("="));
    let at = o.reg();
    o.library(at, Intrinsic::TextFind, [5, equals]);
    let has = o.reg();
    o.emit(Op::Compare { dst: has, op: Compare::Ge, lhs: at, rhs: zero });
    let stop = o.reg();
    o.library(stop, Intrinsic::Max, [at, zero]);
    let range = range(o, None, Some(stop));
    let key = o.reg();
    o.emit(Op::GetSlice { dst: key, on: 5, range: [range, range + 1, range + 2] });
    o.library(key, Intrinsic::TextUpper, [key]);
    let same = o.reg();
    o.emit(Op::Compare { dst: same, op: Compare::Eq, lhs: key, rhs: 6 });
    o.emit(Op::Binary { dst: 7, op: Arith::And, lhs: has, rhs: Operand::Reg(same), in_place: false });
    Ok(())
}

fn piece(b: &mut Builder<Runtime>, name: &str) -> Result<(), String> {
    let index = library(name).ok_or_else(|| format!("missing library function {name}"))?;
    b.ext(ex::LIBCALL, 0, 0, 0);
    b.aux(index as u32);
    Ok(())
}

fn scan_program(name: &str, arity: u8, accumulator: u8, start: &str, test: Option<&str>, last: &str) -> Result<Rc<Proto<Runtime>>, String> {
    let mut b = Builder::<Runtime>::new(name, arity, false);
    piece(&mut b, start)?;
    let top = b.pc();
    let done = b.cmp_jump(Core::JumpIfGe, 3 + u8::from(test.is_none()) * 2, 4 + u8::from(test.is_none()) * 2, false);
    let counter = 3 + u8::from(test.is_none()) * 2;
    let item = if test.is_some() { 5 } else { 7 };
    b.abc(Core::GetIndex, item, 0, counter);
    let found = match test {
        Some(test) => {
            piece(&mut b, test)?;
            Some(b.jump(Core::JumpIf, 7))
        }
        None => {
            piece(&mut b, last)?;
            None
        }
    };
    if test.is_some() {
        piece(&mut b, "%step")?;
    } else {
        piece(&mut b, "%step_item")?;
    }
    b.jump_to(Core::JumpBack, 0, None, top).map_err(|e| e.to_string())?;
    if let Some(found) = found {
        b.here(found).map_err(|e| e.to_string())?;
        b.abc(Core::Move, accumulator, counter, 0);
    }
    b.here(done).map_err(|e| e.to_string())?;
    b.abc(Core::Return, accumulator, 2, 0);
    let data = PasProto { name: name.into(), cols: vec![] };
    b.finish_with_ext_regs(data, |_| 10).map(Rc::new).map_err(|e| e.to_string())
}

fn find_program(name: &str, arity: u8) -> Result<Rc<Proto<Runtime>>, String> {
    scan_program(name, arity, 2, "%find_start", Some("%find_test"), "")
}

fn dependencies(name: &str) -> &'static [&'static str] {
    match name {
        "@values" | "@set_values" | "@index_of_name" => &["%find"],
        "encodedatetime" => &["encodedate", "encodetime"],
        _ => &[],
    }
}

fn parse_checked(o: &mut Out<'_>, end: usize, integer: bool, unsigned: bool) -> Result<(), String> {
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

fn str_to_integer(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    parse_checked(o, end, true, false)
}

fn str_to_unsigned(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    parse_checked(o, end, true, true)
}

fn str_to_float(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    parse_checked(o, end, false, false)
}

fn var_type(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn array_index_ok(o: &mut Out<'_>, index: usize, array: usize) -> usize {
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

fn require_array_index(o: &mut Out<'_>, ok: usize, end: usize) {
    let message = o.reg();
    o.constant(message, Const::text("Out of range"));
    require_kind(o, ok, exc::OUT_OF_RANGE, message, end);
}

fn var_array_get(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn var_array_set(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

const UNIX_DELTA: f64 = 25_569.0;
const SECONDS_PER_DAY: f64 = 86_400.0;

fn in_range(o: &mut Out<'_>, x: usize, below: i64) -> usize {
    let (zero, limit) = (int(o, 0), int(o, below));
    let (low, high) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: low, op: Compare::Ge, lhs: x, rhs: zero });
    o.emit(Op::Compare { dst: high, op: Compare::Lt, lhs: x, rhs: limit });
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: low, rhs: Operand::Reg(high), in_place: false });
    low
}

fn checked_date(o: &mut Out<'_>) -> (usize, usize) {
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

fn checked_time(o: &mut Out<'_>) -> (usize, usize) {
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

fn encode_date(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    let (value, real) = checked_date(o);
    o.copy(0, value);
    let message = o.reg();
    o.constant(message, Const::text("Invalid argument to date encode"));
    require(o, real, message, end);
    Ok(())
}

fn encode_time(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    let (value, real) = checked_time(o);
    o.copy(0, value);
    let message = o.reg();
    o.constant(message, Const::text("Invalid argument to time encode"));
    require(o, real, message, end);
    Ok(())
}

fn encode_date_time(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn store_if(o: &mut Out<'_>, ok: usize, value: usize, target: usize) {
    let (key, container) = reference(o, target);
    let ok = as_int(o, ok);
    let held = scratch(o, true);
    let zero = int(o, 0);
    let chosen = select(o, ok, held, container);
    let at = select(o, ok, zero, key);
    o.emit(Op::SetIndex { on: chosen, key: at, src: value });
}

fn try_encode_date(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (value, real) = checked_date(o);
    store_if(o, real, value, 3);
    o.copy(0, real);
    Ok(())
}

fn try_encode_time(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (value, real) = checked_time(o);
    store_if(o, real, value, 4);
    o.copy(0, real);
    Ok(())
}

fn date_field_of(o: &mut Out<'_>, value: usize, field: i64) -> usize {
    let (code, origin) = (int(o, field), o.reg());
    o.constant(origin, Const::Int(-(UNIX_DELTA as i64)));
    let out = o.reg();
    o.library(out, Intrinsic::DateField, [value, code, origin]);
    out
}

macro_rules! date_part {
    ($name:ident, $field:expr) => {
        fn $name(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn decode_into(o: &mut Out<'_>, fields: &[i64]) {
    for (k, &field) in fields.iter().enumerate() {
        let part = date_field_of(o, 0, field);
        let (key, container) = reference(o, 1 + k);
        o.emit(Op::SetIndex { on: container, key, src: part });
    }
}

fn decode_date(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    decode_into(o, &[0, 1, 2]);
    Ok(())
}

fn decode_time(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    decode_into(o, &[4, 5, 6, 7]);
    Ok(())
}

fn date_of(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let days = date_field_of(o, 0, 8);
    let one = o.reg();
    o.constant(one, Const::Num(1.0));
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: days, rhs: Operand::Reg(one), in_place: false });
    Ok(())
}

fn time_of(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let ms = date_field_of(o, 0, 9);
    let day = o.reg();
    o.constant(day, Const::Num(SECONDS_PER_DAY * 1000.0));
    o.emit(Op::Binary { dst: 0, op: Arith::Div, lhs: ms, rhs: Operand::Reg(day), in_place: false });
    Ok(())
}

fn is_leap_year(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn shift_by(o: &mut Out<'_>, unit: i64) {
    let one = int(o, 1);
    let amount = or_default(o, 1, one);
    let unit = int(o, unit);
    o.library(0, Intrinsic::DateShift, [0, amount, unit]);
}

fn inc_day(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let amount = or_default(o, 1, one);
    o.emit(Op::Binary { dst: 0, op: Arith::Add, lhs: 0, rhs: Operand::Reg(amount), in_place: false });
    Ok(())
}

fn inc_hour(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    shift_by(o, 3_600_000);
    Ok(())
}

fn inc_minute(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    shift_by(o, 60_000);
    Ok(())
}

fn inc_second(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    shift_by(o, 1000);
    Ok(())
}

fn inc_milli_second(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    shift_by(o, 1);
    Ok(())
}

fn inc_month(o: &mut Out<'_>, end: usize) -> Result<(), String> {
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

fn between(o: &mut Out<'_>, unit: i64) {
    let unit = int(o, unit);
    o.library(0, Intrinsic::DateBetween, [0, 1, unit]);
}

fn days_between(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    between(o, 86_400_000);
    Ok(())
}

fn hours_between(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    between(o, 3_600_000);
    Ok(())
}

fn minutes_between(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    between(o, 60_000);
    Ok(())
}

fn seconds_between(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    between(o, 1000);
    Ok(())
}

fn date_time_to_unix(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    let seconds = o.reg();
    o.emit(Op::Binary { dst: seconds, op: Arith::Sub, lhs: 0, rhs: Operand::Reg(delta), in_place: false });
    o.emit(Op::Binary { dst: seconds, op: Arith::Mul, lhs: seconds, rhs: Operand::Reg(day), in_place: false });
    o.library(0, Intrinsic::RoundAway, [seconds]);
    Ok(())
}

fn unix_to_date_time(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    let days = o.reg();
    o.emit(Op::Binary { dst: days, op: Arith::Div, lhs: 0, rhs: Operand::Reg(day), in_place: false });
    o.emit(Op::Binary { dst: 0, op: Arith::Add, lhs: days, rhs: Operand::Reg(delta), in_place: false });
    Ok(())
}

fn render_pattern(o: &mut Out<'_>, pattern: &str, value: usize) -> usize {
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

fn date_to_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let shown = render_pattern(o, "yyyy-mm-dd", 0);
    o.copy(0, shown);
    Ok(())
}

fn time_to_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let shown = render_pattern(o, "hh:nn:ss", 0);
    o.copy(0, shown);
    Ok(())
}

fn date_time_to_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn format_date_time(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.reg(), o.reg());
    o.constant(delta, Const::Num(UNIX_DELTA));
    o.constant(day, Const::Num(SECONDS_PER_DAY));
    let seconds = o.reg();
    o.emit(Op::Binary { dst: seconds, op: Arith::Sub, lhs: 1, rhs: Operand::Reg(delta), in_place: false });
    o.emit(Op::Binary { dst: seconds, op: Arith::Mul, lhs: seconds, rhs: Operand::Reg(day), in_place: false });
    o.library(0, Intrinsic::DateFormat, [0, seconds]);
    Ok(())
}

fn log_n(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let (x, base) = (o.reg(), o.reg());
    o.library(x, Intrinsic::Log, [1]);
    o.library(base, Intrinsic::Log, [0]);
    o.emit(Op::Binary { dst: 0, op: Arith::Div, lhs: x, rhs: Operand::Reg(base), in_place: false });
    Ok(())
}

fn delete(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn insert(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn bool_to_str(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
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

fn sqr(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.emit(Op::Binary { dst: 0, op: Arith::Mul, lhs: 0, rhs: Operand::Reg(0), in_place: false });
    Ok(())
}

fn frac(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let whole = o.reg();
    o.library(whole, Intrinsic::Truncate, [0]);
    o.emit(Op::Binary { dst: 0, op: Arith::Sub, lhs: 0, rhs: Operand::Reg(whole), in_place: false });
    Ok(())
}

fn pi(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Num(std::f64::consts::PI));
    Ok(())
}

fn odd(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let one = int(o, 1);
    let zero = int(o, 0);
    let low = o.reg();
    o.emit(Op::Binary { dst: low, op: Arith::And, lhs: 0, rhs: Operand::Reg(one), in_place: false });
    o.emit(Op::Compare { dst: 0, op: Compare::Ne, lhs: low, rhs: zero });
    Ok(())
}

fn raise_kind(o: &mut Out<'_>, kind: usize, message: usize) {
    let pair = o.regs(2);
    o.emit(Op::GetGlobal { dst: pair, name: CLASS.into(), optional: false });
    o.copy(pair + 1, message);
    o.emit(Op::Construct { dst: pair, class: pair, args: vec![pair + 1] });
    let base = int(o, USER_BASE);
    let code = o.reg();
    o.emit(Op::Binary { dst: code, op: Arith::Add, lhs: kind, rhs: Operand::Reg(base), in_place: false });
    o.emit(Op::SetField { on: pair, name: "code".into(), src: code });
    o.emit(Op::SetField { on: pair, name: "message".into(), src: message });
    o.emit(Op::Throw { value: pair, keeps_frames: false });
}

fn raise_exception(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    raise_kind(o, 0, 1);
    Ok(())
}

fn raise_last_exception(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    let pending = global(o, EXCEPTION);
    o.emit(Op::BranchNil { test: pending, when: true, empty: false, to: end });
    o.emit(Op::Throw { value: pending, keeps_frames: false });
    Ok(())
}

fn exception_type(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    o.constant(0, Const::Int(i64::from(exc::NO_ERROR)));
    let pending = global(o, EXCEPTION);
    o.emit(Op::BranchNil { test: pending, when: true, empty: false, to: end });
    let code = o.reg();
    o.emit(Op::GetField { dst: code, on: pending, name: "code".into(), called: false });
    let kinds = global(o, KINDS);
    let fallback = int(o, i64::from(exc::INTERNAL_ERROR));
    o.library(0, Intrinsic::MapGetOr, [kinds, code, fallback]);
    Ok(())
}

fn exception_param(o: &mut Out<'_>, end: usize) -> Result<(), String> {
    o.constant(0, Const::text(""));
    let pending = global(o, EXCEPTION);
    o.emit(Op::BranchNil { test: pending, when: true, empty: false, to: end });
    let code = o.reg();
    o.emit(Op::GetField { dst: code, on: pending, name: "code".into(), called: false });
    let base = int(o, USER_BASE);
    let user = o.reg();
    o.emit(Op::Compare { dst: user, op: Compare::Ge, lhs: code, rhs: base });
    let user = as_int(o, user);
    let message = o.reg();
    o.emit(Op::GetField { dst: message, on: pending, name: "message".into(), called: false });
    o.library(0, Intrinsic::TextRepeat, [message, user]);
    Ok(())
}

fn exception_to_string(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let empty = o.reg();
    o.constant(empty, Const::text(""));
    let (one, two) = (int(o, 1), int(o, 2));
    let mut looked = [0usize; 4];
    for (slot, (name, default)) in [(TEXTS, empty), (OPEN, empty), (CLOSE, empty), (JOINS, one)].into_iter().enumerate() {
        let table = global(o, name);
        looked[slot] = o.reg();
        o.library(looked[slot], Intrinsic::MapGetOr, [table, 0, default]);
    }
    let [prefix, open, close, mode] = looked;
    let len = o.reg();
    o.emit(Op::Length { dst: len, src: 1 });
    let given = o.reg();
    o.library(given, Intrinsic::Min, [len, one]);
    let (always, optional) = (o.reg(), o.reg());
    o.emit(Op::Compare { dst: always, op: Compare::Eq, lhs: mode, rhs: one });
    let always = as_int(o, always);
    o.emit(Op::Compare { dst: optional, op: Compare::Eq, lhs: mode, rhs: two });
    let optional = as_int(o, optional);
    o.emit(Op::Binary { dst: optional, op: Arith::Mul, lhs: optional, rhs: Operand::Reg(given), in_place: false });
    let joined = o.reg();
    o.emit(Op::Binary { dst: joined, op: Arith::Add, lhs: always, rhs: Operand::Reg(optional), in_place: false });
    let parts = o.regs(4);
    o.copy(parts, prefix);
    o.library(parts + 1, Intrinsic::TextRepeat, [open, joined]);
    o.library(parts + 2, Intrinsic::TextRepeat, [1, joined]);
    o.library(parts + 3, Intrinsic::TextRepeat, [close, joined]);
    o.emit(Op::Concat { dst: 0, parts: vec![parts, parts + 1, parts + 2, parts + 3] });
    Ok(())
}

fn exception_proc(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Int(0));
    Ok(())
}

fn var_is_empty(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let nil = o.reg();
    o.constant(nil, Const::Nil);
    o.emit(Op::Compare { dst: 0, op: Compare::Same, lhs: 0, rhs: nil });
    Ok(())
}

fn var_is_null(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    let null = o.reg();
    o.constant(null, Const::Null);
    o.emit(Op::Compare { dst: 0, op: Compare::Same, lhs: 0, rhs: null });
    Ok(())
}

fn null(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Null);
    Ok(())
}

fn unassigned(o: &mut Out<'_>, _end: usize) -> Result<(), String> {
    o.constant(0, Const::Nil);
    Ok(())
}

fn runtime_kinds() -> Vec<(u32, u8)> {
    vec![
        (base::BOUNDS, exc::OUT_OF_RANGE),
        (base::MISSING, exc::OUT_OF_RANGE),
        (abi::OVERFLOW, exc::OUT_OF_RANGE),
        (base::TYPE, exc::TYPE_MISMATCH),
        (base::ENCODING, exc::TYPE_MISMATCH),
        (abi::MALFORMED, exc::TYPE_MISMATCH),
        (abi::ZERO_DIVISION, exc::DIVIDE_BY_ZERO),
        (abi::DOMAIN, exc::MATH_ERROR),
        (base::ALLOCATION, exc::OUT_OF_MEMORY),
        (abi::STACK_LIMIT, exc::OUT_OF_STACK_RANGE),
        (abi::NOT_CALLABLE, exc::COULD_NOT_CALL_PROC),
        (abi::ARITY, exc::COULD_NOT_CALL_PROC),
        (base::SIGNATURE, exc::COULD_NOT_CALL_PROC),
        (base::METHOD, exc::COULD_NOT_CALL_PROC),
    ]
}

struct Shape {
    prefix: String,
    open: String,
    close: String,
    mode: i64,
}

/// The text of an exception kind: `prefix`, then `open`, the parameter and `close` when `mode` is
/// 1 (always) or 2 (only for a non-empty parameter).
fn exception_text(kind: u8) -> Shape {
    let marked = ops::exc_text(kind, MARK);
    let Some((before, after)) = marked.split_once(MARK) else {
        return Shape { prefix: marked, open: String::new(), close: String::new(), mode: 0 };
    };
    let bare = ops::exc_text(kind, "");
    match before.strip_prefix(bare.as_str()) {
        Some(open) if format!("{before}{after}") != bare => {
            Shape { prefix: bare, open: open.to_string(), close: after.to_string(), mode: 2 }
        }
        _ => Shape { prefix: before.to_string(), open: String::new(), close: after.to_string(), mode: 1 },
    }
}

fn fields(v: &Value) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(field) = ops::field_get(v, out.len()) {
        out.push(field);
    }
    out
}

fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Char(x), Value::Char(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x.as_str() == y.as_str(),
        (Value::Array(_), Value::Array(_)) => {
            let (x, y) = (ops::items(a), ops::items(b));
            x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| same(p, q))
        }
        (Value::Record(_), Value::Record(_)) => {
            let (x, y) = (fields(a), fields(b));
            x.len() == y.len() && x.iter().zip(&y).all(|(p, q)| same(p, q))
        }
        (Value::Set(_), Value::Set(_)) => ops::set_bits(a).ok() == ops::set_bits(b).ok(),
        _ => false,
    }
}

fn closure_proto(v: &Value) -> Option<Rc<Proto<Runtime>>> {
    match Runtime::callee(v) {
        Callee::Closure(c) => Some(c.proto.clone()),
        _ => None,
    }
}

fn narrow(o: &mut Out<'_>, a: usize, b: usize, mask: i64, sign: Option<i64>) {
    let t = o.reg();
    o.emit(Op::Convert { dst: t, src: b, to: abi::INT, narrow: Narrow::Wrap });
    let m = int(o, mask);
    match sign {
        None => o.emit(Op::Binary { dst: a, op: Arith::And, lhs: t, rhs: Operand::Reg(m), in_place: false }),
        Some(bit) => {
            let h = int(o, bit);
            o.emit(Op::Binary { dst: t, op: Arith::And, lhs: t, rhs: Operand::Reg(m), in_place: false });
            o.emit(Op::Binary { dst: t, op: Arith::Xor, lhs: t, rhs: Operand::Reg(h), in_place: false });
            o.emit(Op::Binary { dst: a, op: Arith::Sub, lhs: t, rhs: Operand::Reg(h), in_place: false });
        }
    }
}

fn convert(o: &mut Out<'_>, a: usize, b: usize, conv: Conv) {
    match conv {
        Conv::U8 => narrow(o, a, b, 0xff, None),
        Conv::I8 => narrow(o, a, b, 0xff, Some(0x80)),
        Conv::U16 => narrow(o, a, b, 0xffff, None),
        Conv::I16 => narrow(o, a, b, 0xffff, Some(0x8000)),
        Conv::U32 => narrow(o, a, b, 0xffff_ffff, None),
        Conv::I32 => narrow(o, a, b, 0xffff_ffff, Some(0x8000_0000)),
        Conv::I64 | Conv::Ord | Conv::OrdBool => o.emit(Op::Convert { dst: a, src: b, to: abi::INT, narrow: Narrow::Wrap }),
        Conv::F64 => o.emit(Op::Convert { dst: a, src: b, to: abi::NUM, narrow: Narrow::Wrap }),
        Conv::F32 => {
            let t = o.reg();
            o.emit(Op::Convert { dst: t, src: b, to: abi::FLOAT32, narrow: Narrow::Wrap });
            o.emit(Op::Convert { dst: a, src: t, to: abi::NUM, narrow: Narrow::Wrap });
        }
        Conv::Currency => {
            let t = o.reg();
            o.emit(Op::Convert { dst: t, src: b, to: abi::NUM, narrow: Narrow::Wrap });
            let scale = o.reg();
            o.constant(scale, Const::Num(10000.0));
            o.emit(Op::Binary { dst: t, op: Arith::Mul, lhs: t, rhs: Operand::Reg(scale), in_place: false });
            o.library(t, Intrinsic::RoundAway, [t]);
            o.emit(Op::Binary { dst: a, op: Arith::Div, lhs: t, rhs: Operand::Reg(scale), in_place: false });
        }
        Conv::Bool => o.emit(Op::Convert { dst: a, src: b, to: abi::BOOL, narrow: Narrow::Wrap }),
        Conv::Char => o.library(a, Intrinsic::TextFromUnits, [b]),
        Conv::CharOf => o.copy(a, b),
        Conv::Str => o.emit(Op::Format { dst: a, src: b, quoted: false, spec: None }),
        Conv::OrdChar => {
            let zero = int(o, 0);
            o.library(a, Intrinsic::TextUnitAt, [b, zero]);
        }
    }
}

fn reference(o: &mut Out<'_>, r: usize) -> (usize, usize) {
    let (zero, one) = (int(o, 0), int(o, 1));
    let (key, container) = (o.reg(), o.reg());
    o.emit(Op::GetIndex { dst: key, on: r, key: zero });
    o.emit(Op::GetIndex { dst: container, on: r, key: one });
    (key, container)
}

fn cell_get(o: &mut Out<'_>, dst: usize, cell: usize) {
    let (zero, one) = (int(o, 0), int(o, 1));
    let boxed = o.reg();
    o.emit(Op::GetIndex { dst: boxed, on: cell, key: one });
    o.emit(Op::GetIndex { dst, on: boxed, key: zero });
}

fn cell_set(o: &mut Out<'_>, value: usize, cell: usize) {
    let (zero, one) = (int(o, 0), int(o, 1));
    let boxed = o.reg();
    o.emit(Op::GetIndex { dst: boxed, on: cell, key: one });
    o.emit(Op::SetIndex { on: boxed, key: zero, src: value });
}

fn table(o: &mut Out<'_>, name: &str, pairs: Vec<(Const, Const)>) {
    let mark = o.mark();
    let count = pairs.len();
    let first = o.regs(count * 2);
    for (k, (key, value)) in pairs.into_iter().enumerate() {
        o.constant(first + 2 * k, key);
        o.constant(first + 2 * k + 1, value);
    }
    let map = o.reg();
    o.emit(Op::New { dst: map, kind: abi::MAP, items: run(first, 2 * count) });
    o.emit(Op::SetGlobal { name: name.into(), src: map });
    o.release(mark);
}

struct Standalone {
    globals: Vec<Value>,
    wrappers: Vec<(usize, Rc<Proto<Runtime>>)>,
}

impl Standalone {
    fn is_proc(&self, slot: usize) -> bool {
        self.globals.get(slot).is_some_and(|v| matches!(Runtime::callee(v), Callee::Closure(_)))
    }

    fn variable(&self, slot: usize, what: &str) -> Result<(), String> {
        if slot >= self.globals.len() {
            return Err(format!("Pascal global {slot} is out of range"));
        }
        if self.is_proc(slot) {
            return Err(format!("{what} of a Pascal procedure is not supported in a standalone program"));
        }
        Ok(())
    }

    fn scalar(&self, v: &Value) -> Option<Const> {
        Some(match v {
            Value::Nil => Const::Nil,
            Value::Null => Const::Null,
            Value::Bool(b) => Const::Bool(*b),
            Value::Int(n) => Const::Int(*n),
            Value::Float(x) => Const::Num(*x),
            Value::Str(s) => Const::Text(s.as_str().as_bytes().to_vec()),
            Value::Char(c) => Const::Text(ops::chars_to_string(&[*c]).into_bytes()),
            _ => return None,
        })
    }

    fn native_global(&self, o: &mut Out<'_>, v: &Value, dst: usize) -> Result<(), String> {
        let Some(native) = crate::cli::native(v) else {
            return Err("a Pascal procedure constant is not supported in a standalone program".into());
        };
        match library(&native_key(native)) {
            Some(index) => {
                o.emit(Op::GetGlobal { dst, name: library_name(index).as_str().into(), optional: false });
                Ok(())
            }
            None => Err(format!("Pascal function {} has no standalone implementation", native.name)),
        }
    }

    fn build(&self, o: &mut Out<'_>, v: &Value, dst: usize) -> Result<(), String> {
        match v {
            Value::Str(_) | Value::Char(_) if surrogates(v) => {
                let units = unit_list(v);
                let mark = o.mark();
                let first = o.regs(units.len());
                for (k, unit) in units.iter().enumerate() {
                    o.constant(first + k, Const::Int(i64::from(*unit)));
                }
                o.library(dst, Intrinsic::TextFromUnits, run(first, units.len()));
                o.release(mark);
                Ok(())
            }
            Value::Array(_) => self.sequence(o, &ops::items(v), dst),
            Value::Record(_) => self.sequence(o, &fields(v), dst),
            Value::Set(_) => self.set(o, v, dst),
            Value::Func(_) => self.native_global(o, v, dst),
            Value::Host(_) | Value::Cell(_) | Value::Ref(_) | Value::Exc(_) => {
                Err("a Pascal host object is not available in a standalone program".into())
            }
            other => {
                let value = self.scalar(other).ok_or("unsupported Pascal constant")?;
                o.constant(dst, value);
                Ok(())
            }
        }
    }

    fn sequence(&self, o: &mut Out<'_>, items: &[Value], dst: usize) -> Result<(), String> {
        let mark = o.mark();
        if items.len() > 1 && items.iter().all(|v| same(v, &items[0])) {
            let count = int(o, items.len() as i64);
            let element = o.reg();
            self.build(o, &items[0], element)?;
            o.emit(Op::NewRepeated { dst, kind: abi::VALUE, count, fill: element });
        } else if items.len() <= MAX_LITERAL {
            let first = o.regs(items.len());
            for (k, item) in items.iter().enumerate() {
                self.build(o, item, first + k)?;
            }
            o.emit(Op::New { dst, kind: abi::VALUE, items: run(first, items.len()) });
        } else {
            return Err(format!("a Pascal constant of {} different elements is too large", items.len()));
        }
        o.release(mark);
        Ok(())
    }

    fn set(&self, o: &mut Out<'_>, v: &Value, dst: usize) -> Result<(), String> {
        let bits = ops::set_bits(v).map_err(|_| "invalid Pascal set constant".to_string())?;
        let members: Vec<i64> = (0..256).filter(|&n| bits.has(n)).collect();
        let mark = o.mark();
        let acc = o.reg();
        o.emit(Op::New { dst: acc, kind: abi::SET, items: vec![] });
        for chunk in members.chunks(64) {
            let inner = o.mark();
            let first = o.regs(chunk.len());
            for (k, &n) in chunk.iter().enumerate() {
                o.constant(first + k, Const::Int(n));
            }
            let part = o.reg();
            o.emit(Op::New { dst: part, kind: abi::SET, items: run(first, chunk.len()) });
            o.library(acc, Intrinsic::SetUnion, [acc, part]);
            o.release(inner);
        }
        o.copy(dst, acc);
        o.release(mark);
        Ok(())
    }

    fn init(&self, o: &mut Out<'_>) -> Result<(), String> {
        let list = o.reg();
        let count = int(o, self.globals.len() as i64);
        let nil = o.reg();
        o.constant(nil, Const::Nil);
        o.emit(Op::NewRepeated { dst: list, kind: abi::LIST, count, fill: nil });
        o.emit(Op::SetGlobal { name: GLOBALS.into(), src: list });
        for (slot, v) in self.globals.iter().enumerate() {
            if self.is_proc(slot) || matches!(v, Value::Nil) {
                continue;
            }
            let mark = o.mark();
            let value = o.reg();
            self.build(o, v, value)?;
            let key = int(o, slot as i64);
            o.emit(Op::SetIndex { on: list, key, src: value });
            o.release(mark);
        }
        let kinds: Vec<(Const, Const)> = runtime_kinds()
            .into_iter()
            .map(|(code, kind)| (i64::from(code), i64::from(kind)))
            .chain((0..=exc::CUSTOM_ERROR).map(|kind| (USER_BASE + i64::from(kind), i64::from(kind))))
            .map(|(code, kind)| (Const::Int(code), Const::Int(kind)))
            .collect();
        table(o, KINDS, kinds);
        let codes = [(0, 0), (1, 1), (3, 11), (4, 3), (5, 5), (16 + i64::from(abi::ON_TEXT), 0x102), (16 + i64::from(abi::ON_LIST), 0x200C)];
        table(o, VARTYPES, codes.into_iter().map(|(tag, code)| (Const::Int(tag), Const::Int(code))).collect());
        let shapes: Vec<(Const, Shape)> =
            (0..=exc::CUSTOM_ERROR).map(|kind| (Const::Int(i64::from(kind)), exception_text(kind))).collect();
        let pick = |field: fn(&Shape) -> Const| shapes.iter().map(|(kind, shape)| (kind.clone(), field(shape))).collect();
        table(o, TEXTS, pick(|s| Const::text(&s.prefix)));
        table(o, OPEN, pick(|s| Const::text(&s.open)));
        table(o, CLOSE, pick(|s| Const::text(&s.close)));
        table(o, JOINS, pick(|s| Const::Int(s.mode)));
        o.constant(nil, Const::Nil);
        o.emit(Op::SetGlobal { name: EXCEPTION.into(), src: nil });
        Ok(())
    }

    fn lower_ext(&self, _p: &Proto<Runtime>, pc: usize, i: &Insn, o: &mut Out<'_>) -> Result<(), String> {
        let (a, b, c) = (i.a(), i.b(), i.c());
        let aux = i.aux as usize;
        match i.opcode() {
            ex::LDGLOB => {
                if aux >= self.globals.len() {
                    return Err(format!("Pascal global {aux} is out of range"));
                }
                if self.is_proc(aux) {
                    o.emit(Op::GetGlobal { dst: a, name: proc_name(aux).as_str().into(), optional: false });
                } else {
                    let list = global(o, GLOBALS);
                    let key = int(o, aux as i64);
                    o.emit(Op::GetIndex { dst: a, on: list, key });
                }
            }
            ex::STGLOB => {
                self.variable(aux, "assignment")?;
                let list = global(o, GLOBALS);
                let key = int(o, aux as i64);
                o.emit(Op::SetIndex { on: list, key, src: a });
            }
            ex::CONV => {
                let conv = *Conv::ALL.get(c).ok_or("invalid Pascal conversion")?;
                convert(o, a, b, conv);
            }
            ex::NOTNULL => {
                let null = o.reg();
                o.constant(null, Const::Null);
                let holds = o.reg();
                o.emit(Op::Compare { dst: holds, op: Compare::Same, lhs: a, rhs: null });
                o.emit(Op::Truth { dst: holds, src: holds, negate: true });
                let message = o.reg();
                o.constant(message, Const::text(""));
                require_kind(o, holds, exc::NULL_VARIANT_ERROR, message, pc + usize::from(i.len));
            }
            ex::BITS | ex::BOOLBITS => match Bits::from_u32(i.aux.min(4)) {
                Bits::And => o.emit(Op::Binary { dst: a, op: Arith::And, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                Bits::Or => o.emit(Op::Binary { dst: a, op: Arith::Or, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                Bits::Xor => o.emit(Op::Binary { dst: a, op: Arith::Xor, lhs: b, rhs: Operand::Reg(c), in_place: false }),
                shift => {
                    let mask = int(o, 63);
                    let count = o.reg();
                    o.emit(Op::Binary { dst: count, op: Arith::And, lhs: c, rhs: Operand::Reg(mask), in_place: false });
                    let op = if shift == Bits::Shl { Arith::Shl } else { Arith::UShr };
                    o.emit(Op::Binary { dst: a, op, lhs: b, rhs: Operand::Reg(count), in_place: false });
                }
            },
            ex::NOT => o.emit(Op::Invert { dst: a, src: b }),
            ex::NOTB => o.emit(Op::Truth { dst: a, src: b, negate: true }),
            ex::COPY => o.emit(Op::CopyValue { dst: a, src: b }),
            ex::FIELD => {
                let key = int(o, aux as i64);
                o.emit(Op::GetIndex { dst: a, on: b, key });
            }
            ex::SETFIELD => {
                let key = int(o, aux as i64);
                o.emit(Op::SetIndex { on: b, key, src: a });
            }
            ex::REFEL => {
                let pair = o.regs(2);
                o.copy(pair, c);
                o.copy(pair + 1, b);
                o.emit(Op::New { dst: a, kind: abi::LIST, items: vec![pair, pair + 1] });
            }
            ex::REFFLD => {
                let pair = o.regs(2);
                o.constant(pair, Const::Int(aux as i64));
                o.copy(pair + 1, b);
                o.emit(Op::New { dst: a, kind: abi::LIST, items: vec![pair, pair + 1] });
            }
            ex::REFGLOB => {
                self.variable(aux, "a reference")?;
                let pair = o.regs(2);
                o.constant(pair, Const::Int(aux as i64));
                o.emit(Op::GetGlobal { dst: pair + 1, name: GLOBALS.into(), optional: false });
                o.emit(Op::New { dst: a, kind: abi::LIST, items: vec![pair, pair + 1] });
            }
            ex::REFGET => {
                let (key, container) = reference(o, b);
                o.emit(Op::GetIndex { dst: a, on: container, key });
            }
            ex::REFSET => {
                let (key, container) = reference(o, a);
                o.emit(Op::SetIndex { on: container, key, src: b });
            }
            ex::STRGET => {
                let one = int(o, 1);
                let k = o.reg();
                o.emit(Op::Binary { dst: k, op: Arith::Sub, lhs: c, rhs: Operand::Reg(one), in_place: false });
                o.emit(Op::GetIndex { dst: a, on: b, key: k });
            }
            ex::STRSET => {
                let one = int(o, 1);
                let k = o.reg();
                o.emit(Op::Binary { dst: k, op: Arith::Sub, lhs: b, rhs: Operand::Reg(one), in_place: false });
                let probe = o.reg();
                o.emit(Op::GetIndex { dst: probe, on: a, key: k });
                let head = range(o, None, Some(k));
                let parts = o.regs(3);
                o.emit(Op::GetSlice { dst: parts, on: a, range: [head, head + 1, head + 2] });
                o.copy(parts + 1, c);
                let tail = o.regs(3);
                o.emit(Op::Binary { dst: tail, op: Arith::Add, lhs: k, rhs: Operand::Reg(one), in_place: false });
                o.constant(tail + 1, Const::Nil);
                o.constant(tail + 2, Const::Nil);
                o.emit(Op::GetSlice { dst: parts + 2, on: a, range: [tail, tail + 1, tail + 2] });
                o.emit(Op::Concat { dst: a, parts: vec![parts, parts + 1, parts + 2] });
            }
            ex::MKARR => o.emit(Op::New { dst: a, kind: abi::LIST, items: run(b, c) }),
            ex::MKSTATIC => o.emit(Op::New { dst: a, kind: abi::VALUE, items: run(b, c) }),
            ex::MKSET => {
                let acc = o.reg();
                o.emit(Op::New { dst: acc, kind: abi::SET, items: vec![] });
                let one = int(o, 1);
                for k in 0..c {
                    let mark = o.mark();
                    let bounds = o.regs(2);
                    o.copy(bounds, b + 2 * k);
                    o.emit(Op::Binary { dst: bounds + 1, op: Arith::Add, lhs: b + 2 * k + 1, rhs: Operand::Reg(one), in_place: false });
                    let run = o.reg();
                    o.library(run, Intrinsic::Range, [bounds, bounds + 1]);
                    o.library(run, Intrinsic::SetFrom, [run]);
                    o.library(acc, Intrinsic::SetUnion, [acc, run]);
                    o.release(mark);
                }
                o.copy(a, acc);
            }
            ex::IN => o.emit(Op::Contains { dst: a, item: b, on: c }),
            ex::SETOP => {
                let op = match i.aux {
                    0 => Arith::Or,
                    1 => Arith::Sub,
                    _ => Arith::And,
                };
                o.emit(Op::Binary { dst: a, op, lhs: b, rhs: Operand::Reg(c), in_place: false });
            }
            ex::SETBIT => {
                let single = o.reg();
                o.emit(Op::New { dst: single, kind: abi::SET, items: vec![b] });
                let op = if i.aux == 1 { Arith::Or } else { Arith::Sub };
                o.emit(Op::Binary { dst: a, op, lhs: a, rhs: Operand::Reg(single), in_place: false });
            }
            ex::THROW => o.emit(Op::Throw { value: a, keeps_frames: false }),
            ex::CATCH => o.emit(Op::SetGlobal { name: EXCEPTION.into(), src: a }),
            ex::LENGTH => o.emit(Op::Length { dst: a, src: b }),
            ex::SETLEN => {
                let zero = int(o, 0);
                let len = o.reg();
                o.emit(Op::Length { dst: len, src: a });
                let keep = o.reg();
                o.library(keep, Intrinsic::Min, [len, b]);
                o.library(keep, Intrinsic::Max, [keep, zero]);
                let range = range(o, None, Some(keep));
                let head = o.reg();
                o.emit(Op::GetSlice { dst: head, on: a, range: [range, range + 1, range + 2] });
                let extra = o.reg();
                o.emit(Op::Binary { dst: extra, op: Arith::Sub, lhs: b, rhs: Operand::Reg(keep), in_place: false });
                let tail = o.reg();
                o.emit(Op::NewRepeated { dst: tail, kind: abi::LIST, count: extra, fill: c });
                o.library(a, Intrinsic::ListConcat, [head, tail]);
            }
            ex::SETSTRLEN => {
                let fill = o.reg();
                o.constant(fill, Const::Text(vec![0]));
                let pad = o.reg();
                o.library(pad, Intrinsic::TextRepeat, [fill, b]);
                let parts = o.regs(2);
                o.copy(parts, a);
                o.copy(parts + 1, pad);
                let joined = o.reg();
                o.emit(Op::Concat { dst: joined, parts: vec![parts, parts + 1] });
                let range = range(o, None, Some(b));
                o.emit(Op::GetSlice { dst: a, on: joined, range: [range, range + 1, range + 2] });
            }
            ex::ISCLS => o.constant(a, Const::Bool(false)),
            ex::ASCLS => {
                o.copy(a, b);
                o.emit(Op::BranchNil { test: b, when: true, empty: false, to: pc + usize::from(i.len) });
                let (kind, message) = (int(o, i64::from(exc::INTERFACE_NOT_SUPPORTED)), o.reg());
                o.constant(message, Const::text(""));
                raise_kind(o, kind, message);
            }
            ex::LIBCALL => {
                let lib = LIBS.get(aux).ok_or("invalid Pascal library function")?;
                apply(o, lib, pc + usize::from(i.len))?;
            }
            ex::INITGLOBALS => self.init(o)?,
            other => return Err(format!("unsupported Pascal extension opcode {other}")),
        }
        Ok(())
    }

    fn lower_core(&self, p: &Proto<Runtime>, i: &Insn, o: &mut Out<'_>) -> Result<bool, String> {
        let Some(op) = i.op() else { return Ok(false) };
        let (a, b) = (i.a(), i.b());
        match op {
            Core::NewCell => {
                let pair = o.regs(2);
                let holder = o.reg();
                o.copy(holder, b);
                o.emit(Op::New { dst: pair + 1, kind: abi::LIST, items: vec![holder] });
                o.constant(pair, Const::Int(0));
                o.emit(Op::New { dst: a, kind: abi::LIST, items: vec![pair, pair + 1] });
            }
            Core::Add | Core::Sub | Core::Mul | Core::Div | Core::Mod => {
                let arith = match op {
                    Core::Add => Arith::Add,
                    Core::Sub => Arith::Sub,
                    Core::Mul => Arith::Mul,
                    Core::Div => Arith::Div,
                    _ => Arith::Mod,
                };
                null_arith(o, a, b, i.c(), arith);
            }
            Core::Neg => {
                let null = o.reg();
                o.constant(null, Const::Null);
                let holds = o.reg();
                o.emit(Op::Compare { dst: holds, op: Compare::Same, lhs: b, rhs: null });
                let any = as_int(o, holds);
                let one = int(o, 1);
                let operand = select(o, any, b, one);
                let negated = o.reg();
                o.emit(Op::Negate { dst: negated, src: operand });
                let chosen = select(o, any, negated, null);
                o.copy(a, chosen);
            }
            Core::GetCell => cell_get(o, a, b),
            Core::SetCell => cell_set(o, b, a),
            Core::GetUpvalCell => {
                let cell = o.reg();
                o.emit(Op::GetCapture { dst: cell, index: b });
                cell_get(o, a, cell);
            }
            Core::SetUpvalCell => {
                let cell = o.reg();
                o.emit(Op::GetCapture { dst: cell, index: b });
                cell_set(o, a, cell);
            }
            Core::LoadK | Core::LoadKX => {
                let k = if op == Core::LoadK { i.du() } else { i.aux as usize };
                let v = p.consts.get(k).ok_or("constant out of range")?;
                if !(matches!(v, Value::Array(_) | Value::Record(_) | Value::Set(_) | Value::Func(_)) || surrogates(v)) {
                    return Ok(false);
                }
                self.build(o, v, a)?;
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

impl Source<Runtime> for Standalone {
    fn rules(&self) -> Rules {
        Rules::new(ZERO_BASED, UTF16, NumberFormat::Significant15)
            .with_display(DisplayStyle::Plain)
            .with(Rules::MISSING_THROWS)
            .with(Rules::ZERO_DIVISION_THROWS)
            .with(Rules::ADD_TEXT)
            .with(Rules::ADD_FORMATS)
            .with(Rules::TEXT_TO_NUMBER)
            .with(Rules::FALSY_ZERO)
            .with(Rules::LOOSE_EQUALITY)
            .with(Rules::STRUCTURAL_EQUALITY)
            .with(Rules::BOOL_IS_INT)
            .with(Rules::MATH_DOMAIN_ERRORS)
            .with(Rules::NIL_IS_EMPTY)
            .with(Rules::TITLE_BOOLEANS)
    }

    fn constant(&self, value: &Value) -> Option<Const> {
        self.scalar(value)
    }

    fn facts(&self, p: &Proto<Runtime>) -> Facts {
        let required = if p.name.starts_with("pas.lib.") { 0 } else { usize::from(p.nparams) };
        Facts { required, ..Facts::default() }
    }

    fn instruction(&self, p: &Proto<Runtime>, pc: usize, i: &Insn, out: &mut Out<'_>) -> Result<bool, String> {
        if i.is_ext() {
            self.lower_ext(p, pc, i, out)?;
            return Ok(true);
        }
        self.lower_core(p, i, out)
    }

    fn function(&self, key: u64) -> Result<Rc<Proto<Runtime>>, String> {
        if key & LIBRARY != 0 {
            let index = (key & !LIBRARY) as usize;
            return self
                .wrappers
                .iter()
                .find(|(i, _)| *i == index)
                .map(|(_, p)| p.clone())
                .ok_or_else(|| format!("unresolved Pascal library function {index}"));
        }
        self.globals
            .get(key as usize)
            .and_then(closure_proto)
            .ok_or_else(|| format!("unresolved Pascal procedure {key}"))
    }

    fn library(&self) -> Library {
        Library {
            globals: vec![(CLASS.to_string(), Global::ErrorClass { base: None })],
            kinds: vec![(abi::ON_NULL, "Null".to_string())],
            errors: runtime_kinds().into_iter().map(|(code, _)| (code, CLASS.to_string())).collect(),
            ..Library::default()
        }
    }
}

fn wrapper(index: usize) -> Result<Rc<Proto<Runtime>>, String> {
    let lib = &LIBS[index];
    let name = library_name(index);
    if let Body::Program(build) = lib.body {
        return build(&name, lib.arity);
    }
    let mut b = Builder::<Runtime>::new(&name, lib.arity, false);
    b.ext(ex::LIBCALL, 0, 0, 0);
    b.aux(index as u32);
    b.abc(Core::Return, 0, 2, 0);
    let bound = usize::from(lib.arity).max(2);
    let data = PasProto { name: name.as_str().into(), cols: vec![] };
    b.finish_with_ext_regs(data, |_| bound).map(Rc::new).map_err(|e| e.to_string())
}

fn initializer() -> Result<Rc<Proto<Runtime>>, String> {
    let mut b = Builder::<Runtime>::new("pas.init", 0, false);
    b.ext(ex::INITGLOBALS, 0, 0, 0);
    b.abc(Core::Return, 0, 1, 0);
    let data = PasProto { name: "pas.init".into(), cols: vec![] };
    b.finish_with_ext_regs(data, |_| 1).map(Rc::new).map_err(|e| e.to_string())
}

fn note(value: &Value, used: &mut BTreeSet<usize>, missing: &mut BTreeSet<String>) {
    let Some(native) = crate::cli::native(value) else { return };
    match library(&native_key(native)) {
        Some(index) => {
            used.insert(index);
        }
        None => {
            missing.insert(native.name.to_string());
        }
    }
}

/// The library name of a native: a class member is told apart by its Rust name, as a getter and
/// a setter share the property's name.
fn native_key(native: &crate::obj::NativeFn) -> String {
    if native.desc.class().is_some() {
        format!("@{}", native.desc.name)
    } else {
        native.name.to_ascii_lowercase()
    }
}

fn scan(p: &Proto<Runtime>, used: &mut BTreeSet<usize>, missing: &mut BTreeSet<String>) {
    for (_, i) in p.insns() {
        let k = match i.op() {
            Some(Core::LoadK) => i.du(),
            Some(Core::LoadKX) => i.aux as usize,
            _ => continue,
        };
        if let Some(value) = p.consts.get(k) {
            note(value, used, missing);
        }
    }
    for child in p.protos.iter() {
        scan(child, used, missing);
    }
}

/// Compile a Pascal Script program for a standalone dynamic module.
pub fn compile_dynamic(compiler: &mut Compiler, source: &str, path: &str) -> Result<(), String> {
    let file = Path::new(path);
    let mut rt = crate::cli::file_runtime(file);
    let name = file.file_stem().unwrap_or_default().to_string_lossy().into_owned();
    let (program, _) = crate::compile::compile_with_unit(&mut rt, &name, source)
        .map_err(|e| format!("{}{e}", file.display()))?;
    let main = closure_proto(&program.main).ok_or("missing Pascal main")?;
    let globals = rt.globals.clone();
    let mut entries = Vec::new();
    let (mut used, mut missing) = (BTreeSet::new(), BTreeSet::new());
    scan(&main, &mut used, &mut missing);
    for (slot, v) in globals.iter().enumerate() {
        match closure_proto(v) {
            Some(proto) => {
                scan(&proto, &mut used, &mut missing);
                entries.push((proc_name(slot), slot as u64));
            }
            None => note(v, &mut used, &mut missing),
        }
    }
    if !missing.is_empty() {
        let names: Vec<_> = missing.into_iter().collect();
        return Err(format!(
            "Pascal functions and host class members (TObject, TStringList) without a standalone implementation: {}",
            names.join(", ")
        ));
    }
    for index in used.clone() {
        for dependency in dependencies(LIBS[index].name) {
            used.extend(library(dependency));
        }
    }
    let mut wrappers = Vec::new();
    for index in used {
        wrappers.push((index, wrapper(index)?));
        entries.push((library_name(index), LIBRARY | index as u64));
    }
    let adapter = Standalone { globals, wrappers };
    let roots = vec![initializer()?, main];
    compiler.add_program(import::module(&adapter, &roots, &entries)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn library_names_are_unique_and_lower_case() {
        for (n, lib) in LIBS.iter().enumerate() {
            assert_eq!(lib.name, lib.name.to_ascii_lowercase());
            assert_eq!(library(lib.name), Some(n), "{}", lib.name);
        }
    }

    #[test]
    fn exception_texts_reproduce_the_hosted_ones() {
        for kind in 0..=exc::CUSTOM_ERROR {
            let shape = exception_text(kind);
            for param in ["", "param"] {
                let rebuilt = match (shape.mode, param.is_empty()) {
                    (0, _) | (2, true) => shape.prefix.clone(),
                    _ => format!("{}{}{param}{}", shape.prefix, shape.open, shape.close),
                };
                assert_eq!(rebuilt, ops::exc_text(kind, param), "kind {kind} param {param:?}");
            }
        }
    }

    #[test]
    fn every_runtime_error_has_a_kind() {
        let kinds = runtime_kinds();
        let codes: BTreeSet<u32> = kinds.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes.len(), kinds.len());
    }
}
