//! Delphi's `Format` and `FormatFloat`: `%d %u %x %s %f %e %g %n %m` with index specifiers
//! (`%2:s`), `*` width and precision, and picture strings for floats. Arguments are neutral
//! values so every host that runs Delphi-style programs shares one formatter.

use crate::float::format as digits_of;
use crate::numtext::{self, Symbols};
use crate::rounding::Mode;
use alloc::{format, string::{String, ToString}, vec::Vec};

/// Separators and currency symbol the number layouts use.
#[derive(Clone, Debug)]
pub struct Locale {
    pub decimal: char,
    pub thousand: char,
    pub currency: String,
}

impl Default for Locale {
    fn default() -> Self {
        Locale { decimal: '.', thousand: ',', currency: "$".to_string() }
    }
}

/// One argument of `Format`.
#[derive(Clone, Debug)]
pub enum Arg {
    Int(i64),
    Float(f64),
    Bool(bool),
    Text(String),
    /// A character: its ordinal and its text.
    Char(u16, String),
    /// An empty variant.
    Empty,
    /// A value no conversion accepts.
    Other,
}

fn group(digits: &str, sep: char) -> String {
    let n = digits.len();
    let mut out = String::with_capacity(n + n / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (n - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}

fn non_finite(x: f64) -> Option<String> {
    if x.is_nan() {
        Some("NAN".into())
    } else if x.is_infinite() {
        Some(if x < 0.0 { "-INF" } else { "INF" }.into())
    } else {
        None
    }
}

/// `FloatToStr` with `prec` significant digits: scientific form (`1E20`) outside the range
/// `10^-4 ..< 10^prec`.
pub fn general_text(x: f64, prec: usize, decimal: char) -> String {
    if let Some(t) = non_finite(x) {
        return t;
    }
    if x == 0.0 {
        return "0".into();
    }
    let prec = prec.clamp(1, 17);
    let (mut d, e) = digits_of::significant(x.abs(), prec, Mode::HalfUp);
    while d.len() > 1 && d.ends_with('0') {
        d.pop();
    }
    let point = e + 1;
    let sign = if x < 0.0 { "-" } else { "" };
    let dec = decimal.to_string();
    let body = if point > prec as i32 || point < -3 {
        let rest = if d.len() > 1 { format!("{dec}{}", &d[1..]) } else { String::new() };
        format!("{}{rest}E{e}", &d[..1])
    } else if point <= 0 {
        format!("0{dec}{}{d}", "0".repeat((-point) as usize))
    } else if d.len() as i32 <= point {
        format!("{d}{}", "0".repeat(point as usize - d.len()))
    } else {
        format!("{}{dec}{}", &d[..point as usize], &d[point as usize..])
    };
    format!("{sign}{body}")
}

fn unsigned(n: i64) -> u64 {
    if (i32::MIN as i64..0).contains(&n) {
        n as i32 as u32 as u64
    } else {
        n as u64
    }
}

fn as_int(v: &Arg) -> Option<i64> {
    match v {
        Arg::Int(n) => Some(*n),
        Arg::Bool(b) => Some(*b as i64),
        Arg::Char(c, _) => Some(i64::from(*c)),
        Arg::Float(x) if x.abs() < 9.0e18 => {
            let n = *x as i64;
            (n as f64 == *x).then_some(n)
        }
        _ => None,
    }
}

fn as_float(v: &Arg) -> Option<f64> {
    match v {
        Arg::Float(x) => Some(*x),
        Arg::Int(n) => Some(*n as f64),
        _ => None,
    }
}

fn as_text(v: &Arg) -> Option<String> {
    match v {
        Arg::Text(s) | Arg::Char(_, s) => Some(s.clone()),
        Arg::Empty => Some(String::new()),
        Arg::Int(n) => Some(n.to_string()),
        Arg::Float(x) => Some(general_text(*x, 15, '.')),
        Arg::Bool(b) => Some(if *b { "True" } else { "False" }.to_string()),
        Arg::Other => None,
    }
}

fn assemble(sign: &str, body: &str, width: usize, left: bool, zero: bool) -> String {
    let len = sign.chars().count() + body.chars().count();
    if len >= width {
        format!("{sign}{body}")
    } else if left {
        format!("{sign}{body}{}", " ".repeat(width - len))
    } else if zero {
        format!("{sign}{}{body}", "0".repeat(width - len))
    } else {
        format!("{}{sign}{body}", " ".repeat(width - len))
    }
}

fn read_number(c: &[char], i: &mut usize) -> Option<usize> {
    let start = *i;
    let mut n: usize = 0;
    while let Some(d) = c.get(*i).and_then(|c| c.to_digit(10)) {
        n = n.saturating_mul(10).saturating_add(d as usize);
        *i += 1;
    }
    (*i > start).then_some(n)
}

fn grouped_fixed(x: f64, prec: usize, f: &Locale) -> (String, bool) {
    let s = digits_of::fixed(x.abs(), prec, Mode::HalfUp);
    let (int, frac) = s.split_once('.').unwrap_or((&s, ""));
    let mut body = group(int, f.thousand);
    if prec > 0 {
        body.push(f.decimal);
        body.push_str(frac);
    }
    let nonzero = s.bytes().any(|b| matches!(b, b'1'..=b'9'));
    (body, x < 0.0 && nonzero)
}

fn scientific(x: f64, prec: usize, f: &Locale) -> (String, bool) {
    let total = prec.max(1);
    let (d, e) = digits_of::significant(x.abs(), total, Mode::HalfUp);
    let mut body = d[..1].to_string();
    if total > 1 {
        body.push(f.decimal);
        body.push_str(&d[1..]);
    }
    body.push_str(&format!("E{}{:03}", if e < 0 { '-' } else { '+' }, e.abs()));
    (body, x < 0.0)
}

/// Delphi's `Format`. The error is the message of the exception.
pub fn format_text(fmt: &str, args: &[Arg], f: &Locale) -> Result<String, String> {
    let c: Vec<char> = fmt.chars().collect();
    let invalid = || format!("Format '{fmt}' invalid or incompatible with argument");
    let mut out = String::new();
    let mut i = 0;
    let mut next = 0usize;
    while i < c.len() {
        let ch = c[i];
        i += 1;
        if ch != '%' {
            out.push(ch);
            continue;
        }
        if c.get(i) == Some(&'%') {
            out.push('%');
            i += 1;
            continue;
        }
        let mut index = None;
        let save = i;
        if let Some(n) = read_number(&c, &mut i) {
            if c.get(i) == Some(&':') {
                index = Some(n);
                i += 1;
            } else {
                i = save;
            }
        }
        let mut left = false;
        if c.get(i) == Some(&'-') {
            left = true;
            i += 1;
        }
        let mut zero = false;
        let mut width = 0usize;
        if c.get(i) == Some(&'*') {
            i += 1;
            let w = args.get(next).and_then(as_int).ok_or("Argument out of range")?;
            next += 1;
            left |= w < 0;
            width = w.unsigned_abs() as usize;
        } else {
            zero = c.get(i) == Some(&'0');
            width = read_number(&c, &mut i).unwrap_or(width);
        }
        let mut prec = None;
        if c.get(i) == Some(&'.') {
            i += 1;
            if c.get(i) == Some(&'*') {
                i += 1;
                let p = args.get(next).and_then(as_int).ok_or("Argument out of range")?;
                next += 1;
                prec = Some(p.max(0) as usize);
            } else {
                prec = Some(read_number(&c, &mut i).unwrap_or(0));
            }
        }
        let t = c.get(i).ok_or_else(invalid)?.to_ascii_lowercase();
        i += 1;
        let at = index.unwrap_or(next);
        next = at + 1;
        let arg = args.get(at).ok_or("Argument out of range")?;
        let prec = prec.map(|p| p.min(40));
        let piece = match t {
            'd' | 'u' | 'x' => {
                let n = as_int(arg).ok_or_else(invalid)?;
                let (neg, mut digits) = match t {
                    'd' => (n < 0, n.unsigned_abs().to_string()),
                    'u' => (false, unsigned(n).to_string()),
                    _ => (false, format!("{:X}", unsigned(n))),
                };
                if let Some(p) = prec {
                    if digits.len() < p {
                        digits = format!("{}{digits}", "0".repeat(p - digits.len()));
                    }
                }
                assemble(if neg { "-" } else { "" }, &digits, width, left, zero)
            }
            's' => {
                let mut s = as_text(arg).ok_or_else(invalid)?;
                if let Some(p) = prec {
                    s = s.chars().take(p).collect();
                }
                assemble("", &s, width, left, false)
            }
            'f' | 'e' | 'g' | 'n' | 'm' => {
                let x = as_float(arg).ok_or_else(invalid)?;
                if let Some(text) = non_finite(x) {
                    assemble("", &text, width, left, false)
                } else {
                    let (body, neg) = match t {
                        'f' => plain_fixed(x, prec.unwrap_or(2), f),
                        'e' => scientific(x, prec.unwrap_or(15), f),
                        'g' => {
                            let g = general_text(x.abs(), prec.unwrap_or(15), f.decimal);
                            (g, x < 0.0 && x != 0.0)
                        }
                        'n' => grouped_fixed(x, prec.unwrap_or(2), f),
                        _ => {
                            let (b, n) = grouped_fixed(x, prec.unwrap_or(2), f);
                            (format!("{}{b}", f.currency), n)
                        }
                    };
                    assemble(if neg { "-" } else { "" }, &body, width, left, zero)
                }
            }
            _ => return Err(invalid()),
        };
        out.push_str(&piece);
    }
    Ok(out)
}

fn plain_fixed(x: f64, prec: usize, f: &Locale) -> (String, bool) {
    let s = digits_of::fixed(x.abs(), prec, Mode::HalfUp);
    let body = if f.decimal == '.' { s.clone() } else { s.replace('.', &f.decimal.to_string()) };
    (body, x < 0.0 && s.bytes().any(|b| matches!(b, b'1'..=b'9')))
}

/// Delphi's `FormatFloat`: a digit placeholder picture, laid out by the shared number text
/// code. An empty picture is the general format.
pub fn format_float(fmt: &str, x: f64, f: &Locale) -> String {
    if let Some(t) = non_finite(x) {
        return t;
    }
    if fmt.is_empty() {
        return general_text(x, 15, f.decimal);
    }
    let (decimal, group) = (f.decimal.to_string(), f.thousand.to_string());
    let symbols = Symbols {
        negative: "-",
        decimal: &decimal,
        group: &group,
        percent: "%",
        per_mille: "\u{2030}",
        currency: &f.currency,
        nan: "NAN",
        positive_infinity: "INF",
        negative_infinity: "-INF",
    };
    numtext::format_picture(x, fmt, &symbols)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integer_argument_preserves_the_float_range_without_rounding() {
        for x in [-0.0, 0.0, -1.0, 10.0, 9_007_199_254_740_992.0, -8.0e18] {
            assert_eq!(as_int(&Arg::Float(x)), Some(x as i64));
        }
        for x in [9.0e18, -9.0e18, 1.5, -0.5, f64::from_bits(1), f64::INFINITY, f64::NAN] {
            assert_eq!(as_int(&Arg::Float(x)), None);
        }
    }

    fn fmt(f: &str, args: &[Arg]) -> String {
        format_text(f, args, &Locale::default()).unwrap()
    }

    fn text(s: &str) -> Arg {
        Arg::Text(s.to_string())
    }

    #[test]
    fn integers() {
        assert_eq!(fmt("%d|%5d|%-5d|%05d|%.3d", &[Arg::Int(42), Arg::Int(42), Arg::Int(42), Arg::Int(-42), Arg::Int(7)]), "42|   42|42   |-0042|007");
        assert_eq!(fmt("%x %u", &[Arg::Int(255), Arg::Int(-1)]), "FF 4294967295");
        assert_eq!(fmt("%1:s %0:s %%", &[text("a"), text("b")]), "b a %");
    }

    #[test]
    fn indexes() {
        assert_eq!(fmt("%1:s%0:s", &[text("a"), text("b")]), "ba");
        assert_eq!(fmt("%*d", &[Arg::Int(4), Arg::Int(1)]), "   1");
    }

    #[test]
    fn floats() {
        assert_eq!(fmt("%.2f|%8.3f|%f", &[Arg::Float(2.71459), Arg::Float(-2.5), Arg::Float(1.0)]), "2.71|  -2.500|1.00");
        assert_eq!(fmt("%n", &[Arg::Float(1234567.891)]), "1,234,567.89");
        assert_eq!(fmt("%m", &[Arg::Float(-1234.5)]), "-$1,234.50");
        assert_eq!(fmt("%e", &[Arg::Float(12345.0)]), "1.23450000000000E+004");
        assert_eq!(fmt("%g", &[Arg::Float(1e20)]), "1E20");
    }

    #[test]
    fn errors() {
        assert!(format_text("%d", &[], &Locale::default()).is_err());
        assert!(format_text("%d", &[text("x")], &Locale::default()).is_err());
    }

    #[test]
    fn general() {
        assert_eq!(general_text(0.1, 15, '.'), "0.1");
        assert_eq!(general_text(1e-5, 15, '.'), "1E-5");
        assert_eq!(general_text(100.0, 15, '.'), "100");
    }

    #[test]
    fn float_patterns() {
        let f = Locale::default();
        assert_eq!(format_float("0.00", 2.71459, &f), "2.71");
        assert_eq!(format_float("#,##0.00", 1234567.891, &f), "1,234,567.89");
        assert_eq!(format_float("0.00;(0.00)", -2.5, &f), "(2.50)");
        assert_eq!(format_float("0.00E+00", 12345.0, &f), "1.23E+04");
    }
}
