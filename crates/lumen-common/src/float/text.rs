//! Number text by the conventions of a language family: the shortest round-trip spelling with
//! each family's exponent thresholds and special values, the fixed, exponential and precision
//! forms, and the parsers that read those spellings back.

use super::fixed::POW10;
use super::format::{fixed, significant};
use super::{shortest, shortest_f32, Digits, IntegerBuffer};
use crate::printf::{exp_form, general_form};
use crate::rounding::Mode;
use crate::scan::{decimal_prefix, space_or_mark};
use alloc::{format, string::{String, ToString}};

/// The largest count of fraction or significant digits any form produces.
pub const MAX_DIGITS: usize = 1100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberStyle {
    /// ECMAScript: decimal-point positions -5..=21 are fixed, else `d.ddde+x`; `NaN`, `Infinity`.
    Ecma,
    /// Python `repr`: a trailing `.0` for integral values, `e+XX` from 1e16 and below 1e-4.
    Repr,
    /// Fixed notation for positions -5..=21, else `d.ddde+XX`; `nan`, `inf`.
    Plain,
    /// Invariant .NET: `E+XX` from 1e15 and below 1e-4; `NaN`, `Infinity`.
    Invariant,
    /// Rounded to 15 significant digits without trailing zeros; `E` exponents unpadded; `NAN`, `INF`.
    Significant15,
    /// Whole numbers within the 64-bit range as integer digits and `.0`, other numbers rounded to 14 digits in total with trailing zeros removed; `nan`, `inf`.
    Rounded14,
    /// C's `%g` with this many significant digits (`%.14g` is Lua 5.2's number text); `nan`, `inf`.
    General(u8),
}

impl NumberStyle {
    /// Spelled as C does: lower case specials and two digit exponents.
    pub fn c_like(self) -> bool {
        matches!(self, Self::Repr | Self::Plain | Self::Rounded14 | Self::General(_))
    }

    /// How exact ties round in the fixed and exponential forms.
    pub fn tie_mode(self) -> Mode {
        if self.c_like() || self == Self::Significant15 { Mode::HalfEven } else { Mode::HalfUp }
    }
}

fn special(n: f64, style: NumberStyle) -> Option<&'static str> {
    let (nan, pos, neg) = match style {
        NumberStyle::Significant15 => ("NAN", "INF", "-INF"),
        s if s.c_like() => ("nan", "inf", "-inf"),
        _ => ("NaN", "Infinity", "-Infinity"),
    };
    if n.is_nan() { Some(nan) } else if n.is_infinite() { Some(if n > 0.0 { pos } else { neg }) } else { None }
}

fn push_significant15(out: &mut String, a: f64) {
    let (ds, e) = significant(a, 15, Mode::HalfEven);
    let digits = ds.trim_end_matches('0');
    let digits = if digits.is_empty() { "0" } else { digits };
    if (-3..=15).contains(&e) {
        push_positional(out, digits, e + 1, false);
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('E');
        if e < 0 { out.push('-'); }
        out.push_str(&e.unsigned_abs().to_string());
    }
}

fn push_zeros(out: &mut String, n: usize) {
    out.extend(core::iter::repeat_n('0', n));
}

fn push_exponent(out: &mut String, exp: i32, marker: char, min_digits: usize) {
    out.push(marker);
    out.push(if exp < 0 { '-' } else { '+' });
    let mut buffer = IntegerBuffer::default();
    let digits = buffer.signed(i64::from(exp.unsigned_abs()));
    push_zeros(out, min_digits.saturating_sub(digits.len()));
    out.push_str(digits);
}

fn push_scientific(out: &mut String, digits: &str, decpt: i32, marker: char, min_digits: usize) {
    out.push_str(&digits[..1]);
    if digits.len() > 1 {
        out.push('.');
        out.push_str(&digits[1..]);
    }
    push_exponent(out, decpt - 1, marker, min_digits);
}

