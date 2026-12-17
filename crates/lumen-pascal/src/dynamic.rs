//! A Pascal Script program as a standalone program of the dynamic tier. Global variables live in
//! one list, procedures are published globals, and the library functions a program names become
//! small wrapper functions whose bodies are steps over the shared intrinsics.
use std::collections::BTreeSet;
use std::path::Path;
use std::rc::Rc;

use lumen_vm::aot_abi::dynamic::{self as abi, DisplayStyle, Intrinsic, NumberFormat, Rules, Service};
use lumen_vm::aot_abi::{self as base, UTF16, ZERO_BASED};
use lumen_vm::bytecode::jit::llvm::dynamic::{Adapter, Const, FunctionFacts, Global, Program, Step};
use lumen_vm::bytecode::jit::llvm::Compiler;
use lumen_vm::bytecode::{Builder, Callee, Insn, Lang, Op, Proto};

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

const OP_ADD: u32 = 0;
const OP_SUB: u32 = 1;
const OP_MUL: u32 = 2;
const OP_DIV: u32 = 3;
const OP_IDIV: u32 = 4;
const OP_MOD: u32 = 5;
const OPEN: &str = "pas.opens";
const CLOSE: &str = "pas.closes";
const CMP_EQ: u32 = 0;
const CMP_NE: u32 = 1;
const CMP_LT: u32 = 2;
const CMP_LE: u32 = 3;
const CMP_GT: u32 = 4;
const CMP_GE: u32 = 5;

fn proc_name(slot: usize) -> String {
    format!("pas.p.{slot}")
}

fn library_name(index: usize) -> String {
    format!("pas.lib.{}", LIBS[index].name)
}

fn text(s: &str) -> Const {
    Const::Text(s.as_bytes().to_vec())
}

struct Out {
    base: usize,
    used: usize,
    peak: usize,
    steps: Vec<Step>,
}

impl Out {
    fn new(base: usize) -> Self {
        Out { base, used: 0, peak: 0, steps: Vec::new() }
    }

    fn temps(&mut self, n: usize) -> usize {
        let first = self.base + self.used;
        self.used += n;
        self.peak = self.peak.max(self.used);
        first
    }

    fn temp(&mut self) -> usize {
        self.temps(1)
    }

    fn mark(&self) -> usize {
        self.used
    }

    fn release(&mut self, mark: usize) {
        self.used = mark;
    }

    fn svc(&mut self, service: Service, a: usize, b: usize, c: usize, imm: u32) {
        self.steps.push(Step::service(service, a, b, c, imm));
    }

    fn named(&mut self, service: Service, a: usize, b: usize, c: usize, name: &str) {
        self.steps.push(Step::named(service, a, b, c, text(name)));
    }

    fn load(&mut self, dst: usize, value: Const) {
        self.steps.push(Step::Load { dst, value });
    }

    fn int(&mut self, n: i64) -> usize {
        let r = self.temp();
        self.load(r, Const::Int(n));
        r
    }

    fn copy(&mut self, dst: usize, src: usize) {
        if dst != src {
            self.svc(Service::Copy, dst, src, 0, 0);
        }
    }

    fn intrinsic(&mut self, dst: usize, id: Intrinsic, args: &[usize]) {
        let mark = self.mark();
        let ordered = args.windows(2).all(|w| w[1] == w[0] + 1);
        let first = match args.first() {
            Some(&first) if ordered => first,
            _ => {
                let first = self.temps(args.len());
                for (k, &arg) in args.iter().enumerate() {
                    self.copy(first + k, arg);
                }
                first
            }
        };
        self.steps.push(Step::Intrinsic { dst, id, first, count: args.len() });
        self.release(mark);
    }

    fn global(&mut self, name: &str) -> usize {
        let r = self.temp();
        self.named(Service::GetGlobal, r, 0, 0, name);
        r
    }

    fn range(&mut self, start: Option<usize>, stop: Option<usize>) -> usize {
        let first = self.temps(3);
        for (k, bound) in [start, stop, None].into_iter().enumerate() {
            match bound {
                Some(r) => self.copy(first + k, r),
                None => self.load(first + k, Const::Nil),
            }
        }
        first
    }
}

enum Body {
    Intrinsic(Intrinsic),
    Rounded(Intrinsic),
    Real(Intrinsic),
    Format,
    Steps(fn(&mut Out, usize) -> Result<(), String>),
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
    lib("format", 2, Body::Steps(format_text)),
    lib("formatfloat", 2, Body::Steps(format_float)),
    lib("!copystr", 3, Body::Steps(copy_str)),
    lib("midstr", 3, Body::Steps(copy_str)),
    lib("!copyarr", 3, Body::Steps(copy_array)),
    lib("leftstr", 2, Body::Steps(left_str)),
    lib("rightstr", 2, Body::Steps(right_str)),
    lib("pos", 2, Body::Steps(pos)),
    lib("delete", 3, Body::Steps(delete)),
    lib("insert", 3, Body::Steps(insert)),
    lib("booltostr", 2, Body::Steps(bool_to_str)),
    lib("uppercase", 1, Body::Intrinsic(Intrinsic::TextUpper)),
    lib("ansiuppercase", 1, Body::Intrinsic(Intrinsic::TextUpper)),
    lib("lowercase", 1, Body::Intrinsic(Intrinsic::TextLower)),
    lib("ansilowercase", 1, Body::Intrinsic(Intrinsic::TextLower)),
    lib("trim", 1, Body::Intrinsic(Intrinsic::TextTrim)),
    lib("trimleft", 1, Body::Intrinsic(Intrinsic::TextTrimStart)),
    lib("trimright", 1, Body::Intrinsic(Intrinsic::TextTrimEnd)),
    lib("stringofchar", 2, Body::Steps(repeat_text)),
    lib("replicate", 2, Body::Steps(repeat_text)),
    lib("dupestring", 2, Body::Steps(repeat_text)),
    lib("posex", 3, Body::Steps(pos_ex)),
    lib("padz", 2, Body::Steps(pad_zero)),
    lib("quotedstr", 1, Body::Steps(quoted_str)),
    lib("comparestr", 2, Body::Intrinsic(Intrinsic::TextDifference)),
    lib("ansicomparestr", 2, Body::Intrinsic(Intrinsic::TextDifference)),
    lib("comparetext", 2, Body::Steps(compare_text)),
    lib("ansicomparetext", 2, Body::Steps(compare_text)),
    lib("sametext", 2, Body::Steps(same_text)),
    lib("startstext", 2, Body::Steps(starts_text)),
    lib("ansistartstext", 2, Body::Steps(starts_text)),
    lib("endstext", 2, Body::Steps(ends_text)),
    lib("ansiendstext", 2, Body::Steps(ends_text)),
    lib("containstext", 2, Body::Steps(contains_text)),
    lib("ansicontainstext", 2, Body::Steps(contains_text)),
    lib("stringreplace", 4, Body::Steps(string_replace)),
    lib("strtobool", 1, Body::Steps(str_to_bool)),
    lib("strtobooldef", 2, Body::Steps(str_to_bool_def)),
    lib("strtointdef", 2, Body::Steps(parse_integer_or)),
    lib("strtoint64def", 2, Body::Steps(parse_integer_or)),
    lib("strtofloatdef", 2, Body::Intrinsic(Intrinsic::ParseNumber)),
    lib("inttohex", 2, Body::Steps(int_to_hex)),
    lib("uinttostr", 1, Body::Steps(uint_to_str)),
    lib("uint64tostr", 1, Body::Steps(uint_to_str)),
    lib("random", 0, Body::Intrinsic(Intrinsic::RandomNext)),
    lib("!randomint", 1, Body::Steps(random_int)),
    lib("randomize", 0, Body::Steps(randomize)),
    lib("sleep", 1, Body::Steps(sleep)),
    lib("hi", 1, Body::Steps(hi)),
    lib("lo", 1, Body::Steps(lo)),
    lib("logn", 2, Body::Steps(log_n)),
    lib("intpower", 2, Body::Intrinsic(Intrinsic::Pow)),
    lib("encodedate", 3, Body::Steps(encode_date)),
    lib("encodetime", 4, Body::Steps(encode_time)),
    lib("formatdatetime", 2, Body::Steps(format_date_time)),
    lib("strtouint64def", 2, Body::Steps(str_to_unsigned_def)),
    lib("encodedatetime", 7, Body::Steps(encode_date_time)),
    lib("tryencodedate", 4, Body::Steps(try_encode_date)),
    lib("tryencodetime", 5, Body::Steps(try_encode_time)),
    lib("decodedate", 4, Body::Steps(decode_date)),
    lib("decodetime", 5, Body::Steps(decode_time)),
    lib("dayofweek", 1, Body::Steps(day_of_week)),
    lib("datetimetounix", 1, Body::Steps(date_time_to_unix)),
    lib("unixtodatetime", 1, Body::Steps(unix_to_date_time)),
    lib("datetostr", 1, Body::Steps(date_to_str)),
    lib("timetostr", 1, Body::Steps(time_to_str)),
    lib("datetimetostr", 1, Body::Steps(date_time_to_str)),
    lib("incday", 2, Body::Steps(inc_day)),
    lib("inchour", 2, Body::Steps(inc_hour)),
    lib("incminute", 2, Body::Steps(inc_minute)),
    lib("incsecond", 2, Body::Steps(inc_second)),
    lib("incmillisecond", 2, Body::Steps(inc_milli_second)),
    lib("incmonth", 2, Body::Steps(inc_month)),
    lib("daysbetween", 2, Body::Steps(days_between)),
    lib("hoursbetween", 2, Body::Steps(hours_between)),
    lib("minutesbetween", 2, Body::Steps(minutes_between)),
    lib("secondsbetween", 2, Body::Steps(seconds_between)),
    lib("dayof", 1, Body::Steps(day_of)),
    lib("monthof", 1, Body::Steps(month_of)),
    lib("yearof", 1, Body::Steps(year_of)),
    lib("hourof", 1, Body::Steps(hour_of)),
    lib("minuteof", 1, Body::Steps(minute_of)),
    lib("secondof", 1, Body::Steps(second_of)),
    lib("dateof", 1, Body::Steps(date_of)),
    lib("timeof", 1, Body::Steps(time_of)),
    lib("isleapyear", 1, Body::Steps(is_leap_year)),
    lib("reversestring", 1, Body::Intrinsic(Intrinsic::TextReverse)),
    lib("padl", 2, Body::Intrinsic(Intrinsic::TextPadStart)),
    lib("padr", 2, Body::Intrinsic(Intrinsic::TextPadEnd)),
    lib("strtoint", 1, Body::Steps(str_to_integer)),
    lib("strtoint64", 1, Body::Steps(str_to_integer)),
    lib("strtouint64", 1, Body::Steps(str_to_unsigned)),
    lib("strtofloat", 1, Body::Steps(str_to_float)),
    lib("vartype", 1, Body::Steps(var_type)),
    lib("vararrayget", 2, Body::Steps(var_array_get)),
    lib("vararrayset", 3, Body::Steps(var_array_set)),
    lib("@create", 0, Body::Steps(string_list_create)),
    lib("@add", 2, Body::Steps(string_list_add)),
    lib("@count", 1, Body::Steps(string_list_count)),
    lib("@free", 1, Body::Steps(string_list_free)),
    lib("@clear", 1, Body::Steps(string_list_clear)),
    lib("@sort", 1, Body::Steps(string_list_sort)),
    lib("@sorted", 1, Body::Steps(string_list_sorted)),
    lib("@set_sorted", 2, Body::Steps(string_list_set_sorted)),
    lib("@delimiter", 1, Body::Steps(string_list_delimiter)),
    lib("@set_delimiter", 2, Body::Steps(string_list_set_delimiter)),
    lib("@quote_char", 1, Body::Steps(string_list_quote)),
    lib("@set_quote_char", 2, Body::Steps(string_list_set_quote)),
    lib("@strict_delimiter", 1, Body::Steps(string_list_strict)),
    lib("@set_strict_delimiter", 2, Body::Steps(string_list_set_strict)),
    lib("@strings", 2, Body::Steps(string_list_get)),
    lib("@set_strings", 3, Body::Steps(string_list_set)),
    lib("@names", 2, Body::Steps(string_list_name)),
    lib("@value_from_index", 2, Body::Steps(string_list_value_from_index)),
    lib("@set_value_from_index", 3, Body::Steps(string_list_set_value_from_index)),
    lib("@values", 2, Body::Steps(string_list_value)),
    lib("@set_values", 3, Body::Steps(string_list_set_value)),
    lib("@text", 1, Body::Steps(string_list_text)),
    lib("@set_text", 2, Body::Steps(string_list_set_text)),
    lib("@comma_text", 1, Body::Steps(string_list_comma_text)),
    lib("@delimited_text", 1, Body::Steps(string_list_delimited_text)),
    lib("@set_comma_text", 2, Body::Steps(string_list_set_comma_text)),
    lib("@set_delimited_text", 2, Body::Steps(string_list_set_delimited_text)),
    lib("@case_sensitive", 1, Body::Steps(string_list_case_sensitive)),
    lib("@set_case_sensitive", 2, Body::Steps(string_list_set_case_sensitive)),
    lib("@index_of", 2, Body::Steps(string_list_index_of)),
    lib("@index_of_name", 2, Body::Steps(string_list_index_of_name)),
    lib("@delete", 2, Body::Steps(string_list_delete)),
    lib("@insert", 3, Body::Steps(string_list_insert)),
    lib("@exchange", 3, Body::Steps(string_list_exchange)),
    lib("%find", 2, Body::Program(find_program)),
    lib("%find_start", 0, Body::Steps(find_start)),
    lib("%find_test", 0, Body::Steps(find_test)),
    lib("%step", 0, Body::Steps(step)),
    lib("%step_item", 0, Body::Steps(step_item)),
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
    lib("sqr", 1, Body::Steps(sqr)),
    lib("frac", 1, Body::Steps(frac)),
    lib("pi", 0, Body::Steps(pi)),
    lib("odd", 1, Body::Steps(odd)),
    lib("raiseexception", 2, Body::Steps(raise_exception)),
    lib("raiselastexception", 0, Body::Steps(raise_last_exception)),
    lib("exceptiontype", 0, Body::Steps(exception_type)),
    lib("exceptionparam", 0, Body::Steps(exception_param)),
    lib("exceptiontostring", 2, Body::Steps(exception_to_string)),
    lib("exceptionproc", 0, Body::Steps(exception_proc)),
    lib("varisempty", 1, Body::Steps(var_is_empty)),
    lib("varisclear", 1, Body::Steps(var_is_empty)),
    lib("varisnull", 1, Body::Steps(var_is_null)),
    lib("null", 0, Body::Steps(null)),
    lib("unassigned", 0, Body::Steps(unassigned)),
];

