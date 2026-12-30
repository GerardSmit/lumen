//! The `utf8` library (`lutf8lib.cpp`). Decoding is strict UTF-8 (`lumen_common::utf8_ops`).

use crate::bind::Multi;
use crate::error::{LResult, LuauError};
use crate::obj::{entry_of, new_entry};
use crate::ops;
use crate::runtime::Runtime;
use crate::stdlib::string::ByteStrArg;
use crate::value::Value;
use crate::work;
use lumen_common::utf8_ops::{self, Length, Utf8Error};
use lumen_vm::string::ByteStr;

pub(crate) fn codes_step(_: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let first = args.first().unwrap_or_else(|| <crate::bind::Luau as lumen_bind::Host>::absent());
    let s = ops::to_str_coerce(first)
        .ok_or_else(|| crate::bind::wrong_type(first, 1, None, "string", first.type_name()))?;
    let previous = args.get(1).and_then(ops::to_number).map_or(0, |d| d as i64);
    match utf8_ops::next_character(s.as_bytes(), previous) {
        Ok(Some((at, code))) => {
            out.push(Value::Num(at as f64));
            out.push(Value::Num(code as f64));
            Ok(())
        }
        Ok(None) => Ok(()),
        Err(_) => Err(LuauError::rt("invalid UTF-8 code")),
    }
}

fn failure(e: Utf8Error, function: &str) -> LuauError {
    LuauError::rt(match e {
        Utf8Error::InitialOutOfString => format!("invalid argument #2 to '{function}' (initial position out of string)"),
        Utf8Error::FinalOutOfString => format!("invalid argument #3 to '{function}' (final position out of string)"),
        Utf8Error::StartOutOfRange => format!("invalid argument #2 to '{function}' (out of range)"),
        Utf8Error::EndOutOfRange => format!("invalid argument #3 to '{function}' (out of range)"),
        Utf8Error::OffsetOutOfRange => format!("invalid argument #3 to '{function}' (position out of range)"),
        Utf8Error::ContinuationStart => "initial position is a continuation byte".to_string(),
        Utf8Error::InvalidCode => "invalid UTF-8 code".to_string(),
    })
}

#[lumen_bind::module(name = "utf8")]
pub mod utf8 {
    use super::*;

    #[init]
    pub fn init(_: &mut crate::runtime::LuauCtx, m: &Value) -> LResult<()> {
        if let Value::Table(t) = m {
            crate::obj::table_mut(t).set_str("charpattern", Value::str(b"[\0-\x7F\xC2-\xF4][\x80-\xBF]*"));
        }
        Ok(())
    }

    #[op(coerce)]
    pub fn char(#[varargs] codes: &[Value]) -> LResult<ByteStr> {
        work::values(codes.len());
        let mut out = Vec::new();
        for (i, v) in codes.iter().enumerate() {
            let c = ops::to_number(v).ok_or_else(|| {
                LuauError::rt(format!(
                    "invalid argument #{} to 'char' (number expected, got {})",
                    i + 1,
                    v.type_name()
                ))
            })? as i32 as i64;
            if !(0..=utf8_ops::MAX_CODE_POINT).contains(&c) {
                return Err(LuauError::rt(format!(
                    "invalid argument #{} to 'char' (value out of range)",
                    i + 1
                )));
            }
            utf8_ops::encode(&mut out, c as u32);
        }
        Ok(ByteStr::from(out))
    }

    #[op(coerce)]
    pub fn len(s: &[u8], #[default(1)] i: i32, #[default(-1)] j: i32) -> LResult<Multi> {
        match utf8_ops::length(s, i64::from(i), i64::from(j)) {
            Ok(Length::Count(n)) => {
                work::letters(n);
                Ok(Multi(vec![Value::Num(n as f64)]))
            }
            Ok(Length::Invalid(at)) => Ok(Multi(vec![Value::Nil, Value::Num(at as f64)])),
            Err(e) => Err(failure(e, "len")),
        }
    }

    #[op(coerce)]
    pub fn codepoint(s: &[u8], #[default(1)] i: i32, j: Option<i32>) -> LResult<Multi> {
        let points = utf8_ops::code_points(s, i64::from(i), i64::from(j.unwrap_or(i))).map_err(|e| failure(e, "codepoint"))?;
        work::values(points.len());
        Ok(Multi(points.into_iter().map(|c| Value::Num(f64::from(c))).collect()))
    }

    #[op(coerce)]
    pub fn offset(s: ByteStrArg, n: i32, i: Option<i32>) -> LResult<Value> {
        work::letters(s.0.len().min(n.unsigned_abs() as usize));
        match utf8_ops::offset(&s.0, i64::from(n), i.map(i64::from)) {
            Ok(Some(at)) => Ok(Value::Num(at as f64)),
            Ok(None) => Ok(Value::Nil),
            Err(e) => Err(failure(e, "offset")),
        }
    }

    #[op(coerce)]
    pub fn codes(s: ByteStrArg) -> Multi {
        Multi(vec![
            new_entry("codes", entry_of!(codes_step), Vec::new()),
            Value::Str(s.0),
            Value::Num(0.0),
        ])
    }
}
