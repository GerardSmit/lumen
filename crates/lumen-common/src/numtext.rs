//! Numbers as text under a format specification: the named formats (`C`, `D`, `E`, `F`, `G`, `N`, `P`,
//! `R`, `X`, `B`), digit placeholder pictures (`0.00`, `#,##0.###`, `0.0E+00`, sections, quoted text),
//! and the parser that reads text back under a set of style flags. The symbols of the culture are data.
//!
//! A number is held as decimal digits and a scale: the value is `0.d1d2d3... * 10^scale`. Floats are
//! cut to the digits a format asks for with the exact binary value deciding ties, so the named formats
//! round half to even on the exact value while pictures round the digits they keep half up.

use crate::float::format::{fixed, significant};
use crate::float::{shortest, shortest_f32};
use crate::rounding::Mode;
use alloc::{format, string::{String, ToString}, vec::Vec};

const MAX_FRACTION: usize = 1100;
const MAX_PADDING: usize = 1_000_000;
const CUSTOM_DOUBLE_DIGITS: usize = 15;
const CUSTOM_SINGLE_DIGITS: usize = 7;

/// The texts a culture spells numbers with.
#[derive(Clone, Copy, Debug)]
pub struct Symbols<'a> {
    pub negative: &'a str,
    pub decimal: &'a str,
    pub group: &'a str,
    pub percent: &'a str,
    pub per_mille: &'a str,
    pub currency: &'a str,
    pub nan: &'a str,
    pub positive_infinity: &'a str,
    pub negative_infinity: &'a str,
}

pub const INVARIANT: Symbols<'static> = Symbols {
    negative: "-",
    decimal: ".",
    group: ",",
    percent: "%",
    per_mille: "\u{2030}",
    currency: "\u{a4}",
    nan: "NaN",
    positive_infinity: "Infinity",
    negative_infinity: "-Infinity",
};

/// The specification does not apply to the number.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BadFormat;

/// What is formatted. Integers keep the low `bits` of `raw`, read as unsigned or two's complement.
#[derive(Clone, Copy, Debug)]
pub enum Source {
    Integer { raw: i64, bits: u32, unsigned: bool },
    Double(f64),
    Single(f32),
    /// The bits of an IEEE binary16 number.
    Half(u16),
    /// A decimal number of up to 128 bits: `magnitude / 10^scale`. `keep_scale` makes the general format show
    /// every fraction digit, as a decimal type does.
    Wide { negative: bool, magnitude: u128, scale: u32, keep_scale: bool },
}

fn mask(bits: u32) -> u64 {
    if bits >= 64 { u64::MAX } else { (1u64 << bits) - 1 }
}

fn integer_parts(raw: i64, bits: u32, unsigned: bool) -> (bool, u64) {
    let bits = bits.clamp(1, 64);
    let low = (raw as u64) & mask(bits);
    if unsigned {
        return (false, low);
    }
    let shift = 64 - bits;
    let value = ((low << shift) as i64) >> shift;
    (value < 0, value.unsigned_abs())
}

struct Number {
    negative: bool,
    digits: Vec<u8>,
    scale: i32,
    rounded: bool,
    integer: bool,
}

#[derive(Clone, Copy)]
enum Cut {
    Fixed(usize),
    Significant(usize),
    Shortest,
}

fn trim_zeros(digits: &mut Vec<u8>) {
    while digits.last() == Some(&b'0') {
        digits.pop();
    }
}

fn from_plain(negative: bool, plain: &str) -> Number {
    let (int, frac) = plain.split_once('.').unwrap_or((plain, ""));
    let mut digits: Vec<u8> = int.bytes().chain(frac.bytes()).collect();
    let mut scale = int.len() as i32;
    let lead = digits.iter().take_while(|&&b| b == b'0').count();
    digits.drain(..lead);
    scale -= lead as i32;
    trim_zeros(&mut digits);
    if digits.is_empty() {
        scale = 0;
    }
    Number { negative, digits, scale, rounded: true, integer: false }
}

fn integer_number(negative: bool, magnitude: u64) -> Number {
    let mut digits = if magnitude == 0 { Vec::new() } else { magnitude.to_string().into_bytes() };
    let mut scale = digits.len() as i32;
    trim_zeros(&mut digits);
    if digits.is_empty() {
        scale = 0;
    }
    Number { negative, digits, scale, rounded: false, integer: true }
}

fn float_number(value: f64, single: bool, cut: Cut) -> Number {
    let negative = value.is_sign_negative();
    let a = value.abs();
    if a == 0.0 {
        return Number { negative, digits: Vec::new(), scale: 0, rounded: true, integer: false };
    }
    match cut {
        Cut::Fixed(n) => from_plain(negative, &fixed(a, n.min(MAX_FRACTION), Mode::HalfEven)),
        Cut::Significant(n) => {
            let (text, exp) = significant(a, n.clamp(1, MAX_FRACTION), Mode::HalfEven);
            let mut digits = text.into_bytes();
            trim_zeros(&mut digits);
            Number { negative, digits, scale: exp + 1, rounded: true, integer: false }
        }
        Cut::Shortest => {
            let d = if single { shortest_f32(a as f32) } else { shortest(a) };
            Number { negative, digits: d.as_str().as_bytes().to_vec(), scale: d.decpt, rounded: true, integer: false }
        }
    }
}

