//! Number conversion, math and random numbers.

use std::cell::RefCell;

use lumen_common::mt19937::Mt19937;

use crate::ops::{self, R};
use crate::runtime::PasCtx;
use crate::system::{custom, math_error};

/// The integer a script text means (`123`, `-5`, `$FF`) and whether it was hexadecimal.
fn parse_integer(s: &str) -> Option<(i128, bool)> {
    let t = s.trim();
    let (neg, rest) = match t.strip_prefix('-') {
        Some(r) => (true, r),
        None => (false, t.strip_prefix('+').unwrap_or(t)),
    };
    let hex = rest.strip_prefix('$').or_else(|| rest.strip_prefix("0x")).or_else(|| rest.strip_prefix("0X"));
    let (radix, digits) = match hex {
        Some(h) => (16, h),
        None => (10, rest),
    };
    if digits.is_empty() || digits.len() > 40 || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let v = i128::from_str_radix(digits, radix).ok()?;
    Some((if neg { -v } else { v }, radix == 16))
}

fn to_i32(s: &str) -> Option<i32> {
    let (v, hex) = parse_integer(s)?;
    match v {
        v if (i32::MIN as i128..=i32::MAX as i128).contains(&v) => Some(v as i32),
        v if hex && (0..=u32::MAX as i128).contains(&v) => Some(v as u32 as i32),
        _ => None,
    }
}

fn to_i64(s: &str) -> Option<i64> {
    let (v, hex) = parse_integer(s)?;
    match v {
        v if (i64::MIN as i128..=i64::MAX as i128).contains(&v) => Some(v as i64),
        v if hex && (0..=u64::MAX as i128).contains(&v) => Some(v as u64 as i64),
        _ => None,
    }
}

fn to_u64(s: &str) -> Option<u64> {
    let (v, _) = parse_integer(s)?;
    u64::try_from(v).ok()
}

fn invalid(s: &str, what: &str) -> crate::value::Value {
    custom(format!("'{s}' is not a valid {what} value"))
}

/// A floating point number in script text; the decimal separator is `decimal`.
pub(crate) fn parse_float(s: &str, decimal: char) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | 'e' | 'E') || c == '.' || c == decimal) {
        return None;
    }
    let t: String = t.chars().map(|c| if c == decimal { '.' } else { c }).collect();
    t.parse::<f64>().ok().filter(|x| x.is_finite())
}

fn hex_text(v: i64, digits: i32) -> String {
    let u = if (i32::MIN as i64..0).contains(&v) { v as i32 as u32 as u64 } else { v as u64 };
    format!("{u:0width$X}", width = digits.clamp(0, 64) as usize)
}

thread_local! {
    static RNG: RefCell<Option<Mt19937>> = const { RefCell::new(None) };
}

fn seeded() -> Mt19937 {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0x9E37_79B9, |d| d.as_nanos() as u64);
    let mut mt = Mt19937::new();
    mt.init_genrand((nanos ^ (nanos >> 32)) as u32);
    mt
}

fn next_random() -> f64 {
    RNG.with(|r| r.borrow_mut().get_or_insert_with(seeded).next_f64())
}

#[lumen_bind::module(name = "math")]
pub mod fns {
    use super::*;

    #[op(only(pascal))]
    pub fn int_to_str(v: i64) -> String {
        v.to_string()
    }

    #[op(only(pascal), name = "UIntToStr")]
    pub fn uint_to_str(v: u64) -> String {
        v.to_string()
    }

    #[op(only(pascal), name = "Int64ToStr")]
    pub fn int64_to_str(v: i64) -> String {
        v.to_string()
    }

    #[op(only(pascal), name = "UInt64ToStr")]
    pub fn uint64_to_str(v: u64) -> String {
        v.to_string()
    }

    #[op(only(pascal))]
    pub fn str_to_int(s: &str) -> R<i32> {
        to_i32(s).ok_or_else(|| invalid(s, "integer"))
    }

