//! Number text of the dynamic tier: adapters over the shared number text in
//! `lumen_common::float::text`, radix conversion and the format-specification mini-language.
use crate::math::functions as libm;
use crate::aot_abi::dynamic::{NumberFormat, Rules};
use alloc::{format, string::{String, ToString}, vec::Vec};
use lumen_common::float::format::fixed;
use lumen_common::float::text::{self, NumberStyle};
use lumen_common::fmtspec::{self, Spec};
use lumen_common::printf::{exp_form, general_form, general_form_with};
use lumen_common::rounding::Mode;

pub(super) use text::MAX_DIGITS;

pub(super) fn style(format: NumberFormat) -> NumberStyle {
    match format {
        NumberFormat::Shortest => NumberStyle::Ecma,
        NumberFormat::Repr => NumberStyle::Repr,
        NumberFormat::Plain => NumberStyle::Plain,
        NumberFormat::Invariant => NumberStyle::Invariant,
        NumberFormat::Significant15 => NumberStyle::Significant15,
        NumberFormat::Rounded14 => NumberStyle::Rounded14,
    }
}

/// The shortest text that reads back as `n`.
pub fn format_number(n: f64, format: NumberFormat) -> String {
    text::format_number(n, style(format))
}

pub(super) fn format_float32(n: f32, format: NumberFormat) -> String {
    text::format_f32(n, style(format))
}

/// The decimal text of an integer.
pub(super) fn format_integer(n: i64) -> String {
    let mut out = String::new();
    push_integer(&mut out, n);
    out
}

/// Append the decimal text of an integer.
pub(super) fn push_integer(out: &mut String, n: i64) {
    lumen_common::scan::push_short(out, lumen_common::integer::IntegerBuffer::default().signed(n));
}

/// Append the text [`format_number`] gives.
pub(super) fn push_number(out: &mut String, n: f64, format: NumberFormat) {
    text::push_number(out, n, style(format))
}

pub(super) fn to_fixed(n: f64, digits: usize, format: NumberFormat) -> String {
    text::to_fixed(n, digits, style(format))
}

pub(super) fn to_exponential(n: f64, digits: Option<usize>, format: NumberFormat) -> String {
    text::to_exponential(n, digits, style(format))
}

pub(super) fn to_precision(n: f64, precision: usize, format: NumberFormat) -> String {
    text::to_precision(n, precision, style(format))
}

/// A text that spells a number without the white space around it.
pub(super) fn trimmed(s: &str, rules: Rules) -> &str {
    if rules.has(Rules::MARK_IS_SPACE) { text::trim_space(s) } else { s.trim() }
}

pub(super) fn parse_number_with(s: &str, format: NumberFormat) -> Option<f64> {
    text::parse_number_with(s, style(format))
}

/// The number that the library reads in a text: what its start spells, or under other rules all of it.
pub(super) fn read(s: &str, rules: Rules) -> Option<f64> {
    if rules.has(Rules::PARSES_PREFIXES) { text::parse_number_prefix(s) } else { parse_number_with(s, rules.format()) }
}

/// The number that converting a text gives.
pub(super) fn converted(s: &str, rules: Rules) -> Option<f64> {
    let s = trimmed(s, rules);
    if s.is_empty() && rules.has(Rules::COERCES_TO_NUMBER) { Some(0.0) } else { parse_number_with(s, rules.format()) }
}

pub(super) fn parse_integer(s: &str, radix: u32, prefix: bool) -> Option<f64> {
    text::parse_integer(s, radix, prefix)
}

const DIGITS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";

/// The digits of an integer in a radix from 2 to 36.
pub(super) fn radix_digits(n: i64, radix: u32, room: &mut [u8; 65]) -> &[u8] {
    let (mut magnitude, mut from) = (n.unsigned_abs(), room.len());
    let mut put = |digit| {
        from -= 1;
        room[from] = digit;
    };
    loop {
        put(DIGITS[(magnitude % u64::from(radix)) as usize]);
        magnitude /= u64::from(radix);
        if magnitude == 0 { break; }
    }
    if n < 0 { put(b'-'); }
    &room[from..]
}