fn push_positional(out: &mut String, digits: &str, decpt: i32, dot_zero: bool) {
    let k = digits.len() as i32;
    if decpt <= 0 {
        out.push_str("0.");
        push_zeros(out, (-decpt) as usize);
        out.push_str(digits);
    } else if decpt >= k {
        out.push_str(digits);
        push_zeros(out, (decpt - k) as usize);
        if dot_zero { out.push_str(".0"); }
    } else {
        out.push_str(&digits[..decpt as usize]);
        out.push('.');
        out.push_str(&digits[decpt as usize..]);
    }
}

fn push_digits(out: &mut String, d: &Digits, style: NumberStyle, round_trip: i32) {
    let (digits, decpt) = (d.as_str(), d.decpt);
    match style {
        NumberStyle::Ecma | NumberStyle::Plain => {
            if -6 < decpt && decpt <= 21 { push_positional(out, digits, decpt, false); }
            else { push_scientific(out, digits, decpt, 'e', if style == NumberStyle::Ecma { 1 } else { 2 }); }
        }
        NumberStyle::Repr | NumberStyle::Rounded14 => {
            if decpt <= -4 || decpt > 16 { push_scientific(out, digits, decpt, 'e', 2); }
            else { push_positional(out, digits, decpt, true); }
        }
        NumberStyle::Significant15 => push_scientific(out, digits, decpt, 'E', 1),
        NumberStyle::General(precision) => {
            if decpt <= -4 || decpt > i32::from(precision) { push_scientific(out, digits, decpt, 'e', 2); }
            else { push_positional(out, digits, decpt, false); }
        }
        NumberStyle::Invariant => {
            if decpt > round_trip.max(digits.len() as i32) || decpt < -3 { push_scientific(out, digits, decpt, 'E', 2); }
            else { push_positional(out, digits, decpt, false); }
        }
    }
}

fn push_zero(out: &mut String, negative: bool, style: NumberStyle) {
    if negative && !matches!(style, NumberStyle::Ecma | NumberStyle::Significant15) { out.push('-'); }
    out.push('0');
    if style == NumberStyle::Repr { out.push_str(".0"); }
}

fn push_rounded14(out: &mut String, n: f64) {
    if (-9.223372036854775808e18..9.223372036854775808e18).contains(&n) && (n as i64) as f64 == n {
        out.push_str(&(n as i64).to_string());
        out.push_str(".0");
        return;
    }
    let a = n.abs();
    let (digits, exp) = significant(a, 17, Mode::HalfUp);
    let mut decimals: i32 = 14;
    if a > 10.0 {
        decimals -= exp;
    }
    let mut s = if decimals >= 0 {
        fixed(a, decimals as usize, Mode::HalfUp)
    } else {
        let int_len = exp as usize + 1;
        let mut s = String::with_capacity(int_len + 8);
        if int_len >= digits.len() {
            s.push_str(&digits);
            s.push_str(&"0".repeat(int_len - digits.len()));
            s.push_str(".000000");
        } else {
            s.push_str(&digits[..int_len]);
            s.push('.');
            s.push_str(&digits[int_len..]);
        }
        s
    };
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.push('0');
        }
    }
    if n < 0.0 {
        out.push('-');
    }
    out.push_str(&s);
}

/// Append the shortest text that reads back as `n`.
#[inline]
pub fn push_number(out: &mut String, n: f64, style: NumberStyle) {
    let by_digits = !matches!(style, NumberStyle::Repr | NumberStyle::Rounded14 | NumberStyle::Significant15) && in_full(n.abs(), style);
    match IntegerBuffer::exact_value(n).filter(|&whole| by_digits && whole != 0) {
        Some(whole) => push_integer(out, whole),
        None => push_any(out, n, style),
    }
}

/// Whether the whole number `a` is written with all its digits, and not with an exponent as it has more than the precision.
#[inline]
fn in_full(a: f64, style: NumberStyle) -> bool {
    !matches!(style, NumberStyle::General(p) if POW10.get(usize::from(p)).is_some_and(|&limit| a >= limit))
}

fn push_integer(out: &mut String, n: i64) {
    match n {
        0..10 => out.push(char::from(b'0' + n as u8)),
        _ => crate::scan::push_short(out, IntegerBuffer::default().signed(n)),
    }
}