/// The shortest digits that read back as the same half, or the exact digits under any other cut.
fn half_number(bits: u16, cut: Cut) -> Number {
    let value = crate::float16::f16_bits_to_f64(bits);
    let mut n = float_number(value, false, if matches!(cut, Cut::Shortest) { Cut::Significant(17) } else { cut });
    if !matches!(cut, Cut::Shortest) || value == 0.0 { return n; }
    let a = value.abs();
    for digits in 1..=5 {
        let (text, exp) = significant(a, digits, Mode::HalfEven);
        let literal = format!("0.{text}e{}", exp + 1);
        let back = literal.parse::<f64>().ok().and_then(crate::float16::f64_to_f16_bits);
        if back == Some(bits & 0x7fff) {
            let mut d = text.into_bytes();
            trim_zeros(&mut d);
            n = Number { negative: n.negative, digits: d, scale: exp + 1, rounded: true, integer: false };
            break;
        }
    }
    n
}

fn number_of(src: Source, cut: Cut) -> Number {
    match src {
        Source::Integer { raw, bits, unsigned } => {
            let (negative, magnitude) = integer_parts(raw, bits, unsigned);
            integer_number(negative, magnitude)
        }
        Source::Double(v) => float_number(v, false, cut),
        Source::Single(v) => float_number(f64::from(v), true, cut),
        Source::Half(bits) => half_number(bits, cut),
        Source::Wide { negative, magnitude, scale, keep_scale } => {
            let all = magnitude.to_string();
            let mut digits = all.clone().into_bytes();
            trim_zeros(&mut digits);
            let exp = if magnitude == 0 { 0 } else { all.len() as i32 - scale as i32 };
            Number { negative: negative && magnitude != 0, digits, scale: exp, rounded: false, integer: !keep_scale }
        }
    }
}

/// Keeps `pos` digits. Digits that are exact already are cut as they are, the others round half up.
fn round_number(n: &mut Number, pos: i32) {
    if pos < 0 {
        n.digits.clear();
    } else {
        let p = pos as usize;
        if n.digits.len() > p {
            let up = !n.rounded && n.digits[p] >= b'5';
            n.digits.truncate(p);
            if up {
                let mut i = p;
                while i > 0 && n.digits[i - 1] == b'9' {
                    i -= 1;
                }
                if i > 0 {
                    n.digits.truncate(i);
                    n.digits[i - 1] += 1;
                } else {
                    n.scale += 1;
                    n.digits.clear();
                    n.digits.push(b'1');
                }
            }
        }
    }
    trim_zeros(&mut n.digits);
    if n.digits.is_empty() {
        n.scale = 0;
        if n.integer {
            n.negative = false;
        }
    }
}

fn push_digit(out: &mut String, digits: &[u8], cur: &mut usize) {
    match digits.get(*cur) {
        Some(&d) => {
            *cur += 1;
            out.push(d as char);
        }
        None => out.push('0'),
    }
}

fn push_grouped(out: &mut String, int: &str, sep: &str) {
    let n = int.len();
    for (i, c) in int.chars().enumerate() {
        if i > 0 && (n - i) % 3 == 0 {
            out.push_str(sep);
        }
        out.push(c);
    }
}

fn write_fixed(out: &mut String, n: &Number, places: usize, grouped: bool, sym: &Symbols) {
    let mut cur = 0usize;
    if n.scale > 0 {
        let mut int = String::new();
        for _ in 0..n.scale {
            push_digit(&mut int, &n.digits, &mut cur);
        }
        if grouped { push_grouped(out, &int, sym.group) } else { out.push_str(&int) }
    } else {
        out.push('0');
    }
    if places > 0 {
        out.push_str(sym.decimal);
        let mut left = places;
        if n.scale < 0 {
            let zeros = ((-n.scale) as usize).min(left);
            for _ in 0..zeros {
                out.push('0');
            }
            left -= zeros;
        }
        while left > 0 {
            push_digit(out, &n.digits, &mut cur);
            left -= 1;
        }
    }
}

fn write_exponent(out: &mut String, exp: i32, marker: char, min_digits: usize, positive_sign: bool, sym: &Symbols) {
    out.push(marker);
    let mut e = i64::from(exp);
    if e < 0 {
        out.push_str(sym.negative);
        e = -e;
    } else if positive_sign {
        out.push('+');
    }
    let text = e.to_string();
    for _ in text.len()..min_digits {
        out.push('0');
    }
    out.push_str(&text);
}

fn write_scientific(out: &mut String, n: &Number, max_digits: usize, marker: char, sym: &Symbols) {
    let mut cur = 0usize;
    push_digit(out, &n.digits, &mut cur);
    if max_digits != 1 {
        out.push_str(sym.decimal);
    }
    for _ in 1..max_digits {
        push_digit(out, &n.digits, &mut cur);
    }
    let e = if n.digits.is_empty() { 0 } else { n.scale - 1 };
    write_exponent(out, e, marker, 3, true, sym);
}