/// A double in a radix from 2 to 36, with as many fraction digits as the value needs.
pub(super) fn to_radix(value: f64, radix: u32, format: NumberFormat) -> String {
    if !value.is_finite() || !(2..=36).contains(&radix) { return format_number(value, format); }
    let negative = value < 0.0;
    let value = value.abs();
    let r = f64::from(radix);
    let mut integer = libm::floor(value);
    let mut fraction = value - integer;
    let mut delta = (0.5 * (value.next_up() - value)).max(0.0f64.next_up());
    let mut after: Vec<u8> = Vec::new();
    if fraction >= delta {
        loop {
            fraction *= r;
            delta *= r;
            let digit = fraction as u32;
            after.push(DIGITS[digit as usize]);
            fraction -= f64::from(digit);
            if (fraction > 0.5 || (fraction == 0.5 && digit & 1 == 1)) && fraction + delta > 1.0 {
                loop {
                    let Some(c) = after.pop() else { integer += 1.0; break };
                    let d = u32::from(if c > b'9' { c - b'a' + 10 } else { c - b'0' });
                    if d + 1 < radix { after.push(DIGITS[(d + 1) as usize]); break; }
                }
                break;
            }
            if fraction < delta || after.len() >= MAX_DIGITS { break; }
        }
    }
    let mut before: Vec<u8> = Vec::new();
    while integer >= 9_007_199_254_740_992.0 {
        integer /= r;
        before.push(b'0');
    }
    loop {
        let rem = libm::fmod(integer, r);
        before.push(DIGITS[rem as usize]);
        integer = (integer - rem) / r;
        if integer <= 0.0 { break; }
    }
    if negative { before.push(b'-'); }
    before.reverse();
    if !after.is_empty() {
        before.push(b'.');
        before.extend_from_slice(&after);
    }
    String::from_utf8(before).unwrap_or_default()
}

/// A number to format under a specification.
#[derive(Clone, Copy)]
pub(super) enum Num {
    Int(i64),
    Float(f64),
}

fn sign_of(sp: &Spec, negative: bool) -> &'static str {
    if negative { "-" } else {
        match sp.sign { Some('+') => "+", Some(' ') => " ", _ => "" }
    }
}

fn group_integer_part(body: &str, sep: char) -> String {
    let end = body.find(|c: char| !c.is_ascii_digit()).unwrap_or(body.len());
    format!("{}{}", fmtspec::group_digits(&body[..end], sep, 3), &body[end..])
}

fn format_float_spec(v: f64, sp: &Spec, format: NumberFormat) -> Option<String> {
    let ty = sp.ty;
    let upper = matches!(ty, Some('E' | 'F' | 'G'));
    let mut negative = v.is_sign_negative() && !v.is_nan();
    let a = v.abs();
    let mut body = if !a.is_finite() {
        String::from(if a.is_nan() { "nan" } else { "inf" })
    } else {
        let precision = sp.precision;
        match ty {
            None if precision.is_none() => format_number(a, format),
            None => general_form_with(a, precision.unwrap_or(6), sp.alt, 1),
            Some('n' | 'g' | 'G') => general_form(a, precision.unwrap_or(6), sp.alt),
            Some('e' | 'E') => exp_form(a, precision.unwrap_or(6).min(MAX_DIGITS), sp.alt),
            Some('f' | 'F') => {
                let mut s = fixed(a, precision.unwrap_or(6).min(MAX_DIGITS), Mode::HalfEven);
                if sp.alt && precision == Some(0) { s.push('.'); }
                s
            }
            Some('%') => {
                let mut s = fixed(a * 100.0, precision.unwrap_or(6).min(MAX_DIGITS), Mode::HalfEven);
                s.push('%');
                s
            }
            _ => return None,
        }
    };
    if upper { body.make_ascii_uppercase(); }
    if sp.z && body.bytes().all(|b| matches!(b, b'0' | b'.' | b'%')) { negative = false; }
    if a.is_finite() {
        if let Some(sep) = sp.grouping { body = group_integer_part(&body, sep); }
        if let Some(sep) = sp.frac_grouping {
            if let Some(dot) = body.find('.') {
                let end = body[dot + 1..].find(|c: char| !c.is_ascii_digit()).map_or(body.len(), |i| dot + 1 + i);
                let grouped = fmtspec::group_fraction(&body[dot + 1..end], sep);
                body = format!("{}.{}{}", &body[..dot], grouped, &body[end..]);
            }
        }
    }
    Some(fmtspec::layout_number(sp, sign_of(sp, negative), "", &body, '>'))
}

fn format_int_spec(n: i64, sp: &Spec) -> Option<String> {
    if sp.precision.is_some() || sp.z { return None; }
    let ty = sp.ty.unwrap_or('d');
    if ty == 'c' {
        if sp.sign.is_some() { return None; }
        let c = lumen_common::smuggle::code_point_str(u32::try_from(n).ok()?)?;
        return Some(fmtspec::pad(&c, sp.width.unwrap_or(0), sp.fill.unwrap_or(' ' as u32), sp.align.unwrap_or('>')));
    }
    let magnitude = n.unsigned_abs();
    let (mut digits, prefix, size) = match ty {
        'd' | 'n' => (magnitude.to_string(), "", 3),
        'b' => (format!("{magnitude:b}"), "0b", 4),
        'o' => (format!("{magnitude:o}"), "0o", 4),
        'x' => (format!("{magnitude:x}"), "0x", 4),
        'X' => (format!("{magnitude:X}"), "0X", 4),
        _ => return None,
    };
    if let Some(sep) = sp.grouping {
        if size == 4 && sep == ',' { return None; }
        digits = fmtspec::group_digits(&digits, sep, size);
    }
    let prefix = if sp.alt { prefix } else { "" };
    Some(fmtspec::layout_number(sp, sign_of(sp, n < 0), prefix, &digits, '>'))
}

