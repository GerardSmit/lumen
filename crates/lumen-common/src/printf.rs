//! C `printf` conversions (`%d %i %o %u %x %X %e %E %f %F %g %G %c %s`) with the flags
//! `-+ #0`, a width and a precision, as glibc formats them. Floats are correctly rounded
//! (ties to even on the exact binary value), like glibc and the UCRT.

use crate::float::format::{fixed, significant};
use alloc::{format, string::{String, ToString}, vec::Vec};
use crate::rounding::Mode;

/// A parsed conversion specification (everything between `%` and the conversion letter).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Spec {
    /// `-`: left-justify.
    pub minus: bool,
    /// `+`: always a sign.
    pub plus: bool,
    /// ` `: a space where a `+` would go.
    pub space: bool,
    /// `#`: the alternate form.
    pub alt: bool,
    /// `0`: pad numbers with zeros.
    pub zero: bool,
    pub width: Option<usize>,
    pub precision: Option<usize>,
}

impl Spec {
    /// Parse flags, width and precision from `s`; returns the spec and the bytes consumed.
    /// Width and precision take at most `max_digits` digits each (Luau: 2); more is `Err`.
    /// Repeated flags beyond five are `Err` too (Luau's "repeated flags").
    pub fn parse(s: &[u8], max_digits: usize) -> Result<(Spec, usize), &'static str> {
        let mut sp = Spec::default();
        let mut i = 0;
        while let Some(&c) = s.get(i) {
            match c {
                b'-' => sp.minus = true,
                b'+' => sp.plus = true,
                b' ' => sp.space = true,
                b'#' => sp.alt = true,
                b'0' => sp.zero = true,
                _ => break,
            }
            i += 1;
        }
        if i > 5 {
            return Err("invalid format (repeated flags)");
        }
        let digits = |i: &mut usize| -> Option<usize> {
            let start = *i;
            while *i - start < max_digits && s.get(*i).is_some_and(u8::is_ascii_digit) {
                *i += 1;
            }
            (*i > start).then(|| {
                s[start..*i]
                    .iter()
                    .fold(0usize, |n, d| n * 10 + (d - b'0') as usize)
            })
        };
        sp.width = digits(&mut i);
        if s.get(i) == Some(&b'.') {
            i += 1;
            sp.precision = Some(digits(&mut i).unwrap_or(0));
        }
        if s.get(i).is_some_and(u8::is_ascii_digit) {
            return Err("invalid format (width or precision too long)");
        }
        Ok((sp, i))
    }

    fn sign(&self, negative: bool) -> &'static str {
        if negative {
            "-"
        } else if self.plus {
            "+"
        } else if self.space {
            " "
        } else {
            ""
        }
    }

    /// Lay out `sign` + `prefix` + `body` in the field width; `zero_ok` allows zero padding.
    fn pad(&self, sign: &str, prefix: &str, body: &[u8], zero_ok: bool) -> Vec<u8> {
        let len = sign.len() + prefix.len() + body.len();
        let fill = self.width.unwrap_or(0).saturating_sub(len);
        let mut out = Vec::with_capacity(len + fill);
        if self.minus {
            out.extend_from_slice(sign.as_bytes());
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(body);
            out.resize(out.len() + fill, b' ');
        } else if self.zero && zero_ok {
            out.extend_from_slice(sign.as_bytes());
            out.extend_from_slice(prefix.as_bytes());
            out.resize(out.len() + fill, b'0');
            out.extend_from_slice(body);
        } else {
            out.resize(fill, b' ');
            out.extend_from_slice(sign.as_bytes());
            out.extend_from_slice(prefix.as_bytes());
            out.extend_from_slice(body);
        }
        out
    }
}

fn int_digits(spec: &Spec, digits: String) -> String {
    match spec.precision {
        Some(0) if digits == "0" => String::new(),
        Some(p) if digits.len() < p => format!("{}{digits}", "0".repeat(p - digits.len())),
        _ => digits,
    }
}

/// `%d` / `%i`.
pub fn format_signed(spec: &Spec, v: i64) -> Vec<u8> {
    let digits = int_digits(spec, v.unsigned_abs().to_string());
    spec.pad(spec.sign(v < 0), "", digits.as_bytes(), spec.precision.is_none())
}

/// `%o`, `%u`, `%x`, `%X`.
pub fn format_unsigned(spec: &Spec, v: u64, conv: u8) -> Vec<u8> {
    let raw = match conv {
        b'o' => format!("{v:o}"),
        b'x' => format!("{v:x}"),
        b'X' => format!("{v:X}"),
        _ => v.to_string(),
    };
    let mut digits = int_digits(spec, raw);
    let mut prefix = "";
    if spec.alt {
        match conv {
            b'o' if !digits.starts_with('0') => digits.insert(0, '0'),
            b'x' if v != 0 => prefix = "0x",
            b'X' if v != 0 => prefix = "0X",
            _ => {}
        }
    }
    spec.pad("", prefix, digits.as_bytes(), spec.precision.is_none())
}