fn write_general(out: &mut String, n: &Number, max_digits: i32, marker: char, sym: &Symbols) {
    let mut pos = n.scale;
    let mut scientific = false;
    if pos > max_digits || pos < -3 {
        pos = 1;
        scientific = true;
    }
    let mut cur = 0usize;
    if pos > 0 {
        for _ in 0..pos {
            push_digit(out, &n.digits, &mut cur);
        }
    } else {
        out.push('0');
    }
    if cur < n.digits.len() || pos < 0 {
        out.push_str(sym.decimal);
        while pos < 0 {
            out.push('0');
            pos += 1;
        }
        while cur < n.digits.len() {
            out.push(n.digits[cur] as char);
            cur += 1;
        }
    }
    if scientific {
        write_exponent(out, n.scale - 1, marker, 2, true, sym);
    }
}

fn wide_plain(magnitude: u128, scale: u32) -> String {
    let mut digits = magnitude.to_string();
    let scale = scale as usize;
    if scale == 0 { return digits; }
    if digits.len() <= scale { digits = format!("{}{digits}", "0".repeat(scale + 1 - digits.len())); }
    let at = digits.len() - scale;
    format!("{}.{}", &digits[..at], &digits[at..])
}

fn padded(digits: String, precision: Option<usize>) -> String {
    match precision {
        Some(p) if p > digits.len() => {
            let mut out = "0".repeat(p.min(MAX_PADDING) - digits.len().min(p.min(MAX_PADDING)));
            out.push_str(&digits);
            out
        }
        _ => digits,
    }
}

/// `(letter, precision)` of a named format, or None for a picture.
fn specifier(spec: &str) -> Option<(char, Option<usize>)> {
    let first = *spec.as_bytes().first()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    let rest = &spec[1..];
    if rest.is_empty() {
        return Some((first as char, None));
    }
    if rest.len() <= 9 && rest.bytes().all(|b| b.is_ascii_digit()) {
        return Some((first as char, rest.parse().ok()));
    }
    None
}

fn standard(src: Source, letter: char, precision: Option<usize>, sym: &Symbols) -> Result<String, BadFormat> {
    let upper = letter.to_ascii_uppercase();
    if let Source::Integer { raw, bits, unsigned } = src {
        let (negative, magnitude) = integer_parts(raw, bits, unsigned);
        let plain = upper == 'D' || (matches!(upper, 'G' | 'R') && matches!(precision, None | Some(0)));
        if plain {
            let digits = padded(magnitude.to_string(), precision);
            return Ok(if negative { format!("{}{digits}", sym.negative) } else { digits });
        }
        let bits = bits.clamp(1, 64);
        let value = (raw as u64) & mask(bits);
        match upper {
            'X' => return Ok(padded(if letter == 'x' { format!("{value:x}") } else { format!("{value:X}") }, precision)),
            'B' => return Ok(padded(format!("{value:b}"), precision)),
            _ => {}
        }
    }
    if let Source::Wide { negative, magnitude, scale, keep_scale } = src {
        if (upper == 'D' && !keep_scale) || (matches!(upper, 'G' | 'R') && matches!(precision, None | Some(0))) {
            let mut text = wide_plain(magnitude, scale);
            if upper == 'D' { text = padded(text, precision); }
            return Ok(if negative && magnitude != 0 { format!("{}{text}", sym.negative) } else { text });
        }
        if matches!(upper, 'D' | 'X' | 'B') { return Err(BadFormat); }
    }
    let single = matches!(src, Source::Single(_));
    let mut out = String::new();
    match upper {
        'F' | 'N' | 'C' => {
            let places = precision.unwrap_or(2).min(MAX_FRACTION);
            let mut n = number_of(src, Cut::Fixed(places));
            let keep = n.scale + places as i32;
            round_number(&mut n, keep);
            if upper == 'C' {
                let mut body = String::new();
                write_fixed(&mut body, &n, places, true, sym);
                if n.negative {
                    out.push('(');
                }
                out.push_str(sym.currency);
                out.push_str(&body);
                if n.negative {
                    out.push(')');
                }
            } else {
                if n.negative {
                    out.push_str(sym.negative);
                }
                write_fixed(&mut out, &n, places, upper == 'N', sym);
            }
        }
        'P' => {
            let places = precision.unwrap_or(2).min(MAX_FRACTION);
            let mut n = number_of(src, Cut::Fixed(places + 2));
            if !n.digits.is_empty() {
                n.scale += 2;
            }
            let keep = n.scale + places as i32;
            round_number(&mut n, keep);
            if n.negative {
                out.push_str(sym.negative);
            }
            write_fixed(&mut out, &n, places, true, sym);
            out.push(' ');
            out.push_str(sym.percent);
        }
        'E' => {
            let places = precision.unwrap_or(6).min(MAX_FRACTION);
            let mut n = number_of(src, Cut::Significant(places + 1));
            round_number(&mut n, places as i32 + 1);
            if n.negative {
                out.push_str(sym.negative);
            }
            write_scientific(&mut out, &n, places + 1, letter, sym);
        }
        'G' | 'R' => {
            let marker = if letter == 'g' { 'e' } else { 'E' };
            let (n, max_digits) = match precision {
                Some(p) if p > 0 => {
                    let p = p.min(MAX_FRACTION);
                    let mut n = number_of(src, Cut::Significant(p));
                    round_number(&mut n, p as i32);
                    (n, p as i32)
                }
                _ => {
                    let n = number_of(src, Cut::Shortest);
                    let round_trip = match src { Source::Half(_) => 5, Source::Single(_) => 9, _ => 17 };
                    let max = (n.digits.len() as i32).max(round_trip);
                    (n, max)
                }
            };
            if n.negative {
                out.push_str(sym.negative);
            }
            write_general(&mut out, &n, max_digits, marker, sym);
        }
        _ => return Err(BadFormat),
    }
    Ok(out)
}

