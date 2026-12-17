//! The `bit32` library (`lbitlib.cpp`).

use crate::error::{LResult, LuauError};
use crate::ops;
use crate::value::Value;

/// `luaL_checkunsigned` for a varargs element (`luai_num2unsigned`: through a 64-bit integer).
fn unsigned(v: &Value, argn: usize, fname: &str) -> LResult<u32> {
    let d = ops::to_number(v).ok_or_else(|| {
        LuauError::rt(format!(
            "invalid argument #{argn} to '{fname}' (number expected, got {})",
            v.type_name()
        ))
    })?;
    Ok(if d.is_nan() { 0 } else { d as i64 as u32 })
}

fn fold(args: &[Value], fname: &str, init: u32, f: fn(u32, u32) -> u32) -> LResult<u32> {
    let mut r = init;
    for (i, v) in args.iter().enumerate() {
        r = f(r, unsigned(v, i + 1, fname)?);
    }
    Ok(r)
}

use lumen_common::bitfield::{self, FieldError};

fn field_args(f: i32, w: i32, farg: u32) -> LResult<(u32, u32)> {
    let name = if farg == 2 { "extract" } else { "replace" };
    bitfield::field(i64::from(f), i64::from(w)).map_err(|e| match e {
        FieldError::NegativeField => {
            LuauError::rt(format!("invalid argument #{farg} to '{name}' ({})", e.message()))
        }
        FieldError::NonPositiveWidth => {
            LuauError::rt(format!("invalid argument #{} to '{name}' ({})", farg + 1, e.message()))
        }
        FieldError::OutOfRange => LuauError::rt(e.message()),
    })
}

#[lumen_bind::module(name = "bit32")]
pub mod bit32 {
    use super::*;

    #[op(coerce)]
    pub fn band(#[varargs] args: &[Value]) -> LResult<u32> {
        fold(args, "band", u32::MAX, |a, b| a & b)
    }
    #[op(coerce)]
    pub fn btest(#[varargs] args: &[Value]) -> LResult<bool> {
        fold(args, "btest", u32::MAX, |a, b| a & b).map(|r| r != 0)
    }
    #[op(coerce)]
    pub fn bor(#[varargs] args: &[Value]) -> LResult<u32> {
        fold(args, "bor", 0, |a, b| a | b)
    }
    #[op(coerce)]
    pub fn bxor(#[varargs] args: &[Value]) -> LResult<u32> {
        fold(args, "bxor", 0, |a, b| a ^ b)
    }
    #[op(coerce)]
    pub fn bnot(x: u32) -> u32 {
        !x
    }
    #[op(coerce)]
    pub fn lshift(x: u32, disp: i32) -> u32 {
        bitfield::shift(x, disp)
    }
    #[op(coerce)]
    pub fn rshift(x: u32, disp: i32) -> u32 {
        bitfield::shift(x, disp.wrapping_neg())
    }
    #[op(coerce)]
    pub fn arshift(x: u32, disp: i32) -> u32 {
        bitfield::arithmetic_shift(x, disp)
    }
    #[op(coerce)]
    pub fn lrotate(x: u32, disp: i32) -> u32 {
        x.rotate_left((disp & 31) as u32)
    }
    #[op(coerce)]
    pub fn rrotate(x: u32, disp: i32) -> u32 {
        x.rotate_left((disp.wrapping_neg() & 31) as u32)
    }
    #[op(coerce)]
    pub fn extract(n: u32, field: i32, #[default(1)] width: i32) -> LResult<u32> {
        let (f, w) = field_args(field, width, 2)?;
        Ok(bitfield::extract(n, f, w))
    }
    #[op(coerce)]
    pub fn replace(n: u32, v: u32, field: i32, #[default(1)] width: i32) -> LResult<u32> {
        let (f, w) = field_args(field, width, 3)?;
        Ok(bitfield::replace(n, v, f, w))
    }
    #[op(coerce)]
    pub fn countlz(n: u32) -> u32 {
        n.leading_zeros()
    }
    #[op(coerce)]
    pub fn countrz(n: u32) -> u32 {
        n.trailing_zeros()
    }
    #[op(coerce)]
    pub fn byteswap(n: u32) -> u32 {
        n.swap_bytes()
    }
}