/// A number under a parsed specification. None when the specification does not apply to it.
pub(super) fn format_spec_number(n: Num, sp: &Spec, format: NumberFormat) -> Option<String> {
    let float_type = matches!(sp.ty, Some('e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%'));
    match n {
        Num::Float(f) if matches!(sp.ty, Some('d' | 'b' | 'o' | 'x' | 'X' | 'c')) => {
            let i = f as i64;
            if i as f64 == f && f.abs() < 9_007_199_254_740_992.0 { format_int_spec(i, sp) } else { None }
        }
        Num::Float(f) => format_float_spec(f, sp, format),
        Num::Int(i) if float_type => format_float_spec(i as f64, sp, format),
        Num::Int(i) if sp.ty.is_none() && sp.precision.is_none() && sp.grouping.is_none() && sp.width.is_none() && sp.sign.is_none() => {
            Some(format_integer(i))
        }
        Num::Int(i) => format_int_spec(i, sp),
    }
}

/// Text under a parsed specification: a precision truncates, the field pads.
pub(super) fn format_spec_text(s: &str, sp: &Spec) -> Option<String> {
    if !matches!(sp.ty, None | Some('s')) || sp.sign.is_some() || sp.alt || sp.z || sp.grouping.is_some()
        || sp.align == Some('=')
    {
        return None;
    }
    let body = match sp.precision {
        Some(p) => &s[..lumen_common::smuggle::code_point_offset(s, p)],
        None => s,
    };
    let fill = sp.fill.unwrap_or(if sp.zero { '0' } else { ' ' } as u32);
    Some(fmtspec::pad(body, sp.width.unwrap_or(0), fill, sp.align.unwrap_or('<')))
}


#[cfg(test)]
mod tests {
    use super::*;
    use NumberFormat::*;

    #[test]
    fn radix() {
        assert_eq!(to_radix(255.0, 16, Shortest), "ff");
        assert_eq!(to_radix(-0.5, 2, Shortest), "-0.1");
        assert_eq!(radix_digits(-35, 36, &mut [0; 65]), b"-z");
    }

    #[test]
    fn specifications() {
        let spec = |s: &str| fmtspec::parse(s).unwrap();
        assert_eq!(format_spec_number(Num::Int(255), &spec("#x"), Shortest).as_deref(), Some("0xff"));
        assert_eq!(format_spec_number(Num::Int(1234567), &spec(","), Shortest).as_deref(), Some("1,234,567"));
        assert_eq!(format_spec_number(Num::Float(3.14159), &spec("8.2f"), Shortest).as_deref(), Some("    3.14"));
        assert_eq!(format_spec_number(Num::Int(5), &spec("05"), Shortest).as_deref(), Some("00005"));
        assert_eq!(format_spec_number(Num::Float(0.25), &spec(".0%"), Shortest).as_deref(), Some("25%"));
        assert_eq!(format_spec_text("héllo", &spec("*^9.4")).as_deref(), Some("**héll***"));
    }
}

/// An integer of any size under a parsed specification.
#[cfg(feature = "aot-bigint")]
pub(super) fn format_big_spec(n: &lumen_common::bigint::BigInt, sp: &Spec, format: NumberFormat) -> Option<String> {
    if matches!(sp.ty, Some('e' | 'E' | 'f' | 'F' | 'g' | 'G' | '%')) {
        return format_float_spec(n.to_f64(), sp, format);
    }
    if sp.precision.is_some() || sp.z { return None; }
    let magnitude = n.abs();
    let (mut digits, prefix, size) = match sp.ty.unwrap_or('d') {
        'd' | 'n' => (magnitude.to_string_radix(10), "", 3),
        'b' => (magnitude.to_string_radix(2), "0b", 4),
        'o' => (magnitude.to_string_radix(8), "0o", 4),
        'x' => (magnitude.to_string_radix(16), "0x", 4),
        'X' => (magnitude.to_string_radix(16).to_ascii_uppercase(), "0X", 4),
        _ => return None,
    };
    if let Some(sep) = sp.grouping {
        if size == 4 && sep == ',' { return None; }
        digits = fmtspec::group_digits(&digits, sep, size);
    }
    let prefix = if sp.alt { prefix } else { "" };
    Some(fmtspec::layout_number(sp, sign_of(sp, n.is_negative()), prefix, &digits, '>'))
}
