//! `Format` and `FormatFloat`.

use lumen_common::float::format as digits_of;
use lumen_common::rounding::Mode;

use crate::ops::{self, R};
use crate::runtime::PasCtx;
use crate::system::{custom, Formats};
use crate::value::Value;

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

fn as_int(v: &Value) -> Option<i64> {
    match v {
        Value::Int(n) => Some(*n),
        Value::Bool(b) => Some(*b as i64),
        Value::Char(c) => Some(*c as i64),
        Value::Float(x) if x.fract() == 0.0 && x.abs() < 9.0e18 => Some(*x as i64),
        _ => None,
    }
}

fn as_float(v: &Value) -> Option<f64> {
    match v {
        Value::Float(x) => Some(*x),
        Value::Int(n) => Some(*n as f64),
        _ => None,
    }
}

fn as_text(v: &Value) -> Option<String> {
    match v {
        Value::Str(s) => Some(s.as_str().to_string()),
        Value::Char(c) => Some(ops::chars_to_string(&[*c])),
        Value::Nil => Some(String::new()),
        v => ops::variant_text(v).ok(),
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

fn grouped_fixed(x: f64, prec: usize, f: &Formats) -> (String, bool) {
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

fn scientific(x: f64, prec: usize, f: &Formats) -> (String, bool) {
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
pub fn format_text(fmt: &str, args: &[Value], f: &Formats) -> Result<String, String> {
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

fn plain_fixed(x: f64, prec: usize, f: &Formats) -> (String, bool) {
    let s = digits_of::fixed(x.abs(), prec, Mode::HalfUp);
    let body = if f.decimal == '.' { s.clone() } else { s.replace('.', &f.decimal.to_string()) };
    (body, x < 0.0 && s.bytes().any(|b| matches!(b, b'1'..=b'9')))
}

enum Piece {
    Lit(String),
    Zero,
    Hash,
    Point,
    Comma,
    Percent,
    Exp { plus: bool, digits: usize },
}

fn sections(fmt: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut quote = None;
    for ch in fmt.chars() {
        match (quote, ch) {
            (Some(q), c) if c == q => quote = None,
            (None, '\'' | '"') => quote = Some(ch),
            (None, ';') => {
                out.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = out.last_mut() {
            last.push(ch);
        }
    }
    out
}

fn pieces(section: &str) -> Vec<Piece> {
    let c: Vec<char> = section.chars().collect();
    let mut out: Vec<Piece> = Vec::new();
    let lit = |out: &mut Vec<Piece>, s: &str| match out.last_mut() {
        Some(Piece::Lit(l)) => l.push_str(s),
        _ => out.push(Piece::Lit(s.to_string())),
    };
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        i += 1;
        match ch {
            '0' => out.push(Piece::Zero),
            '#' => out.push(Piece::Hash),
            '.' => out.push(Piece::Point),
            ',' => out.push(Piece::Comma),
            '%' => out.push(Piece::Percent),
            'E' | 'e' if matches!(c.get(i), Some('+' | '-')) && c.get(i + 1) == Some(&'0') => {
                let plus = c[i] == '+';
                i += 1;
                let mut digits = 0;
                while c.get(i) == Some(&'0') {
                    digits += 1;
                    i += 1;
                }
                out.push(Piece::Exp { plus, digits });
            }
            '\'' | '"' => {
                let start = i;
                while i < c.len() && c[i] != ch {
                    i += 1;
                }
                let text: String = c[start..i].iter().collect();
                i = (i + 1).min(c.len());
                lit(&mut out, &text);
            }
            other => lit(&mut out, &other.to_string()),
        }
    }
    out
}

fn is_digit_piece(p: &Piece) -> bool {
    matches!(p, Piece::Zero | Piece::Hash | Piece::Point | Piece::Comma)
}

fn trim_fraction(mut frac: String, min: usize) -> String {
    while frac.len() > min && frac.ends_with('0') {
        frac.pop();
    }
    frac
}

/// The number of one section and whether it shows a non-zero digit.
fn render(section: &[Piece], v: f64, f: &Formats) -> (String, bool) {
    let v = if section.iter().any(|p| matches!(p, Piece::Percent)) { v * 100.0 } else { v };
    let lits = |ps: &[Piece]| -> String {
        ps.iter()
            .map(|p| match p {
                Piece::Lit(s) => s.as_str(),
                Piece::Percent => "%",
                _ => "",
            })
            .collect()
    };
    let Some(first) = section.iter().position(is_digit_piece) else {
        return (lits(section), false);
    };
    let exp_at = section.iter().position(|p| matches!(p, Piece::Exp { .. }));
    let limit = exp_at.unwrap_or(section.len());
    let last = section[..limit].iter().rposition(is_digit_piece).unwrap_or(first);
    let block = &section[first..=last];
    let point = block.iter().position(|p| matches!(p, Piece::Point));
    let (int_pat, frac_pat) = match point {
        Some(p) => (&block[..p], &block[p + 1..]),
        None => (block, &block[..0]),
    };
    let count = |ps: &[Piece], zero: bool| ps.iter().filter(|p| matches!(p, Piece::Zero) || (!zero && matches!(p, Piece::Hash))).count();
    let int_zero = count(int_pat, true);
    let int_slots = count(int_pat, false);
    let frac_min = count(frac_pat, true);
    let frac_max = count(frac_pat, false);
    let grouping = int_pat.iter().any(|p| matches!(p, Piece::Comma));

    let (mut int, frac, exp_text) = if let Some(Piece::Exp { plus, digits }) = exp_at.map(|i| &section[i]) {
        let intd = int_slots.max(1);
        let total = intd + frac_max;
        let (d, e) = if v == 0.0 { ("0".repeat(total), 0) } else { digits_of::significant(v, total, Mode::HalfUp) };
        let e = if v == 0.0 { 0 } else { e - (intd as i32 - 1) };
        let sign = if e < 0 {
            "-"
        } else if *plus {
            "+"
        } else {
            ""
        };
        let text = format!("E{sign}{:0width$}", e.abs(), width = *digits);
        (d[..intd].to_string(), trim_fraction(d[intd..].to_string(), frac_min), text)
    } else {
        let s = digits_of::fixed(v, frac_max, Mode::HalfUp);
        let (i, fr) = s.split_once('.').unwrap_or((&s, ""));
        let i = if i == "0" { String::new() } else { i.to_string() };
        (i, trim_fraction(fr.to_string(), frac_min), String::new())
    };
    if int.len() < int_zero {
        int = format!("{}{int}", "0".repeat(int_zero - int.len()));
    }
    if int.is_empty() && frac.is_empty() {
        int = "0".into();
    }
    if grouping {
        int = group(&int, f.thousand);
    }
    let nonzero = int.bytes().chain(frac.bytes()).any(|b| matches!(b, b'1'..=b'9'));
    let mut number = int;
    if !frac.is_empty() {
        number.push(f.decimal);
        number.push_str(&frac);
    }
    let rest_from = if exp_at.is_some() { limit + 1 } else { last + 1 };
    let text = format!("{}{number}{exp_text}{}", lits(&section[..first]), lits(&section[rest_from.min(section.len())..]));
    (text, nonzero)
}

/// Delphi's `FormatFloat`.
pub fn format_float(fmt: &str, x: f64, f: &Formats) -> String {
    if let Some(t) = non_finite(x) {
        return t;
    }
    let secs = sections(fmt);
    let filled = |n: usize| secs.get(n).is_some_and(|s| !s.is_empty());
    let (pick, neg_sign) = if x < 0.0 {
        if filled(1) {
            (1, false)
        } else {
            (0, true)
        }
    } else if x == 0.0 && filled(2) {
        (2, false)
    } else {
        (0, false)
    };
    if secs[pick].is_empty() {
        return general_text(x, 15, f.decimal);
    }
    let (text, nonzero) = render(&pieces(&secs[pick]), x.abs(), f);
    if neg_sign && nonzero {
        format!("-{text}")
    } else {
        text
    }
}

#[lumen_bind::module(name = "sysutils")]
pub mod fns {
    use super::*;

    #[op(only(pascal))]
    pub fn format(cx: &mut PasCtx, fmt: &str, args: Vec<Value>) -> R<String> {
        format_text(fmt, &args, &cx.formats).map_err(custom)
    }

    #[op(only(pascal))]
    pub fn format_float(cx: &mut PasCtx, fmt: &str, x: f64) -> String {
        super::format_float(fmt, x, &cx.formats)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fmt(f: &str, args: &[Value]) -> String {
        format_text(f, args, &Formats::default()).unwrap()
    }

    #[test]
    fn integers() {
        assert_eq!(fmt("%d|%5d|%-5d|%05d|%.3d", &[Value::Int(42), Value::Int(42), Value::Int(42), Value::Int(-42), Value::Int(7)]), "42|   42|42   |-0042|007");
        assert_eq!(fmt("%x %u", &[Value::Int(255), Value::Int(-1)]), "FF 4294967295");
        assert_eq!(fmt("%1:s %0:s %%", &[Value::str("a"), Value::str("b")]), "b a %");
    }

    #[test]
    fn indexes() {
        assert_eq!(fmt("%1:s%0:s", &[Value::str("a"), Value::str("b")]), "ba");
        assert_eq!(fmt("%*d", &[Value::Int(4), Value::Int(1)]), "   1");
    }

    #[test]
    fn floats() {
        assert_eq!(fmt("%.2f|%8.3f|%f", &[Value::Float(2.71459), Value::Float(-2.5), Value::Float(1.0)]), "2.71|  -2.500|1.00");
        assert_eq!(fmt("%n", &[Value::Float(1234567.891)]), "1,234,567.89");
        assert_eq!(fmt("%m", &[Value::Float(-1234.5)]), "-$1,234.50");
        assert_eq!(fmt("%e", &[Value::Float(12345.0)]), "1.23450000000000E+004");
        assert_eq!(fmt("%g", &[Value::Float(1e20)]), "1E20");
    }

    #[test]
    fn errors() {
        assert!(format_text("%d", &[], &Formats::default()).is_err());
        assert!(format_text("%d", &[Value::str("x")], &Formats::default()).is_err());
    }

    #[test]
    fn general() {
        assert_eq!(general_text(0.1, 15, '.'), "0.1");
        assert_eq!(general_text(123456.789, 15, '.'), "123456.789");
        assert_eq!(general_text(1e-5, 15, '.'), "1E-5");
        assert_eq!(general_text(100.0, 15, '.'), "100");
        assert_eq!(general_text(-0.0001, 15, '.'), "-0.0001");
    }

    #[test]
    fn float_patterns() {
        let f = Formats::default();
        assert_eq!(format_float("0.00", 2.71459, &f), "2.71");
        assert_eq!(format_float("#,##0.00", 1234567.891, &f), "1,234,567.89");
        assert_eq!(format_float("#.##", 0.5, &f), ".5");
        assert_eq!(format_float("#.##", 2.0, &f), "2");
        assert_eq!(format_float("000", 7.0, &f), "007");
        assert_eq!(format_float("0.0%", 0.256, &f), "25.6%");
        assert_eq!(format_float("0.00;(0.00)", -2.5, &f), "(2.50)");
        assert_eq!(format_float("0.00", -2.5, &f), "-2.50");
        assert_eq!(format_float("0.00", -0.001, &f), "0.00");
        assert_eq!(format_float("0.00E+00", 12345.0, &f), "1.23E+04");
        assert_eq!(format_float("'x'0", 5.0, &f), "x5");
    }
}