fn push_any(out: &mut String, n: f64, style: NumberStyle) {
    if let Some(s) = special(n, style) {
        out.push_str(s);
        return;
    }
    if style == NumberStyle::Rounded14 {
        push_rounded14(out, n);
        return;
    }
    if n == 0.0 {
        push_zero(out, n.is_sign_negative(), style);
        return;
    }
    if style == NumberStyle::Significant15 {
        if n.is_sign_negative() { out.push('-'); }
        push_significant15(out, n.abs());
        return;
    }
    if n.is_sign_negative() { out.push('-'); }
    let a = n.abs();
    if let Some(text) = IntegerBuffer::default().exact(a) {
        if in_full(a, style) {
            crate::scan::push_short(out, text);
            if style == NumberStyle::Repr { out.push_str(".0"); }
            return;
        }
    }
    if let NumberStyle::General(precision) = style {
        out.push_str(&general_form(a, usize::from(precision), false));
        return;
    }
    // The shortest writer often already chose the right layout for a fraction.
    // Only regroup its digits when an exponent or a different threshold requires it.
    let mut buffer = zmij::Buffer::new();
    let text = buffer.format_finite(a);
    let lower = if matches!(style, NumberStyle::Ecma | NumberStyle::Plain) { 1e-6 } else { 1e-4 };
    if (lower..9_007_199_254_740_992.0).contains(&a) && !text.as_bytes().contains(&b'e') {
        out.push_str(text);
    } else {
        push_digits(out, &super::shortest::digits(text), style, 17);
    }
}

pub fn format_number(n: f64, style: NumberStyle) -> String {
    let mut out = String::with_capacity(24);
    push_number(&mut out, n, style);
    out
}

/// As [`format_number`] for a single-precision value.
pub fn format_f32(n: f32, style: NumberStyle) -> String {
    let wide = f64::from(n);
    if special(wide, style).is_some() || n == 0.0 || matches!(style, NumberStyle::Significant15 | NumberStyle::Rounded14 | NumberStyle::General(_)) { return format_number(wide, style); }
    let mut out = String::with_capacity(16);
    if n.is_sign_negative() { out.push('-'); }
    push_digits(&mut out, &shortest_f32(n), style, 9);
    out
}

fn signed(negative: bool, body: String) -> String {
    if negative { format!("-{body}") } else { body }
}

/// `n` with exactly `digits` fraction digits.
pub fn to_fixed(n: f64, digits: usize, style: NumberStyle) -> String {
    if !n.is_finite() || (style == NumberStyle::Ecma && n.abs() >= 1e21) { return format_number(n, style); }
    let negative = if style == NumberStyle::Ecma { n < 0.0 } else { n.is_sign_negative() };
    signed(negative, fixed(n, digits.min(MAX_DIGITS), style.tie_mode()))
}

/// `n` as `d.ddde+x`. Without `digits` as many digits as it takes to read back.
pub fn to_exponential(n: f64, digits: Option<usize>, style: NumberStyle) -> String {
    if !n.is_finite() { return format_number(n, style); }
    let negative = n.is_sign_negative() && n != 0.0;
    let a = n.abs();
    if style.c_like() {
        let precision = match digits {
            Some(d) => d.min(MAX_DIGITS),
            None if a == 0.0 => 0,
            None => shortest(a).len() - 1,
        };
        return signed(negative, exp_form(a, precision, false));
    }
    let (ds, exp) = match digits {
        Some(d) => significant(a, d.min(MAX_DIGITS) + 1, style.tie_mode()),
        None if a == 0.0 => (String::from("0"), 0),
        None => { let s = shortest(a); (String::from(s.as_str()), s.decpt - 1) }
    };
    let mut out = String::new();
    if negative { out.push('-'); }
    push_scientific(&mut out, &ds, exp + 1, if matches!(style, NumberStyle::Invariant | NumberStyle::Significant15) { 'E' } else { 'e' }, 1);
    out
}

