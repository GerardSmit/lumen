//! Operations on values: errors, strings, conversions, arithmetic, comparison, containers and
//! references. The dispatch hooks and the extension instructions are thin wrappers over these.

use std::borrow::Cow;
use std::cmp::Ordering;
use std::rc::Rc;

use lumen_common::smuggle::{cmp_utf16, utf16_from_units, utf16_unit_len, utf16_units};
use lumen_vm::bytecode::{ArithOp, CmpOp};
use lumen_vm::heap::Gc;

use crate::ast::Pos;
use crate::extops::{Bits, Conv};
use crate::obj::{alloc, payload, ExcObj, Obj, ObjKind, RefObj, SetBits};
use crate::runtime::Runtime;
use crate::value::{PStr, Value};

/// `Err` is always a `Value::Exc`.
pub type R<T> = Result<T, Value>;

/// The ordinals of `TIFException`.
pub mod exc {
    pub const NO_ERROR: u8 = 0;
    pub const CANNOT_IMPORT: u8 = 1;
    pub const INVALID_TYPE: u8 = 2;
    pub const INTERNAL_ERROR: u8 = 3;
    pub const INVALID_HEADER: u8 = 4;
    pub const INVALID_OPCODE: u8 = 5;
    pub const INVALID_OPCODE_PARAMETER: u8 = 6;
    pub const NO_MAIN_PROC: u8 = 7;
    pub const OUT_OF_GLOBAL_VARS_RANGE: u8 = 8;
    pub const OUT_OF_PROC_RANGE: u8 = 9;
    pub const OUT_OF_RANGE: u8 = 10;
    pub const OUT_OF_STACK_RANGE: u8 = 11;
    pub const TYPE_MISMATCH: u8 = 12;
    pub const UNEXPECTED_EOF: u8 = 13;
    pub const VERSION_ERROR: u8 = 14;
    pub const DIVIDE_BY_ZERO: u8 = 15;
    pub const MATH_ERROR: u8 = 16;
    pub const COULD_NOT_CALL_PROC: u8 = 17;
    pub const OUT_OF_RECORD_RANGE: u8 = 18;
    pub const OUT_OF_MEMORY: u8 = 19;
    pub const EXCEPTION: u8 = 20;
    pub const NULL_POINTER_EXCEPTION: u8 = 21;
    pub const NULL_VARIANT_ERROR: u8 = 22;
    pub const INTERFACE_NOT_SUPPORTED: u8 = 23;
    pub const CUSTOM_ERROR: u8 = 24;

    pub const NAMES: [&str; 25] = [
        "erNoError",
        "erCannotImport",
        "erInvalidType",
        "erInternalError",
        "erInvalidHeader",
        "erInvalidOpcode",
        "erInvalidOpcodeParameter",
        "erNoMainProc",
        "erOutOfGlobalVarsRange",
        "erOutOfProcRange",
        "erOutOfRange",
        "erOutOfStackRange",
        "erTypeMismatch",
        "erUnexpectedEof",
        "erVersionError",
        "erDivideByZero",
        "erMathError",
        "erCouldNotCallProc",
        "erOutofRecordRange",
        "erOutOfMemory",
        "erException",
        "erNullPointerException",
        "erNullVariantError",
        "erInterfaceNotSupported",
        "erCustomError",
    ];
}

use exc::*;

/// The most elements `SetLength` makes.
const MAX_ELEMS: i64 = 1 << 28;

// ---- errors -------------------------------------------------------------------------------------

/// A thrown exception; the position is filled in as it passes the frame that raised it.
pub fn throw(kind: u8, param: &str) -> Value {
    Value::Exc(alloc(ObjKind::Exc(ExcObj { kind, param: Rc::from(param), pos: Pos::default(), proc: Rc::from(""), fatal: false })))
}

fn tm() -> Value {
    throw(TYPE_MISMATCH, "")
}

fn out_of_range() -> Value {
    throw(OUT_OF_RANGE, "")
}

pub fn exc_text(kind: u8, param: &str) -> String {
    let fixed = match kind {
        NO_ERROR => "No Error",
        INVALID_TYPE => "Invalid Type",
        INTERNAL_ERROR => "Internal error",
        INVALID_HEADER => "Invalid Header",
        INVALID_OPCODE => "Invalid Opcode",
        INVALID_OPCODE_PARAMETER => "Invalid Opcode Parameter",
        NO_MAIN_PROC => "no Main Proc",
        OUT_OF_GLOBAL_VARS_RANGE => "Out of Global Vars range",
        OUT_OF_PROC_RANGE => "Out of Proc Range",
        OUT_OF_RANGE => "Out Of Range",
        OUT_OF_STACK_RANGE => "Out Of Stack Range",
        TYPE_MISMATCH => "Type Mismatch",
        UNEXPECTED_EOF => "Unexpected End Of File",
        VERSION_ERROR => "Version error",
        DIVIDE_BY_ZERO => "divide by Zero",
        MATH_ERROR => "Math error",
        OUT_OF_RECORD_RANGE => "Out of Record Fields Range",
        OUT_OF_MEMORY => "Out Of Memory",
        NULL_POINTER_EXCEPTION => "Null Pointer Exception",
        NULL_VARIANT_ERROR => "Null variant error",
        INTERFACE_NOT_SUPPORTED => "Interface not supported",
        CANNOT_IMPORT => return format!("Cannot Import {param}"),
        COULD_NOT_CALL_PROC if param.is_empty() => "Could not call proc",
        COULD_NOT_CALL_PROC => return format!("Could not call proc ({param})"),
        EXCEPTION => return format!("Exception: {param}"),
        _ => return param.to_string(),
    };
    fixed.to_string()
}

pub fn exc(v: &Value) -> Option<&ExcObj> {
    match v {
        // SAFETY: exception objects are only borrowed mutably for a moment by `Lang::throw_at`.
        Value::Exc(g) => match unsafe { &payload(g).kind } {
            ObjKind::Exc(e) => Some(e),
            _ => None,
        },
        _ => None,
    }
}

