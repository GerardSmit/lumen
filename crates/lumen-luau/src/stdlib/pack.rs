//! `string.pack` / `packsize` / `unpack` (Lua 5.3's format language as Luau has it: `j`, `J`,
//! `T` are 4 bytes, `l` / `L` 8, numbers are doubles) over `lumen_common::binary_format`.

use crate::error::{LResult, LuauError};
use crate::ops;
use crate::value::Value;
use lumen_bind::Index;
use lumen_common::binary_format::{self, Item, Out, Want};

/// The largest size that a format can stand for (upstream's `MAXSSIZE`), which is more than a string can have.
const MAX_FORMAT: usize = 1 << 30;

fn failure(function: &str, e: binary_format::Error) -> LuauError {
    match e.argument {
        Some(n) => LuauError::rt(format!("invalid argument #{n} to '{function}' ({})", e.message)),
        None => LuauError::rt(e.message),
    }
}

/// `string.pack`, of at most `most` bytes.
pub fn pack(fmt: &[u8], args: &[Value], most: usize) -> LResult<Vec<u8>> {
    binary_format::pack(fmt, most, |n, want| {
        let value = args.get(n - 2);
        let got = value.map_or("no value", Value::type_name);
        let v = value.unwrap_or(&Value::Nil);
        match want {
            Want::Number => ops::to_number(v).map(Item::Number).ok_or_else(|| format!("number expected, got {got}")),
            Want::Bytes => ops::to_str_coerce(v)
                .map(|s| Item::Bytes(s.as_bytes().to_vec()))
                .ok_or_else(|| format!("string expected, got {got}")),
        }
    })
    .map_err(|e| failure("pack", e))
}

pub fn packsize(fmt: &[u8]) -> LResult<f64> {
    binary_format::size(fmt, MAX_FORMAT).map(|n| n as f64).map_err(|e| failure("packsize", e))
}

pub fn unpack(fmt: &[u8], data: &[u8], pos: Index) -> LResult<Vec<Value>> {
    let start = pos.resolve(data.len()).max(0) as usize;
    let (values, next) = binary_format::unpack(fmt, MAX_FORMAT, data, start).map_err(|e| failure("unpack", e))?;
    let mut out: Vec<Value> = values
        .into_iter()
        .map(|v| match v {
            Out::Number(n) => Value::Num(n),
            Out::Integer(n) => Value::Num(n as f64),
            Out::Bytes(b) => Value::str(&b),
        })
        .collect();
    out.push(Value::Num((next + 1) as f64));
    Ok(out)
}
