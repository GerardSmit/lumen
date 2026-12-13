//! The `utf8` library (`lutf8lib.cpp`). Decoding is strict UTF-8 (`lumen_common::utf`).

use crate::bind::Multi;
use crate::error::{LResult, LuauError};
use crate::obj::new_native;
use crate::ops;
use crate::runtime::Runtime;
use crate::stdlib::string::ByteStrArg;
use crate::value::Value;
use lumen_common::utf::{step_utf8, Step};
use lumen_vm::string::ByteStr;

const MAX_UNICODE: i64 = 0x10FFFF;

/// The code point at `pos` and the position after it.
fn decode(s: &[u8], pos: usize) -> Option<(u32, usize)> {
    match step_utf8(s, pos, true) {
        Step::Char(c, n) => Some((c, pos + n)),
        _ if s.get(pos) == Some(&0) => Some((0, pos + 1)),
        _ => None,
    }
}

fn is_cont(s: &[u8], i: usize) -> bool {
    s.get(i).is_some_and(|&b| b & 0xC0 == 0x80)
}

fn posrelat(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if pos.unsigned_abs() as usize > len {
        0
    } else {
        len as i64 + pos + 1
    }
}

/// `luaO_utf8esc`: surrogates are encoded like any other value.
fn encode(out: &mut Vec<u8>, x: u32) {
    if x < 0x80 {
        out.push(x as u8);
        return;
    }
    let mut buf = [0u8; 8];
    let mut n = 1;
    let mut x = x;
    let mut mfb = 0x3fu32;
    loop {
        buf[8 - n] = 0x80 | (x & 0x3f) as u8;
        n += 1;
        x >>= 6;
        mfb >>= 1;
        if x <= mfb {
            break;
        }
    }
    buf[8 - n] = ((!mfb << 1) | x) as u8;
    out.extend_from_slice(&buf[8 - n..]);
}

fn codes_step(_: &mut Runtime, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
    let s = args.first().and_then(ops::to_str_coerce).ok_or_else(|| {
        LuauError::rt(format!(
            "invalid argument #1 to 'codes' (string expected, got {})",
            args.first().map_or("no value", Value::type_name)
        ))
    })?;
    let s = s.as_bytes();
    let len = s.len() as i64;
    let mut n = args.get(1).and_then(ops::to_number).map_or(0, |d| d as i64) - 1;
    if n < 0 {
        n = 0;
    } else if n < len {
        n += 1;
        while is_cont(s, n as usize) {
            n += 1;
        }
    }
    if n >= len {
        return Ok(());
    }
    match decode(s, n as usize) {
        Some((code, next)) if !is_cont(s, next) => {
            out.push(Value::Num((n + 1) as f64));
            out.push(Value::Num(code as f64));
            Ok(())
        }
        _ => Err(LuauError::rt("invalid UTF-8 code")),
    }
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
        let mut out = Vec::new();
        for (i, v) in codes.iter().enumerate() {
            let c = ops::to_number(v).ok_or_else(|| {
                LuauError::rt(format!(
                    "invalid argument #{} to 'char' (number expected, got {})",
                    i + 1,
                    v.type_name()
                ))
            })? as i32 as i64;
            if !(0..=MAX_UNICODE).contains(&c) {
                return Err(LuauError::rt(format!(
                    "invalid argument #{} to 'char' (value out of range)",
                    i + 1
                )));
            }
            encode(&mut out, c as u32);
        }
        Ok(ByteStr::from(out))
    }

    #[op(coerce)]
    pub fn len(s: &[u8], #[default(1)] i: i32, #[default(-1)] j: i32) -> LResult<Multi> {
        let l = s.len() as i64;
        let mut posi = posrelat(i as i64, s.len());
        let posj = posrelat(j as i64, s.len()) - 1;
        posi -= 1;
        if !(0 <= posi && posi <= l) {
            return Err(LuauError::rt("invalid argument #2 to 'len' (initial position out of string)"));
        }
        if posj >= l {
            return Err(LuauError::rt("invalid argument #3 to 'len' (final position out of string)"));
        }
        let mut n = 0;
        while posi <= posj {
            match decode(s, posi as usize) {
                Some((_, next)) => posi = next as i64,
                None => return Ok(Multi(vec![Value::Nil, Value::Num((posi + 1) as f64)])),
            }
            n += 1;
        }
        Ok(Multi(vec![Value::Num(n as f64)]))
    }

    #[op(coerce)]
    pub fn codepoint(s: &[u8], #[default(1)] i: i32, j: Option<i32>) -> LResult<Multi> {
        let posi = posrelat(i as i64, s.len());
        let pose = posrelat(j.unwrap_or(i) as i64, s.len());
        if posi < 1 {
            return Err(LuauError::rt("invalid argument #2 to 'codepoint' (out of range)"));
        }
        if pose > s.len() as i64 {
            return Err(LuauError::rt("invalid argument #3 to 'codepoint' (out of range)"));
        }
        let mut out = Vec::new();
        let mut p = posi as usize - 1;
        while (p as i64) < pose {
            let (c, next) = decode(s, p).ok_or_else(|| LuauError::rt("invalid UTF-8 code"))?;
            out.push(Value::Num(c as f64));
            p = next;
        }
        Ok(Multi(out))
    }

    #[op(coerce)]
    pub fn offset(s: &[u8], n: i32, i: Option<i32>) -> LResult<Value> {
        let len = s.len() as i64;
        let mut n = n as i64;
        let default = if n >= 0 { 1 } else { len + 1 };
        let mut posi = posrelat(i.map_or(default, |i| i as i64), s.len()) - 1;
        if !(0 <= posi && posi <= len) {
            return Err(LuauError::rt("invalid argument #3 to 'offset' (position out of range)"));
        }
        let cont = |p: i64| is_cont(s, p as usize);
        if n == 0 {
            while posi > 0 && cont(posi) {
                posi -= 1;
            }
        } else {
            if cont(posi) {
                return Err(LuauError::rt("initial position is a continuation byte"));
            }
            if n < 0 {
                while n < 0 && posi > 0 {
                    loop {
                        posi -= 1;
                        if !(posi > 0 && cont(posi)) {
                            break;
                        }
                    }
                    n += 1;
                }
            } else {
                n -= 1;
                while n > 0 && posi < len {
                    loop {
                        posi += 1;
                        if !cont(posi) {
                            break;
                        }
                    }
                    n -= 1;
                }
            }
        }
        Ok(if n == 0 { Value::Num((posi + 1) as f64) } else { Value::Nil })
    }

    #[op(coerce)]
    pub fn codes(s: ByteStrArg) -> Multi {
        Multi(vec![
            new_native("codes", codes_step, Vec::new()),
            Value::Str(s.0),
            Value::Num(0.0),
        ])
    }
}
