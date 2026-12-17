//! Hexadecimal floating-point text (`0x1.8p+1`), as `float.hex()` and `float.fromhex()` spell it.
use alloc::{format, string::String};

/// The text of `x`: `nan`, `inf`, `-inf`, or sign, `0x`, a leading digit, 13 hexadecimal fraction digits
/// and a decimal binary exponent.
pub fn format(x: f64) -> String {
    if x.is_nan() {
        return String::from("nan");
    }
    let sign = if x.is_sign_negative() { "-" } else { "" };
    if x.is_infinite() {
        return format!("{sign}inf");
    }
    if x == 0.0 {
        return format!("{sign}0x0.0p+0");
    }
    let bits = x.to_bits();
    let exp = ((bits >> 52) & 0x7ff) as i64;
    let fraction = bits & ((1u64 << 52) - 1);
    let (lead, e) = if exp == 0 { (0, -1022) } else { (1, exp - 1023) };
    let exponent_sign = if e < 0 { '-' } else { '+' };
    format!("{sign}0x{lead}.{fraction:013x}p{exponent_sign}{}", e.abs())
}

/// `m * 2^e` with one rounding.
fn scale(mut x: f64, mut e: i64) -> f64 {
    let power = |n: i64| f64::from_bits(((n + 1023) as u64) << 52);
    while e > 1000 {
        x *= power(1000);
        e -= 1000;
    }
    while e < -1000 {
        x *= power(-1000);
        e += 1000;
    }
    x * power(e)
}

/// The value of hexadecimal float text, rounded to nearest even: optional sign, `inf`, `infinity`, `nan`
/// or an optional `0x`, hexadecimal digits with an optional point and an optional `p` exponent. None
/// when the text is malformed. A value too large is infinite.
pub fn parse(text: &str) -> Option<f64> {
    let t = text.trim();
    let (negative, t) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let lower = t.to_ascii_lowercase();
    let signed = |v: f64| if negative { -v } else { v };
    match lower.as_str() {
        "inf" | "infinity" => return Some(signed(f64::INFINITY)),
        "nan" => return Some(f64::NAN),
        _ => {}
    }
    let body = lower.strip_prefix("0x").unwrap_or(&lower);
    let (mantissa, power) = match body.split_once('p') {
        Some((m, p)) => {
            let digits = p.strip_prefix(['+', '-']).unwrap_or(p);
            if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let value = digits.bytes().fold(0i64, |acc, b| acc.saturating_mul(10).saturating_add(i64::from(b - b'0')));
            (m, if p.starts_with('-') { -value } else { value })
        }
        None => (body, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let (mut m, mut exp, mut sticky) = (0u64, power, false);
    for c in whole.chars() {
        let d = u64::from(c.to_digit(16)?);
        if m >> 60 == 0 {
            m = m << 4 | d;
        } else {
            exp = exp.saturating_add(4);
            sticky |= d != 0;
        }
    }
    for c in fraction.chars() {
        let d = u64::from(c.to_digit(16)?);
        if m >> 60 == 0 {
            m = m << 4 | d;
            exp = exp.saturating_sub(4);
        } else {
            sticky |= d != 0;
        }
    }
    if m == 0 {
        return Some(signed(0.0));
    }
    if sticky {
        m |= 1;
    }
    let exp = exp.clamp(-4000, 4000);
    Some(signed(scale(m as f64, exp)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spells_and_reads() {
        assert_eq!(format(1.0), "0x1.0000000000000p+0");
        assert_eq!(format(-0.5), "-0x1.0000000000000p-1");
        assert_eq!(format(5e-324), "0x0.0000000000001p-1022");
        assert_eq!(parse("0x1.8p+1"), Some(3.0));
        assert_eq!(parse("-0x.8"), Some(-0.5));
        assert_eq!(parse("0x0.0000000000001p-1022"), Some(5e-324));
        assert_eq!(parse("0x1p1024"), Some(f64::INFINITY));
        assert_eq!(parse("0x"), None);
    }
}
