//! The `bit32` library (`lbitlib.cpp`).

use crate::error::{LResult, LuauError};
use lumen_bind::Rest;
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
    pub fn band(#[varargs] args: Rest<u32>) -> u32 {
        args.iter().fold(u32::MAX, |a, b| a & b)
    }
    #[op(coerce)]
    pub fn btest(#[varargs] args: Rest<u32>) -> bool {
        args.iter().fold(u32::MAX, |a, b| a & b) != 0
    }
    #[op(coerce)]
    pub fn bor(#[varargs] args: Rest<u32>) -> u32 {
        args.iter().fold(0, |a, b| a | b)
    }
    #[op(coerce)]
    pub fn bxor(#[varargs] args: Rest<u32>) -> u32 {
        args.iter().fold(0, |a, b| a ^ b)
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
    #[op(coerce, hint(luau(number_second_first)))]
    pub fn lrotate(x: u32, disp: i32) -> u32 {
        x.rotate_left((disp & 31) as u32)
    }
    #[op(coerce, hint(luau(number_second_first)))]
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
