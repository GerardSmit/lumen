//! Number <-> string conversions with Luau's rules: `tostring` (the shared `Plain` number text)
//! and the runtime's string coercion (`luaO_str2d`: C `strtod`, hex included, surrounding
//! spaces allowed). Source literals (`0b`, `_` separators) are the lexer's business.

use lumen_common::float::text::{push_number, NumberStyle};

/// The number text of a runtime: the shortest exact one, or with `lua` Lua 5.2's `%.14g`.
pub const fn style(lua: bool) -> NumberStyle {
    if lua { NumberStyle::General(14) } else { NumberStyle::Plain }
}

/// [`num_to_string`] in the number text `style`.
pub fn num_to_text(n: f64, style: NumberStyle) -> String {
    let mut out = String::with_capacity(24);
    push_number(&mut out, n, style);
    out
}

/// `tostring(n)` / `luai_num2str`.
pub fn num_to_string(n: f64) -> String {
    let mut out = String::with_capacity(24);
    push_num(&mut out, n);
    out
}

/// Append `tostring(n)` to `out`.
/// More bytes than the text of a number has (upstream's `LUAI_MAXNUM2STR`).
pub const MAX_LEN: usize = 48;

pub fn push_num(out: &mut String, n: f64) {
    push_number(out, n, NumberStyle::Plain);
}