fn library(name: &str) -> Option<usize> {
    LIBS.iter().position(|l| l.name == name)
}

fn apply(o: &mut Out, lib: &Lib, end: usize) -> Result<(), String> {
    let count = usize::from(lib.arity);
    match lib.body {
        Body::Intrinsic(id) => o.steps.push(Step::Intrinsic { dst: 0, id, first: 0, count }),
        Body::Rounded(id) => {
            o.steps.push(Step::Intrinsic { dst: 0, id, first: 0, count });
            o.svc(Service::Convert, 0, 0, 1, abi::INT);
        }
        Body::Real(id) => {
            o.steps.push(Step::Intrinsic { dst: 0, id, first: 0, count });
            o.svc(Service::Convert, 0, 0, 0, abi::NUM);
        }
        Body::Format => o.svc(Service::Format, 0, 0, 0, 0),
        Body::Steps(build) => build(o, end)?,
        Body::Program(_) => return Err("a program library function has no steps".into()),
    }
    Ok(())
}

fn format_text(o: &mut Out, end: usize) -> Result<(), String> {
    let values = o.temp();
    o.intrinsic(values, Intrinsic::ToTuple, &[1]);
    let formatted = o.temp();
    o.intrinsic(formatted, Intrinsic::TextFormatDirectives, &[0, values]);
    let one = o.int(1);
    let message = o.temp();
    o.intrinsic(message, Intrinsic::TextFormatDirectives, &[0, values, one]);
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let ok = o.temp();
    o.svc(Service::Compare, ok, formatted, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, ok, ok, 0, 1);
    o.copy(0, formatted);
    require(o, ok, message, end);
    Ok(())
}

fn format_float(o: &mut Out, _end: usize) -> Result<(), String> {
    let kind = o.int(1 << 13);
    o.intrinsic(0, Intrinsic::NumberFormatPicture, &[1, 0, kind]);
    Ok(())
}

fn copy_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let (one, zero) = (o.int(1), o.int(0));
    let from = o.temp();
    o.intrinsic(from, Intrinsic::Max, &[1, one]);
    let count = o.temp();
    o.intrinsic(count, Intrinsic::Max, &[2, zero]);
    let range = o.temps(3);
    o.svc(Service::Arith, range, from, one, OP_SUB);
    o.svc(Service::Arith, range + 1, range, count, OP_ADD);
    o.load(range + 2, Const::Nil);
    o.svc(Service::Slice, 0, 0, range, 0);
    Ok(())
}

fn copy_array(o: &mut Out, _end: usize) -> Result<(), String> {
    let zero = o.int(0);
    let from = o.temp();
    o.intrinsic(from, Intrinsic::Max, &[1, zero]);
    let count = o.temp();
    o.intrinsic(count, Intrinsic::Max, &[2, zero]);
    let range = o.temps(3);
    o.copy(range, from);
    o.svc(Service::Arith, range + 1, from, count, OP_ADD);
    o.load(range + 2, Const::Nil);
    o.svc(Service::Slice, 0, 0, range, 0);
    Ok(())
}

fn left_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let zero = o.int(0);
    let count = o.temp();
    o.intrinsic(count, Intrinsic::Max, &[1, zero]);
    let range = o.range(None, Some(count));
    o.svc(Service::Slice, 0, 0, range, 0);
    Ok(())
}

fn right_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let zero = o.int(0);
    let len = o.temp();
    o.svc(Service::Len, len, 0, 0, 0);
    let start = o.temp();
    o.svc(Service::Arith, start, len, 1, OP_SUB);
    o.intrinsic(start, Intrinsic::Max, &[start, zero]);
    let range = o.range(Some(start), None);
    o.svc(Service::Slice, 0, 0, range, 0);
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

fn nonempty(o: &mut Out, text: usize) -> usize {
    let zero = o.int(0);
    let len = o.temp();
    o.svc(Service::Len, len, text, 0, 0);
    let flag = o.temp();
    o.svc(Service::Compare, flag, len, zero, CMP_GT);
    flag
}

fn as_int(o: &mut Out, flag: usize) -> usize {
    let n = o.temp();
    o.svc(Service::Convert, n, flag, 0, abi::INT);
    n
}

fn or_default(o: &mut Out, value: usize, default: usize) -> usize {
    let pair = o.temps(2);
    o.copy(pair, value);
    o.copy(pair + 1, default);
    let list = o.temp();
    o.svc(Service::New, list, pair, 2, abi::LIST);
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let flag = o.temp();
    o.svc(Service::Compare, flag, value, nil, abi::CMP_IDENTITY);
    let at = as_int(o, flag);
    let out = o.temp();
    o.svc(Service::GetIndex, out, list, at, 0);
    out
}

fn pos(o: &mut Out, _end: usize) -> Result<(), String> {
    let found = o.temp();
    o.intrinsic(found, Intrinsic::TextFind, &[1, 0]);
    let one = o.int(1);
    o.svc(Service::Arith, found, found, one, OP_ADD);
    let present = nonempty(o, 0);
    let present = as_int(o, present);
    o.svc(Service::Arith, 0, found, present, OP_MUL);
    Ok(())
}

fn pos_ex(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    let offset = or_default(o, 2, one);
    let from = o.temp();
    o.intrinsic(from, Intrinsic::Max, &[offset, one]);
    o.svc(Service::Arith, from, from, one, OP_SUB);
    let len = o.temp();
    o.svc(Service::Len, len, 1, 0, 0);
    o.intrinsic(from, Intrinsic::Min, &[from, len]);
    let found = o.temp();
    o.intrinsic(found, Intrinsic::TextFind, &[1, 0, from]);
    o.svc(Service::Arith, found, found, one, OP_ADD);
    let present = nonempty(o, 0);
    let present = as_int(o, present);
    o.svc(Service::Arith, 0, found, present, OP_MUL);
    Ok(())
}

fn repeat_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let zero = o.int(0);
    let count = o.temp();
    o.intrinsic(count, Intrinsic::Max, &[1, zero]);
    o.intrinsic(0, Intrinsic::TextRepeat, &[0, count]);
    Ok(())
}

fn pad_zero(o: &mut Out, _end: usize) -> Result<(), String> {
    let fill = o.temp();
    o.load(fill, text("0"));
    o.intrinsic(0, Intrinsic::TextPadStart, &[0, 1, fill]);
    Ok(())
}

fn quote(o: &mut Out, source: usize) -> usize {
    let (single, double) = (o.temp(), o.temp());
    o.load(single, text("'"));
    o.load(double, text("''"));
    let escaped = o.temp();
    o.intrinsic(escaped, Intrinsic::TextReplace, &[source, single, double]);
    let parts = o.temps(3);
    o.copy(parts, single);
    o.copy(parts + 1, escaped);
    o.copy(parts + 2, single);
    let joined = o.temp();
    o.svc(Service::Concat, joined, parts, parts + 2, 0);
    joined
}

fn quoted_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let quoted = quote(o, 0);
    o.copy(0, quoted);
    Ok(())
}

fn upper_pair(o: &mut Out) -> usize {
    let pair = o.temps(2);
    o.intrinsic(pair, Intrinsic::TextUpper, &[0]);
    o.intrinsic(pair + 1, Intrinsic::TextUpper, &[1]);
    pair
}

fn compare_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let pair = upper_pair(o);
    o.intrinsic(0, Intrinsic::TextDifference, &[pair, pair + 1]);
    Ok(())
}

fn same_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let pair = upper_pair(o);
    o.svc(Service::Compare, 0, pair, pair + 1, CMP_EQ);
    Ok(())
}

fn affix(o: &mut Out, id: Intrinsic, sub: usize, whole: usize) {
    let (a, b) = (o.temp(), o.temp());
    o.intrinsic(a, Intrinsic::TextUpper, &[whole]);
    o.intrinsic(b, Intrinsic::TextUpper, &[sub]);
    let hit = o.temp();
    o.intrinsic(hit, id, &[a, b]);
    let present = nonempty(o, sub);
    o.svc(Service::Arith, 0, hit, present, abi::ARITH_AND);
}

fn starts_text(o: &mut Out, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextStartsWith, 0, 1);
    Ok(())
}

fn ends_text(o: &mut Out, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextEndsWith, 0, 1);
    Ok(())
}

fn contains_text(o: &mut Out, _end: usize) -> Result<(), String> {
    affix(o, Intrinsic::TextContains, 1, 0);
    Ok(())
}

fn require(o: &mut Out, ok: usize, message: usize, end: usize) {
    require_kind(o, ok, exc::CUSTOM_ERROR, message, end);
}

fn select(o: &mut Out, at: usize, first: usize, second: usize) -> usize {
    let pair = o.temps(2);
    o.copy(pair, first);
    o.copy(pair + 1, second);
    let list = o.temp();
    o.svc(Service::New, list, pair, 2, abi::LIST);
    let out = o.temp();
    o.svc(Service::GetIndex, out, list, at, 0);
    out
}

/// `R(a) = R(b) op R(c)`, where a Null operand makes the result Null.
fn null_arith(o: &mut Out, a: usize, b: usize, c: usize, imm: u32) {
    let null = o.temp();
    o.load(null, Const::Null);
    let (nb, nc) = (o.temp(), o.temp());
    o.svc(Service::Compare, nb, b, null, abi::CMP_IDENTITY);
    o.svc(Service::Compare, nc, c, null, abi::CMP_IDENTITY);
    o.svc(Service::Arith, nb, nb, nc, abi::ARITH_OR);
    let any = as_int(o, nb);
    let one = o.int(1);
    let (left, right) = (select(o, any, b, one), select(o, any, c, one));
    let result = o.temp();
    o.svc(Service::Arith, result, left, right, imm);
    let chosen = select(o, any, result, null);
    o.copy(a, chosen);
}

fn require_kind(o: &mut Out, ok: usize, kind: u8, message: usize, end: usize) {
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let pair = o.temps(2);
    o.copy(pair, message);
    o.copy(pair + 1, nil);
    let list = o.temp();
    o.svc(Service::New, list, pair, 2, abi::LIST);
    let at = as_int(o, ok);
    let chosen = o.temp();
    o.svc(Service::GetIndex, chosen, list, at, 0);
    o.steps.push(Step::BranchNil { test: chosen, when: true, empty: false, target: end });
    let kind = o.int(i64::from(kind));
    raise_kind(o, kind, chosen);
}

fn string_replace(o: &mut Out, end: usize) -> Result<(), String> {
    let (zero, one) = (o.int(0), o.int(1));
    let all = o.temp();
    o.svc(Service::Contains, all, zero, 3, 0);
    let all = as_int(o, all);
    let two = o.int(2);
    let limit = o.temp();
    o.svc(Service::Arith, limit, all, two, OP_MUL);
    o.svc(Service::Arith, limit, one, limit, OP_SUB);
    let replaced = o.temp();
    o.intrinsic(replaced, Intrinsic::TextReplace, &[0, 1, 2, limit]);
    let pair = o.temps(2);
    o.copy(pair, 0);
    o.copy(pair + 1, replaced);
    let list = o.temp();
    o.svc(Service::New, list, pair, 2, abi::LIST);
    let present = nonempty(o, 1);
    let present = as_int(o, present);
    let ignoring = o.temp();
    o.svc(Service::Contains, ignoring, one, 3, 0);
    o.svc(Service::GetIndex, 0, list, present, 0);
    o.svc(Service::Test, ignoring, ignoring, 0, 1);
    let message = o.temp();
    o.load(message, text("StringReplace with rfIgnoreCase is not available in a standalone program"));
    require(o, ignoring, message, end);
    Ok(())
}