fn find_section(fmt: &[char], section: usize) -> usize {
    if section == 0 {
        return 0;
    }
    let mut left = section;
    let mut src = 0;
    while src < fmt.len() {
        let ch = fmt[src];
        src += 1;
        match ch {
            '\'' | '"' => {
                while src < fmt.len() {
                    let c = fmt[src];
                    src += 1;
                    if c == ch {
                        break;
                    }
                }
            }
            '\\' => {
                if src < fmt.len() {
                    src += 1;
                }
            }
            ';' => {
                left -= 1;
                if left == 0 {
                    if src >= fmt.len() || fmt[src] == ';' {
                        return 0;
                    }
                    return src;
                }
            }
            _ => {}
        }
    }
    0
}

fn exponent_follows(fmt: &[char], src: usize) -> bool {
    match fmt.get(src) {
        Some('0') => true,
        Some('+' | '-') => fmt.get(src + 1) == Some(&'0'),
        _ => false,
    }
}

fn picture(mut n: Number, fmt: &[char], sym: &Symbols) -> String {
    let mut section = find_section(fmt, if n.digits.is_empty() { 2 } else if n.negative { 1 } else { 0 });
    let (digit_count, decimal_pos, first_digit, last_digit, scientific, thousand_seps) = loop {
        let (mut digit_count, mut decimal_pos, mut first_digit, mut last_digit) = (0i32, -1i32, i32::MAX, 0i32);
        let (mut scientific, mut thousand_seps) = (false, false);
        let (mut thousand_pos, mut thousand_count, mut scale_adjust) = (-1i32, 0i32, 0i32);
        let mut src = section;
        while src < fmt.len() {
            let ch = fmt[src];
            src += 1;
            if ch == ';' {
                break;
            }
            match ch {
                '#' => digit_count += 1,
                '0' => {
                    if first_digit == i32::MAX {
                        first_digit = digit_count;
                    }
                    digit_count += 1;
                    last_digit = digit_count;
                }
                '.' => {
                    if decimal_pos < 0 {
                        decimal_pos = digit_count;
                    }
                }
                ',' => {
                    if digit_count > 0 && decimal_pos < 0 {
                        if thousand_pos >= 0 {
                            if thousand_pos == digit_count {
                                thousand_count += 1;
                                continue;
                            }
                            thousand_seps = true;
                        }
                        thousand_pos = digit_count;
                        thousand_count = 1;
                    }
                }
                '%' => scale_adjust += 2,
                '\u{2030}' => scale_adjust += 3,
                '\'' | '"' => {
                    while src < fmt.len() {
                        let c = fmt[src];
                        src += 1;
                        if c == ch {
                            break;
                        }
                    }
                }
                '\\' => {
                    if src < fmt.len() {
                        src += 1;
                    }
                }
                'E' | 'e' => {
                    if exponent_follows(fmt, src) {
                        src += 1;
                        while src < fmt.len() && fmt[src] == '0' {
                            src += 1;
                        }
                        scientific = true;
                    }
                }
                _ => {}
            }
        }
        if decimal_pos < 0 {
            decimal_pos = digit_count;
        }
        if thousand_pos >= 0 {
            if thousand_pos == decimal_pos {
                scale_adjust -= thousand_count * 3;
            } else {
                thousand_seps = true;
            }
        }
        if !n.digits.is_empty() {
            n.scale += scale_adjust;
            let pos = if scientific { digit_count } else { n.scale + digit_count - decimal_pos };
            round_number(&mut n, pos);
            if n.digits.is_empty() {
                let other = find_section(fmt, 2);
                if other != section {
                    section = other;
                    continue;
                }
            }
        } else {
            if n.integer {
                n.negative = false;
            }
            n.scale = 0;
        }
        break (digit_count, decimal_pos, first_digit, last_digit, scientific, thousand_seps);
    };

    let first_zero = if first_digit < decimal_pos { decimal_pos - first_digit } else { 0 };
    let last_zero_fraction = if last_digit > decimal_pos { last_digit - decimal_pos } else { 0 };
    let fraction_places = digit_count - decimal_pos;
    let effective = if scientific { decimal_pos } else { n.scale };
    let len = n.digits.len() as i32;
    let fraction_shows = (1..=fraction_places).any(|q| {
        let idx = effective + q - 1;
        idx < 0 || idx < len || q <= last_zero_fraction
    });
    let digit_at = |idx: i32| -> char {
        if idx >= 0 && idx < len { n.digits[idx as usize] as char } else { '0' }
    };

    let mut out = String::new();
    if n.negative && section == 0 && !n.digits.is_empty() {
        out.push_str(sym.negative);
    }
    let mut int_pos = decimal_pos;
    let mut frac_q = 1i32;
    let mut after_point = false;
    let mut extra_done = false;
    let mut scientific_left = scientific;
    let mut src = section;
    let group_after = |out: &mut String, p: i32| {
        if thousand_seps && p > 1 && (p - 1) % 3 == 0 {
            out.push_str(sym.group);
        }
    };
    while src < fmt.len() {
        let ch = fmt[src];
        src += 1;
        if ch == ';' {
            break;
        }
        if matches!(ch, '#' | '0' | '.') && !extra_done {
            extra_done = true;
            if effective > decimal_pos {
                for p in ((decimal_pos + 1)..=effective).rev() {
                    out.push(digit_at(effective - p));
                    group_after(&mut out, p);
                }
            }
        }
        match ch {
            '#' | '0' => {
                if !after_point {
                    let p = int_pos;
                    let idx = effective - p;
                    let shown = if idx >= 0 {
                        Some(digit_at(idx))
                    } else if p <= first_zero {
                        Some('0')
                    } else {
                        None
                    };
                    if let Some(c) = shown {
                        out.push(c);
                        group_after(&mut out, p);
                    }
                    int_pos -= 1;
                } else {
                    let q = frac_q;
                    let idx = effective + q - 1;
                    if idx < 0 || idx < len || q <= last_zero_fraction {
                        out.push(digit_at(idx));
                    }
                    frac_q += 1;
                }
            }
            '.' => {
                if !after_point {
                    after_point = true;
                    if fraction_shows {
                        out.push_str(sym.decimal);
                    }
                }
            }
            '%' => out.push_str(sym.percent),
            '\u{2030}' => out.push_str(sym.per_mille),
            ',' => {}
            '\'' | '"' => {
                while src < fmt.len() && fmt[src] != ch {
                    out.push(fmt[src]);
                    src += 1;
                }
                if src < fmt.len() {
                    src += 1;
                }
            }
            '\\' => {
                if src < fmt.len() {
                    out.push(fmt[src]);
                    src += 1;
                }
            }
            'E' | 'e' => {
                if scientific_left && exponent_follows(fmt, src) {
                    let mut positive = false;
                    let mut min_digits = 0usize;
                    match fmt[src] {
                        '0' => min_digits += 1,
                        '+' => positive = true,
                        _ => {}
                    }
                    src += 1;
                    while src < fmt.len() && fmt[src] == '0' {
                        min_digits += 1;
                        src += 1;
                    }
                    let exp = if n.digits.is_empty() { 0 } else { n.scale - decimal_pos };
                    write_exponent(&mut out, exp, ch, min_digits.min(10), positive, sym);
                    scientific_left = false;
                } else {
                    out.push(ch);
                    if matches!(fmt.get(src), Some('+' | '-')) {
                        out.push(fmt[src]);
                        src += 1;
                    }
                    while src < fmt.len() && fmt[src] == '0' {
                        out.push('0');
                        src += 1;
                    }
                }
            }
            _ => out.push(ch),
        }
    }
    out
}

