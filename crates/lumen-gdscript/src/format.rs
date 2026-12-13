//! `String % args` (Godot's `String::sprintf`). Number conversions use the shared printf core;
//! the spec grammar and the error texts are Godot's.

use lumen_common::printf::{format_float, Spec};

use crate::ops::{self, err, R};
use crate::runtime::Runtime;
use crate::value::Value;

/// `fmt % args`; errors carry Godot's text plus the operator suffix the VM adds.
pub fn format_op(rt: &mut Runtime, fmt: &str, args: &Value) -> R<Value> {
    let values = match args {
        Value::Array(g) => ops::with_array(g, |a| a.items.clone()),
        v => vec![v.clone()],
    };
    sprintf(rt, fmt, &values).map(Value::string).map_err(|e| err(format!("{e} in operator '%'.")))
}

fn pad(s: String, width: usize, left: bool, zeros: bool) -> String {
    let n = s.chars().count();
    if n >= width {
        return s;
    }
    let fill = width - n;
    if left {
        return format!("{s}{}", " ".repeat(fill));
    }
    if zeros {
        let (sign, rest) = match s.chars().next() {
            Some(c @ ('-' | '+')) => (c.to_string(), s[1..].to_string()),
            _ => (String::new(), s),
        };
        return format!("{sign}{}{rest}", "0".repeat(fill));
    }
    format!("{}{s}", " ".repeat(fill))
}

pub fn sprintf(rt: &mut Runtime, fmt: &str, values: &[Value]) -> Result<String, &'static str> {
    let mut out = String::new();
    let mut next = 0usize;
    let mut it = fmt.chars().peekable();
    let mut take = |next: &mut usize| -> Result<Value, &'static str> {
        let v = values.get(*next).cloned().ok_or("not enough arguments for format string")?;
        *next += 1;
        Ok(v)
    };
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let (mut left, mut plus, mut zeros) = (false, false, false);
        let mut width = 0usize;
        let mut prec: Option<usize> = None;
        loop {
            let Some(&d) = it.peek() else { return Err("incomplete format") };
            match d {
                '%' if width == 0 && prec.is_none() => {
                    it.next();
                    out.push('%');
                    break;
                }
                '-' => {
                    left = true;
                    it.next();
                }
                '+' => {
                    plus = true;
                    it.next();
                }
                '0' if width == 0 && prec.is_none() => {
                    zeros = true;
                    it.next();
                }
                '0'..='9' => {
                    it.next();
                    let n = d as usize - '0' as usize;
                    match &mut prec {
                        Some(p) => *p = *p * 10 + n,
                        None => width = width * 10 + n,
                    }
                }
                '.' => {
                    it.next();
                    if prec.is_some() {
                        return Err("too many decimal points in format");
                    }
                    prec = Some(0);
                }
                '*' => {
                    it.next();
                    let v = take(&mut next)?;
                    let n = match v {
                        Value::Int(i) => i,
                        Value::Float(f) => f as i64,
                        _ => return Err("* wants number"),
                    };
                    match &mut prec {
                        Some(p) => *p = n.max(0) as usize,
                        None => {
                            if n < 0 {
                                left = true;
                            }
                            width = n.unsigned_abs() as usize;
                        }
                    }
                }
                'd' | 'o' | 'x' | 'X' => {
                    it.next();
                    let v = take(&mut next)?;
                    let n = match v {
                        Value::Int(i) => i,
                        Value::Float(f) => f as i64,
                        Value::Bool(b) => b as i64,
                        _ => return Err("a number is required"),
                    };
                    let base = match d {
                        'd' => 10,
                        'o' => 8,
                        _ => 16,
                    };
                    let mut s = crate::builtins::string::string_statics::num_int64(n.wrapping_abs(), base, d == 'X');
                    if let Some(p) = prec {
                        if s.len() < p {
                            s = format!("{}{s}", "0".repeat(p - s.len()));
                        }
                    }
                    if n < 0 {
                        s.insert(0, '-');
                    } else if plus {
                        s.insert(0, '+');
                    }
                    out.push_str(&pad(s, width, left, zeros));
                    break;
                }
                'f' => {
                    it.next();
                    let v = take(&mut next)?;
                    let f = v.as_f64().ok_or("a number is required")?;
                    let spec = Spec { plus, precision: Some(prec.unwrap_or(6)), ..Spec::default() };
                    let s = if f.is_finite() {
                        String::from_utf8(format_float(&spec, f, b'f')).unwrap_or_default()
                    } else if f.is_nan() {
                        "nan".into()
                    } else if f > 0.0 {
                        if plus { "+inf".into() } else { "inf".into() }
                    } else {
                        "-inf".into()
                    };
                    out.push_str(&pad(s, width, left, zeros && f.is_finite()));
                    break;
                }
                's' => {
                    it.next();
                    let v = take(&mut next)?;
                    let s = ops::stringify(rt, &v);
                    out.push_str(&pad(s, width, left, false));
                    break;
                }
                'c' => {
                    it.next();
                    let v = take(&mut next)?;
                    let s = match &v {
                        Value::Int(i) => char::from_u32(*i as u32).map(String::from).unwrap_or_default(),
                        Value::Float(f) => char::from_u32(*f as u32).map(String::from).unwrap_or_default(),
                        Value::Str(s) | Value::StrName(s) if s.chars().count() == 1 => s.to_string(),
                        _ => return Err("%c requires number or single-character string"),
                    };
                    out.push_str(&pad(s, width, left, false));
                    break;
                }
                'v' => {
                    it.next();
                    let v = take(&mut next)?;
                    let comps = crate::bind::host_components(&v).ok_or("%v requires a vector type (Vector2/3/4/2i/3i/4i)")?;
                    let spec = Spec { plus, precision: Some(prec.unwrap_or(6)), ..Spec::default() };
                    let parts: Vec<String> = comps
                        .iter()
                        .map(|c| {
                            let s = match c {
                                Value::Int(i) => i.to_string(),
                                Value::Float(f) => String::from_utf8(format_float(&spec, *f, b'f')).unwrap_or_default(),
                                _ => String::new(),
                            };
                            pad(s, width, left, zeros)
                        })
                        .collect();
                    out.push_str(&format!("({})", parts.join(", ")));
                    break;
                }
                _ => return Err("unsupported format character"),
            }
        }
    }
    if next < values.len() {
        return Err("not all arguments converted during string formatting");
    }
    Ok(out)
}