fn bool_parse(o: &mut Out) -> (usize, usize) {
    let trimmed = o.temp();
    o.intrinsic(trimmed, Intrinsic::TextTrim, &[0]);
    let lower = o.temp();
    o.intrinsic(lower, Intrinsic::TextLower, &[trimmed]);
    let (yes, no) = (o.temp(), o.temp());
    let literal = o.temp();
    o.load(literal, text("true"));
    o.svc(Service::Compare, yes, lower, literal, CMP_EQ);
    o.load(literal, text("false"));
    o.svc(Service::Compare, no, lower, literal, CMP_EQ);
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let number = o.temp();
    o.intrinsic(number, Intrinsic::ParseNumber, &[trimmed, nil]);
    let numeric = o.temp();
    o.svc(Service::Compare, numeric, number, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, numeric, numeric, 0, 1);
    let zero = o.int(0);
    let known = or_default(o, number, zero);
    let nonzero = o.temp();
    o.svc(Service::Compare, nonzero, known, zero, CMP_NE);
    let value = o.temp();
    o.svc(Service::Arith, value, yes, nonzero, abi::ARITH_OR);
    let matched = o.temp();
    o.svc(Service::Arith, matched, yes, no, abi::ARITH_OR);
    o.svc(Service::Arith, matched, matched, numeric, abi::ARITH_OR);
    (value, matched)
}

fn str_to_bool(o: &mut Out, end: usize) -> Result<(), String> {
    let original = o.temp();
    o.copy(original, 0);
    let (value, matched) = bool_parse(o);
    let parts = o.temps(2);
    let quoted = quote(o, original);
    o.copy(parts, quoted);
    o.load(parts + 1, text(" is not a valid boolean value"));
    let message = o.temp();
    o.svc(Service::Concat, message, parts, parts + 1, 0);
    o.copy(0, value);
    require(o, matched, message, end);
    Ok(())
}

fn str_to_bool_def(o: &mut Out, _end: usize) -> Result<(), String> {
    let (value, matched) = bool_parse(o);
    let pair = o.temps(2);
    o.copy(pair, 1);
    o.copy(pair + 1, value);
    let list = o.temp();
    o.svc(Service::New, list, pair, 2, abi::LIST);
    let at = as_int(o, matched);
    o.svc(Service::GetIndex, 0, list, at, 0);
    Ok(())
}

fn parse_integer_or(o: &mut Out, _end: usize) -> Result<(), String> {
    let args = o.temps(4);
    o.copy(args, 0);
    o.load(args + 1, Const::Nil);
    o.load(args + 2, Const::Nil);
    o.copy(args + 3, 1);
    o.intrinsic(0, Intrinsic::ParseInteger, &[args, args + 1, args + 2, args + 3]);
    Ok(())
}

fn str_to_unsigned_def(o: &mut Out, _end: usize) -> Result<(), String> {
    let args = o.temps(4);
    o.copy(args, 0);
    for k in 1..4 {
        o.load(args + k, Const::Nil);
    }
    let value = o.temp();
    o.intrinsic(value, Intrinsic::ParseInteger, &[args, args + 1, args + 2, args + 3]);
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let ok = o.temp();
    o.svc(Service::Compare, ok, value, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, ok, ok, 0, 1);
    let zero = o.int(0);
    let known = or_default(o, value, zero);
    let positive = o.temp();
    o.svc(Service::Compare, positive, known, zero, CMP_GE);
    o.svc(Service::Arith, ok, ok, positive, abi::ARITH_AND);
    let at = as_int(o, ok);
    let chosen = select(o, at, 1, known);
    o.copy(0, chosen);
    Ok(())
}

fn int_to_hex(o: &mut Out, _end: usize) -> Result<(), String> {
    let zero = o.int(0);
    let lowest = o.int(i64::from(i32::MIN));
    let (below, fits) = (o.temp(), o.temp());
    o.svc(Service::Compare, below, 0, zero, CMP_LT);
    o.svc(Service::Compare, fits, 0, lowest, CMP_GE);
    o.svc(Service::Arith, below, below, fits, abi::ARITH_AND);
    let wraps = as_int(o, below);
    let span = o.int(1 << 32);
    o.svc(Service::Arith, wraps, wraps, span, OP_MUL);
    let adjusted = o.temp();
    o.svc(Service::Arith, adjusted, 0, wraps, OP_ADD);
    let negative = o.temp();
    o.svc(Service::Compare, negative, adjusted, zero, CMP_LT);
    let wide = as_int(o, negative);
    let one = o.int(1);
    let narrow = o.temp();
    o.svc(Service::Arith, narrow, one, wide, OP_SUB);
    let (four, mask, sixteen) = (o.int(4), o.int(15), o.int(16));
    let high = o.temp();
    o.svc(Service::Arith, high, adjusted, four, abi::ARITH_USHR);
    let low = o.temp();
    o.svc(Service::Arith, low, adjusted, mask, abi::ARITH_AND);
    let parts = o.temps(3);
    o.intrinsic(parts, Intrinsic::NumberToRadix, &[adjusted, sixteen]);
    o.intrinsic(parts, Intrinsic::TextRepeat, &[parts, narrow]);
    o.intrinsic(parts + 1, Intrinsic::NumberToRadix, &[high, sixteen]);
    o.intrinsic(parts + 1, Intrinsic::TextRepeat, &[parts + 1, wide]);
    o.intrinsic(parts + 2, Intrinsic::NumberToRadix, &[low, sixteen]);
    o.intrinsic(parts + 2, Intrinsic::TextRepeat, &[parts + 2, wide]);
    let joined = o.temp();
    o.svc(Service::Concat, joined, parts, parts + 2, 0);
    o.intrinsic(joined, Intrinsic::TextUpper, &[joined]);
    let fill = o.temp();
    o.load(fill, text("0"));
    o.intrinsic(0, Intrinsic::TextPadStart, &[joined, 1, fill]);
    Ok(())
}

fn uint_to_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let (zero, one, five, ten) = (o.int(0), o.int(1), o.int(5), o.int(10));
    let negative = o.temp();
    o.svc(Service::Compare, negative, 0, zero, CMP_LT);
    let wide = as_int(o, negative);
    let narrow = o.temp();
    o.svc(Service::Arith, narrow, one, wide, OP_SUB);
    let half = o.temp();
    o.svc(Service::Arith, half, 0, one, abi::ARITH_USHR);
    let quotient = o.temp();
    o.svc(Service::Arith, quotient, half, five, OP_IDIV);
    let product = o.temp();
    o.svc(Service::Arith, product, quotient, ten, OP_MUL);
    let rest = o.temp();
    o.svc(Service::Arith, rest, 0, product, OP_SUB);
    let digits = o.temps(2);
    o.svc(Service::Format, digits, quotient, 0, 0);
    o.svc(Service::Format, digits + 1, rest, 0, 0);
    let big = o.temp();
    o.svc(Service::Concat, big, digits, digits + 1, 0);
    let results = o.temps(2);
    o.intrinsic(results, Intrinsic::TextRepeat, &[big, wide]);
    o.svc(Service::Format, results + 1, 0, 0, 0);
    o.intrinsic(results + 1, Intrinsic::TextRepeat, &[results + 1, narrow]);
    o.svc(Service::Concat, 0, results, results + 1, 0);
    Ok(())
}

fn random_int(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    let args = o.temps(2);
    o.load(args, Const::Int(0));
    o.intrinsic(args + 1, Intrinsic::Max, &[0, one]);
    o.svc(Service::Arith, args + 1, args + 1, one, OP_SUB);
    o.intrinsic(0, Intrinsic::RandomNext, &[args, args + 1]);
    Ok(())
}

fn randomize(o: &mut Out, _end: usize) -> Result<(), String> {
    let now = o.temp();
    o.intrinsic(now, Intrinsic::ClockWall, &[]);
    o.intrinsic(0, Intrinsic::RandomSeed, &[now]);
    Ok(())
}

fn sleep(_o: &mut Out, _end: usize) -> Result<(), String> {
    Ok(())
}

fn hi(o: &mut Out, _end: usize) -> Result<(), String> {
    let (eight, mask) = (o.int(8), o.int(255));
    let shifted = o.temp();
    o.svc(Service::Arith, shifted, 0, eight, abi::ARITH_USHR);
    o.svc(Service::Arith, 0, shifted, mask, abi::ARITH_AND);
    Ok(())
}

fn lo(o: &mut Out, _end: usize) -> Result<(), String> {
    let mask = o.int(255);
    o.svc(Service::Arith, 0, 0, mask, abi::ARITH_AND);
    Ok(())
}

fn field(o: &mut Out, object: usize, name: &str) -> usize {
    let key = o.temp();
    o.load(key, text(name));
    let value = o.temp();
    o.svc(Service::GetIndex, value, object, key, 0);
    value
}

fn set_field(o: &mut Out, object: usize, name: &str, value: usize) {
    let key = o.temp();
    o.load(key, text(name));
    o.svc(Service::SetIndex, value, object, key, 0);
}

fn scratch(o: &mut Out, filled: bool) -> usize {
    let list = o.temp();
    if filled {
        let item = o.temp();
        o.load(item, Const::Nil);
        o.svc(Service::New, list, item, 1, abi::LIST);
    } else {
        o.svc(Service::New, list, 0, 0, abi::LIST);
    }
    list
}

fn library_global(name: &str) -> Result<String, String> {
    library(name).map(library_name).ok_or_else(|| format!("missing library function {name}"))
}

fn call_library(o: &mut Out, name: &str, args: &[usize]) -> Result<usize, String> {
    let frame = o.temps(args.len() + 1);
    o.named(Service::GetGlobal, frame, 0, 0, &library_global(name)?);
    for (k, &arg) in args.iter().enumerate() {
        o.copy(frame + 1 + k, arg);
    }
    o.svc(Service::Call, frame, args.len() + 1, 2, 0);
    Ok(frame)
}

fn sort_list(o: &mut Out, list: usize) {
    let args = o.temps(3);
    o.copy(args, list);
    o.load(args + 1, Const::Nil);
    o.load(args + 2, Const::Native(Intrinsic::TextUpper));
    let sorted = o.temp();
    o.intrinsic(sorted, Intrinsic::ListSort, &[args, args + 1, args + 2]);
}

fn string_list_create(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = o.temp();
    o.svc(Service::New, items, 0, 0, abi::LIST);
    let pairs = o.temps(10);
    for (k, name) in ["items", "sorted", "delimiter", "quote", "strict"].into_iter().enumerate() {
        o.load(pairs + 2 * k, text(name));
    }
    o.copy(pairs + 1, items);
    o.load(pairs + 3, Const::Bool(false));
    o.load(pairs + 5, text(","));
    o.load(pairs + 7, text("\""));
    o.load(pairs + 9, Const::Bool(false));
    o.svc(Service::New, 0, pairs, 5, abi::MAP);
    Ok(())
}

fn string_list_add(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let sorted = field(o, 0, "sorted");
    let sorted = as_int(o, sorted);
    let count = o.temp();
    o.intrinsic(count, Intrinsic::ListPush, &[items, 1]);
    let empty = scratch(o, false);
    let target = select(o, sorted, empty, items);
    sort_list(o, target);
    let source = select(o, sorted, empty, items);
    let upper = o.temp();
    let (names, key) = (o.temp(), o.temp());
    o.copy(names, source);
    o.load(key, Const::Native(Intrinsic::TextUpper));
    o.intrinsic(upper, Intrinsic::ListMap, &[names, key]);
    let wanted = o.temp();
    o.intrinsic(wanted, Intrinsic::TextUpper, &[1]);
    let zero = o.int(0);
    let anchored = o.temp();
    o.intrinsic(anchored, Intrinsic::ListInsert, &[upper, zero, wanted]);
    let shifted = o.temp();
    o.intrinsic(shifted, Intrinsic::ListLastIndexOf, &[upper, wanted]);
    let one = o.int(1);
    let last = o.temp();
    o.svc(Service::Arith, last, shifted, one, OP_SUB);
    let plain = o.temp();
    o.svc(Service::Arith, plain, count, one, OP_SUB);
    let chosen = select(o, sorted, plain, last);
    o.copy(0, chosen);
    Ok(())
}

fn string_list_count(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    o.svc(Service::Len, 0, items, 0, 0);
    Ok(())
}

fn string_list_free(_o: &mut Out, _end: usize) -> Result<(), String> {
    Ok(())
}

fn string_list_clear(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let cleared = o.temp();
    o.intrinsic(cleared, Intrinsic::ListClear, &[items]);
    Ok(())
}

fn string_list_sort(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    sort_list(o, items);
    Ok(())
}

fn string_list_sorted(o: &mut Out, _end: usize) -> Result<(), String> {
    let sorted = field(o, 0, "sorted");
    o.copy(0, sorted);
    Ok(())
}

fn string_list_set_sorted(o: &mut Out, _end: usize) -> Result<(), String> {
    set_field(o, 0, "sorted", 1);
    let items = field(o, 0, "items");
    let on = as_int(o, 1);
    let empty = scratch(o, false);
    let target = select(o, on, empty, items);
    sort_list(o, target);
    Ok(())
}

fn string_list_delimiter(o: &mut Out, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "delimiter");
    o.copy(0, value);
    Ok(())
}

fn string_list_set_delimiter(o: &mut Out, _end: usize) -> Result<(), String> {
    set_field(o, 0, "delimiter", 1);
    Ok(())
}

fn string_list_quote(o: &mut Out, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "quote");
    o.copy(0, value);
    Ok(())
}

fn string_list_set_quote(o: &mut Out, _end: usize) -> Result<(), String> {
    set_field(o, 0, "quote", 1);
    Ok(())
}

fn string_list_strict(o: &mut Out, _end: usize) -> Result<(), String> {
    let value = field(o, 0, "strict");
    o.copy(0, value);
    Ok(())
}