    #[op(only(pascal))]
    pub fn str_to_int_def(s: &str, default: i32) -> i32 {
        to_i32(s).unwrap_or(default)
    }

    #[op(only(pascal), name = "StrToInt64")]
    pub fn str_to_int64(s: &str) -> R<i64> {
        to_i64(s).ok_or_else(|| invalid(s, "integer"))
    }

    #[op(only(pascal), name = "StrToInt64Def")]
    pub fn str_to_int64_def(s: &str, default: i64) -> i64 {
        to_i64(s).unwrap_or(default)
    }

    #[op(only(pascal), name = "StrToUInt64")]
    pub fn str_to_uint64(s: &str) -> R<u64> {
        to_u64(s).ok_or_else(|| invalid(s, "integer"))
    }

    #[op(only(pascal), name = "StrToUInt64Def")]
    pub fn str_to_uint64_def(s: &str, default: u64) -> u64 {
        to_u64(s).unwrap_or(default)
    }

    #[op(only(pascal))]
    pub fn int_to_hex(v: i64, digits: i32) -> String {
        hex_text(v, digits)
    }

    #[op(only(pascal))]
    pub fn float_to_str(cx: &mut PasCtx, v: f64) -> String {
        let text = ops::float_text(v);
        match cx.formats.decimal {
            '.' => text,
            d => text.replace('.', &d.to_string()),
        }
    }

    #[op(only(pascal))]
    pub fn str_to_float(cx: &mut PasCtx, s: &str) -> R<f64> {
        parse_float(s, cx.formats.decimal).ok_or_else(|| invalid(s, "floating point"))
    }

    #[op(only(pascal))]
    pub fn str_to_float_def(cx: &mut PasCtx, s: &str, default: f64) -> f64 {
        parse_float(s, cx.formats.decimal).unwrap_or(default)
    }

    #[op(only(pascal))]
    pub fn sin(x: f64) -> f64 {
        x.sin()
    }

    #[op(only(pascal))]
    pub fn cos(x: f64) -> f64 {
        x.cos()
    }

    #[op(only(pascal))]
    pub fn tan(x: f64) -> f64 {
        x.tan()
    }

    #[op(only(pascal))]
    pub fn arc_tan(x: f64) -> f64 {
        x.atan()
    }