/// `n` with `precision` significant digits.
pub fn to_precision(n: f64, precision: usize, style: NumberStyle) -> String {
    if !n.is_finite() { return format_number(n, style); }
    let precision = precision.clamp(1, MAX_DIGITS);
    let negative = n.is_sign_negative() && n != 0.0;
    let a = n.abs();
    if style.c_like() { return signed(negative, general_form(a, precision, false)); }
    let (ds, e) = significant(a, precision, style.tie_mode());
    let mut out = String::new();
    if negative { out.push('-'); }
    if e < -6 || e >= precision as i32 {
        push_scientific(&mut out, &ds, e + 1, 'e', 1);
    } else if e >= 0 {
        out.push_str(&ds[..e as usize + 1]);
        if (e as usize) + 1 < ds.len() {
            out.push('.');
            out.push_str(&ds[e as usize + 1..]);
        }
    } else {
        out.push_str("0.");
        push_zeros(&mut out, (-(e + 1)) as usize);
        out.push_str(&ds);
    }
    out
}

/// The length of the longest decimal literal `b` starts with. An exponent marker counts only
/// with digits after it.
fn decimal_run(b: &[u8], mut i: usize) -> usize {
    let mut digits = i;
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() { i += 1; digits += 1; }
    }
    if digits == 0 { return 0; }
    if i < b.len() && (b[i] | 0x20) == b'e' {
        let mut end = i + 1;
        if end < b.len() && (b[end] == b'+' || b[end] == b'-') { end += 1; }
        let start = end;
        while end < b.len() && b[end].is_ascii_digit() { end += 1; }
        if end > start { i = end; }
    }
    i
}

/// Remove single underscores between digits of `radix`, preserving all other
/// text for the caller's number grammar. Reject misplaced underscores and
/// radices outside 2 through 36.
pub fn without_separators(s: &str, radix: u32) -> Option<String> {
    if !(2..=36).contains(&radix) { return None; }
    let b = s.as_bytes();
    let digit = |j: usize| (b[j] as char).is_digit(radix);
    let mut out = String::with_capacity(s.len());
    let mut from = 0;
    for (i, &c) in b.iter().enumerate() {
        if c == b'_' {
            if !(i > 0 && i + 1 < b.len() && digit(i - 1) && digit(i + 1)) { return None; }
            out.push_str(&s[from..i]);
            from = i + 1;
        }
    }
    out.push_str(&s[from..]);
    Some(out)
}

/// Recognize a binary, octal or hexadecimal prefix (`0b`, `0o`, `0x`, either
/// case). The caller checks the remaining text, which may be empty.
#[inline]
pub fn radix_prefixed(s: &str) -> Option<(u32, &str)> {
    let b = s.as_bytes();
    if b.len() < 2 || b[0] != b'0' { return None; }
    match b[1] | 0x20 { b'x' => Some((16, &s[2..])), b'o' => Some((8, &s[2..])), b'b' => Some((2, &s[2..])), _ => None }
}

fn digits_value(s: &str, radix: u32) -> Option<f64> {
    if s.is_empty() { return None; }
    let mut exact: u128 = 0;
    let mut approx = 0.0f64;
    let mut wide = false;
    for c in s.chars() {
        let d = c.to_digit(radix)?;
        approx = approx * f64::from(radix) + f64::from(d);
        if !wide {
            match exact.checked_mul(u128::from(radix)).and_then(|v| v.checked_add(u128::from(d))) {
                Some(v) => exact = v,
                None => wide = true,
            }
        }
    }
    Some(if wide { approx } else { exact as f64 })
}

/// The text without the white space of [`space_or_mark`] around it.
pub fn trim_space(s: &str) -> &str {
    if matches!(s.as_bytes(), [b'!'..=b'~'] | [b'!'..=b'~', .., b'!'..=b'~']) { return s; }
    s.trim_matches(space_or_mark)
}

/// The number the longest literal at the start of a text spells: digits with a fraction and an
/// exponent, or `Infinity`, after an optional sign.
pub fn parse_number_prefix(s: &str) -> Option<f64> {
    let t = trim_space(s);
    let (negative, body) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let (len, small) = decimal_prefix(body.as_bytes());
    let end = decimal_run(body.as_bytes(), len);
    let v = match small {
        Some(n) if end == len => n as f64,
        _ if body.starts_with("Infinity") => f64::INFINITY,
        _ => body[..end].parse().ok()?,
    };
    Some(if negative { -v } else { v })
}