fn string_list_set_strict(o: &mut Out, _end: usize) -> Result<(), String> {
    set_field(o, 0, "strict", 1);
    Ok(())
}

fn list_index_ok(o: &mut Out, index: usize, list: usize) -> usize {
    let zero = o.int(0);
    let len = o.temp();
    o.svc(Service::Len, len, list, 0, 0);
    let (low, high) = (o.temp(), o.temp());
    o.svc(Service::Compare, low, index, zero, CMP_GE);
    o.svc(Service::Compare, high, index, len, CMP_LT);
    o.svc(Service::Arith, low, low, high, abi::ARITH_AND);
    low
}

fn require_list_index(o: &mut Out, ok: usize, index: usize, end: usize) {
    let parts = o.temps(3);
    o.load(parts, text("List index out of bounds ("));
    o.svc(Service::Format, parts + 1, index, 0, 0);
    o.load(parts + 2, text(")"));
    let message = o.temp();
    o.svc(Service::Concat, message, parts, parts + 2, 0);
    require_kind(o, ok, exc::EXCEPTION, message, end);
}

fn item_at(o: &mut Out, items: usize, index: usize) -> usize {
    let zero = o.int(0);
    let clamped = o.temp();
    o.intrinsic(clamped, Intrinsic::Max, &[index, zero]);
    let value = o.temp();
    o.intrinsic(value, Intrinsic::ListAt, &[items, clamped]);
    let empty = o.temp();
    o.load(empty, text(""));
    or_default(o, value, empty)
}

fn string_list_get(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let value = item_at(o, items, 1);
    o.copy(0, value);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn string_list_set(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let zero = o.int(0);
    let held = scratch(o, true);
    let ok_at = as_int(o, ok);
    let target = select(o, ok_at, held, items);
    let at = select(o, ok_at, zero, 1);
    o.svc(Service::SetIndex, 2, target, at, 0);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn string_list_name(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let item = item_at(o, items, 1);
    let equals = o.temp();
    o.load(equals, text("="));
    let at = o.temp();
    o.intrinsic(at, Intrinsic::TextFind, &[item, equals]);
    let zero = o.int(0);
    let stop = o.temp();
    o.intrinsic(stop, Intrinsic::Max, &[at, zero]);
    let range = o.range(None, Some(stop));
    o.svc(Service::Slice, 0, item, range, 0);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn string_list_value_from_index(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let item = item_at(o, items, 1);
    let equals = o.temp();
    o.load(equals, text("="));
    let at = o.temp();
    o.intrinsic(at, Intrinsic::TextFind, &[item, equals]);
    let zero = o.int(0);
    let found = o.temp();
    o.svc(Service::Compare, found, at, zero, CMP_GE);
    let found = as_int(o, found);
    let rest = value_of(o, item);
    let empty = o.temp();
    o.load(empty, text(""));
    let chosen = select(o, found, empty, rest);
    o.copy(0, chosen);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn string_list_set_value_from_index(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let item = item_at(o, items, 1);
    let equals = o.temp();
    o.load(equals, text("="));
    let at = o.temp();
    o.intrinsic(at, Intrinsic::TextFind, &[item, equals]);
    let zero = o.int(0);
    let stop = o.temp();
    o.intrinsic(stop, Intrinsic::Max, &[at, zero]);
    let range = o.range(None, Some(stop));
    let parts = o.temps(3);
    o.svc(Service::Slice, parts, item, range, 0);
    o.copy(parts + 1, equals);
    o.copy(parts + 2, 2);
    let line = o.temp();
    o.svc(Service::Concat, line, parts, parts + 2, 0);
    let ok_at = as_int(o, ok);
    let held = scratch(o, true);
    let target = select(o, ok_at, held, items);
    let index = select(o, ok_at, zero, 1);
    o.svc(Service::SetIndex, line, target, index, 0);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn value_of(o: &mut Out, item: usize) -> usize {
    let equals = o.temp();
    o.load(equals, text("="));
    let at = o.temp();
    o.intrinsic(at, Intrinsic::TextFind, &[item, equals]);
    let one = o.int(1);
    o.svc(Service::Arith, at, at, one, OP_ADD);
    let range = o.range(Some(at), None);
    let rest = o.temp();
    o.svc(Service::Slice, rest, item, range, 0);
    rest
}

fn string_list_value(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let at = call_library(o, "%find", &[items, 1])?;
    let zero = o.int(0);
    let found = o.temp();
    o.svc(Service::Compare, found, at, zero, CMP_GE);
    let found = as_int(o, found);
    let item = item_at(o, items, at);
    let rest = value_of(o, item);
    let empty = o.temp();
    o.load(empty, text(""));
    let chosen = select(o, found, empty, rest);
    o.copy(0, chosen);
    Ok(())
}

fn string_list_index_of_name(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let at = call_library(o, "%find", &[items, 1])?;
    o.copy(0, at);
    Ok(())
}

fn string_list_set_value(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let sorted = field(o, 0, "sorted");
    let sorted = as_int(o, sorted);
    let at = call_library(o, "%find", &[items, 1])?;
    let (zero, one) = (o.int(0), o.int(1));
    let found = o.temp();
    o.svc(Service::Compare, found, at, zero, CMP_GE);
    let found = as_int(o, found);
    let blank = o.temp();
    o.svc(Service::Len, blank, 2, 0, 0);
    o.svc(Service::Compare, blank, blank, zero, CMP_EQ);
    let blank = as_int(o, blank);
    let (missing, kept) = (o.temp(), o.temp());
    o.svc(Service::Arith, missing, one, found, OP_SUB);
    o.svc(Service::Arith, kept, one, blank, OP_SUB);
    let parts = o.temps(3);
    o.copy(parts, 1);
    o.load(parts + 1, text("="));
    o.copy(parts + 2, 2);
    let line = o.temp();
    o.svc(Service::Concat, line, parts, parts + 2, 0);
    let (remove, replace, append) = (o.temp(), o.temp(), o.temp());
    o.svc(Service::Arith, remove, found, blank, OP_MUL);
    o.svc(Service::Arith, replace, found, kept, OP_MUL);
    o.svc(Service::Arith, append, missing, kept, OP_MUL);
    let held = scratch(o, true);
    let target = select(o, remove, held, items);
    let index = select(o, remove, zero, at);
    let removed = o.temp();
    o.intrinsic(removed, Intrinsic::ListRemoveAt, &[target, index]);
    let held = scratch(o, true);
    let target = select(o, replace, held, items);
    let index = select(o, replace, zero, at);
    o.svc(Service::SetIndex, line, target, index, 0);
    let held = scratch(o, false);
    let target = select(o, append, held, items);
    let pushed = o.temp();
    o.intrinsic(pushed, Intrinsic::ListPush, &[target, line]);
    let both = o.temp();
    o.svc(Service::Arith, both, append, sorted, OP_MUL);
    let held = scratch(o, false);
    let target = select(o, both, held, items);
    sort_list(o, target);
    Ok(())
}

fn string_list_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let (lines, one) = (o.temp(), o.int(1));
    o.load(lines, text("\r\n"));
    let joined = o.temp();
    o.intrinsic(joined, Intrinsic::TextJoin, &[items, lines]);
    let len = o.temp();
    o.svc(Service::Len, len, items, 0, 0);
    o.intrinsic(len, Intrinsic::Min, &[len, one]);
    let parts = o.temps(2);
    o.copy(parts, joined);
    o.intrinsic(parts + 1, Intrinsic::TextRepeat, &[lines, len]);
    o.svc(Service::Concat, 0, parts, parts + 1, 0);
    Ok(())
}

fn string_list_set_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let (crlf, lf, cr) = (o.temp(), o.temp(), o.temp());
    o.load(crlf, text("\r\n"));
    o.load(lf, text("\n"));
    o.load(cr, text("\r"));
    let unified = o.temp();
    o.intrinsic(unified, Intrinsic::TextReplace, &[1, crlf, lf]);
    o.intrinsic(unified, Intrinsic::TextReplace, &[unified, cr, lf]);
    let parts = o.temp();
    o.intrinsic(parts, Intrinsic::TextSplit, &[unified, lf]);
    let (zero, one) = (o.int(0), o.int(1));
    let count = o.temp();
    o.svc(Service::Len, count, parts, 0, 0);
    let last = o.temp();
    o.svc(Service::Arith, last, count, one, OP_SUB);
    let tail = o.temp();
    o.intrinsic(tail, Intrinsic::ListAt, &[parts, last]);
    let width = o.temp();
    o.svc(Service::Len, width, tail, 0, 0);
    let blank = o.temp();
    o.svc(Service::Compare, blank, width, zero, CMP_EQ);
    let blank = as_int(o, blank);
    let held = scratch(o, true);
    let target = select(o, blank, held, parts);
    let at = select(o, blank, zero, last);
    let removed = o.temp();
    o.intrinsic(removed, Intrinsic::ListRemoveAt, &[target, at]);
    set_field(o, 0, "items", parts);
    let sorted = field(o, 0, "sorted");
    let on = as_int(o, sorted);
    let empty = scratch(o, false);
    let sortable = select(o, on, empty, parts);
    sort_list(o, sortable);
    Ok(())
}

fn delimited_join(o: &mut Out, delimiter: usize, quote: usize, strict: usize) {
    let items = field(o, 0, "items");
    o.intrinsic(0, Intrinsic::TextJoinDelimited, &[items, delimiter, quote, strict]);
}

fn string_list_comma_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (o.temp(), o.temp(), o.temp());
    o.load(delimiter, text(","));
    o.load(quote, text("\""));
    o.load(strict, Const::Bool(false));
    delimited_join(o, delimiter, quote, strict);
    Ok(())
}

fn string_list_delimited_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (field(o, 0, "delimiter"), field(o, 0, "quote"), field(o, 0, "strict"));
    delimited_join(o, delimiter, quote, strict);
    Ok(())
}

fn replace_items(o: &mut Out, items: usize) {
    set_field(o, 0, "items", items);
    let sorted = field(o, 0, "sorted");
    let on = as_int(o, sorted);
    let empty = scratch(o, false);
    let sortable = select(o, on, empty, items);
    sort_list(o, sortable);
}

fn string_list_set_comma_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (o.temp(), o.temp(), o.temp());
    o.load(delimiter, text(","));
    o.load(quote, text("\""));
    o.load(strict, Const::Bool(false));
    let items = o.temp();
    o.intrinsic(items, Intrinsic::TextParseDelimited, &[1, delimiter, quote, strict]);
    replace_items(o, items);
    Ok(())
}

fn string_list_set_delimited_text(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delimiter, quote, strict) = (field(o, 0, "delimiter"), field(o, 0, "quote"), field(o, 0, "strict"));
    let items = o.temp();
    o.intrinsic(items, Intrinsic::TextParseDelimited, &[1, delimiter, quote, strict]);
    replace_items(o, items);
    Ok(())
}

fn string_list_case_sensitive(o: &mut Out, _end: usize) -> Result<(), String> {
    o.load(0, Const::Bool(false));
    Ok(())
}

fn string_list_set_case_sensitive(o: &mut Out, end: usize) -> Result<(), String> {
    let keep = o.temp();
    o.svc(Service::Test, keep, 1, 0, 1);
    let message = o.temp();
    o.load(message, text("TStringList.CaseSensitive is not available in a standalone program"));
    require(o, keep, message, end);
    Ok(())
}

fn string_list_index_of(o: &mut Out, _end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let (names, key) = (o.temp(), o.temp());
    o.copy(names, items);
    o.load(key, Const::Native(Intrinsic::TextUpper));
    let upper = o.temp();
    o.intrinsic(upper, Intrinsic::ListMap, &[names, key]);
    let wanted = o.temp();
    o.intrinsic(wanted, Intrinsic::TextUpper, &[1]);
    let pushed = o.temp();
    o.intrinsic(pushed, Intrinsic::ListPush, &[upper, wanted]);
    let first = o.temp();
    o.intrinsic(first, Intrinsic::ListIndexOf, &[upper, wanted]);
    let one = o.int(1);
    let sentinel = o.temp();
    o.svc(Service::Arith, sentinel, pushed, one, OP_SUB);
    let hit = o.temp();
    o.svc(Service::Compare, hit, first, sentinel, CMP_LT);
    let hit = as_int(o, hit);
    let none = o.int(-1);
    let chosen = select(o, hit, none, first);
    o.copy(0, chosen);
    Ok(())
}

fn string_list_delete(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let ok = list_index_ok(o, 1, items);
    let zero = o.int(0);
    let held = scratch(o, true);
    let ok_at = as_int(o, ok);
    let target = select(o, ok_at, held, items);
    let at = select(o, ok_at, zero, 1);
    let removed = o.temp();
    o.intrinsic(removed, Intrinsic::ListRemoveAt, &[target, at]);
    require_list_index(o, ok, 1, end);
    Ok(())
}

fn string_list_insert(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let zero = o.int(0);
    let len = o.temp();
    o.svc(Service::Len, len, items, 0, 0);
    let (low, high) = (o.temp(), o.temp());
    o.svc(Service::Compare, low, 1, zero, CMP_GE);
    o.svc(Service::Compare, high, 1, len, CMP_LE);
    o.svc(Service::Arith, low, low, high, abi::ARITH_AND);
    let held = scratch(o, false);
    let ok_at = as_int(o, low);
    let target = select(o, ok_at, held, items);
    let at = select(o, ok_at, zero, 1);
    o.intrinsic(len, Intrinsic::ListInsert, &[target, at, 2]);
    require_list_index(o, low, 1, end);
    Ok(())
}