pub fn kind_name(v: &Value) -> &'static str {
    match v {
        Value::Nil => "Empty",
        Value::Null => "Null",
        Value::Bool(_) => "Boolean",
        Value::Int(_) => "Integer",
        Value::Float(_) => "Float",
        Value::Str(_) => "String",
        Value::Char(_) => "Char",
        Value::Array(_) => "Array",
        Value::Record(_) => "Record",
        Value::Host(_) => "Object",
        Value::Func(_) => "Procedure",
        Value::Cell(_) => "Cell",
        Value::Ref(_) => "Reference",
        Value::Set(_) => "Set",
        Value::Exc(_) => exc(v).and_then(|e| NAMES.get(e.kind as usize).copied()).unwrap_or("Exception"),
    }
}

// ---- strings ------------------------------------------------------------------------------------

/// A string or a character as text.
pub fn text(v: &Value) -> Option<Cow<'_, str>> {
    match v {
        Value::Str(s) => Some(Cow::Borrowed(s.as_str())),
        Value::Char(c) => Some(Cow::Owned(chars_to_string(&[*c]))),
        _ => None,
    }
}

/// Length in UTF-16 units.
pub fn str_len(s: &str) -> usize {
    utf16_unit_len(s)
}

/// The unit at `i` (from 1).
pub fn str_char(s: &PStr, i: i64) -> Option<u16> {
    let k = usize::try_from(i.checked_sub(1)?).ok()?;
    let t = s.as_str();
    if s.ascii_hint() {
        return t.as_bytes().get(k).map(|b| *b as u16);
    }
    if t.is_ascii() {
        s.mark_ascii();
        return t.as_bytes().get(k).map(|b| *b as u16);
    }
    utf16_units(t).get(k).copied()
}

/// `Copy(s, from, count)`: `from` counts from 1 and everything is clamped.
pub fn str_slice(s: &str, from: i64, count: i64) -> String {
    if count <= 0 {
        return String::new();
    }
    let start = (from.max(1) - 1) as usize;
    let count = count as usize;
    if s.is_ascii() {
        if start >= s.len() {
            return String::new();
        }
        return s[start..start.saturating_add(count).min(s.len())].to_string();
    }
    let units = utf16_units(s);
    if start >= units.len() {
        return String::new();
    }
    chars_to_string(&units[start..start.saturating_add(count).min(units.len())])
}

pub fn chars_to_string(units: &[u16]) -> String {
    utf16_from_units(units)
}

pub fn char_string(c: u16) -> Value {
    Value::string(chars_to_string(&[c]))
}

fn first_unit(v: &Value) -> R<u16> {
    match v {
        Value::Char(c) => Ok(*c),
        Value::Int(n) => Ok(*n as u16),
        Value::Str(s) => Ok(utf16_units(s.as_str()).first().copied().unwrap_or(0)),
        _ => Err(tm()),
    }
}

/// `s[i] := c` as a new string.
pub fn str_set(s: &Value, i: i64, c: &Value) -> R<Value> {
    let unit = first_unit(c)?;
    let t = text(s).unwrap_or(Cow::Borrowed(""));
    let k = usize::try_from(i.wrapping_sub(1)).ok().ok_or_else(|| throw(OUT_OF_RANGE, "Out of string range"))?;
    if t.is_ascii() && unit < 128 {
        let mut b = t.into_owned().into_bytes();
        *b.get_mut(k).ok_or_else(|| throw(OUT_OF_RANGE, "Out of string range"))? = unit as u8;
        return Ok(Value::string(String::from_utf8(b).unwrap_or_default()));
    }
    let mut units = utf16_units(&t);
    *units.get_mut(k).ok_or_else(|| throw(OUT_OF_RANGE, "Out of string range"))? = unit;
    Ok(Value::string(chars_to_string(&units)))
}

/// `s[i]` (from 1) as a `Char`.
pub fn str_get(s: &Value, i: i64) -> R<Value> {
    match s {
        Value::Str(s) => str_char(s, i).map(Value::Char).ok_or_else(|| throw(OUT_OF_RANGE, "Out of string range")),
        Value::Char(c) if i == 1 => Ok(Value::Char(*c)),
        _ => Err(throw(OUT_OF_RANGE, "Out of string range")),
    }
}

// ---- containers ---------------------------------------------------------------------------------

pub fn new_array(items: Vec<Value>) -> Value {
    Value::Array(alloc(ObjKind::Array(items)))
}

pub fn new_record(fields: Vec<Value>) -> Value {
    Value::Record(alloc(ObjKind::Record(fields)))
}

pub fn new_set(bits: SetBits) -> Value {
    Value::Set(alloc(ObjKind::Set(bits)))
}

/// The elements of an array (nil: none).
pub fn items(v: &Value) -> Vec<Value> {
    match v {
        // SAFETY: no borrow of the object is live here.
        Value::Array(g) => match unsafe { &payload(g).kind } {
            ObjKind::Array(a) => a.clone(),
            _ => Vec::new(),
        },
        _ => Vec::new(),
    }
}

pub fn array_len(g: &Gc<Obj>) -> usize {
    // SAFETY: as in `items`.
    match unsafe { &payload(g).kind } {
        ObjKind::Array(a) => a.len(),
        _ => 0,
    }
}