/// The number a text spells under the conventions of `style`: whitespace around it is ignored,
/// an empty text is no number, and the spellings of the specials, radix prefixes and digit
/// separators follow the style.
pub fn parse_number_with(s: &str, style: NumberStyle) -> Option<f64> {
    parse_number_trimmed(trim_space(s), style)
}

/// As [`parse_number_with`] after the caller applies its own whitespace rules.
pub fn parse_number_trimmed(t: &str, style: NumberStyle) -> Option<f64> {
    let (negative, body) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    if body.is_empty() { return None; }
    let sign = |v: f64| if negative { -v } else { v };
    if body.len() <= 15 {
        let (len, small) = decimal_prefix(body.as_bytes());
        if len == body.len() { return small.map(|v| sign(v as f64)); }
    }
    if style == NumberStyle::Ecma && body == "Infinity" { return Some(sign(f64::INFINITY)); }
    if matches!(style, NumberStyle::Repr | NumberStyle::Invariant | NumberStyle::Significant15 | NumberStyle::Rounded14) {
        if body.eq_ignore_ascii_case("infinity") || (style != NumberStyle::Invariant && body.eq_ignore_ascii_case("inf")) {
            return Some(sign(f64::INFINITY));
        }
        if body.eq_ignore_ascii_case("nan") { return Some(f64::NAN); }
    }
    let allow_radix = match style {
        NumberStyle::Ecma => t.len() == body.len(),
        NumberStyle::Plain => true,
        _ => false,
    };
    if allow_radix {
        if let Some((radix, digits)) = radix_prefixed(body) { return digits_value(digits, radix).map(sign); }
    }
    let cleaned;
    let body = if style == NumberStyle::Repr && body.contains('_') {
        cleaned = without_separators(body, 10)?;
        cleaned.as_str()
    } else {
        body
    };
    // Exclude a second sign and the extra special spellings accepted by
    // FromStr. The decimal parser checks the remaining grammar in one pass.
    if !matches!(body.as_bytes().first(), Some(b'0'..=b'9' | b'.')) { return None; }
    body.parse::<f64>().ok().map(sign)
}

/// An integer in `radix` (0 detects a prefix, 10 or 16 as ECMAScript does). With `prefix` the
/// longest valid run of digits counts and only `0x` is a radix prefix. Otherwise the whole text must be digits, with single
/// underscores allowed between them.
pub fn parse_integer(s: &str, radix: u32, prefix: bool) -> Option<f64> {
    let t = trim_space(s);
    let (negative, body) = match t.as_bytes().first()? {
        b'-' => (true, &t[1..]),
        b'+' => (false, &t[1..]),
        _ => (false, t),
    };
    let (radix, body) = match (radix, radix_prefixed(body).filter(|&(r, _)| !prefix || r == 16)) {
        (0, Some((r, rest))) => (r, rest),
        (0, None) => (10, body),
        (r, Some((p, rest))) if r == p => (r, rest),
        (r, _) if (2..=36).contains(&r) => (r, body),
        _ => return None,
    };
    if radix == 10 {
        let (len, small) = decimal_prefix(body.as_bytes());
        if prefix || len == body.len() {
            let v = match small {
                Some(n) => n as f64,
                None => body[..len].parse::<f64>().ok()?,
            };
            return Some(if negative { -v } else { v });
        }
    }
    let valid = if prefix {
        body.char_indices().find(|(_, c)| c.to_digit(radix).is_none()).map_or(body.len(), |(i, _)| i)
    } else {
        body.len()
    };
    let digits = &body[..valid];
    let cleaned;
    let digits = if !prefix && digits.contains('_') {
        cleaned = without_separators(digits, radix)?;
        cleaned.as_str()
    } else {
        digits
    };
    let v = digits_value(digits, radix)?;
    Some(if negative { -v } else { v })
}

#[cfg(test)]
mod tests {
    use super::*;
    use NumberStyle::*;