fn string_list_exchange(o: &mut Out, end: usize) -> Result<(), String> {
    let items = field(o, 0, "items");
    let (first, second) = (list_index_ok(o, 1, items), list_index_ok(o, 2, items));
    let ok = o.temp();
    o.svc(Service::Arith, ok, first, second, abi::ARITH_AND);
    let (a, b) = (item_at(o, items, 1), item_at(o, items, 2));
    let zero = o.int(0);
    let held = scratch(o, true);
    let ok_at = as_int(o, ok);
    let target = select(o, ok_at, held, items);
    let (at_a, at_b) = (select(o, ok_at, zero, 1), select(o, ok_at, zero, 2));
    o.svc(Service::SetIndex, b, target, at_a, 0);
    o.svc(Service::SetIndex, a, target, at_b, 0);
    let first_at = as_int(o, first);
    let bad = select(o, first_at, 1, 2);
    require_list_index(o, ok, bad, end);
    Ok(())
}

fn step(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    o.svc(Service::Arith, 3, 3, one, OP_ADD);
    Ok(())
}

fn step_item(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    o.svc(Service::Arith, 5, 5, one, OP_ADD);
    Ok(())
}

fn find_start(o: &mut Out, _end: usize) -> Result<(), String> {
    o.load(2, Const::Int(-1));
    o.load(3, Const::Int(0));
    o.svc(Service::Len, 4, 0, 0, 0);
    o.intrinsic(6, Intrinsic::TextUpper, &[1]);
    Ok(())
}