/// `x` laid out by the digit placeholder picture `spec`, whatever letters it holds. A value that
/// is no finite number is spelled by `sym`.
pub fn format_picture(x: f64, spec: &str, sym: &Symbols) -> String {
    if x.is_nan() {
        return sym.nan.to_string();
    }
    if x.is_infinite() {
        return (if x > 0.0 { sym.positive_infinity } else { sym.negative_infinity }).to_string();
    }
    let fmt: Vec<char> = spec.chars().collect();
    let mut n = number_of(Source::Double(x), Cut::Significant(CUSTOM_DOUBLE_DIGITS));
    n.rounded = false;
    picture(n, &fmt, sym)
}

/// `src` as text under `spec`. An empty specification is the general format.
pub fn format(src: Source, spec: &str, sym: &Symbols) -> Result<String, BadFormat> {
    let value = match src {
        Source::Double(v) => Some(v),
        Source::Single(v) => Some(f64::from(v)),
        Source::Half(bits) => Some(crate::float16::f16_bits_to_f64(bits)),
        Source::Integer { .. } | Source::Wide { .. } => None,
    };
    let named = if spec.is_empty() { Some(('G', None)) } else { specifier(spec) };
    if let (Some(v), Some((letter, _))) = (value, named) {
        if !matches!(letter.to_ascii_uppercase(), 'C' | 'E' | 'F' | 'G' | 'N' | 'P' | 'R') {
            return Err(BadFormat);
        }
        if v.is_nan() {
            return Ok(sym.nan.to_string());
        }
        if v.is_infinite() {
            return Ok((if v > 0.0 { sym.positive_infinity } else { sym.negative_infinity }).to_string());
        }
    }
    if let Some((letter, precision)) = named {
        return standard(src, letter, precision, sym);
    }
    if let Some(v) = value {
        if v.is_nan() {
            return Ok(sym.nan.to_string());
        }
        if v.is_infinite() {
            return Ok((if v > 0.0 { sym.positive_infinity } else { sym.negative_infinity }).to_string());
        }
    }
    let fmt: Vec<char> = spec.chars().collect();
    let digits = if matches!(src, Source::Single(_)) { CUSTOM_SINGLE_DIGITS } else { CUSTOM_DOUBLE_DIGITS };
    let mut n = number_of(src, Cut::Significant(digits));
    n.rounded = false;
    Ok(picture(n, &fmt, sym))
}