    #[test]
    fn shortest_text_by_style() {
        assert_eq!(format_number(1e21, Ecma), "1e+21");
        assert_eq!(format_number(123456789012345680000.0, Ecma), "123456789012345680000");
        assert_eq!(format_number(1e-7, Ecma), "1e-7");
        assert_eq!(format_number(0.000001, Ecma), "0.000001");
        assert_eq!(format_number(-0.0, Ecma), "0");
        assert_eq!(format_number(0.5, Ecma), "0.5");
        assert_eq!(format_number(1.0, Repr), "1.0");
        assert_eq!(format_number(1e16, Repr), "1e+16");
        assert_eq!(format_number(1e-5, Repr), "1e-05");
        assert_eq!(format_number(f64::NAN, Repr), "nan");
        assert_eq!(format_number(1e22, Plain), "1e+22");
        assert_eq!(format_number(1e20, Plain), "100000000000000000000");
        assert_eq!(format_number(3.0, Plain), "3");
        assert_eq!(format_number(-0.0, Plain), "-0");
        assert_eq!(format_number(1e-6, Plain), "0.000001");
        assert_eq!(format_number(1.5e-7, Plain), "1.5e-07");
        assert_eq!(format_number(f64::NEG_INFINITY, Plain), "-inf");
        assert_eq!(format_number(1e15, Invariant), "1000000000000000");
        assert_eq!(format_number(1e17, Invariant), "1E+17");
        assert_eq!(format_f32(1e9, Invariant), "1E+09");
        assert_eq!(format_number(0.0001, Invariant), "0.0001");
        assert_eq!(format_number(f64::INFINITY, Invariant), "Infinity");
        assert_eq!(format_f32(0.1, Ecma), "0.1");
        for (n, want) in [
            (0.1 + 0.2, "0.3"), (1e14, "1e+14"), (1e13, "10000000000000"), (-9007199254740992.0, "-9.007199254741e+15"),
            (1.0 / 3.0, "0.33333333333333"), (-0.0, "-0"), (1e-5, "1e-05"), (-123456.5, "-123456.5"), (f64::NAN, "nan"),
        ] {
            assert_eq!(format_number(n, General(14)), want);
        }
    }

    #[test]
    fn appended_numbers_agree_with_the_digit_layout_at_boundaries() {
        for n in [1.0, 0.0001, 0.000001, 0.01, 1e15, 1e16, 1e21, 2.0_f64.powi(-25), f64::MIN_POSITIVE] {
            for a in [n.next_down(), n, n.next_up()] {
                for style in [Ecma, Plain, Repr, Invariant] {
                    let mut expected = String::from("x-");
                    push_digits(&mut expected, &shortest(a), style, 17);
                    let mut actual = String::from("x");
                    push_number(&mut actual, -a, style);
                    assert_eq!(actual, expected, "{style:?}, {a:?}");
                }
            }
        }
    }

    #[test]
    fn fixed_exponential_precision() {
        assert_eq!(to_fixed(1.005, 2, Ecma), "1.00");
        assert_eq!(to_fixed(2.5, 0, Ecma), "3");
        assert_eq!(to_fixed(2.5, 0, Repr), "2");
        assert_eq!(to_fixed(-0.0001, 2, Ecma), "-0.00");
        assert_eq!(to_exponential(123456.0, Some(2), Ecma), "1.23e+5");
        assert_eq!(to_exponential(0.0, Some(2), Ecma), "0.00e+0");
        assert_eq!(to_exponential(1234.5, None, Ecma), "1.2345e+3");
        assert_eq!(to_precision(123.456, 4, Ecma), "123.5");
        assert_eq!(to_precision(0.000123, 2, Ecma), "0.00012");
        assert_eq!(to_precision(1e21, 3, Ecma), "1.00e+21");
    }

    #[test]
    fn radix_prefixes_and_digit_separators_leave_the_surrounding_grammar_intact() {
        assert_eq!(radix_prefixed("0Xf_Fλ"), Some((16, "f_Fλ")));
        assert_eq!(radix_prefixed("0b"), Some((2, "")));
        assert_eq!(radix_prefixed("0O77"), Some((8, "77")));
        for text in ["", "0", "00", "0π", "+0x", "0e1"] {
            assert_eq!(radix_prefixed(text), None);
        }
        assert_eq!(without_separators("λf_F_0🙂", 16).as_deref(), Some("λfF0🙂"));
        assert_eq!(without_separators("0.1_2e+3_4", 10).as_deref(), Some("0.12e+34"));
        for (text, base) in [("1_0", 1), ("1_0", 37), ("1_2", 2), ("λ_0", 16),
                             ("f_π", 16), ("1__0", 10), ("0_", 8), ("_0", 8)] {
            assert_eq!(without_separators(text, base), None, "{text} with base {base}");
        }
    }