    #[op(only(pascal))]
    pub fn arc_sin(x: f64) -> R<f64> {
        if (-1.0..=1.0).contains(&x) {
            Ok(x.asin())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal))]
    pub fn arc_cos(x: f64) -> R<f64> {
        if (-1.0..=1.0).contains(&x) {
            Ok(x.acos())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal), name = "ArcTan2")]
    pub fn arc_tan2(y: f64, x: f64) -> f64 {
        y.atan2(x)
    }

    #[op(only(pascal))]
    pub fn exp(x: f64) -> f64 {
        x.exp()
    }

    #[op(only(pascal))]
    pub fn ln(x: f64) -> R<f64> {
        if x > 0.0 {
            Ok(x.ln())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal), name = "Log10")]
    pub fn log10(x: f64) -> R<f64> {
        if x > 0.0 {
            Ok(x.log10())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal), name = "Log2")]
    pub fn log2(x: f64) -> R<f64> {
        if x > 0.0 {
            Ok(x.log2())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal), name = "LogN")]
    pub fn log_n(base: f64, x: f64) -> R<f64> {
        if x > 0.0 && base > 0.0 && base != 1.0 {
            Ok(x.ln() / base.ln())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal))]
    pub fn power(base: f64, exponent: f64) -> R<f64> {
        let r = base.powf(exponent);
        if r.is_nan() {
            Err(math_error())
        } else {
            Ok(r)
        }
    }

    #[op(only(pascal))]
    pub fn int_power(base: f64, exponent: i32) -> f64 {
        base.powi(exponent)
    }

    #[op(only(pascal))]
    pub fn sqrt(x: f64) -> R<f64> {
        if x >= 0.0 {
            Ok(x.sqrt())
        } else {
            Err(math_error())
        }
    }

    #[op(only(pascal))]
    pub fn sqr(x: f64) -> f64 {
        x * x
    }

    #[op(only(pascal))]
    pub fn round(x: f64) -> i64 {
        x.round_ties_even() as i64
    }

    #[op(only(pascal))]
    pub fn trunc(x: f64) -> i64 {
        x.trunc() as i64
    }

    #[op(only(pascal))]
    pub fn int(x: f64) -> f64 {
        x.trunc()
    }

    #[op(only(pascal))]
    pub fn frac(x: f64) -> f64 {
        x - x.trunc()
    }

    #[op(only(pascal))]
    pub fn ceil(x: f64) -> i64 {
        x.ceil() as i64
    }

    #[op(only(pascal))]
    pub fn floor(x: f64) -> i64 {
        x.floor() as i64
    }

    #[op(only(pascal))]
    pub fn pi() -> f64 {
        std::f64::consts::PI
    }

    #[op(only(pascal))]
    pub fn abs(x: f64) -> f64 {
        x.abs()
    }

    #[op(only(pascal), name = "!absint")]
    pub fn abs_int(x: i64) -> i64 {
        x.wrapping_abs()
    }

    #[op(only(pascal))]
    pub fn max(a: f64, b: f64) -> f64 {
        if a > b {
            a
        } else {
            b
        }
    }

    #[op(only(pascal))]
    pub fn min(a: f64, b: f64) -> f64 {
        if a < b {
            a
        } else {
            b
        }
    }

    #[op(only(pascal), name = "!maxint")]
    pub fn max_int(a: i64, b: i64) -> i64 {
        a.max(b)
    }

    #[op(only(pascal), name = "!minint")]
    pub fn min_int(a: i64, b: i64) -> i64 {
        a.min(b)
    }

    #[op(only(pascal))]
    pub fn random() -> f64 {
        next_random()
    }

    #[op(only(pascal), name = "!randomint")]
    pub fn random_int(n: i32) -> i32 {
        if n <= 0 {
            0
        } else {
            ((next_random() * n as f64) as i32).min(n - 1)
        }
    }

    #[op(only(pascal))]
    pub fn randomize() {
        RNG.with(|r| *r.borrow_mut() = Some(seeded()));
    }

    #[op(only(pascal))]
    pub fn odd(n: i64) -> bool {
        n & 1 != 0
    }

    #[op(only(pascal))]
    pub fn hi(n: i64) -> u8 {
        (n >> 8) as u8
    }

    #[op(only(pascal))]
    pub fn lo(n: i64) -> u8 {
        n as u8
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers() {
        assert_eq!(to_i32(" 42 "), Some(42));
        assert_eq!(to_i32("-$FF"), Some(-255));
        assert_eq!(to_i32("$FFFFFFFF"), Some(-1));
        assert_eq!(to_i32("2147483648"), None);
        assert_eq!(to_i32("1 2"), None);
        assert_eq!(to_i32(""), None);
        assert_eq!(to_u64("18446744073709551615"), Some(u64::MAX));
        assert_eq!(to_u64("-1"), None);
    }

    #[test]
    fn floats() {
        assert_eq!(parse_float("1.5e2", '.'), Some(150.0));
        assert_eq!(parse_float("1,5", ','), Some(1.5));
        assert_eq!(parse_float("inf", '.'), None);
        assert_eq!(parse_float("", '.'), None);
    }

    #[test]
    fn hex() {
        assert_eq!(hex_text(255, 4), "00FF");
        assert_eq!(hex_text(-1, 1), "FFFFFFFF");
        assert_eq!(hex_text(-1 << 40, 1), "FFFFFF0000000000");
    }
}