/// Flags of the styles a text is read under.
pub mod styles {
    pub const LEADING_WHITE: u32 = 0x1;
    pub const TRAILING_WHITE: u32 = 0x2;
    pub const LEADING_SIGN: u32 = 0x4;
    pub const TRAILING_SIGN: u32 = 0x8;
    pub const PARENTHESES: u32 = 0x10;
    pub const DECIMAL_POINT: u32 = 0x20;
    pub const THOUSANDS: u32 = 0x40;
    pub const EXPONENT: u32 = 0x80;
    pub const CURRENCY: u32 = 0x100;
    pub const HEX: u32 = 0x200;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParseError {
    Malformed,
    Overflow,
}

struct Scanned {
    negative: bool,
    int: Vec<u8>,
    frac: Vec<u8>,
    exp: i64,
}

fn is_white(c: char) -> bool {
    matches!(c, ' ' | '\t'..='\r')
}

fn skip_white(c: &[char], mut i: usize) -> usize {
    while i < c.len() && is_white(c[i]) {
        i += 1;
    }
    i
}

fn scan(text: &str, flags: u32, sym: &Symbols) -> Option<Scanned> {
    use styles::*;
    let c: Vec<char> = text.chars().collect();
    let has = |f: u32| flags & f != 0;
    let decimal = sym.decimal.chars().next().unwrap_or('.');
    let group = sym.group.chars().next().unwrap_or(',');
    let mut i = 0;
    if has(LEADING_WHITE) {
        i = skip_white(&c, i);
    }
    let (mut negative, mut signed, mut paren) = (false, false, false);
    if has(LEADING_SIGN) {
        match c.get(i).copied() {
            Some('-') => {
                negative = true;
                signed = true;
                i += 1;
            }
            Some('+') => {
                signed = true;
                i += 1;
            }
            _ => {}
        }
    }
    if !signed && has(PARENTHESES) && c.get(i) == Some(&'(') {
        paren = true;
        negative = true;
        i += 1;
    }
    if has(CURRENCY) {
        let symbol: Vec<char> = sym.currency.chars().collect();
        if !symbol.is_empty() && c[i..].starts_with(&symbol) {
            i += symbol.len();
        }
    }
    let (mut int, mut frac) = (Vec::new(), Vec::new());
    let mut point = false;
    while let Some(&ch) = c.get(i) {
        if ch.is_ascii_digit() {
            if point { frac.push(ch as u8) } else { int.push(ch as u8) }
            i += 1;
        } else if ch == decimal && has(DECIMAL_POINT) && !point {
            point = true;
            i += 1;
        } else if ch == group && has(THOUSANDS) && !int.is_empty() && !point {
            i += 1;
        } else {
            break;
        }
    }
    if int.is_empty() && frac.is_empty() {
        return None;
    }
    let mut exp = 0i64;
    if has(EXPONENT) && matches!(c.get(i).copied(), Some('e' | 'E')) {
        let mut j = i + 1;
        let mut negative_exp = false;
        match c.get(j).copied() {
            Some('-') => {
                negative_exp = true;
                j += 1;
            }
            Some('+') => j += 1,
            _ => {}
        }
        let start = j;
        let mut e = 0i64;
        while let Some(d) = c.get(j).and_then(|x| x.to_digit(10)) {
            e = (e * 10 + i64::from(d)).min(1_000_000_000);
            j += 1;
        }
        if j > start {
            exp = if negative_exp { -e } else { e };
            i = j;
        }
    }
    if has(TRAILING_WHITE) {
        i = skip_white(&c, i);
    }
    if has(TRAILING_SIGN) && !signed {
        match c.get(i).copied() {
            Some('-') => {
                negative = true;
                i += 1;
            }
            Some('+') => i += 1,
            _ => {}
        }
        if has(TRAILING_WHITE) {
            i = skip_white(&c, i);
        }
    }
    if paren {
        if c.get(i) != Some(&')') {
            return None;
        }
        i += 1;
    }
    if has(TRAILING_WHITE) {
        i = skip_white(&c, i);
    }
    (i == c.len()).then_some(Scanned { negative, int, frac, exp })
}

fn scan_hex(text: &str, flags: u32) -> Option<Vec<u32>> {
    use styles::*;
    let c: Vec<char> = text.chars().collect();
    let mut i = 0;
    if flags & LEADING_WHITE != 0 {
        i = skip_white(&c, i);
    }
    let mut digits = Vec::new();
    while let Some(d) = c.get(i).and_then(|x| x.to_digit(16)) {
        digits.push(d);
        i += 1;
    }
    if digits.is_empty() {
        return None;
    }
    if flags & TRAILING_WHITE != 0 {
        i = skip_white(&c, i);
    }
    (i == c.len()).then_some(digits)
}

fn sign_extend(value: u64, bits: u32, unsigned: bool) -> i64 {
    if unsigned || bits >= 64 {
        return value as i64;
    }
    let shift = 64 - bits;
    ((value << shift) as i64) >> shift
}

/// The integer `text` spells, as the low `bits` of the result read as unsigned or two's complement.
pub fn parse_integer(text: &str, flags: u32, bits: u32, unsigned: bool, sym: &Symbols) -> Result<i64, ParseError> {
    let bits = bits.clamp(1, 64);
    if flags & styles::HEX != 0 {
        let digits = scan_hex(text, flags).ok_or(ParseError::Malformed)?;
        let mut value: u128 = 0;
        for d in digits {
            value = value * 16 + u128::from(d);
            if value > u128::from(mask(bits)) {
                return Err(ParseError::Overflow);
            }
        }
        return Ok(sign_extend(value as u64, bits, unsigned));
    }
    let s = scan(text, flags, sym).ok_or(ParseError::Malformed)?;
    let mut digits: Vec<u8> = s.int.iter().chain(s.frac.iter()).copied().collect();
    let shift = s.exp - s.frac.len() as i64;
    if shift >= 0 {
        if digits.iter().any(|&d| d != b'0') {
            if shift > 20 {
                return Err(ParseError::Overflow);
            }
            digits.extend(core::iter::repeat_n(b'0', shift as usize));
        }
    } else {
        let cut = (-shift) as usize;
        if cut >= digits.len() {
            if digits.iter().any(|&d| d != b'0') {
                return Err(ParseError::Overflow);
            }
            digits.clear();
        } else {
            let at = digits.len() - cut;
            if digits[at..].iter().any(|&d| d != b'0') {
                return Err(ParseError::Overflow);
            }
            digits.truncate(at);
        }
    }
    let lead = digits.iter().take_while(|&&d| d == b'0').count();
    let digits = &digits[lead..];
    if digits.len() > 20 {
        return Err(ParseError::Overflow);
    }
    let mut magnitude: u128 = 0;
    for &d in digits {
        magnitude = magnitude * 10 + u128::from(d - b'0');
    }
    let negative = s.negative && magnitude != 0;
    let limit = if unsigned {
        u128::from(mask(bits))
    } else if negative {
        1u128 << (bits - 1)
    } else {
        (1u128 << (bits - 1)) - 1
    };
    if (unsigned && negative) || magnitude > limit {
        return Err(ParseError::Overflow);
    }
    let magnitude = magnitude as u64;
    Ok(if negative { (magnitude as i64).wrapping_neg() } else { magnitude as i64 })
}

fn trimmed(text: &str, flags: u32) -> &str {
    let mut t = text;
    if flags & styles::LEADING_WHITE != 0 {
        t = t.trim_start_matches(is_white);
    }
    if flags & styles::TRAILING_WHITE != 0 {
        t = t.trim_end_matches(is_white);
    }
    t
}

/// The double (or single, widened) `text` spells. Out of range spells an infinity.
pub fn parse_float(text: &str, flags: u32, single: bool, sym: &Symbols) -> Result<f64, ParseError> {
    let t = trimmed(text, flags);
    let (negative, body) = match t.as_bytes().first() {
        Some(b'-') if flags & styles::LEADING_SIGN != 0 => (true, &t[1..]),
        Some(b'+') if flags & styles::LEADING_SIGN != 0 => (false, &t[1..]),
        _ => (false, t),
    };
    if body.eq_ignore_ascii_case(sym.nan) {
        return Ok(f64::NAN);
    }
    if body.eq_ignore_ascii_case("infinity") || body.eq_ignore_ascii_case(sym.positive_infinity) {
        return Ok(if negative { f64::NEG_INFINITY } else { f64::INFINITY });
    }
    let s = scan(text, flags, sym).ok_or(ParseError::Malformed)?;
    let int = if s.int.is_empty() { "0" } else { core::str::from_utf8(&s.int).unwrap_or("0") };
    let frac = if s.frac.is_empty() { "0" } else { core::str::from_utf8(&s.frac).unwrap_or("0") };
    let literal = format!("{}{int}.{frac}e{}", if s.negative { "-" } else { "" }, s.exp);
    let parsed = if single { literal.parse::<f32>().map(f64::from).ok() } else { literal.parse::<f64>().ok() };
    parsed.ok_or(ParseError::Malformed)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(v: i64) -> Source {
        Source::Integer { raw: v, bits: 32, unsigned: false }
    }

    fn f(src: Source, spec: &str) -> String {
        format(src, spec, &INVARIANT).unwrap()
    }

    #[test]
    fn named_integers() {
        assert_eq!(f(int(42), "D5"), "00042");
        assert_eq!(f(int(-5), "D3"), "-005");
        assert_eq!(f(int(255), "X"), "FF");
        assert_eq!(f(int(255), "x4"), "00ff");
        assert_eq!(f(int(-1), "X"), "FFFFFFFF");
        assert_eq!(f(int(255), "b"), "11111111");
        assert_eq!(f(int(1234567), "N0"), "1,234,567");
        assert_eq!(f(int(42), "C"), "\u{a4}42.00");
        assert_eq!(f(int(5), ""), "5");
    }

    #[test]
    fn named_floats() {
        assert_eq!(f(Source::Double(3.14159), "F2"), "3.14");
        assert_eq!(f(Source::Double(3.14159), "E3"), "3.142E+000");
        assert_eq!(f(Source::Double(3.14159), "P1"), "314.2 %");
        assert_eq!(f(Source::Double(3.14159), "G3"), "3.14");
        assert_eq!(f(Source::Double(2.5), "F0"), "2");
        assert_eq!(f(Source::Double(3.5), "F0"), "4");
        assert_eq!(f(Source::Double(0.125), "F2"), "0.12");
        assert_eq!(f(Source::Double(-0.0), "F1"), "-0.0");
        assert_eq!(f(Source::Double(1234.5678), "N1"), "1,234.6");
        assert_eq!(f(Source::Double(12345.6789), "E2"), "1.23E+004");
        assert_eq!(f(Source::Double(0.5), "P0"), "50 %");
        assert_eq!(f(Source::Double(1e15), ""), "1000000000000000");
        assert_eq!(f(Source::Double(1e21), ""), "1E+21");
        assert_eq!(f(Source::Double(f64::NAN), "F2"), "NaN");
    }

    #[test]
    fn pictures() {
        assert_eq!(f(Source::Double(3.14159), "0.00"), "3.14");
        assert_eq!(f(Source::Double(3.14159), "#.#"), "3.1");
        assert_eq!(f(int(42), "000.00"), "042.00");
        assert_eq!(f(Source::Double(1234567.89), "#,##0.0"), "1,234,567.9");
        assert_eq!(f(int(255), "#,0"), "255");
        assert_eq!(f(Source::Double(0.00012345), "0.###e+0"), "1.235e-4");
        assert_eq!(f(Source::Double(0.5), "#.##"), ".5");
        assert_eq!(f(int(100), "000"), "100");
        assert_eq!(f(int(5), "0.0#"), "5.0");
        assert_eq!(f(Source::Double(1.5), "0.###"), "1.5");
        assert_eq!(f(int(-7), "0;(0)"), "(7)");
        assert_eq!(f(int(0), "0;-0;zero"), "zero");
        assert_eq!(f(Source::Double(0.256), "0.0%"), "25.6%");
        assert_eq!(f(Source::Double(-0.5), "0.0"), "-0.5");
    }

    #[test]
    fn wide_numbers() {
        let d = |m: u128, scale: u32| Source::Wide { negative: false, magnitude: m, scale, keep_scale: true };
        assert_eq!(f(d(150, 2), ""), "1.50");
        assert_eq!(f(d(5, 6), ""), "0.000005");
        assert_eq!(f(d(12345, 2), "N1"), "123.5");
        assert_eq!(f(d(12345, 2), "C"), "\u{a4}123.45");
        assert_eq!(f(d(2345, 3), "F2"), "2.35");
        assert_eq!(f(Source::Wide { negative: true, magnitude: 7, scale: 0, keep_scale: false }, "D3"), "-007");
    }

    #[test]
    fn invalid_names() {
        assert_eq!(format(Source::Double(1.0), "D", &INVARIANT), Err(BadFormat));
        assert_eq!(format(int(1), "Z", &INVARIANT), Err(BadFormat));
    }

    #[test]
    fn parsing() {
        let s = styles::LEADING_WHITE | styles::TRAILING_WHITE | styles::LEADING_SIGN;
        assert_eq!(parse_integer(" 5 ", s, 32, false, &INVARIANT), Ok(5));
        assert_eq!(parse_integer("-7", s, 32, false, &INVARIANT), Ok(-7));
        assert_eq!(parse_integer("12x", s, 32, false, &INVARIANT), Err(ParseError::Malformed));
        assert_eq!(parse_integer("2147483648", s, 32, false, &INVARIANT), Err(ParseError::Overflow));
        assert_eq!(parse_integer("ff", styles::HEX, 32, false, &INVARIANT), Ok(255));
        assert_eq!(parse_integer("18446744073709551615", s, 64, true, &INVARIANT), Ok(-1));
        let float = s | styles::DECIMAL_POINT | styles::EXPONENT | styles::THOUSANDS;
        assert_eq!(parse_float("1,5", float, false, &INVARIANT), Ok(15.0));
        assert_eq!(parse_float("1E-5", float, false, &INVARIANT), Ok(1e-5));
        assert_eq!(parse_float("1e309", float, false, &INVARIANT), Ok(f64::INFINITY));
        assert_eq!(parse_float("1_0", float, false, &INVARIANT), Err(ParseError::Malformed));
        assert!(parse_float("NaN", float, false, &INVARIANT).unwrap().is_nan());
    }
}

/// `text` as a decimal number: its sign, its digits as an integer and the count of those digits that
/// follow the point, at most 28 and at most 96 bits wide.
pub fn parse_decimal(text: &str, flags: u32, sym: &Symbols) -> Result<(bool, u128, u32), ParseError> {
    const LIMIT: u128 = (1u128 << 96) - 1;
    let s = scan(text, flags, sym).ok_or(ParseError::Malformed)?;
    let mut digits: Vec<u8> = s.int.iter().chain(s.frac.iter()).copied().collect();
    let mut scale = s.frac.len() as i64 - s.exp;
    while scale < 0 {
        digits.push(b'0');
        scale += 1;
        if digits.len() > 40 { return Err(ParseError::Overflow); }
    }
    let lead = digits.iter().take_while(|&&d| d == b'0').count();
    digits.drain(..lead);
    let mut up = false;
    while scale > 28 || (digits.len() as i64 > 29 && scale > 0) {
        up = digits.pop().is_some_and(|d| d >= b'5');
        scale -= 1;
    }
    let mut value: u128 = 0;
    for d in &digits {
        value = value.checked_mul(10).and_then(|v| v.checked_add(u128::from(d - b'0'))).ok_or(ParseError::Overflow)?;
    }
    if up { value += 1; }
    if value > LIMIT { return Err(ParseError::Overflow); }
    Ok((s.negative, value, scale.max(0) as u32))
}