fn find_test(o: &mut Out, _end: usize) -> Result<(), String> {
    let zero = o.int(0);
    let equals = o.temp();
    o.load(equals, text("="));
    let at = o.temp();
    o.intrinsic(at, Intrinsic::TextFind, &[5, equals]);
    let has = o.temp();
    o.svc(Service::Compare, has, at, zero, CMP_GE);
    let stop = o.temp();
    o.intrinsic(stop, Intrinsic::Max, &[at, zero]);
    let range = o.range(None, Some(stop));
    let key = o.temp();
    o.svc(Service::Slice, key, 5, range, 0);
    o.intrinsic(key, Intrinsic::TextUpper, &[key]);
    let same = o.temp();
    o.svc(Service::Compare, same, key, 6, CMP_EQ);
    o.svc(Service::Arith, 7, has, same, abi::ARITH_AND);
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
    let done = b.cmp_jump(Op::JumpIfGe, 3 + u8::from(test.is_none()) * 2, 4 + u8::from(test.is_none()) * 2, false);
    let counter = 3 + u8::from(test.is_none()) * 2;
    let item = if test.is_some() { 5 } else { 7 };
    b.abc(Op::GetIndex, item, 0, counter);
    let found = match test {
        Some(test) => {
            piece(&mut b, test)?;
            Some(b.jump(Op::JumpIf, 7))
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
    b.jump_to(Op::JumpBack, 0, None, top).map_err(|e| e.to_string())?;
    if let Some(found) = found {
        b.here(found).map_err(|e| e.to_string())?;
        b.abc(Op::Move, accumulator, counter, 0);
    }
    b.here(done).map_err(|e| e.to_string())?;
    b.abc(Op::Return, accumulator, 2, 0);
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

fn parse_checked(o: &mut Out, end: usize, integer: bool, unsigned: bool) -> Result<(), String> {
    let original = o.temp();
    o.copy(original, 0);
    let value = o.temp();
    if integer {
        let args = o.temps(4);
        o.copy(args, 0);
        for k in 1..4 {
            o.load(args + k, Const::Nil);
        }
        o.intrinsic(value, Intrinsic::ParseInteger, &[args, args + 1, args + 2, args + 3]);
    } else {
        let nil = o.temp();
        o.load(nil, Const::Nil);
        o.intrinsic(value, Intrinsic::ParseNumber, &[0, nil]);
    }
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let ok = o.temp();
    o.svc(Service::Compare, ok, value, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, ok, ok, 0, 1);
    let zero = o.int(0);
    let known = or_default(o, value, zero);
    if unsigned {
        let positive = o.temp();
        o.svc(Service::Compare, positive, known, zero, CMP_GE);
        o.svc(Service::Arith, ok, ok, positive, abi::ARITH_AND);
    }
    o.copy(0, known);
    let parts = o.temps(3);
    o.load(parts, text("'"));
    o.copy(parts + 1, original);
    o.load(parts + 2, text(if integer { "' is not a valid integer value" } else { "' is not a valid floating point value" }));
    let message = o.temp();
    o.svc(Service::Concat, message, parts, parts + 2, 0);
    require(o, ok, message, end);
    Ok(())
}

fn str_to_integer(o: &mut Out, end: usize) -> Result<(), String> {
    parse_checked(o, end, true, false)
}

fn str_to_unsigned(o: &mut Out, end: usize) -> Result<(), String> {
    parse_checked(o, end, true, true)
}

fn str_to_float(o: &mut Out, end: usize) -> Result<(), String> {
    parse_checked(o, end, false, false)
}

fn var_type(o: &mut Out, _end: usize) -> Result<(), String> {
    let tag = o.temp();
    o.intrinsic(tag, Intrinsic::TypeCode, &[0]);
    let table = o.global(VARTYPES);
    let other = o.int(13);
    let code = o.temp();
    o.intrinsic(code, Intrinsic::MapGetOr, &[table, tag, other]);
    let (integer, wide) = (o.int(i64::from(abi::INT)), o.int(20));
    let (is_integer, low, high) = (o.temp(), o.temp(), o.temp());
    o.svc(Service::Compare, is_integer, tag, integer, CMP_EQ);
    let (lowest, highest) = (o.int(i64::from(i32::MIN)), o.int(i64::from(i32::MAX)));
    o.svc(Service::Compare, low, 0, lowest, CMP_LT);
    o.svc(Service::Compare, high, 0, highest, CMP_GT);
    o.svc(Service::Arith, low, low, high, abi::ARITH_OR);
    o.svc(Service::Arith, low, low, is_integer, abi::ARITH_AND);
    let at = as_int(o, low);
    let chosen = select(o, at, code, wide);
    o.copy(0, chosen);
    Ok(())
}

fn array_index_ok(o: &mut Out, index: usize, array: usize) -> usize {
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let present = o.temp();
    o.svc(Service::Compare, present, array, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, present, present, 0, 1);
    let present = as_int(o, present);
    let empty = scratch(o, false);
    let source = select(o, present, empty, array);
    list_index_ok(o, index, source)
}

fn require_array_index(o: &mut Out, ok: usize, end: usize) {
    let message = o.temp();
    o.load(message, text("Out of range"));
    require_kind(o, ok, exc::OUT_OF_RANGE, message, end);
}

fn var_array_get(o: &mut Out, end: usize) -> Result<(), String> {
    let (key, container) = reference(o, 0);
    let array = o.temp();
    o.svc(Service::GetIndex, array, container, key, 0);
    let ok = array_index_ok(o, 1, array);
    let ok_at = as_int(o, ok);
    let held = scratch(o, true);
    let source = select(o, ok_at, held, array);
    let zero = o.int(0);
    let at = select(o, ok_at, zero, 1);
    o.intrinsic(0, Intrinsic::ListAt, &[source, at]);
    require_array_index(o, ok, end);
    Ok(())
}

fn var_array_set(o: &mut Out, end: usize) -> Result<(), String> {
    let (key, container) = reference(o, 2);
    let array = o.temp();
    o.svc(Service::GetIndex, array, container, key, 0);
    let ok = array_index_ok(o, 1, array);
    let ok_at = as_int(o, ok);
    let held = scratch(o, true);
    let target = select(o, ok_at, held, array);
    let zero = o.int(0);
    let at = select(o, ok_at, zero, 1);
    o.svc(Service::SetIndex, 0, target, at, 0);
    require_array_index(o, ok, end);
    Ok(())
}

const UNIX_DELTA: f64 = 25_569.0;
const SECONDS_PER_DAY: f64 = 86_400.0;

fn in_range(o: &mut Out, x: usize, below: i64) -> usize {
    let (zero, limit) = (o.int(0), o.int(below));
    let (low, high) = (o.temp(), o.temp());
    o.svc(Service::Compare, low, x, zero, CMP_GE);
    o.svc(Service::Compare, high, x, limit, CMP_LT);
    o.svc(Service::Arith, low, low, high, abi::ARITH_AND);
    low
}

fn checked_date(o: &mut Out) -> (usize, usize) {
    let days = o.temp();
    o.intrinsic(days, Intrinsic::DateFromParts, &[0, 1, 2]);
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let real = o.temp();
    o.svc(Service::Compare, real, days, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, real, real, 0, 1);
    let (one, limit) = (o.int(1), o.int(10_000));
    let (low, high) = (o.temp(), o.temp());
    o.svc(Service::Compare, low, 0, one, CMP_GE);
    o.svc(Service::Compare, high, 0, limit, CMP_LT);
    o.svc(Service::Arith, real, real, low, abi::ARITH_AND);
    o.svc(Service::Arith, real, real, high, abi::ARITH_AND);
    let zero = o.int(0);
    let known = or_default(o, days, zero);
    let delta = o.temp();
    o.load(delta, Const::Num(UNIX_DELTA));
    let value = o.temp();
    o.svc(Service::Arith, value, known, delta, OP_ADD);
    (value, real)
}

fn checked_time(o: &mut Out) -> (usize, usize) {
    let hour = in_range(o, 0, 24);
    let minute = in_range(o, 1, 60);
    let second = in_range(o, 2, 60);
    let milli = in_range(o, 3, 1000);
    for part in [minute, second, milli] {
        o.svc(Service::Arith, hour, hour, part, abi::ARITH_AND);
    }
    let (hours, minutes, seconds) = (o.int(3_600_000), o.int(60_000), o.int(1000));
    let total = o.temp();
    o.svc(Service::Arith, total, 0, hours, OP_MUL);
    let piece = o.temp();
    for (reg, scale) in [(1, minutes), (2, seconds)] {
        o.svc(Service::Arith, piece, reg, scale, OP_MUL);
        o.svc(Service::Arith, total, total, piece, OP_ADD);
    }
    o.svc(Service::Arith, total, total, 3, OP_ADD);
    let day = o.temp();
    o.load(day, Const::Num(SECONDS_PER_DAY * 1000.0));
    let value = o.temp();
    o.svc(Service::Arith, value, total, day, OP_DIV);
    (value, hour)
}

fn encode_date(o: &mut Out, end: usize) -> Result<(), String> {
    let (value, real) = checked_date(o);
    o.copy(0, value);
    let message = o.temp();
    o.load(message, text("Invalid argument to date encode"));
    require(o, real, message, end);
    Ok(())
}

fn encode_time(o: &mut Out, end: usize) -> Result<(), String> {
    let (value, real) = checked_time(o);
    o.copy(0, value);
    let message = o.temp();
    o.load(message, text("Invalid argument to time encode"));
    require(o, real, message, end);
    Ok(())
}

fn encode_date_time(o: &mut Out, _end: usize) -> Result<(), String> {
    let date = call_library(o, "encodedate", &[0, 1, 2])?;
    let time = call_library(o, "encodetime", &[3, 4, 5, 6])?;
    let (zero, one, two) = (o.int(0), o.int(1), o.int(2));
    let negative = o.temp();
    o.svc(Service::Compare, negative, date, zero, CMP_LT);
    let negative = as_int(o, negative);
    let sign = o.temp();
    o.svc(Service::Arith, sign, negative, two, OP_MUL);
    o.svc(Service::Arith, sign, one, sign, OP_SUB);
    let signed = o.temp();
    o.svc(Service::Arith, signed, time, sign, OP_MUL);
    o.svc(Service::Arith, 0, date, signed, OP_ADD);
    Ok(())
}

fn store_if(o: &mut Out, ok: usize, value: usize, target: usize) {
    let (key, container) = reference(o, target);
    let ok = as_int(o, ok);
    let held = scratch(o, true);
    let zero = o.int(0);
    let chosen = select(o, ok, held, container);
    let at = select(o, ok, zero, key);
    o.svc(Service::SetIndex, value, chosen, at, 0);
}

fn try_encode_date(o: &mut Out, _end: usize) -> Result<(), String> {
    let (value, real) = checked_date(o);
    store_if(o, real, value, 3);
    o.copy(0, real);
    Ok(())
}

fn try_encode_time(o: &mut Out, _end: usize) -> Result<(), String> {
    let (value, real) = checked_time(o);
    store_if(o, real, value, 4);
    o.copy(0, real);
    Ok(())
}

fn date_field_of(o: &mut Out, value: usize, field: i64) -> usize {
    let (code, origin) = (o.int(field), o.temp());
    o.load(origin, Const::Int(-(UNIX_DELTA as i64)));
    let out = o.temp();
    o.intrinsic(out, Intrinsic::DateField, &[value, code, origin]);
    out
}

macro_rules! date_part {
    ($name:ident, $field:expr) => {
        fn $name(o: &mut Out, _end: usize) -> Result<(), String> {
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

fn decode_into(o: &mut Out, fields: &[i64]) {
    for (k, &field) in fields.iter().enumerate() {
        let part = date_field_of(o, 0, field);
        let (key, container) = reference(o, 1 + k);
        o.svc(Service::SetIndex, part, container, key, 0);
    }
}

fn decode_date(o: &mut Out, _end: usize) -> Result<(), String> {
    decode_into(o, &[0, 1, 2]);
    Ok(())
}

fn decode_time(o: &mut Out, _end: usize) -> Result<(), String> {
    decode_into(o, &[4, 5, 6, 7]);
    Ok(())
}

fn date_of(o: &mut Out, _end: usize) -> Result<(), String> {
    let days = date_field_of(o, 0, 8);
    let one = o.temp();
    o.load(one, Const::Num(1.0));
    o.svc(Service::Arith, 0, days, one, OP_MUL);
    Ok(())
}

fn time_of(o: &mut Out, _end: usize) -> Result<(), String> {
    let ms = date_field_of(o, 0, 9);
    let day = o.temp();
    o.load(day, Const::Num(SECONDS_PER_DAY * 1000.0));
    o.svc(Service::Arith, 0, ms, day, OP_DIV);
    Ok(())
}

fn is_leap_year(o: &mut Out, _end: usize) -> Result<(), String> {
    let (zero, four, hundred, quad) = (o.int(0), o.int(4), o.int(100), o.int(400));
    let (a, b, c) = (o.temp(), o.temp(), o.temp());
    o.svc(Service::Arith, a, 0, four, OP_MOD);
    o.svc(Service::Compare, a, a, zero, CMP_EQ);
    o.svc(Service::Arith, b, 0, hundred, OP_MOD);
    o.svc(Service::Compare, b, b, zero, CMP_NE);
    o.svc(Service::Arith, c, 0, quad, OP_MOD);
    o.svc(Service::Compare, c, c, zero, CMP_EQ);
    o.svc(Service::Arith, b, b, c, abi::ARITH_OR);
    o.svc(Service::Arith, 0, a, b, abi::ARITH_AND);
    Ok(())
}

fn shift_by(o: &mut Out, unit: i64) {
    let one = o.int(1);
    let amount = or_default(o, 1, one);
    let unit = o.int(unit);
    o.intrinsic(0, Intrinsic::DateShift, &[0, amount, unit]);
}

fn inc_day(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    let amount = or_default(o, 1, one);
    o.svc(Service::Arith, 0, 0, amount, OP_ADD);
    Ok(())
}

fn inc_hour(o: &mut Out, _end: usize) -> Result<(), String> {
    shift_by(o, 3_600_000);
    Ok(())
}

fn inc_minute(o: &mut Out, _end: usize) -> Result<(), String> {
    shift_by(o, 60_000);
    Ok(())
}

fn inc_second(o: &mut Out, _end: usize) -> Result<(), String> {
    shift_by(o, 1000);
    Ok(())
}

fn inc_milli_second(o: &mut Out, _end: usize) -> Result<(), String> {
    shift_by(o, 1);
    Ok(())
}

fn inc_month(o: &mut Out, end: usize) -> Result<(), String> {
    let one = o.int(1);
    let amount = or_default(o, 1, one);
    let origin = o.temp();
    o.load(origin, Const::Int(-(UNIX_DELTA as i64)));
    let moved = o.temp();
    o.intrinsic(moved, Intrinsic::DateShiftMonths, &[0, amount, origin]);
    let nil = o.temp();
    o.load(nil, Const::Nil);
    let ok = o.temp();
    o.svc(Service::Compare, ok, moved, nil, abi::CMP_IDENTITY);
    o.svc(Service::Test, ok, ok, 0, 1);
    o.copy(0, moved);
    let message = o.temp();
    o.load(message, text("Invalid argument to date encode"));
    require(o, ok, message, end);
    Ok(())
}

fn between(o: &mut Out, unit: i64) {
    let unit = o.int(unit);
    o.intrinsic(0, Intrinsic::DateBetween, &[0, 1, unit]);
}

fn days_between(o: &mut Out, _end: usize) -> Result<(), String> {
    between(o, 86_400_000);
    Ok(())
}

fn hours_between(o: &mut Out, _end: usize) -> Result<(), String> {
    between(o, 3_600_000);
    Ok(())
}

fn minutes_between(o: &mut Out, _end: usize) -> Result<(), String> {
    between(o, 60_000);
    Ok(())
}

fn seconds_between(o: &mut Out, _end: usize) -> Result<(), String> {
    between(o, 1000);
    Ok(())
}

fn date_time_to_unix(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.temp(), o.temp());
    o.load(delta, Const::Num(UNIX_DELTA));
    o.load(day, Const::Num(SECONDS_PER_DAY));
    let seconds = o.temp();
    o.svc(Service::Arith, seconds, 0, delta, OP_SUB);
    o.svc(Service::Arith, seconds, seconds, day, OP_MUL);
    o.intrinsic(0, Intrinsic::RoundAway, &[seconds]);
    Ok(())
}

fn unix_to_date_time(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.temp(), o.temp());
    o.load(delta, Const::Num(UNIX_DELTA));
    o.load(day, Const::Num(SECONDS_PER_DAY));
    let days = o.temp();
    o.svc(Service::Arith, days, 0, day, OP_DIV);
    o.svc(Service::Arith, 0, days, delta, OP_ADD);
    Ok(())
}

fn render_pattern(o: &mut Out, pattern: &str, value: usize) -> usize {
    let (delta, day, shape) = (o.temp(), o.temp(), o.temp());
    o.load(delta, Const::Num(UNIX_DELTA));
    o.load(day, Const::Num(SECONDS_PER_DAY));
    o.load(shape, text(pattern));
    let seconds = o.temp();
    o.svc(Service::Arith, seconds, value, delta, OP_SUB);
    o.svc(Service::Arith, seconds, seconds, day, OP_MUL);
    let out = o.temp();
    o.intrinsic(out, Intrinsic::DateFormat, &[shape, seconds]);
    out
}

fn date_to_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let shown = render_pattern(o, "yyyy-mm-dd", 0);
    o.copy(0, shown);
    Ok(())
}

fn time_to_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let shown = render_pattern(o, "hh:nn:ss", 0);
    o.copy(0, shown);
    Ok(())
}

fn date_time_to_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let date = render_pattern(o, "yyyy-mm-dd", 0);
    let time = render_pattern(o, "hh:nn:ss", 0);
    let parts = o.temps(3);
    o.copy(parts, date);
    o.load(parts + 1, text(" "));
    o.copy(parts + 2, time);
    let both = o.temp();
    o.svc(Service::Concat, both, parts, parts + 2, 0);
    let (ms, days) = (date_field_of(o, 0, 9), date_field_of(o, 0, 8));
    let zero = o.int(0);
    let (has_time, has_date) = (o.temp(), o.temp());
    o.svc(Service::Compare, has_time, ms, zero, CMP_NE);
    o.svc(Service::Compare, has_date, days, zero, CMP_NE);
    let (has_time, has_date) = (as_int(o, has_time), as_int(o, has_date));
    let one = o.int(1);
    let kind = o.temp();
    o.svc(Service::Arith, kind, has_date, one, OP_ADD);
    o.svc(Service::Arith, kind, kind, has_time, OP_MUL);
    let choices = o.temps(3);
    o.copy(choices, date);
    o.copy(choices + 1, time);
    o.copy(choices + 2, both);
    let list = o.temp();
    o.svc(Service::New, list, choices, 3, abi::LIST);
    o.svc(Service::GetIndex, 0, list, kind, 0);
    Ok(())
}

fn format_date_time(o: &mut Out, _end: usize) -> Result<(), String> {
    let (delta, day) = (o.temp(), o.temp());
    o.load(delta, Const::Num(UNIX_DELTA));
    o.load(day, Const::Num(SECONDS_PER_DAY));
    let seconds = o.temp();
    o.svc(Service::Arith, seconds, 1, delta, OP_SUB);
    o.svc(Service::Arith, seconds, seconds, day, OP_MUL);
    o.intrinsic(0, Intrinsic::DateFormat, &[0, seconds]);
    Ok(())
}

fn log_n(o: &mut Out, _end: usize) -> Result<(), String> {
    let (x, base) = (o.temp(), o.temp());
    o.intrinsic(x, Intrinsic::Log, &[1]);
    o.intrinsic(base, Intrinsic::Log, &[0]);
    o.svc(Service::Arith, 0, x, base, OP_DIV);
    Ok(())
}

fn delete(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    let (key, container) = reference(o, 0);
    let s = o.temp();
    o.svc(Service::GetIndex, s, container, key, 0);
    let len = o.temp();
    o.svc(Service::Len, len, s, 0, 0);
    let (from_ok, within, count_ok) = (o.temp(), o.temp(), o.temp());
    o.svc(Service::Compare, from_ok, 1, one, CMP_GE);
    o.svc(Service::Compare, within, 1, len, CMP_LE);
    o.svc(Service::Compare, count_ok, 2, one, CMP_GE);
    o.svc(Service::Arith, from_ok, from_ok, within, abi::ARITH_AND);
    o.svc(Service::Arith, from_ok, from_ok, count_ok, abi::ARITH_AND);
    let valid = o.temp();
    o.svc(Service::Convert, valid, from_ok, 0, abi::INT);
    let start = o.temp();
    o.svc(Service::Arith, start, 1, one, OP_SUB);
    o.svc(Service::Arith, start, start, len, OP_SUB);
    o.svc(Service::Arith, start, start, valid, OP_MUL);
    o.svc(Service::Arith, start, len, start, OP_ADD);
    let count = o.temp();
    o.svc(Service::Arith, count, 2, valid, OP_MUL);
    o.svc(Service::Arith, count, start, count, OP_ADD);
    let parts = o.temps(2);
    let head = o.range(None, Some(start));
    o.svc(Service::Slice, parts, s, head, 0);
    let tail = o.range(Some(count), None);
    o.svc(Service::Slice, parts + 1, s, tail, 0);
    let joined = o.temp();
    o.svc(Service::Concat, joined, parts, parts + 1, 0);
    o.svc(Service::SetIndex, joined, container, key, 0);
    Ok(())
}

fn insert(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    let (key, container) = reference(o, 1);
    let s = o.temp();
    o.svc(Service::GetIndex, s, container, key, 0);
    let limit = o.temp();
    o.svc(Service::Len, limit, s, 0, 0);
    o.svc(Service::Arith, limit, limit, one, OP_ADD);
    let at = o.temp();
    o.intrinsic(at, Intrinsic::Max, &[2, one]);
    o.intrinsic(at, Intrinsic::Min, &[at, limit]);
    o.svc(Service::Arith, at, at, one, OP_SUB);
    let parts = o.temps(3);
    let head = o.range(None, Some(at));
    o.svc(Service::Slice, parts, s, head, 0);
    o.copy(parts + 1, 0);
    let tail = o.range(Some(at), None);
    o.svc(Service::Slice, parts + 2, s, tail, 0);
    let joined = o.temp();
    o.svc(Service::Concat, joined, parts, parts + 2, 0);
    o.svc(Service::SetIndex, joined, container, key, 0);
    Ok(())
}

fn bool_to_str(o: &mut Out, _end: usize) -> Result<(), String> {
    let spellings = o.temps(4);
    for (k, spelling) in ["0", "-1", "False", "True"].into_iter().enumerate() {
        o.load(spellings + k, text(spelling));
    }
    let list = o.temp();
    o.svc(Service::New, list, spellings, 4, abi::LIST);
    let (flag, named) = (o.temp(), o.temp());
    o.svc(Service::Test, flag, 0, 0, 0);
    o.svc(Service::Convert, flag, flag, 0, abi::INT);
    o.svc(Service::Test, named, 1, 0, 0);
    o.svc(Service::Convert, named, named, 0, abi::INT);
    let two = o.int(2);
    o.svc(Service::Arith, named, named, two, OP_MUL);
    o.svc(Service::Arith, flag, flag, named, OP_ADD);
    o.svc(Service::GetIndex, 0, list, flag, 0);
    Ok(())
}

fn sqr(o: &mut Out, _end: usize) -> Result<(), String> {
    o.svc(Service::Arith, 0, 0, 0, OP_MUL);
    Ok(())
}

fn frac(o: &mut Out, _end: usize) -> Result<(), String> {
    let whole = o.temp();
    o.intrinsic(whole, Intrinsic::Truncate, &[0]);
    o.svc(Service::Arith, 0, 0, whole, OP_SUB);
    Ok(())
}

fn pi(o: &mut Out, _end: usize) -> Result<(), String> {
    o.load(0, Const::Num(std::f64::consts::PI));
    Ok(())
}

fn odd(o: &mut Out, _end: usize) -> Result<(), String> {
    let one = o.int(1);
    let zero = o.int(0);
    let low = o.temp();
    o.svc(Service::Arith, low, 0, one, abi::ARITH_AND);
    o.svc(Service::Compare, 0, low, zero, CMP_NE);
    Ok(())
}

fn raise_kind(o: &mut Out, kind: usize, message: usize) {
    let pair = o.temps(2);
    o.named(Service::GetGlobal, pair, 0, 0, CLASS);
    o.copy(pair + 1, message);
    o.svc(Service::Construct, pair, 2, 0, 0);
    let base = o.int(USER_BASE);
    let code = o.temp();
    o.svc(Service::Arith, code, kind, base, OP_ADD);
    o.named(Service::SetField, code, pair, 0, "code");
    o.named(Service::SetField, message, pair, 0, "message");
    o.svc(Service::Throw, pair, 0, 0, 0);
}

fn raise_exception(o: &mut Out, _end: usize) -> Result<(), String> {
    raise_kind(o, 0, 1);
    Ok(())
}

fn raise_last_exception(o: &mut Out, end: usize) -> Result<(), String> {
    let pending = o.global(EXCEPTION);
    o.steps.push(Step::BranchNil { test: pending, when: true, empty: false, target: end });
    o.svc(Service::Throw, pending, 0, 0, 0);
    Ok(())
}

fn exception_type(o: &mut Out, end: usize) -> Result<(), String> {
    o.load(0, Const::Int(i64::from(exc::NO_ERROR)));
    let pending = o.global(EXCEPTION);
    o.steps.push(Step::BranchNil { test: pending, when: true, empty: false, target: end });
    let code = o.temp();
    o.named(Service::GetField, code, pending, 0, "code");
    let kinds = o.global(KINDS);
    let fallback = o.int(i64::from(exc::INTERNAL_ERROR));
    o.intrinsic(0, Intrinsic::MapGetOr, &[kinds, code, fallback]);
    Ok(())
}

fn exception_param(o: &mut Out, end: usize) -> Result<(), String> {
    o.load(0, text(""));
    let pending = o.global(EXCEPTION);
    o.steps.push(Step::BranchNil { test: pending, when: true, empty: false, target: end });
    let code = o.temp();
    o.named(Service::GetField, code, pending, 0, "code");
    let base = o.int(USER_BASE);
    let user = o.temp();
    o.svc(Service::Compare, user, code, base, CMP_GE);
    let user = as_int(o, user);
    let message = o.temp();
    o.named(Service::GetField, message, pending, 0, "message");
    o.intrinsic(0, Intrinsic::TextRepeat, &[message, user]);
    Ok(())
}

fn exception_to_string(o: &mut Out, _end: usize) -> Result<(), String> {
    let empty = o.temp();
    o.load(empty, text(""));
    let (one, two) = (o.int(1), o.int(2));
    let mut looked = [0usize; 4];
    for (slot, (name, default)) in [(TEXTS, empty), (OPEN, empty), (CLOSE, empty), (JOINS, one)].into_iter().enumerate() {
        let table = o.global(name);
        looked[slot] = o.temp();
        o.intrinsic(looked[slot], Intrinsic::MapGetOr, &[table, 0, default]);
    }
    let [prefix, open, close, mode] = looked;
    let len = o.temp();
    o.svc(Service::Len, len, 1, 0, 0);
    let given = o.temp();
    o.intrinsic(given, Intrinsic::Min, &[len, one]);
    let (always, optional) = (o.temp(), o.temp());
    o.svc(Service::Compare, always, mode, one, CMP_EQ);
    let always = as_int(o, always);
    o.svc(Service::Compare, optional, mode, two, CMP_EQ);
    let optional = as_int(o, optional);
    o.svc(Service::Arith, optional, optional, given, OP_MUL);
    let joined = o.temp();
    o.svc(Service::Arith, joined, always, optional, OP_ADD);
    let parts = o.temps(4);
    o.copy(parts, prefix);
    o.intrinsic(parts + 1, Intrinsic::TextRepeat, &[open, joined]);
    o.intrinsic(parts + 2, Intrinsic::TextRepeat, &[1, joined]);
    o.intrinsic(parts + 3, Intrinsic::TextRepeat, &[close, joined]);
    o.svc(Service::Concat, 0, parts, parts + 3, 0);
    Ok(())
}

fn exception_proc(o: &mut Out, _end: usize) -> Result<(), String> {
    o.load(0, Const::Int(0));
    Ok(())
}

fn var_is_empty(o: &mut Out, _end: usize) -> Result<(), String> {
    let nil = o.temp();
    o.load(nil, Const::Nil);
    o.svc(Service::Compare, 0, 0, nil, abi::CMP_IDENTITY);
    Ok(())
}

fn var_is_null(o: &mut Out, _end: usize) -> Result<(), String> {
    let null = o.temp();
    o.load(null, Const::Null);
    o.svc(Service::Compare, 0, 0, null, abi::CMP_IDENTITY);
    Ok(())
}

fn null(o: &mut Out, _end: usize) -> Result<(), String> {
    o.load(0, Const::Null);
    Ok(())
}

fn unassigned(o: &mut Out, _end: usize) -> Result<(), String> {
    o.load(0, Const::Nil);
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

fn narrow(o: &mut Out, a: usize, b: usize, mask: i64, sign: Option<i64>) {
    let t = o.temp();
    o.svc(Service::Convert, t, b, 0, abi::INT);
    let m = o.int(mask);
    match sign {
        None => o.svc(Service::Arith, a, t, m, abi::ARITH_AND),
        Some(bit) => {
            let h = o.int(bit);
            o.svc(Service::Arith, t, t, m, abi::ARITH_AND);
            o.svc(Service::Arith, t, t, h, abi::ARITH_XOR);
            o.svc(Service::Arith, a, t, h, OP_SUB);
        }
    }
}

fn convert(o: &mut Out, a: usize, b: usize, conv: Conv) {
    match conv {
        Conv::U8 => narrow(o, a, b, 0xff, None),
        Conv::I8 => narrow(o, a, b, 0xff, Some(0x80)),
        Conv::U16 => narrow(o, a, b, 0xffff, None),
        Conv::I16 => narrow(o, a, b, 0xffff, Some(0x8000)),
        Conv::U32 => narrow(o, a, b, 0xffff_ffff, None),
        Conv::I32 => narrow(o, a, b, 0xffff_ffff, Some(0x8000_0000)),
        Conv::I64 | Conv::Ord | Conv::OrdBool => o.svc(Service::Convert, a, b, 0, abi::INT),
        Conv::F64 => o.svc(Service::Convert, a, b, 0, abi::NUM),
        Conv::F32 => {
            let t = o.temp();
            o.svc(Service::Convert, t, b, 0, abi::FLOAT32);
            o.svc(Service::Convert, a, t, 0, abi::NUM);
        }
        Conv::Currency => {
            let t = o.temp();
            o.svc(Service::Convert, t, b, 0, abi::NUM);
            let scale = o.temp();
            o.load(scale, Const::Num(10000.0));
            o.svc(Service::Arith, t, t, scale, OP_MUL);
            o.intrinsic(t, Intrinsic::RoundAway, &[t]);
            o.svc(Service::Arith, a, t, scale, OP_DIV);
        }
        Conv::Bool => o.svc(Service::Convert, a, b, 0, abi::BOOL),
        Conv::Char => o.intrinsic(a, Intrinsic::TextFromUnits, &[b]),
        Conv::CharOf => o.copy(a, b),
        Conv::Str => o.svc(Service::Format, a, b, 0, 0),
        Conv::OrdChar => {
            let zero = o.int(0);
            o.intrinsic(a, Intrinsic::TextUnitAt, &[b, zero]);
        }
    }
}

fn reference(o: &mut Out, r: usize) -> (usize, usize) {
    let (zero, one) = (o.int(0), o.int(1));
    let (key, container) = (o.temp(), o.temp());
    o.svc(Service::GetIndex, key, r, zero, 0);
    o.svc(Service::GetIndex, container, r, one, 0);
    (key, container)
}

fn cell_get(o: &mut Out, dst: usize, cell: usize) {
    let (zero, one) = (o.int(0), o.int(1));
    let boxed = o.temp();
    o.svc(Service::GetIndex, boxed, cell, one, 0);
    o.svc(Service::GetIndex, dst, boxed, zero, 0);
}

fn cell_set(o: &mut Out, value: usize, cell: usize) {
    let (zero, one) = (o.int(0), o.int(1));
    let boxed = o.temp();
    o.svc(Service::GetIndex, boxed, cell, one, 0);
    o.svc(Service::SetIndex, value, boxed, zero, 0);
}

fn table(o: &mut Out, name: &str, pairs: Vec<(Const, Const)>) {
    let mark = o.mark();
    let count = pairs.len();
    let first = o.temps(count * 2);
    for (k, (key, value)) in pairs.into_iter().enumerate() {
        o.load(first + 2 * k, key);
        o.load(first + 2 * k + 1, value);
    }
    let map = o.temp();
    o.svc(Service::New, map, first, count, abi::MAP);
    o.named(Service::SetGlobal, map, 0, 0, name);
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

    fn native_global(&self, o: &mut Out, v: &Value, dst: usize) -> Result<(), String> {
        let Some(native) = crate::cli::native(v) else {
            return Err("a Pascal procedure constant is not supported in a standalone program".into());
        };
        match library(&native_key(native)) {
            Some(index) => {
                o.named(Service::GetGlobal, dst, 0, 0, &library_name(index));
                Ok(())
            }
            None => Err(format!("Pascal function {} has no standalone implementation", native.name)),
        }
    }

    fn build(&self, o: &mut Out, v: &Value, dst: usize) -> Result<(), String> {
        match v {
            Value::Str(_) | Value::Char(_) if surrogates(v) => {
                let units = unit_list(v);
                let mark = o.mark();
                let first = o.temps(units.len());
                for (k, unit) in units.iter().enumerate() {
                    o.load(first + k, Const::Int(i64::from(*unit)));
                }
                let args: Vec<usize> = (first..first + units.len()).collect();
                o.intrinsic(dst, Intrinsic::TextFromUnits, &args);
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
                o.load(dst, value);
                Ok(())
            }
        }
    }

    fn sequence(&self, o: &mut Out, items: &[Value], dst: usize) -> Result<(), String> {
        let mark = o.mark();
        if items.len() > 1 && items.iter().all(|v| same(v, &items[0])) {
            let count = o.int(items.len() as i64);
            let element = o.temp();
            self.build(o, &items[0], element)?;
            o.svc(Service::NewRepeated, dst, count, element, abi::VALUE);
        } else if items.len() <= MAX_LITERAL {
            let first = o.temps(items.len());
            for (k, item) in items.iter().enumerate() {
                self.build(o, item, first + k)?;
            }
            o.svc(Service::New, dst, first, items.len(), abi::VALUE);
        } else {
            return Err(format!("a Pascal constant of {} different elements is too large", items.len()));
        }
        o.release(mark);
        Ok(())
    }

    fn set(&self, o: &mut Out, v: &Value, dst: usize) -> Result<(), String> {
        let bits = ops::set_bits(v).map_err(|_| "invalid Pascal set constant".to_string())?;
        let members: Vec<i64> = (0..256).filter(|&n| bits.has(n)).collect();
        let mark = o.mark();
        let acc = o.temp();
        o.svc(Service::New, acc, 0, 0, abi::SET);
        for chunk in members.chunks(64) {
            let inner = o.mark();
            let first = o.temps(chunk.len());
            for (k, &n) in chunk.iter().enumerate() {
                o.load(first + k, Const::Int(n));
            }
            let part = o.temp();
            o.svc(Service::New, part, first, chunk.len(), abi::SET);
            o.intrinsic(acc, Intrinsic::SetUnion, &[acc, part]);
            o.release(inner);
        }
        o.copy(dst, acc);
        o.release(mark);
        Ok(())
    }

    fn init(&self, o: &mut Out) -> Result<(), String> {
        let list = o.temp();
        let count = o.int(self.globals.len() as i64);
        let nil = o.temp();
        o.load(nil, Const::Nil);
        o.svc(Service::NewRepeated, list, count, nil, abi::LIST);
        o.named(Service::SetGlobal, list, 0, 0, GLOBALS);
        for (slot, v) in self.globals.iter().enumerate() {
            if self.is_proc(slot) || matches!(v, Value::Nil) {
                continue;
            }
            let mark = o.mark();
            let value = o.temp();
            self.build(o, v, value)?;
            let key = o.int(slot as i64);
            o.svc(Service::SetIndex, value, list, key, 0);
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
        table(o, TEXTS, pick(|s| text(&s.prefix)));
        table(o, OPEN, pick(|s| text(&s.open)));
        table(o, CLOSE, pick(|s| text(&s.close)));
        table(o, JOINS, pick(|s| Const::Int(s.mode)));
        o.load(nil, Const::Nil);
        o.named(Service::SetGlobal, nil, 0, 0, EXCEPTION);
        Ok(())
    }

    fn lower_ext(&self, p: &Proto<Runtime>, pc: usize, i: &Insn) -> Result<(Vec<Step>, usize), String> {
        let mut o = Out::new(usize::from(p.max_stack));
        let (a, b, c) = (i.a(), i.b(), i.c());
        let aux = i.aux as usize;
        match i.opcode() {
            ex::LDGLOB => {
                if aux >= self.globals.len() {
                    return Err(format!("Pascal global {aux} is out of range"));
                }
                if self.is_proc(aux) {
                    o.named(Service::GetGlobal, a, 0, 0, &proc_name(aux));
                } else {
                    let list = o.global(GLOBALS);
                    let key = o.int(aux as i64);
                    o.svc(Service::GetIndex, a, list, key, 0);
                }
            }
            ex::STGLOB => {
                self.variable(aux, "assignment")?;
                let list = o.global(GLOBALS);
                let key = o.int(aux as i64);
                o.svc(Service::SetIndex, a, list, key, 0);
            }
            ex::CONV => {
                let conv = *Conv::ALL.get(c).ok_or("invalid Pascal conversion")?;
                convert(&mut o, a, b, conv);
            }
            ex::NOTNULL => {
                let null = o.temp();
                o.load(null, Const::Null);
                let holds = o.temp();
                o.svc(Service::Compare, holds, a, null, abi::CMP_IDENTITY);
                o.svc(Service::Test, holds, holds, 0, 1);
                let message = o.temp();
                o.load(message, text(""));
                require_kind(&mut o, holds, exc::NULL_VARIANT_ERROR, message, pc + usize::from(i.len));
            }
            ex::BITS | ex::BOOLBITS => match Bits::from_u32(i.aux.min(4)) {
                Bits::And => o.svc(Service::Arith, a, b, c, abi::ARITH_AND),
                Bits::Or => o.svc(Service::Arith, a, b, c, abi::ARITH_OR),
                Bits::Xor => o.svc(Service::Arith, a, b, c, abi::ARITH_XOR),
                shift => {
                    let mask = o.int(63);
                    let count = o.temp();
                    o.svc(Service::Arith, count, c, mask, abi::ARITH_AND);
                    let op = if shift == Bits::Shl { abi::ARITH_SHL } else { abi::ARITH_USHR };
                    o.svc(Service::Arith, a, b, count, op);
                }
            },
            ex::NOT => o.svc(Service::Invert, a, b, 0, 0),
            ex::NOTB => o.svc(Service::Test, a, b, 0, 1),
            ex::COPY => o.svc(Service::CopyValue, a, b, 0, 0),
            ex::FIELD => {
                let key = o.int(aux as i64);
                o.svc(Service::GetIndex, a, b, key, 0);
            }
            ex::SETFIELD => {
                let key = o.int(aux as i64);
                o.svc(Service::SetIndex, a, b, key, 0);
            }
            ex::REFEL => {
                let pair = o.temps(2);
                o.copy(pair, c);
                o.copy(pair + 1, b);
                o.svc(Service::New, a, pair, 2, abi::LIST);
            }
            ex::REFFLD => {
                let pair = o.temps(2);
                o.load(pair, Const::Int(aux as i64));
                o.copy(pair + 1, b);
                o.svc(Service::New, a, pair, 2, abi::LIST);
            }
            ex::REFGLOB => {
                self.variable(aux, "a reference")?;
                let pair = o.temps(2);
                o.load(pair, Const::Int(aux as i64));
                o.named(Service::GetGlobal, pair + 1, 0, 0, GLOBALS);
                o.svc(Service::New, a, pair, 2, abi::LIST);
            }
            ex::REFGET => {
                let (key, container) = reference(&mut o, b);
                o.svc(Service::GetIndex, a, container, key, 0);
            }
            ex::REFSET => {
                let (key, container) = reference(&mut o, a);
                o.svc(Service::SetIndex, b, container, key, 0);
            }
            ex::STRGET => {
                let one = o.int(1);
                let k = o.temp();
                o.svc(Service::Arith, k, c, one, OP_SUB);
                o.svc(Service::GetIndex, a, b, k, 0);
            }
            ex::STRSET => {
                let one = o.int(1);
                let k = o.temp();
                o.svc(Service::Arith, k, b, one, OP_SUB);
                let probe = o.temp();
                o.svc(Service::GetIndex, probe, a, k, 0);
                let head = o.range(None, Some(k));
                let parts = o.temps(3);
                o.svc(Service::Slice, parts, a, head, 0);
                o.copy(parts + 1, c);
                let tail = o.temps(3);
                o.svc(Service::Arith, tail, k, one, OP_ADD);
                o.load(tail + 1, Const::Nil);
                o.load(tail + 2, Const::Nil);
                o.svc(Service::Slice, parts + 2, a, tail, 0);
                o.svc(Service::Concat, a, parts, parts + 2, 0);
            }
            ex::MKARR => o.svc(Service::New, a, b, c, abi::LIST),
            ex::MKSTATIC => o.svc(Service::New, a, b, c, abi::VALUE),
            ex::MKSET => {
                let acc = o.temp();
                o.svc(Service::New, acc, 0, 0, abi::SET);
                let one = o.int(1);
                for k in 0..c {
                    let mark = o.mark();
                    let bounds = o.temps(2);
                    o.copy(bounds, b + 2 * k);
                    o.svc(Service::Arith, bounds + 1, b + 2 * k + 1, one, OP_ADD);
                    let run = o.temp();
                    o.intrinsic(run, Intrinsic::Range, &[bounds, bounds + 1]);
                    o.intrinsic(run, Intrinsic::SetFrom, &[run]);
                    o.intrinsic(acc, Intrinsic::SetUnion, &[acc, run]);
                    o.release(mark);
                }
                o.copy(a, acc);
            }
            ex::IN => o.svc(Service::Contains, a, b, c, 0),
            ex::SETOP => {
                let op = match i.aux {
                    0 => abi::ARITH_OR,
                    1 => OP_SUB,
                    _ => abi::ARITH_AND,
                };
                o.svc(Service::Arith, a, b, c, op);
            }
            ex::SETBIT => {
                let single = o.temp();
                o.svc(Service::New, single, b, 1, abi::SET);
                let op = if i.aux == 1 { abi::ARITH_OR } else { OP_SUB };
                o.svc(Service::Arith, a, a, single, op);
            }
            ex::THROW => o.svc(Service::Throw, a, 0, 0, 0),
            ex::CATCH => o.named(Service::SetGlobal, a, 0, 0, EXCEPTION),
            ex::LENGTH => o.svc(Service::Len, a, b, 0, 0),
            ex::SETLEN => {
                let zero = o.int(0);
                let len = o.temp();
                o.svc(Service::Len, len, a, 0, 0);
                let keep = o.temp();
                o.intrinsic(keep, Intrinsic::Min, &[len, b]);
                o.intrinsic(keep, Intrinsic::Max, &[keep, zero]);
                let range = o.range(None, Some(keep));
                let head = o.temp();
                o.svc(Service::Slice, head, a, range, 0);
                let extra = o.temp();
                o.svc(Service::Arith, extra, b, keep, OP_SUB);
                let tail = o.temp();
                o.svc(Service::NewRepeated, tail, extra, c, abi::LIST);
                o.intrinsic(a, Intrinsic::ListConcat, &[head, tail]);
            }
            ex::SETSTRLEN => {
                let fill = o.temp();
                o.load(fill, Const::Text(vec![0]));
                let pad = o.temp();
                o.intrinsic(pad, Intrinsic::TextRepeat, &[fill, b]);
                let parts = o.temps(2);
                o.copy(parts, a);
                o.copy(parts + 1, pad);
                let joined = o.temp();
                o.svc(Service::Concat, joined, parts, parts + 1, 0);
                let range = o.range(None, Some(b));
                o.svc(Service::Slice, a, joined, range, 0);
            }
            ex::ISCLS => o.load(a, Const::Bool(false)),
            ex::ASCLS => {
                o.copy(a, b);
                o.steps.push(Step::BranchNil { test: b, when: true, empty: false, target: pc + usize::from(i.len) });
                let (kind, message) = (o.int(i64::from(exc::INTERFACE_NOT_SUPPORTED)), o.temp());
                o.load(message, text(""));
                raise_kind(&mut o, kind, message);
            }
            ex::LIBCALL => {
                let lib = LIBS.get(aux).ok_or("invalid Pascal library function")?;
                apply(&mut o, lib, pc + usize::from(i.len))?;
            }
            ex::INITGLOBALS => self.init(&mut o)?,
            other => return Err(format!("unsupported Pascal extension opcode {other}")),
        }
        Ok((o.steps, o.peak))
    }

    fn lower_core(&self, p: &Proto<Runtime>, i: &Insn) -> Result<Option<(Vec<Step>, usize)>, String> {
        let Some(op) = i.op() else { return Ok(None) };
        let mut o = Out::new(usize::from(p.max_stack));
        let (a, b) = (i.a(), i.b());
        match op {
            Op::NewCell => {
                let pair = o.temps(2);
                let holder = o.temp();
                o.copy(holder, b);
                o.svc(Service::New, pair + 1, holder, 1, abi::LIST);
                o.load(pair, Const::Int(0));
                o.svc(Service::New, a, pair, 2, abi::LIST);
            }
            Op::Add | Op::Sub | Op::Mul | Op::Div | Op::Mod => {
                let imm = match op {
                    Op::Add => OP_ADD,
                    Op::Sub => OP_SUB,
                    Op::Mul => OP_MUL,
                    Op::Div => OP_DIV,
                    _ => OP_MOD,
                };
                null_arith(&mut o, a, b, i.c(), imm);
            }
            Op::Neg => {
                let null = o.temp();
                o.load(null, Const::Null);
                let holds = o.temp();
                o.svc(Service::Compare, holds, b, null, abi::CMP_IDENTITY);
                let any = as_int(&mut o, holds);
                let one = o.int(1);
                let operand = select(&mut o, any, b, one);
                let negated = o.temp();
                o.svc(Service::Neg, negated, operand, 0, 0);
                let chosen = select(&mut o, any, negated, null);
                o.copy(a, chosen);
            }
            Op::GetCell => cell_get(&mut o, a, b),
            Op::SetCell => cell_set(&mut o, b, a),
            Op::GetUpvalCell => {
                let cell = o.temp();
                o.svc(Service::GetUpvalue, cell, b, 0, 0);
                cell_get(&mut o, a, cell);
            }
            Op::SetUpvalCell => {
                let cell = o.temp();
                o.svc(Service::GetUpvalue, cell, b, 0, 0);
                cell_set(&mut o, a, cell);
            }
            Op::LoadK | Op::LoadKX => {
                let k = if op == Op::LoadK { i.du() } else { i.aux as usize };
                let v = p.consts.get(k).ok_or("constant out of range")?;
                if !(matches!(v, Value::Array(_) | Value::Record(_) | Value::Set(_) | Value::Func(_)) || surrogates(v)) {
                    return Ok(None);
                }
                self.build(&mut o, v, a)?;
            }
            _ => return Ok(None),
        }
        Ok(Some((o.steps, o.peak)))
    }
}

impl Adapter<Runtime> for Standalone {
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

    fn facts(&self, p: &Proto<Runtime>) -> FunctionFacts {
        let mut temporaries = 0;
        for (pc, i) in p.insns() {
            let peak = if i.is_ext() {
                self.lower_ext(p, pc, &i).map(|(_, peak)| peak)
            } else {
                self.lower_core(p, &i).map(|steps| steps.map_or(0, |(_, peak)| peak))
            };
            temporaries = temporaries.max(peak.unwrap_or(0));
        }
        let required = if p.name.starts_with("pas.lib.") { 0 } else { usize::from(p.nparams) };
        FunctionFacts { required, temporaries, ..Default::default() }
    }

    fn extension(&self, p: &Proto<Runtime>, pc: usize, i: &Insn) -> Result<Vec<Step>, String> {
        self.lower_ext(p, pc, i).map(|(steps, _)| steps)
    }

    fn core(&self, p: &Proto<Runtime>, _pc: usize, i: &Insn) -> Result<Option<Vec<Step>>, String> {
        Ok(self.lower_core(p, i)?.map(|(steps, _)| steps))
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

    fn globals(&self) -> Vec<(String, Global)> {
        vec![(CLASS.to_string(), Global::ErrorClass { base: None })]
    }

    fn methods(&self) -> Vec<(u8, &'static str, Intrinsic)> {
        Vec::new()
    }

    fn kind_names(&self) -> Vec<(u8, &'static str)> {
        vec![(abi::ON_NULL, "Null")]
    }

    fn errors(&self) -> Vec<(u32, &'static str)> {
        runtime_kinds().into_iter().map(|(code, _)| (code, CLASS)).collect()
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
    b.abc(Op::Return, 0, 2, 0);
    let bound = usize::from(lib.arity).max(2);
    let data = PasProto { name: name.as_str().into(), cols: vec![] };
    b.finish_with_ext_regs(data, |_| bound).map(Rc::new).map_err(|e| e.to_string())
}

fn initializer() -> Result<Rc<Proto<Runtime>>, String> {
    let mut b = Builder::<Runtime>::new("pas.init", 0, false);
    b.ext(ex::INITGLOBALS, 0, 0, 0);
    b.abc(Op::Return, 0, 1, 0);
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
            Some(Op::LoadK) => i.du(),
            Some(Op::LoadKX) => i.aux as usize,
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
    compiler.add_dynamic(Program { lang: &rt, adapter: &adapter, roots, entries })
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
    fn arguments_are_made_contiguous() {
        let mut o = Out::new(5);
        o.intrinsic(0, Intrinsic::Max, &[3, 1]);
        match o.steps.last() {
            Some(Step::Intrinsic { first, count, .. }) => assert_eq!((*first, *count), (5, 2)),
            other => panic!("unexpected step {other:?}"),
        }
        assert_eq!(o.peak, 2);
        assert_eq!(o.mark(), 0);
    }

    #[test]
    fn adjacent_arguments_are_used_in_place() {
        let mut o = Out::new(5);
        o.intrinsic(0, Intrinsic::Max, &[1, 2]);
        assert_eq!(o.steps.len(), 1);
        assert_eq!(o.peak, 0);
    }

    #[test]
    fn every_runtime_error_has_a_kind() {
        let kinds = runtime_kinds();
        let codes: BTreeSet<u32> = kinds.iter().map(|(code, _)| *code).collect();
        assert_eq!(codes.len(), kinds.len());
    }
}