/// A copy of a record or static array with what they contain by value; nested arrays are copied
/// too.
pub fn copy_value(v: &Value) -> Value {
    match v {
        // SAFETY: as in `items`.
        Value::Record(g) => match unsafe { &payload(g).kind } {
            ObjKind::Record(f) => new_record(f.iter().map(copy_value).collect()),
            _ => v.clone(),
        },
        Value::Array(g) => match unsafe { &payload(g).kind } {
            ObjKind::Array(a) => new_array(a.iter().map(copy_value).collect()),
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

fn busy() -> Value {
    throw(EXCEPTION, "object is already in use")
}

pub fn elem_get(arr: &Value, i: i64) -> R<Value> {
    let Value::Array(g) = arr else { return Err(out_of_range()) };
    // SAFETY: as in `items`.
    match unsafe { &payload(g).kind } {
        ObjKind::Array(a) => usize::try_from(i).ok().and_then(|i| a.get(i)).cloned().ok_or_else(out_of_range),
        _ => Err(tm()),
    }
}

pub fn elem_set(g: &Gc<Obj>, i: usize, v: Value) -> R<()> {
    let old = {
        let mut b = g.try_borrow_mut().map_err(|_| busy())?;
        let ObjKind::Array(a) = &mut b.kind else { return Err(tm()) };
        let slot = a.get_mut(i).ok_or_else(out_of_range)?;
        std::mem::replace(slot, v)
    };
    drop(old);
    Ok(())
}

pub fn field_get(rec: &Value, i: usize) -> R<Value> {
    let Value::Record(g) = rec else { return Err(tm()) };
    // SAFETY: as in `items`.
    match unsafe { &payload(g).kind } {
        ObjKind::Record(f) => f.get(i).cloned().ok_or_else(|| throw(OUT_OF_RECORD_RANGE, "")),
        _ => Err(tm()),
    }
}

pub fn field_set(g: &Gc<Obj>, i: usize, v: Value) -> R<()> {
    let old = {
        let mut b = g.try_borrow_mut().map_err(|_| busy())?;
        let ObjKind::Record(f) = &mut b.kind else { return Err(tm()) };
        let slot = f.get_mut(i).ok_or_else(|| throw(OUT_OF_RECORD_RANGE, ""))?;
        std::mem::replace(slot, v)
    };
    drop(old);
    Ok(())
}

fn index_of(key: &Value) -> R<i64> {
    match key {
        Value::Int(n) => Ok(*n),
        Value::Bool(b) => Ok(*b as i64),
        Value::Char(c) => Ok(*c as i64),
        _ => Err(tm()),
    }
}

/// `obj[key]`, counted from 0.
pub fn index_get(obj: &Value, key: &Value) -> R<Value> {
    match obj {
        Value::Array(_) | Value::Nil => elem_get(obj, index_of(key)?),
        Value::Record(_) => field_get(obj, usize::try_from(index_of(key)?).map_err(|_| out_of_range())?),
        Value::Str(s) => str_char(s, index_of(key)?.wrapping_add(1)).map(Value::Char).ok_or_else(out_of_range),
        _ => Err(tm()),
    }
}

/// `obj[key] := val`, counted from 0.
pub fn index_set(obj: &Value, key: &Value, val: Value) -> R<()> {
    match obj {
        Value::Array(g) => {
            let i = usize::try_from(index_of(key)?).map_err(|_| out_of_range())?;
            elem_set(g, i, val)
        }
        Value::Record(g) => field_set(g, usize::try_from(index_of(key)?).map_err(|_| out_of_range())?, val),
        Value::Nil => Err(out_of_range()),
        _ => Err(tm()),
    }
}

/// `SetLength` of a dynamic array (copied when others share it) or a string.
pub fn set_length(cur: &Value, n: i64, fill: &Value) -> R<Value> {
    let n = element_count(n)?;
    match cur {
        Value::Nil => Ok(new_array((0..n).map(|_| copy_value(fill)).collect())),
        Value::Array(g) => {
            let len = array_len(g);
            // The caller's clone is one reference, the variable the other.
            if Gc::strong_count(g) > 2 {
                let mut v = items(cur);
                v.truncate(n);
                v.extend((len..n).map(|_| copy_value(fill)));
                return Ok(new_array(v));
            }
            resize(cur, n, fill)?;
            Ok(cur.clone())
        }
        Value::Str(s) => {
            let mut units = utf16_units(s.as_str());
            units.resize(n, 0);
            Ok(Value::string(chars_to_string(&units)))
        }
        _ => Err(tm()),
    }
}

/// `Length(v)`.
pub fn length(v: &Value) -> R<i64> {
    match v {
        Value::Str(s) => Ok(str_len(s.as_str()) as i64),
        Value::Char(_) => Ok(1),
        Value::Array(g) => Ok(array_len(g) as i64),
        Value::Nil | Value::Null => Ok(0),
        _ => Err(tm()),
    }
}

// ---- sets ---------------------------------------------------------------------------------------

pub fn set_bits(v: &Value) -> R<SetBits> {
    match v {
        // SAFETY: as in `items`.
        Value::Set(g) => match unsafe { &payload(g).kind } {
            ObjKind::Set(b) => Ok(*b),
            _ => Err(tm()),
        },
        Value::Nil => Ok(SetBits::default()),
        _ => Err(tm()),
    }
}

pub fn ordinal(v: &Value) -> R<i64> {
    match v {
        Value::Int(n) => Ok(*n),
        Value::Bool(b) => Ok(*b as i64),
        Value::Char(c) => Ok(*c as i64),
        Value::Nil => Ok(0),
        _ => Err(tm()),
    }
}

fn set_combine(a: &Value, b: &Value, f: impl Fn(u64, u64) -> u64) -> R<Value> {
    let (x, y) = (set_bits(a)?, set_bits(b)?);
    let mut r = SetBits::default();
    for k in 0..4 {
        r.0[k] = f(x.0[k], y.0[k]);
    }
    Ok(new_set(r))
}

fn subset(a: &SetBits, b: &SetBits) -> bool {
    (0..4).all(|k| a.0[k] & !b.0[k] == 0)
}

/// `set` with or without ordinal `n`, as a new set.
pub fn set_with(set: &Value, n: i64, on: bool) -> R<Value> {
    let mut bits = set_bits(set)?;
    bits.set(n, on);
    Ok(new_set(bits))
}

/// A set of ranges `(lo, hi)`.
pub fn set_of_ranges(pairs: &[(i64, i64)]) -> Value {
    let mut bits = SetBits::default();
    for &(lo, hi) in pairs {
        for n in lo.max(0)..=hi.min(255) {
            bits.set(n, true);
        }
    }
    new_set(bits)
}

// ---- numbers and conversions --------------------------------------------------------------------

#[derive(Clone, Copy)]
enum Num {
    I(i64),
    F(f64),
}

fn parse_num(s: &str) -> Option<Num> {
    let s = s.trim();
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit() || b"+-.eE".contains(&b)) {
        return None;
    }
    match s.parse::<i64>() {
        Ok(n) => Some(Num::I(n)),
        Err(_) => s.parse::<f64>().ok().map(Num::F),
    }
}

fn num_of(v: &Value) -> R<Num> {
    Ok(match v {
        Value::Int(n) => Num::I(*n),
        Value::Float(x) => Num::F(*x),
        Value::Bool(b) => Num::I(*b as i64),
        Value::Nil => Num::I(0),
        Value::Null => return Err(throw(NULL_VARIANT_ERROR, "")),
        Value::Str(_) | Value::Char(_) => {
            let t = text(v).unwrap_or_default();
            parse_num(&t).ok_or_else(|| throw(TYPE_MISMATCH, "Invalid numeric string"))?
        }
        _ => return Err(tm()),
    })
}

fn float_to_int(x: f64) -> R<i64> {
    let r = x.round_ties_even();
    if r.is_nan() || !(-9.223372036854775808e18..9.223372036854775808e18).contains(&r) {
        return Err(out_of_range());
    }
    Ok(r as i64)
}

fn to_int(v: &Value) -> R<i64> {
    match v {
        Value::Char(c) => Ok(*c as i64),
        _ => match num_of(v)? {
            Num::I(n) => Ok(n),
            Num::F(x) => float_to_int(x),
        },
    }
}

fn to_float(v: &Value) -> R<f64> {
    match v {
        Value::Char(c) => Ok(*c as f64),
        _ => Ok(match num_of(v)? {
            Num::I(n) => n as f64,
            Num::F(x) => x,
        }),
    }
}

fn to_bool(v: &Value) -> R<bool> {
    match v {
        Value::Bool(b) => Ok(*b),
        Value::Char(c) => Ok(*c != 0),
        Value::Str(s) if s.as_str().eq_ignore_ascii_case("true") => Ok(true),
        Value::Str(s) if s.as_str().eq_ignore_ascii_case("false") => Ok(false),
        _ => Ok(match num_of(v)? {
            Num::I(n) => n != 0,
            Num::F(x) => x != 0.0,
        }),
    }
}

fn wrap_int(n: i64, c: Conv) -> i64 {
    match c {
        Conv::U8 => n as u8 as i64,
        Conv::I8 => n as i8 as i64,
        Conv::U16 => n as u16 as i64,
        Conv::I16 => n as i16 as i64,
        Conv::U32 => n as u32 as i64,
        Conv::I32 => n as i32 as i64,
        _ => n,
    }
}

pub fn convert(v: &Value, c: Conv) -> R<Value> {
    match c {
        Conv::U8 | Conv::I8 | Conv::U16 | Conv::I16 | Conv::U32 | Conv::I32 | Conv::I64 => {
            if let Value::Int(n) = v {
                return Ok(Value::Int(wrap_int(*n, c)));
            }
            Ok(Value::Int(wrap_int(to_int(v)?, c)))
        }
        Conv::F32 => Ok(Value::Float(to_float(v)? as f32 as f64)),
        Conv::F64 => match v {
            Value::Float(_) => Ok(v.clone()),
            _ => Ok(Value::Float(to_float(v)?)),
        },
        Conv::Currency => Ok(Value::Float((to_float(v)? * 10000.0).round() / 10000.0)),
        Conv::Bool => Ok(Value::Bool(to_bool(v)?)),
        Conv::Char | Conv::CharOf => match v {
            Value::Char(_) => Ok(v.clone()),
            Value::Str(_) => Ok(Value::Char(first_unit(v)?)),
            Value::Nil => Ok(Value::Char(0)),
            _ => Ok(Value::Char(to_int(v)? as u16)),
        },
        Conv::Str => match v {
            Value::Str(_) => Ok(v.clone()),
            _ => Ok(Value::string(variant_text(v)?)),
        },
        Conv::Ord | Conv::OrdBool | Conv::OrdChar => match v {
            Value::Int(_) => Ok(v.clone()),
            Value::Char(c) => Ok(Value::Int(*c as i64)),
            Value::Bool(b) => Ok(Value::Int(*b as i64)),
            Value::Str(_) => Ok(Value::Int(first_unit(v)? as i64)),
            _ => Ok(Value::Int(to_int(v)?)),
        },
    }
}

/// `FloatToStr`: up to 15 significant digits, shortest form, Delphi's exponent notation.
pub fn float_text(x: f64) -> String {
    if x.is_nan() {
        return "NAN".into();
    }
    if x.is_infinite() {
        return if x > 0.0 { "INF" } else { "-INF" }.into();
    }
    if x == 0.0 {
        return "0".into();
    }
    let s = format!("{:.14e}", x.abs());
    let Some((mant, exp)) = s.split_once('e') else { return s };
    let e: i32 = exp.parse().unwrap_or(0);
    let mut digits: String = mant.chars().filter(|c| *c != '.').collect();
    while digits.len() > 1 && digits.ends_with('0') {
        digits.pop();
    }
    let n = digits.len() as i32;
    let point = e + 1;
    let sign = if x < 0.0 { "-" } else { "" };
    let body = if !(-3..=15).contains(&point) {
        let mut m = digits[..1].to_string();
        if n > 1 {
            m.push('.');
            m.push_str(&digits[1..]);
        }
        format!("{m}E{e}")
    } else if point <= 0 {
        format!("0.{}{digits}", "0".repeat((-point) as usize))
    } else if point >= n {
        format!("{digits}{}", "0".repeat((point - n) as usize))
    } else {
        format!("{}.{}", &digits[..point as usize], &digits[point as usize..])
    };
    format!("{sign}{body}")
}

/// A `Variant` converted to a string.
pub fn variant_text(v: &Value) -> R<String> {
    match v {
        Value::Str(s) => Ok(s.as_str().to_string()),
        Value::Char(c) => Ok(chars_to_string(&[*c])),
        Value::Int(n) => Ok(n.to_string()),
        Value::Float(x) => Ok(float_text(*x)),
        Value::Bool(b) => Ok(if *b { "True" } else { "False" }.into()),
        Value::Nil => Ok(String::new()),
        Value::Null => Err(throw(NULL_VARIANT_ERROR, "")),
        _ => Err(tm()),
    }
}

// ---- arithmetic ---------------------------------------------------------------------------------

fn divide_by_zero() -> Value {
    throw(DIVIDE_BY_ZERO, "")
}

fn int_arith(op: ArithOp, a: i64, b: i64) -> R<Value> {
    Ok(Value::Int(match op {
        ArithOp::Add => a.wrapping_add(b),
        ArithOp::Sub => a.wrapping_sub(b),
        ArithOp::Mul => a.wrapping_mul(b),
        ArithOp::Div | ArithOp::IDiv => {
            if b == 0 {
                return Err(divide_by_zero());
            }
            a.wrapping_div(b)
        }
        ArithOp::Mod => {
            if b == 0 {
                return Err(divide_by_zero());
            }
            a.wrapping_rem(b)
        }
        ArithOp::Pow => return Ok(Value::Float((a as f64).powf(b as f64))),
    }))
}

fn float_arith(op: ArithOp, a: f64, b: f64) -> R<Value> {
    Ok(Value::Float(match op {
        ArithOp::Add => a + b,
        ArithOp::Sub => a - b,
        ArithOp::Mul => a * b,
        ArithOp::Div => {
            if b == 0.0 {
                return Err(divide_by_zero());
            }
            a / b
        }
        ArithOp::IDiv => {
            if b == 0.0 {
                return Err(divide_by_zero());
            }
            return Ok(Value::Int(float_to_int((a / b).trunc())?));
        }
        ArithOp::Mod => {
            if b == 0.0 {
                return Err(divide_by_zero());
            }
            a % b
        }
        ArithOp::Pow => a.powf(b),
    }))
}

/// Binary arithmetic on any values (the slow path of the arithmetic instructions).
pub fn arith(op: ArithOp, a: &Value, b: &Value) -> R<Value> {
    if matches!(a, Value::Null) || matches!(b, Value::Null) {
        return Ok(Value::Null);
    }
    if matches!(a, Value::Set(_)) || matches!(b, Value::Set(_)) {
        return match op {
            ArithOp::Add => set_combine(a, b, |x, y| x | y),
            ArithOp::Sub => set_combine(a, b, |x, y| x & !y),
            ArithOp::Mul => set_combine(a, b, |x, y| x & y),
            _ => Err(tm()),
        };
    }
    if op == ArithOp::Add {
        let left_text = matches!(a, Value::Str(_) | Value::Char(_));
        let right_text = matches!(b, Value::Str(_) | Value::Char(_));
        if left_text || (right_text && matches!(a, Value::Nil)) {
            let l = if left_text { variant_text(a)? } else { String::new() };
            let r = variant_text(b)?;
            return Ok(Value::Str(PStr::concat_n(&[l.as_str(), r.as_str()])));
        }
    }
    match (num_of(a)?, num_of(b)?) {
        (Num::I(x), Num::I(y)) => int_arith(op, x, y),
        (x, y) => {
            let f = |n| match n {
                Num::I(i) => i as f64,
                Num::F(x) => x,
            };
            float_arith(op, f(x), f(y))
        }
    }
}

pub fn neg(v: &Value) -> R<Value> {
    match v {
        Value::Null => Ok(Value::Null),
        _ => Ok(match num_of(v)? {
            Num::I(n) => Value::Int(n.wrapping_neg()),
            Num::F(x) => Value::Float(-x),
        }),
    }
}

/// `not`: logical on a boolean, bitwise on an integer.
pub fn not(v: &Value) -> R<Value> {
    match v {
        Value::Bool(b) => Ok(Value::Bool(!b)),
        Value::Int(n) => Ok(Value::Int(!n)),
        Value::Nil => Ok(Value::Int(-1)),
        Value::Null => Ok(Value::Null),
        _ => Err(tm()),
    }
}

fn int_operand(v: &Value) -> R<i64> {
    match v {
        Value::Int(n) => Ok(*n),
        Value::Bool(b) => Ok(*b as i64),
        Value::Nil => Ok(0),
        _ => Err(tm()),
    }
}

pub fn bits(a: &Value, b: &Value, op: Bits) -> R<Value> {
    if matches!(a, Value::Null) || matches!(b, Value::Null) {
        return Ok(Value::Null);
    }
    if let (Value::Bool(x), Value::Bool(y)) = (a, b) {
        match op {
            Bits::And => return Ok(Value::Bool(*x & *y)),
            Bits::Or => return Ok(Value::Bool(*x | *y)),
            Bits::Xor => return Ok(Value::Bool(*x ^ *y)),
            _ => {}
        }
    }
    let (x, y) = (int_operand(a)?, int_operand(b)?);
    let count = (y & 63) as u32;
    Ok(Value::Int(match op {
        Bits::And => x & y,
        Bits::Or => x | y,
        Bits::Xor => x ^ y,
        Bits::Shl => ((x as u64) << count) as i64,
        Bits::Shr => ((x as u64) >> count) as i64,
    }))
}

// ---- comparison ---------------------------------------------------------------------------------

enum Rel {
    Ord(Ordering),
    Unordered,
    Incomparable,
}

fn relate_num(a: Num, b: Num) -> Rel {
    match (a, b) {
        (Num::I(x), Num::I(y)) => Rel::Ord(x.cmp(&y)),
        (x, y) => {
            let f = |n| match n {
                Num::I(i) => i as f64,
                Num::F(x) => x,
            };
            f(x).partial_cmp(&f(y)).map_or(Rel::Unordered, Rel::Ord)
        }
    }
}

fn relate(a: &Value, b: &Value) -> Rel {
    let numeric = |v: &Value| matches!(v, Value::Int(_) | Value::Float(_) | Value::Bool(_));
    let texty = |v: &Value| matches!(v, Value::Str(_) | Value::Char(_));
    match (a, b) {
        (Value::Null, Value::Null) | (Value::Nil, Value::Nil) => return Rel::Ord(Ordering::Equal),
        (Value::Null, _) | (_, Value::Null) => return Rel::Unordered,
        (Value::Bool(x), Value::Bool(y)) => return Rel::Ord(x.cmp(y)),
        (Value::Nil, o) if numeric(o) => return relate(&Value::Int(0), o),
        (o, Value::Nil) if numeric(o) => return relate(o, &Value::Int(0)),
        (Value::Nil, o) if texty(o) => return relate(&Value::str(""), o),
        (o, Value::Nil) if texty(o) => return relate(o, &Value::str("")),
        _ => {}
    }
    if numeric(a) && numeric(b) {
        if let (Ok(x), Ok(y)) = (num_of(a), num_of(b)) {
            return relate_num(x, y);
        }
    }
    if let (Some(x), Some(y)) = (text(a), text(b)) {
        return Rel::Ord(cmp_utf16(&x, &y));
    }
    if (numeric(a) && texty(b)) || (texty(a) && numeric(b)) {
        return match (num_of(a), num_of(b)) {
            (Ok(x), Ok(y)) => relate_num(x, y),
            _ => Rel::Incomparable,
        };
    }
    match (a.as_obj(), b.as_obj()) {
        (Some(x), Some(y)) if Gc::ptr_eq(x, y) => Rel::Ord(Ordering::Equal),
        _ => Rel::Incomparable,
    }
}

fn holds(op: CmpOp, o: Option<Ordering>) -> bool {
    match op {
        CmpOp::Eq => o == Some(Ordering::Equal),
        CmpOp::Ne => o != Some(Ordering::Equal),
        CmpOp::Lt => o == Some(Ordering::Less),
        CmpOp::Le => matches!(o, Some(Ordering::Less | Ordering::Equal)),
        CmpOp::Gt => o == Some(Ordering::Greater),
        CmpOp::Ge => matches!(o, Some(Ordering::Greater | Ordering::Equal)),
    }
}

/// A comparison of two values of any kind.
pub fn compare(op: CmpOp, a: &Value, b: &Value) -> R<bool> {
    if let (Value::Set(_), Value::Set(_)) | (Value::Set(_), Value::Nil) | (Value::Nil, Value::Set(_)) = (a, b) {
        let (x, y) = (set_bits(a)?, set_bits(b)?);
        return Ok(match op {
            CmpOp::Eq => x == y,
            CmpOp::Ne => x != y,
            CmpOp::Le => subset(&x, &y),
            CmpOp::Ge => subset(&y, &x),
            CmpOp::Lt => subset(&x, &y) && x != y,
            CmpOp::Gt => subset(&y, &x) && x != y,
        });
    }
    match relate(a, b) {
        Rel::Ord(o) => Ok(holds(op, Some(o))),
        Rel::Unordered => Ok(holds(op, None)),
        Rel::Incomparable => match op {
            CmpOp::Eq => Ok(false),
            CmpOp::Ne => Ok(true),
            _ => Err(tm()),
        },
    }
}

/// Whether two values are equal (text by content, sets by bits, objects by identity).
pub fn equal(a: &Value, b: &Value) -> bool {
    compare(CmpOp::Eq, a, b).unwrap_or(false)
}

// ---- cells and references -----------------------------------------------------------------------

pub fn new_cell(v: Value) -> Value {
    Value::Cell(alloc(ObjKind::Cell(v)))
}

pub fn cell_get(cell: &Value) -> Value {
    match cell {
        // SAFETY: cells are only borrowed mutably for a store.
        Value::Cell(g) => match unsafe { &payload(g).kind } {
            ObjKind::Cell(v) => v.clone(),
            _ => Value::Nil,
        },
        _ => Value::Nil,
    }
}

pub fn cell_set(cell: &Value, v: Value) {
    if let Value::Cell(g) = cell {
        let old = match g.try_borrow_mut() {
            Ok(mut b) => match &mut b.kind {
                ObjKind::Cell(x) => std::mem::replace(x, v),
                _ => return,
            },
            Err(_) => return,
        };
        drop(old);
    }
}

/// A reference to element `i` of array `arr`.
pub fn ref_elem(arr: &Value, i: i64) -> R<Value> {
    let Value::Array(g) = arr else { return Err(out_of_range()) };
    let i = usize::try_from(i).map_err(|_| out_of_range())?;
    if i >= array_len(g) {
        return Err(out_of_range());
    }
    Ok(Value::Ref(alloc(ObjKind::Ref(RefObj::Elem(arr.clone(), i)))))
}

/// A reference to field `i` of record `rec`.
pub fn ref_field(rec: &Value, i: usize) -> R<Value> {
    field_get(rec, i)?;
    Ok(Value::Ref(alloc(ObjKind::Ref(RefObj::Field(rec.clone(), i)))))
}

pub fn ref_global(rt: &Runtime, i: u32) -> R<Value> {
    if i as usize >= rt.globals.len() {
        return Err(throw(OUT_OF_GLOBAL_VARS_RANGE, ""));
    }
    Ok(Value::Ref(alloc(ObjKind::Ref(RefObj::Global(i)))))
}

/// What a cell or reference refers to; any other value is itself.
pub fn read_ref(rt: &Runtime, r: &Value) -> Value {
    match r {
        Value::Cell(_) => cell_get(r),
        Value::Ref(g) => {
            // SAFETY: references are immutable once made.
            match unsafe { &payload(g).kind } {
                ObjKind::Ref(RefObj::Elem(a, i)) => elem_get(a, *i as i64).unwrap_or_default(),
                ObjKind::Ref(RefObj::Field(rec, i)) => field_get(rec, *i).unwrap_or_default(),
                ObjKind::Ref(RefObj::Global(i)) => rt.globals.get(*i as usize).cloned().unwrap_or_default(),
                _ => Value::Nil,
            }
        }
        Value::Array(_) => match pair_ref(r) {
            Some((key, container)) => container_get(rt, &container, &Value::Int(key)).unwrap_or_default(),
            None => r.clone(),
        },
        _ => r.clone(),
    }
}

pub fn write_ref(rt: &mut Runtime, r: &Value, v: Value) -> R<()> {
    match r {
        Value::Cell(_) => {
            cell_set(r, v);
            Ok(())
        }
        Value::Ref(g) => {
            // SAFETY: as in `read_ref`.
            let target = match unsafe { &payload(g).kind } {
                ObjKind::Ref(t) => match t {
                    RefObj::Elem(a, i) => RefObj::Elem(a.clone(), *i),
                    RefObj::Field(rec, i) => RefObj::Field(rec.clone(), *i),
                    RefObj::Global(i) => RefObj::Global(*i),
                    RefObj::Globals => RefObj::Globals,
                },
                _ => return Err(throw(INTERNAL_ERROR, "not a reference")),
            };
            match target {
                RefObj::Elem(Value::Array(a), i) => elem_set(&a, i, v),
                RefObj::Field(Value::Record(rec), i) => field_set(&rec, i, v),
                RefObj::Global(i) => {
                    let slot = rt.globals.get_mut(i as usize).ok_or_else(|| throw(OUT_OF_GLOBAL_VARS_RANGE, ""))?;
                    let old = std::mem::replace(slot, v);
                    drop(old);
                    Ok(())
                }
                _ => Err(out_of_range()),
            }
        }
        Value::Array(_) => match pair_ref(r) {
            Some((key, container)) => container_set(rt, &container, &Value::Int(key), v),
            None => Err(throw(INTERNAL_ERROR, "not a reference")),
        },
        _ => Err(throw(INTERNAL_ERROR, "not a reference")),
    }
}

// ---- references made of a key and a container ---------------------------------------------------

/// The container that indexes the global slots of the runtime.
pub fn globals_container() -> Value {
    Value::Ref(alloc(ObjKind::Ref(RefObj::Globals)))
}

pub fn is_globals_container(v: &Value) -> bool {
    match v {
        // SAFETY: references are immutable once made.
        Value::Ref(g) => matches!(unsafe { &payload(g).kind }, ObjKind::Ref(RefObj::Globals)),
        _ => false,
    }
}

/// A variable that others refer to, as the compiled code of a program makes it: a list of the key
/// and the container that the key indexes. A cell is the key 0 and a list of one element.
pub fn pair_ref(v: &Value) -> Option<(i64, Value)> {
    let Value::Array(g) = v else { return None };
    // SAFETY: as in `items`.
    match unsafe { &payload(g).kind } {
        ObjKind::Array(a) if a.len() == 2 => match (&a[0], &a[1]) {
            (Value::Int(key), c @ (Value::Array(_) | Value::Record(_))) => Some((*key, c.clone())),
            (Value::Int(key), c) if is_globals_container(c) => Some((*key, c.clone())),
            _ => None,
        },
        _ => None,
    }
}

/// A new variable holding `v`, in the form of [`pair_ref`].
pub fn new_pair_cell(v: Value) -> Value {
    new_array(vec![Value::Int(0), new_array(vec![v])])
}

/// What a variable made by [`new_pair_cell`] holds.
pub fn pair_cell_get(rt: &Runtime, cell: &Value) -> Value {
    read_ref(rt, cell)
}

/// `container[key]` where the container may be the global slots.
pub fn container_get(rt: &Runtime, container: &Value, key: &Value) -> R<Value> {
    if is_globals_container(container) {
        let slot = usize::try_from(index_of(key)?).map_err(|_| throw(OUT_OF_GLOBAL_VARS_RANGE, ""))?;
        return rt.globals.get(slot).cloned().ok_or_else(|| throw(OUT_OF_GLOBAL_VARS_RANGE, ""));
    }
    index_get(container, key)
}

/// `container[key] := val` where the container may be the global slots.
pub fn container_set(rt: &mut Runtime, container: &Value, key: &Value, val: Value) -> R<()> {
    if is_globals_container(container) {
        let slot = usize::try_from(index_of(key)?).map_err(|_| throw(OUT_OF_GLOBAL_VARS_RANGE, ""))?;
        let cell = rt.globals.get_mut(slot).ok_or_else(|| throw(OUT_OF_GLOBAL_VARS_RANGE, ""))?;
        let old = std::mem::replace(cell, val);
        drop(old);
        return Ok(());
    }
    index_set(container, key, val)
}

// ---- operations the compiled code of a program needs ---------------------------------------------

/// `v[start:stop]` of a string, in UTF-16 units, or of an array, counted from 0 and clamped. A
/// missing bound (nil) is the start or the end.
pub fn slice(v: &Value, start: &Value, stop: &Value) -> R<Value> {
    let bound = |b: &Value, default: usize, len: usize| -> R<usize> {
        match b {
            Value::Nil => Ok(default),
            b => Ok(usize::try_from(to_int(b)?.max(0)).unwrap_or(usize::MAX).min(len)),
        }
    };
    match v {
        Value::Str(_) | Value::Char(_) => {
            let units = utf16_units(&text(v).unwrap_or_default());
            let from = bound(start, 0, units.len())?;
            let to = bound(stop, units.len(), units.len())?.max(from);
            Ok(Value::string(chars_to_string(&units[from..to])))
        }
        Value::Array(_) | Value::Nil => {
            let items = items(v);
            let from = bound(start, 0, items.len())?;
            let to = bound(stop, items.len(), items.len())?.max(from);
            Ok(new_array(items[from..to].to_vec()))
        }
        _ => Err(tm()),
    }
}

/// A requested number of elements that an array may have.
pub fn element_count(n: i64) -> R<usize> {
    if n < 0 {
        return Err(out_of_range());
    }
    if n > MAX_ELEMS {
        return Err(throw(OUT_OF_MEMORY, ""));
    }
    Ok(n as usize)
}

/// Give array `arr` itself `n` elements, whoever else refers to it.
pub fn resize(arr: &Value, n: usize, fill: &Value) -> R<()> {
    let Value::Array(g) = arr else { return Err(tm()) };
    let len = array_len(g);
    let extra: Vec<Value> = (len..n).map(|_| copy_value(fill)).collect();
    let dropped = {
        let mut b = g.try_borrow_mut().map_err(|_| busy())?;
        let ObjKind::Array(a) = &mut b.kind else { return Err(tm()) };
        a.extend(extra);
        a.split_off(n)
    };
    drop(dropped);
    Ok(())
}

/// Add the values to the end of array `arr`.
pub fn append(arr: &Value, values: Vec<Value>) -> R<()> {
    let Value::Array(g) = arr else { return Err(tm()) };
    let mut b = g.try_borrow_mut().map_err(|_| busy())?;
    let ObjKind::Array(a) = &mut b.kind else { return Err(tm()) };
    a.extend(values);
    Ok(())
}

/// Make the array `arr`, which nothing else holds yet, a record with the same fields.
pub fn make_record(arr: &Value) -> R<Value> {
    let Value::Array(g) = arr else { return Err(tm()) };
    let mut b = g.try_borrow_mut().map_err(|_| busy())?;
    let ObjKind::Array(a) = &mut b.kind else { return Err(tm()) };
    let fields = std::mem::take(a);
    b.kind = ObjKind::Record(fields);
    Ok(Value::Record(g.clone()))
}

/// A new exception with `message` that the compiled code of a program gives its kind.
pub fn new_exception(message: &Value) -> R<Value> {
    let text = variant_text(message)?;
    Ok(throw(CUSTOM_ERROR, &text))
}

/// Set a field of an exception made by [`new_exception`]. `code` is the kind plus `base`.
pub fn set_exception_field(exc: &Value, name: &str, value: &Value, base: i64) -> R<()> {
    let Value::Exc(g) = exc else { return Err(tm()) };
    let mut b = g.try_borrow_mut().map_err(|_| busy())?;
    let ObjKind::Exc(e) = &mut b.kind else { return Err(tm()) };
    match name {
        "code" => e.kind = u8::try_from(to_int(value)?.wrapping_sub(base)).unwrap_or(CUSTOM_ERROR).min(CUSTOM_ERROR),
        "message" => e.param = Rc::from(variant_text(value)?),
        _ => return Err(tm()),
    }
    Ok(())
}

/// Whether two values are the same: equal scalars of one kind, or one object.
pub fn same(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Nil, Value::Nil) | (Value::Null, Value::Null) => true,
        (Value::Bool(x), Value::Bool(y)) => x == y,
        (Value::Int(x), Value::Int(y)) => x == y,
        (Value::Float(x), Value::Float(y)) => x.to_bits() == y.to_bits(),
        (Value::Char(x), Value::Char(y)) => x == y,
        (Value::Str(x), Value::Str(y)) => x.as_str() == y.as_str(),
        _ => match (a.as_obj(), b.as_obj()) {
            (Some(x), Some(y)) => std::mem::discriminant(a) == std::mem::discriminant(b) && Gc::ptr_eq(x, y),
            _ => false,
        },
    }
}