    #[test]
    fn decimal_prefixes_and_whole_numbers_keep_different_grammars() {
        for t in ["-0", " -000 ", "-0e+0"] {
            assert_eq!(parse_number_with(t, Ecma).unwrap().to_bits(), (-0.0f64).to_bits());
            assert_eq!(parse_number_prefix(t).unwrap().to_bits(), (-0.0f64).to_bits());
            assert_eq!(parse_integer(t, 10, true).unwrap().to_bits(), (-0.0f64).to_bits());
        }
        for t in ["+-1", "-+1", "++1", "inf", "NaN", "1e+", ".e2", "0x", "-0x1"] {
            assert_eq!(parse_number_with(t, Ecma), None, "{t}");
        }
        assert_eq!(parse_number_prefix("123e-x"), Some(123.0));
        assert_eq!(parse_integer("-15.6e2", 0, true), Some(-15.0));
        assert_eq!(parse_number_with(".5E-1", Ecma), Some(0.05));
        assert_eq!(parse_number_trimmed("+1_2.3_4e1_0", Repr), Some(12.34e10));
        assert_eq!(parse_number_trimmed("1__2", Repr), None);
        assert_eq!(parse_number_trimmed("\u{feff}2", Repr), None);
    }

    #[test]
    fn parsing() {
        assert_eq!(parse_number_with("  12.5e1 ", Ecma), Some(125.0));
        assert_eq!(parse_number_with("0x10", Ecma), Some(16.0));
        assert_eq!(parse_number_with("-Infinity", Ecma), Some(f64::NEG_INFINITY));
        assert_eq!(parse_number_with("1_0", Ecma), None);
        assert_eq!(parse_number_with("", Ecma), None);
        assert_eq!(parse_number_with(".", Ecma), None);
        assert_eq!(parse_number_with("1_000.5", Repr), Some(1000.5));
        assert_eq!(parse_number_with("inf", Repr), Some(f64::INFINITY));
        assert_eq!(parse_number_with("-0x10", Plain), Some(-16.0));
        assert_eq!(parse_integer("ff", 16, false), Some(255.0));
        assert_eq!(parse_integer("12px", 10, true), Some(12.0));
        assert_eq!(parse_integer("12.7", 10, true), Some(12.0));
        assert_eq!(parse_integer("12.7", 0, false), None);
        assert_eq!(parse_integer("007", 0, true), Some(7.0));
        assert_eq!(parse_integer("", 10, true), None);
        assert_eq!(parse_integer("999999999999999", 10, true), Some(999999999999999.0));
        assert_eq!(parse_integer("12345678901234567890", 10, true), Some(12345678901234567890.0));
        assert_eq!(parse_integer("12px", 10, false), None);
        assert_eq!(parse_integer("0x1f", 0, true), Some(31.0));
        assert_eq!(parse_integer("0b11", 0, true), Some(0.0));
        assert_eq!(parse_number_prefix(" -3.5e2x"), Some(-350.0));
        assert_eq!(parse_number_prefix("1ex"), Some(1.0));
        assert_eq!(parse_number_prefix("Infinityx"), Some(f64::INFINITY));
        assert_eq!(parse_number_prefix("."), None);
        assert_eq!(parse_integer("1_000", 10, false), Some(1000.0));
    }
}

/// `n` with `decimals` digits after the point, or without a count as its 14 digit form, in either
/// case without trailing zeros, a bare point or a `.0`.
pub fn format_trimmed(n: f64, decimals: Option<usize>) -> String {
    let Some(decimals) = decimals else {
        let s = format_number(n, NumberStyle::Rounded14);
        return match s.strip_suffix(".0") {
            Some(whole) => whole.to_string(),
            None => s,
        };
    };
    let mut s = fixed(n, decimals.min(MAX_DIGITS), Mode::HalfEven);
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    if n < 0.0 && s.bytes().any(|b| b != b'0' && b != b'.') {
        s.insert(0, '-');
    }
    s
}