/// `%c`.
pub fn format_char(spec: &Spec, c: u8) -> Vec<u8> {
    spec.pad("", "", &[c], false)
}

/// `%s` (a precision truncates).
pub fn format_bytes(spec: &Spec, s: &[u8]) -> Vec<u8> {
    let s = match spec.precision {
        Some(p) if p < s.len() => &s[..p],
        _ => s,
    };
    spec.pad("", "", s, false)
}

/// `d.ddde±xx` with `prec` fraction digits.
pub fn exp_form(a: f64, prec: usize, alt: bool) -> String {
    let (digits, ev) = significant(a, prec + 1, Mode::HalfEven);
    let mut m = digits[..1].to_string();
    if prec > 0 || alt {
        m.push('.');
    }
    m.push_str(&digits[1..]);
    format!("{}e{}{:02}", m, if ev < 0 { '-' } else { '+' }, ev.abs())
}

pub fn strip_zeros(s: &str) -> String {
    if s.contains('.') {
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    } else {
        s.to_string()
    }
}

/// `%g` of `|a|` with `prec` significant digits (0 counts as 1).
pub fn general_form(a: f64, prec: usize, alt: bool) -> String {
    general_form_with(a, prec, alt, 0)
}

/// [`general_form`] switching to the exponential form from exponent `p - shorten` up (Python's
/// format with no type letter switches one digit earlier than `g`). A zero is only special for
/// `shorten == 0`.
pub fn general_form_with(a: f64, prec: usize, alt: bool, shorten: i32) -> String {
    let p = prec.max(1);
    let (_, x) = significant(a, p, Mode::HalfEven);
    if a == 0.0 && shorten == 0 {
        return if alt {
            format!("0.{}", "0".repeat(p - 1))
        } else {
            "0".into()
        };
    }
    if x >= -4 && x < p as i32 - shorten {
        let s = fixed(a, (p as i32 - 1 - x).max(0) as usize, Mode::HalfEven);
        if alt {
            if s.contains('.') {
                s
            } else {
                s + "."
            }
        } else {
            strip_zeros(&s)
        }
    } else {
        let s = exp_form(a, p - 1, alt);
        if alt {
            s
        } else {
            let (m, e) = s.split_once('e').unwrap_or((&s, ""));
            format!("{}e{}", strip_zeros(m), e)
        }
    }
}

/// `%e`, `%E`, `%f`, `%F`, `%g`, `%G` (precision 6 by default).
pub fn format_float(spec: &Spec, v: f64, conv: u8) -> Vec<u8> {
    let upper = conv.is_ascii_uppercase();
    let negative = v.is_sign_negative();
    let sign = spec.sign(negative);
    if !v.is_finite() {
        let body = match (v.is_nan(), upper) {
            (true, false) => "nan",
            (true, true) => "NAN",
            (false, false) => "inf",
            (false, true) => "INF",
        };
        return spec.pad(sign, "", body.as_bytes(), false);
    }
    let prec = spec.precision.unwrap_or(6);
    let a = v.abs();
    let mut body = match conv.to_ascii_lowercase() {
        b'e' => exp_form(a, prec, spec.alt),
        b'g' => general_form(a, prec, spec.alt),
        _ => {
            let mut s = fixed(a, prec, Mode::HalfEven);
            if spec.alt && prec == 0 {
                s.push('.');
            }
            s
        }
    };
    if upper {
        body.make_ascii_uppercase();
    }
    spec.pad(sign, "", body.as_bytes(), true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(s: &str) -> Spec {
        Spec::parse(s.as_bytes(), 2).unwrap().0
    }

    #[test]
    fn conversions() {
        assert_eq!(format_signed(&spec("010"), 23), b"0000000023");
        assert_eq!(format_signed(&spec("+.3"), 7), b"+007");
        assert_eq!(format_unsigned(&spec(""), u64::MAX, b'o'), b"1777777777777777777777");
        assert_eq!(format_unsigned(&spec("#"), 255, b'x'), b"0xff");
        assert_eq!(format_float(&spec(""), 1.5, b'e'), b"1.500000e+00");
        assert_eq!(format_float(&spec(""), -1.5, b'E'), b"-1.500000E+00");
        assert_eq!(format_float(&spec(""), 10.3, b'f'), b"10.300000");
        assert_eq!(format_float(&spec(".3"), 0.0001234, b'g'), b"0.000123");
        assert_eq!(format_float(&spec(""), 1e20, b'g'), b"1e+20");
        assert_eq!(format_float(&spec("5.1"), 2.25, b'f'), b"  2.2");
        assert_eq!(format_bytes(&spec("-5"), b"a"), b"a    ");
        assert_eq!(format_char(&spec("5"), 1), b"    \x01");
        assert!(Spec::parse(b"123d", 2).is_err());
        assert!(Spec::parse(b"######d", 2).is_err());
    }
}