/// The integers `lo..hi` that a set can hold, as an array.
pub fn ordinal_range(lo: i64, hi: i64) -> Value {
    new_array((lo.max(0)..hi.min(256)).map(Value::Int).collect())
}

/// A set of the ordinals of the elements of an array.
pub fn set_of_array(arr: &Value) -> R<Value> {
    let mut bits = SetBits::default();
    for v in items(arr) {
        bits.set(ordinal(&v)?, true);
    }
    Ok(new_set(bits))
}

/// A set of the `count` ordinals in `values`.
pub fn set_of_values(values: &[Value]) -> R<Value> {
    let mut bits = SetBits::default();
    for v in values {
        bits.set(ordinal(v)?, true);
    }
    Ok(new_set(bits))
}

/// `text` repeated `count` times.
pub fn repeat_text(v: &Value, count: i64) -> R<Value> {
    let t = text(v).ok_or_else(tm)?;
    Ok(Value::string(t.repeat(usize::try_from(count.max(0)).unwrap_or(0))))
}

/// The text of the character codes in `units`.
pub fn text_of_units(units: &[Value]) -> R<Value> {
    let mut codes = Vec::with_capacity(units.len());
    for u in units {
        codes.push(to_int(u)? as u16);
    }
    Ok(Value::string(chars_to_string(&codes)))
}

/// The code of the UTF-16 unit of a string at `index` (from 0).
pub fn unit_at(v: &Value, index: i64) -> R<Value> {
    let t = text(v).ok_or_else(tm)?;
    let units = utf16_units(&t);
    usize::try_from(index).ok().and_then(|i| units.get(i)).map(|u| Value::Int(i64::from(*u))).ok_or_else(out_of_range)
}

/// `x` rounded to the nearest integer, halves away from zero, as a float.
pub fn round_away(v: &Value) -> R<Value> {
    Ok(Value::Float(to_float(v)?.round()))
}

/// Whether `v` is nil, or Null when `null` also counts.
pub fn is_empty(v: &Value, null: bool) -> bool {
    matches!(v, Value::Nil) || (null && matches!(v, Value::Null))
}

/// An array of `count` copies of `fill`.
pub fn filled(count: i64, fill: &Value) -> R<Value> {
    set_length(&Value::Nil, count, fill)
}
