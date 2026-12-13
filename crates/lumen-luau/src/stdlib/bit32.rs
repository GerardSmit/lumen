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

fn shift(r: u32, i: i32) -> u32 {
    if i < 0 {
        r.checked_shr(i.unsigned_abs()).unwrap_or(0)
    } else {
        r.checked_shl(i as u32).unwrap_or(0)
    }
}

fn field_args(f: i32, w: i32, farg: u32) -> LResult<(u32, u32)> {
    let name = if farg == 2 { "extract" } else { "replace" };
    if f < 0 {
        return Err(LuauError::rt(format!(
            "invalid argument #{farg} to '{name}' (field cannot be negative)"
        )));
    }
    if w <= 0 {
        return Err(LuauError::rt(format!(
            "invalid argument #{} to '{name}' (width must be positive)",
            farg + 1
        )));
    }
    if f as i64 + w as i64 > 32 {
        return Err(LuauError::rt("trying to access non-existent bits"));
    }
    Ok((f as u32, w as u32))
}

fn mask(w: u32) -> u32 {
    if w >= 32 {
        u32::MAX
    } else {
        (1u32 << w) - 1
    }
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
        shift(x, disp)
    }
    #[op(coerce)]
    pub fn rshift(x: u32, disp: i32) -> u32 {
        shift(x, disp.wrapping_neg())
    }
    #[op(coerce)]
    pub fn arshift(x: u32, disp: i32) -> u32 {
        if disp < 0 || x & 0x8000_0000 == 0 {
            shift(x, disp.wrapping_neg())
        } else if disp >= 32 {
            u32::MAX
        } else {
            ((x as i32) >> disp) as u32
        }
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
        Ok((n >> f) & mask(w))
    }
    #[op(coerce)]
    pub fn replace(n: u32, v: u32, field: i32, #[default(1)] width: i32) -> LResult<u32> {
        let (f, w) = field_args(field, width, 3)?;
        let m = mask(w);
        Ok((n & !(m << f)) | ((v & m) << f))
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