fn is_space(c: u8) -> bool {
    matches!(c, b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r')
}

/// The longest prefix of `s` that C `strtod` reads (after leading spaces): its value and end.
pub fn strtod(s: &[u8]) -> Option<(f64, usize)> {
    let mut i = 0;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let start = i;
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    let sign = |v: f64| if neg { -v } else { v };
    let rest = &s[i..];
    let lower: Vec<u8> = rest.iter().take(8).map(u8::to_ascii_lowercase).collect();
    if lower.starts_with(b"infinity") {
        return Some((sign(f64::INFINITY), i + 8));
    }
    if lower.starts_with(b"inf") {
        return Some((sign(f64::INFINITY), i + 3));
    }
    if lower.starts_with(b"nan") {
        let mut end = i + 3;
        if s.get(end) == Some(&b'(') {
            let mut j = end + 1;
            while j < s.len() && (s[j].is_ascii_alphanumeric() || s[j] == b'_') {
                j += 1;
            }
            if s.get(j) == Some(&b')') {
                end = j + 1;
            }
        }
        return Some((sign(f64::NAN), end));
    }
    if lower.starts_with(b"0x") {
        if let Some((v, end)) = hex_float(s, i + 2) {
            return Some((sign(v), end));
        }
        // "0x" with no hex digits reads as the number 0.
        return Some((sign(0.0), i + 1));
    }
    let mut j = i;
    let mut digits = 0;
    while j < s.len() && s[j].is_ascii_digit() {
        j += 1;
        digits += 1;
    }
    if s.get(j) == Some(&b'.') {
        j += 1;
        while j < s.len() && s[j].is_ascii_digit() {
            j += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if matches!(s.get(j), Some(b'e' | b'E')) {
        let mut k = j + 1;
        if matches!(s.get(k), Some(b'+' | b'-')) {
            k += 1;
        }
        if s.get(k).is_some_and(u8::is_ascii_digit) {
            while k < s.len() && s[k].is_ascii_digit() {
                k += 1;
            }
            j = k;
        }
    }
    let text = std::str::from_utf8(&s[start..j]).ok()?;
    let text = text.strip_suffix('.').unwrap_or(text);
    let v: f64 = match text.parse() {
        Ok(v) => v,
        Err(_) => {
            // Rust rejects "1.e5" style; drop the dangling dot before the exponent.
            text.replacen(".e", "e", 1).replacen(".E", "E", 1).parse().ok()?
        }
    };
    Some((v, j))
}

/// A hex float body from `i` (after `0x`): digits, an optional fraction, an optional binary
/// exponent `p±d`.
fn hex_float(s: &[u8], mut i: usize) -> Option<(f64, usize)> {
    let mut mant: u64 = 0;
    let mut exp: i64 = 0;
    let mut any = false;
    let add = |d: u64, frac: bool, exp: &mut i64, mant: &mut u64| {
        if *mant >> 60 == 0 {
            *mant = *mant * 16 + d;
            if frac {
                *exp -= 4;
            }
        } else if !frac {
            *exp += 4;
        }
    };
    while let Some(d) = s.get(i).and_then(|c| (*c as char).to_digit(16)) {
        add(d as u64, false, &mut exp, &mut mant);
        any = true;
        i += 1;
    }
    if s.get(i) == Some(&b'.') {
        let mut j = i + 1;
        let mut frac_any = false;
        while let Some(d) = s.get(j).and_then(|c| (*c as char).to_digit(16)) {
            add(d as u64, true, &mut exp, &mut mant);
            frac_any = true;
            j += 1;
        }
        if any || frac_any {
            i = j;
            any = true;
        }
    }
    if !any {
        return None;
    }
    if matches!(s.get(i), Some(b'p' | b'P')) {
        let mut k = i + 1;
        let neg = match s.get(k) {
            Some(b'-') => {
                k += 1;
                true
            }
            Some(b'+') => {
                k += 1;
                false
            }
            _ => false,
        };
        if s.get(k).is_some_and(u8::is_ascii_digit) {
            let mut e: i64 = 0;
            while let Some(c) = s.get(k).filter(|c| c.is_ascii_digit()) {
                e = (e * 10 + (c - b'0') as i64).min(100_000);
                k += 1;
            }
            exp += if neg { -e } else { e };
            i = k;
        }
    }
    let v = (mant as f64) * 2f64.powi(exp.clamp(-2000, 2000) as i32);
    Some((v, i))
}

/// The runtime's string-to-number coercion (`luaO_str2d`): the whole string must be a number,
/// surrounded by spaces at most. A NUL ends the string as it does for C.
pub fn str_to_number(s: &[u8]) -> Option<f64> {
    crate::work::letters(s.len());
    let s = match s.iter().position(|&c| c == 0) {
        Some(n) => &s[..n],
        None => s,
    };
    let (v, mut end) = strtod(s)?;
    while end < s.len() && is_space(s[end]) {
        end += 1;
    }
    (end == s.len()).then_some(v)
}

/// [`str_to_number`] as Lua 5.2 has it: `nan`, `inf` and a text with a NUL are no numbers.
pub fn str_to_number_lua(s: &[u8]) -> Option<f64> {
    if s.iter().any(|c| matches!(c, 0 | b'n' | b'N')) {
        return None;
    }
    str_to_number(s)
}

/// Lua 5.2's `tonumber(s, base)` for bases 2..=36: spaces, a sign, digits below `base`, spaces.
/// The value is summed as a double, and `0x` is not a prefix.
pub fn str_to_integer_lua(s: &[u8], base: u32) -> Option<f64> {
    crate::work::letters(s.len());
    let start = s.iter().position(|&c| !is_space(c))?;
    let end = s.iter().rposition(|&c| !is_space(c))? + 1;
    let (negative, digits) = match &s[start..end] {
        [b'-', rest @ ..] => (true, rest),
        [b'+', rest @ ..] => (false, rest),
        rest => (false, rest),
    };
    if digits.is_empty() {
        return None;
    }
    let value = digits.iter().try_fold(0.0, |n, &c| {
        (c as char).to_digit(base).map(|d| n * f64::from(base) + f64::from(d))
    })?;
    Some(if negative { -value } else { value })
}

/// `tonumber(s, base)` for bases 2..=36 (C `strtoull`): spaces, a sign (a `-` negates modulo
/// 2^64), `0x` for base 16, at least one digit, then only spaces.
pub fn str_to_number_base(s: &[u8], base: u32) -> Option<f64> {
    crate::work::letters(s.len());
    let s = match s.iter().position(|&c| c == 0) {
        Some(n) => &s[..n],
        None => s,
    };
    let mut i = 0;
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    let neg = match s.get(i) {
        Some(b'-') => {
            i += 1;
            true
        }
        Some(b'+') => {
            i += 1;
            false
        }
        _ => false,
    };
    if base == 16
        && s.get(i) == Some(&b'0')
        && matches!(s.get(i + 1), Some(b'x' | b'X'))
        && s.get(i + 2).and_then(|c| (*c as char).to_digit(16)).is_some()
    {
        i += 2;
    }
    let mut n: u64 = 0;
    let mut overflow = false;
    let start = i;
    while let Some(d) = s.get(i).and_then(|c| (*c as char).to_digit(base)) {
        match n.checked_mul(base as u64).and_then(|m| m.checked_add(d as u64)) {
            Some(m) => n = m,
            None => overflow = true,
        }
        i += 1;
    }
    if i == start {
        return None;
    }
    while i < s.len() && is_space(s[i]) {
        i += 1;
    }
    if i != s.len() {
        return None;
    }
    let n = if overflow {
        u64::MAX
    } else if neg {
        n.wrapping_neg()
    } else {
        n
    };
    Some(n as f64)
}
