//! The library functions of a standalone program. Each one is a function of the module that the
//! program calls by its library name; the operations are written over the shared intrinsics.

mod conversions;
mod dates;
mod errors;
mod lists;
mod math;
mod search;
mod text;

#[cfg(feature = "aot-dynamic")]
pub(super) use self::errors::{exception_text, runtime_kinds, Shape};

#[cfg(feature = "aot-dynamic")]
use lumen_vm::aot_abi::dynamic as abi;
use lumen_vm::aot_abi::dynamic::Intrinsic;
use lumen_vm::ir::{Args, Builder, Function, Label, Op, Results};
#[cfg(feature = "aot-dynamic")]
use lumen_vm::ir::{run, Narrow};

use self::conversions::*;
use self::dates::*;
use self::errors::*;
use self::lists::*;
use self::math::*;
use self::search::*;
use self::text::*;

#[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
pub(super) enum Body {
    Intrinsic(Intrinsic),
    Rounded(Intrinsic),
    Real(Intrinsic),
    Format,
    Ops(fn(&mut Builder, Label) -> Result<(), String>),
    Program(fn(&str, u8) -> Result<Function, String>),
}

#[cfg_attr(not(feature = "aot-dynamic"), allow(dead_code))]
pub(super) struct Lib {
    pub name: &'static str,
    pub arity: u8,
    pub body: Body,
}

const fn lib(name: &'static str, arity: u8, body: Body) -> Lib {
    Lib { name, arity, body }
}

pub(super) fn library(name: &str) -> Option<usize> {
    LIBS.iter().position(|l| l.name == name)
}

/// What the name of every library function of a program starts with.
pub(super) const LIB_PREFIX: &str = "pas.lib.";

pub(super) fn library_name(index: usize) -> String {
    format!("{LIB_PREFIX}{}", LIBS[index].name)
}

pub(super) fn library_global(name: &str) -> Result<String, String> {
    library(name).map(library_name).ok_or_else(|| format!("missing library function {name}"))
}

/// The library functions that `name` calls by name.
#[cfg(feature = "aot-dynamic")]
pub(super) fn dependencies(name: &str) -> &'static [&'static str] {
    match name {
        "strings.values" | "strings.set_values" | "strings.index_of_name" => &["%find"],
        "encodedatetime" => &["encodedate", "encodetime"],
        _ => &[],
    }
}

/// Writes the body of `lib` in `o`, where the parameters are in the first registers and the
/// result goes to register 0. `end` is where the body continues when it succeeds.
#[cfg(feature = "aot-dynamic")]
fn apply(o: &mut Builder, lib: &Lib, end: Label) -> Result<(), String> {
    let count = usize::from(lib.arity);
    match lib.body {
        Body::Intrinsic(id) => o.library(0, id, run(0, count)),
        Body::Rounded(id) => {
            o.library(0, id, run(0, count));
            o.convert(0, 0, abi::INT, Narrow::Saturate);
        }
        Body::Real(id) => {
            o.library(0, id, run(0, count));
            o.convert(0, 0, abi::NUM, Narrow::Wrap);
        }
        Body::Format => o.emit(Op::Format { dst: 0, src: 0, quoted: false, spec: None }),
        Body::Ops(build) => build(o, end)?,
        Body::Program(_) => return Err("a program library function has no steps".into()),
    }
    Ok(())
}

/// The function a program calls for library function `index`.
#[cfg(feature = "aot-dynamic")]
pub(super) fn wrapper(index: usize) -> Result<Function, String> {
    let lib = &LIBS[index];
    let name = library_name(index);
    if let Body::Program(build) = lib.body {
        return build(&name, lib.arity);
    }
    let mut b = Builder::new(name, usize::from(lib.arity));
    b.function().required = 0;
    let end = b.label();
    apply(&mut b, lib, end)?;
    b.bind(end);
    b.ret(Args::one(0));
    b.finish()
}

/// Calls library function `name` with `args` and returns the register of its result.
pub(super) fn call_library(o: &mut Builder, name: &str, args: &[usize]) -> Result<usize, String> {
    let frame = o.regs(args.len() + 1);
    o.emit(Op::GetGlobal { dst: frame, name: library_global(name)?.as_str().into(), optional: false });
    for (k, &arg) in args.iter().enumerate() {
        o.copy(frame + 1 + k, arg);
    }
    o.emit(Op::Call { callee: frame, receiver: None, args: Args::run(frame + 1, args.len()), results: Results::one(frame) });
    Ok(frame)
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
}

pub(super) static LIBS: &[Lib] = &[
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
    lib("stringlist.create", 0, Body::Ops(string_list_create)),
    lib("strings.add", 2, Body::Ops(string_list_add)),
    lib("strings.count", 1, Body::Ops(string_list_count)),
    lib("strings.free", 1, Body::Ops(string_list_free)),
    lib("strings.clear", 1, Body::Ops(string_list_clear)),
    lib("strings.sort", 1, Body::Ops(string_list_sort)),
    lib("strings.sorted", 1, Body::Ops(string_list_sorted)),
    lib("strings.set_sorted", 2, Body::Ops(string_list_set_sorted)),
    lib("strings.delimiter", 1, Body::Ops(string_list_delimiter)),
    lib("strings.set_delimiter", 2, Body::Ops(string_list_set_delimiter)),
    lib("strings.quote_char", 1, Body::Ops(string_list_quote)),
    lib("strings.set_quote_char", 2, Body::Ops(string_list_set_quote)),
    lib("strings.strict_delimiter", 1, Body::Ops(string_list_strict)),
    lib("strings.set_strict_delimiter", 2, Body::Ops(string_list_set_strict)),
    lib("strings.strings", 2, Body::Ops(string_list_get)),
    lib("strings.set_strings", 3, Body::Ops(string_list_set)),
    lib("strings.names", 2, Body::Ops(string_list_name)),
    lib("strings.value_from_index", 2, Body::Ops(string_list_value_from_index)),
    lib("strings.set_value_from_index", 3, Body::Ops(string_list_set_value_from_index)),
    lib("strings.values", 2, Body::Ops(string_list_value)),
    lib("strings.set_values", 3, Body::Ops(string_list_set_value)),
    lib("strings.text", 1, Body::Ops(string_list_text)),
    lib("strings.set_text", 2, Body::Ops(string_list_set_text)),
    lib("strings.comma_text", 1, Body::Ops(string_list_comma_text)),
    lib("strings.delimited_text", 1, Body::Ops(string_list_delimited_text)),
    lib("strings.set_comma_text", 2, Body::Ops(string_list_set_comma_text)),
    lib("strings.set_delimited_text", 2, Body::Ops(string_list_set_delimited_text)),
    lib("strings.case_sensitive", 1, Body::Ops(string_list_case_sensitive)),
    lib("strings.set_case_sensitive", 2, Body::Ops(string_list_set_case_sensitive)),
    lib("strings.index_of", 2, Body::Ops(string_list_index_of)),
    lib("strings.index_of_name", 2, Body::Ops(string_list_index_of_name)),
    lib("strings.delete", 2, Body::Ops(string_list_delete)),
    lib("strings.insert", 3, Body::Ops(string_list_insert)),
    lib("strings.exchange", 3, Body::Ops(string_list_exchange)),
    lib("%find", 2, Body::Program(find_program)),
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
