//! `String` (and `StringName` / `NodePath`) methods. Positions count Unicode code points, as
//! Godot's UTF-32 strings do.

use crate::obj::{PackedData, PackedObj};
use crate::ops::{self, err, R};
use crate::runtime::{GdCtx, Runtime};
use crate::value::Value;

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

fn sub(cs: &[char], from: usize, len: usize) -> String {
    cs.iter().skip(from).take(len).collect()
}

/// Code-point index of byte offset `b`.
fn cp_index(s: &str, b: usize) -> i64 {
    s[..b].chars().count() as i64
}

/// Byte offset of code-point index `i` (clamped to the end).
fn byte_at(s: &str, i: usize) -> usize {
    s.char_indices().nth(i).map_or(s.len(), |(b, _)| b)
}

fn packed_strings(items: Vec<String>) -> Value {
    ops::new_packed(PackedObj { data: PackedData::Str(items.into_iter().map(Into::into).collect()) })
}

/// `String.to_int()`: the leading integer, ignoring other characters as Godot does.
pub fn to_int(s: &str) -> i64 {
    let mut n: i64 = 0;
    let mut neg = false;
    let mut seen = false;
    for c in s.chars() {
        if c == '-' && !seen {
            neg = !neg;
        } else if let Some(d) = c.to_digit(10) {
            seen = true;
            n = n.saturating_mul(10).saturating_add(d as i64);
        } else if c == '.' && seen {
            break;
        }
    }
    if neg {
        -n
    } else {
        n
    }
}

/// `String.to_float()`.
pub fn to_float(s: &str) -> f64 {
    let t = s.trim();
    let end = t
        .char_indices()
        .take_while(|(i, c)| c.is_ascii_digit() || *c == '.' || ((*c == '-' || *c == '+') && *i == 0) || *c == 'e' || *c == 'E')
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());
    let mut num = &t[..end];
    while !num.is_empty() && num.parse::<f64>().is_err() {
        num = &num[..num.len() - 1];
    }
    match t {
        "inf" | "+inf" => f64::INFINITY,
        "-inf" => f64::NEG_INFINITY,
        "nan" => f64::NAN,
        _ => num.parse().unwrap_or(0.0),
    }
}

fn is_valid_int(s: &str) -> bool {
    let t = s.strip_prefix(['-', '+']).unwrap_or(s);
    !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())
}

fn is_valid_float(s: &str) -> bool {
    let t = s.strip_prefix(['-', '+']).unwrap_or(s);
    !t.is_empty() && t.chars().all(|c| c.is_ascii_digit() || c == '.' || c == 'e' || c == 'E' || c == '-' || c == '+') && t.parse::<f64>().is_ok()
}

fn split_words(s: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let cs: Vec<char> = s.chars().collect();
    for (i, &c) in cs.iter().enumerate() {
        if c == '_' || c == ' ' || c == '-' {
            if !cur.is_empty() {
                words.push(std::mem::take(&mut cur));
            }
            continue;
        }
        let boundary = i > 0
            && ((c.is_uppercase() && (cs[i - 1].is_lowercase() || cs[i - 1].is_ascii_digit()))
                || (c.is_uppercase() && i + 1 < cs.len() && cs[i + 1].is_lowercase() && cs[i - 1].is_uppercase())
                || (c.is_ascii_digit() && cs[i - 1].is_alphabetic())
                || (c.is_alphabetic() && cs[i - 1].is_ascii_digit()));
        if boundary && !cur.is_empty() {
            words.push(std::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        words.push(cur);
    }
    words
}

fn capitalize_word(w: &str) -> String {
    let mut cs = w.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
        None => String::new(),
    }
}

pub fn c_unescape(s: &str) -> String {
    let mut o = String::new();
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        if c != '\\' {
            o.push(c);
            continue;
        }
        match it.next() {
            Some('n') => o.push('\n'),
            Some('t') => o.push('\t'),
            Some('r') => o.push('\r'),
            Some('a') => o.push('\x07'),
            Some('b') => o.push('\x08'),
            Some('f') => o.push('\x0c'),
            Some('v') => o.push('\x0b'),
            Some('\\') => o.push('\\'),
            Some('"') => o.push('"'),
            Some('\'') => o.push('\''),
            Some(x) => {
                o.push('\\');
                o.push(x);
            }
            None => o.push('\\'),
        }
    }
    o
}

/// `var_to_str`: the Variant text format.
pub fn var_to_str(rt: &mut Runtime, v: &Value) -> String {
    match v {
        Value::Str(s) => format!("\"{}\"", ops::c_escape(s)),
        Value::StrName(s) => format!("&\"{}\"", ops::c_escape(s)),
        Value::NodePath(s) => format!("NodePath(\"{}\")", ops::c_escape(s)),
        Value::Nil => "null".into(),
        Value::Float(f) => {
            let s = ops::fmt_float(*f);
            if f.is_infinite() {
                return if *f > 0.0 { "inf".into() } else { "-inf".into() };
            }
            s
        }
        Value::Array(g) => {
            let items = ops::with_array(g, |a| a.items.clone());
            let parts: Vec<String> = items.iter().map(|x| var_to_str(rt, x)).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Dict(g) => {
            let es = ops::dict_entries(g);
            if es.is_empty() {
                return "{}".into();
            }
            let parts: Vec<String> = es.iter().map(|(k, x)| format!("{}: {}", var_to_str(rt, k), var_to_str(rt, x))).collect();
            format!("{{\n{}\n}}", parts.join(",\n"))
        }
        v => ops::stringify(rt, v),
    }
}

/// `str_to_var` for the simple forms.
pub fn str_to_var(s: &str) -> Value {
    let t = s.trim();
    if t == "null" {
        return Value::Nil;
    }
    if t == "true" || t == "false" {
        return Value::Bool(t == "true");
    }
    if let Ok(i) = t.parse::<i64>() {
        return Value::Int(i);
    }
    if let Ok(f) = t.parse::<f64>() {
        return Value::Float(f);
    }
    if t.len() >= 2 && t.starts_with('"') && t.ends_with('"') {
        return Value::string(c_unescape(&t[1..t.len() - 1]));
    }
    Value::Nil
}

fn find_from(s: &str, what: &str, from: i64) -> i64 {
    let n = s.chars().count() as i64;
    let from = if from < 0 { (from + n).max(0) } else { from };
    if from > n {
        return -1;
    }
    let b = byte_at(s, from as usize);
    match s[b..].find(what) {
        Some(i) => cp_index(s, b + i),
        None => -1,
    }
}

/// Godot's wildcard match (`*` and `?`).
fn wildcard(pat: &[char], s: &[char], case: bool) -> bool {
    match (pat.first(), s.first()) {
        (None, None) => true,
        (Some('*'), _) => wildcard(&pat[1..], s, case) || (!s.is_empty() && wildcard(pat, &s[1..], case)),
        (Some('?'), Some(_)) => wildcard(&pat[1..], &s[1..], case),
        (Some(p), Some(c)) => {
            let eq = if case { p == c } else { p.to_lowercase().eq(c.to_lowercase()) };
            eq && wildcard(&pat[1..], &s[1..], case)
        }
        _ => false,
    }
}

#[lumen_bind::module(name = "String")]
pub mod string_methods {
    use super::*;

    #[op]
    pub fn length(s: &str) -> i64 {
        s.chars().count() as i64
    }
    #[op]
    pub fn is_empty(s: &str) -> bool {
        s.is_empty()
    }
    #[op]
    pub fn begins_with(s: &str, text: &str) -> bool {
        s.starts_with(text)
    }
    #[op]
    pub fn ends_with(s: &str, text: &str) -> bool {
        s.ends_with(text)
    }
    #[op]
    pub fn contains(s: &str, what: &str) -> bool {
        s.contains(what)
    }
    #[op]
    pub fn containsn(s: &str, what: &str) -> bool {
        s.to_lowercase().contains(&what.to_lowercase())
    }
    #[op]
    pub fn find(s: &str, what: &str, #[default(0)] from: i64) -> i64 {
        find_from(s, what, from)
    }
    #[op]
    pub fn findn(s: &str, what: &str, #[default(0)] from: i64) -> i64 {
        find_from(&s.to_lowercase(), &what.to_lowercase(), from)
    }
    #[op]
    pub fn rfind(s: &str, what: &str, #[default(-1)] from: i64) -> i64 {
        let cs = chars(s);
        let w = chars(what);
        let n = cs.len() as i64;
        let start = if from < 0 { n - w.len() as i64 } else { from.min(n - w.len() as i64) };
        let mut i = start;
        while i >= 0 {
            if cs[i as usize..].starts_with(&w) {
                return i;
            }
            i -= 1;
        }
        -1
    }
    #[op]
    pub fn count(s: &str, what: &str, #[default(0)] from: i64, #[default(0)] to: i64) -> i64 {
        if what.is_empty() {
            return 0;
        }
        let cs = chars(s);
        let to = if to == 0 { cs.len() } else { (to.max(0) as usize).min(cs.len()) };
        let hay: String = cs[(from.max(0) as usize).min(to)..to].iter().collect();
        hay.matches(what).count() as i64
    }
    #[op]
    pub fn countn(s: &str, what: &str) -> i64 {
        if what.is_empty() {
            return 0;
        }
        s.to_lowercase().matches(&what.to_lowercase()).count() as i64
    }
    #[op]
    pub fn substr(s: &str, from: i64, #[default(-1)] len: i64) -> String {
        let cs = chars(s);
        let from = from.max(0) as usize;
        let len = if len < 0 { cs.len() } else { len as usize };
        sub(&cs, from, len)
    }
    #[op]
    pub fn left(s: &str, length: i64) -> String {
        let cs = chars(s);
        let n = if length < 0 { (cs.len() as i64 + length).max(0) } else { length } as usize;
        sub(&cs, 0, n)
    }
    #[op]
    pub fn right(s: &str, length: i64) -> String {
        let cs = chars(s);
        let n = if length < 0 { (cs.len() as i64 + length).max(0) } else { length.min(cs.len() as i64) } as usize;
        sub(&cs, cs.len() - n, n)
    }
    #[op]
    pub fn split(s: &str, #[default("")] delimiter: &str, #[default(true)] allow_empty: bool, #[default(0)] maxsplit: i64) -> Value {
        let parts: Vec<String> = if delimiter.is_empty() {
            s.chars().map(|c| c.to_string()).collect()
        } else if maxsplit > 0 {
            s.splitn(maxsplit as usize + 1, delimiter).map(str::to_string).collect()
        } else {
            s.split(delimiter).map(str::to_string).collect()
        };
        packed_strings(parts.into_iter().filter(|p| allow_empty || !p.is_empty()).collect())
    }
    #[op]
    pub fn rsplit(s: &str, #[default("")] delimiter: &str, #[default(true)] allow_empty: bool, #[default(0)] maxsplit: i64) -> Value {
        let mut parts: Vec<String> = if maxsplit > 0 {
            s.rsplitn(maxsplit as usize + 1, delimiter).map(str::to_string).collect()
        } else {
            s.rsplit(delimiter).map(str::to_string).collect()
        };
        parts.reverse();
        packed_strings(parts.into_iter().filter(|p| allow_empty || !p.is_empty()).collect())
    }
    #[op]
    pub fn split_floats(s: &str, delimiter: &str, #[default(true)] allow_empty: bool) -> Value {
        let items: Vec<f64> = s.split(delimiter).filter(|p| allow_empty || !p.is_empty()).map(to_float).collect();
        ops::new_packed(PackedObj { data: PackedData::Float64(items) })
    }
    #[op]
    pub fn join(rt: &mut GdCtx, s: &str, parts: &Value) -> R<String> {
        let items = match parts {
            Value::Packed(g) => ops::with_packed(g, |p| p.to_values()),
            Value::Array(g) => ops::with_array(g, |a| a.items.clone()),
            _ => return Err(err("Invalid type in function 'join' in base 'String'. Cannot convert argument 1 to PackedStringArray.")),
        };
        let strs: Vec<String> = items.iter().map(|v| ops::stringify(rt, v)).collect();
        Ok(strs.join(s))
    }
    #[op]
    pub fn strip_edges(s: &str, #[default(true)] left: bool, #[default(true)] right: bool) -> String {
        let ws = |c: char| (c as u32) <= 32;
        let mut t = s;
        if left {
            t = t.trim_start_matches(ws);
        }
        if right {
            t = t.trim_end_matches(ws);
        }
        t.to_string()
    }
    #[op]
    pub fn strip_escapes(s: &str) -> String {
        s.chars().filter(|c| (*c as u32) >= 32).collect()
    }
    #[op]
    pub fn lstrip(s: &str, chars: &str) -> String {
        s.trim_start_matches(|c| chars.contains(c)).to_string()
    }
    #[op]
    pub fn rstrip(s: &str, chars: &str) -> String {
        s.trim_end_matches(|c| chars.contains(c)).to_string()
    }
    #[op]
    pub fn to_upper(s: &str) -> String {
        s.to_uppercase()
    }
    #[op]
    pub fn to_lower(s: &str) -> String {
        s.to_lowercase()
    }
    #[op]
    pub fn capitalize(s: &str) -> String {
        split_words(s).iter().map(|w| capitalize_word(w)).collect::<Vec<_>>().join(" ")
    }
    #[op]
    pub fn to_snake_case(s: &str) -> String {
        split_words(s).iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("_")
    }
    #[op]
    pub fn to_camel_case(s: &str) -> String {
        let ws = split_words(s);
        ws.iter().enumerate().map(|(i, w)| if i == 0 { w.to_lowercase() } else { capitalize_word(w) }).collect()
    }
    #[op]
    pub fn to_pascal_case(s: &str) -> String {
        split_words(s).iter().map(|w| capitalize_word(w)).collect()
    }
    #[op]
    pub fn replace(s: &str, what: &str, forwhat: &str) -> String {
        if what.is_empty() {
            return s.to_string();
        }
        s.replace(what, forwhat)
    }
    #[op]
    pub fn replacen(s: &str, what: &str, forwhat: &str) -> String {
        if what.is_empty() {
            return s.to_string();
        }
        let re = regex_lite_ci(what);
        let lower = s.to_lowercase();
        let mut out = String::new();
        let mut last = 0;
        for (i, _) in lower.match_indices(&re) {
            out.push_str(&s[last..i]);
            out.push_str(forwhat);
            last = i + what.len();
        }
        out.push_str(&s[last..]);
        out
    }
    #[op]
    pub fn repeat(s: &str, count: i64) -> String {
        s.repeat(count.max(0) as usize)
    }
    #[op]
    pub fn reverse(s: &str) -> String {
        s.chars().rev().collect()
    }
    #[op]
    pub fn insert(s: &str, position: i64, what: &str) -> String {
        let b = byte_at(s, position.max(0) as usize);
        format!("{}{}{}", &s[..b], what, &s[b..])
    }
    #[op]
    pub fn erase(s: &str, position: i64, #[default(1)] chars: i64) -> String {
        let cs = super::chars(s);
        let p = (position.max(0) as usize).min(cs.len());
        let e = (p + chars.max(0) as usize).min(cs.len());
        cs[..p].iter().chain(cs[e..].iter()).collect()
    }
    #[op]
    pub fn to_int(s: &str) -> i64 {
        super::to_int(s)
    }
    #[op]
    pub fn to_float(s: &str) -> f64 {
        super::to_float(s)
    }
    #[op]
    pub fn is_valid_int(s: &str) -> bool {
        super::is_valid_int(s)
    }
    #[op]
    pub fn is_valid_float(s: &str) -> bool {
        super::is_valid_float(s)
    }
    #[op]
    pub fn is_valid_identifier(s: &str) -> bool {
        let mut cs = s.chars();
        matches!(cs.next(), Some(c) if c == '_' || c.is_alphabetic()) && cs.all(|c| c == '_' || c.is_alphanumeric())
    }
    #[op]
    pub fn is_valid_hex_number(s: &str, #[default(false)] with_prefix: bool) -> bool {
        let t = s.strip_prefix('-').unwrap_or(s);
        let t = if with_prefix {
            match t.strip_prefix("0x") {
                Some(x) => x,
                None => return false,
            }
        } else {
            t
        };
        !t.is_empty() && t.chars().all(|c| c.is_ascii_hexdigit())
    }
    #[op]
    pub fn hex_to_int(s: &str) -> i64 {
        let (neg, t) = match s.strip_prefix('-') {
            Some(x) => (true, x),
            None => (false, s),
        };
        let t = t.strip_prefix("0x").unwrap_or(t);
        let v = i64::from_str_radix(t, 16).unwrap_or(0);
        if neg {
            -v
        } else {
            v
        }
    }
    #[op]
    pub fn bin_to_int(s: &str) -> i64 {
        let (neg, t) = match s.strip_prefix('-') {
            Some(x) => (true, x),
            None => (false, s),
        };
        let t = t.strip_prefix("0b").unwrap_or(t);
        let v = i64::from_str_radix(t, 2).unwrap_or(0);
        if neg {
            -v
        } else {
            v
        }
    }
    #[op]
    pub fn trim_prefix(s: &str, prefix: &str) -> String {
        s.strip_prefix(prefix).unwrap_or(s).to_string()
    }
    #[op]
    pub fn trim_suffix(s: &str, suffix: &str) -> String {
        s.strip_suffix(suffix).unwrap_or(s).to_string()
    }
    #[op]
    pub fn pad_zeros(s: &str, digits: i64) -> String {
        let (sign, t) = match s.strip_prefix('-') {
            Some(x) => ("-", x),
            None => ("", s),
        };
        let int_len = t.find('.').unwrap_or(t.len());
        let pad = (digits.max(0) as usize).saturating_sub(int_len);
        format!("{sign}{}{t}", "0".repeat(pad))
    }
    #[op]
    pub fn pad_decimals(s: &str, digits: i64) -> String {
        let digits = digits.max(0) as usize;
        match s.find('.') {
            Some(i) => {
                let dec = &s[i + 1..];
                if dec.len() >= digits {
                    if digits == 0 {
                        s[..i].to_string()
                    } else {
                        s[..i + 1 + digits].to_string()
                    }
                } else {
                    format!("{s}{}", "0".repeat(digits - dec.len()))
                }
            }
            None => {
                if digits == 0 {
                    s.to_string()
                } else {
                    format!("{s}.{}", "0".repeat(digits))
                }
            }
        }
    }
    #[op]
    pub fn lpad(s: &str, min_length: i64, #[default(" ")] character: &str) -> String {
        let n = s.chars().count();
        let want = min_length.max(0) as usize;
        if n >= want {
            return s.to_string();
        }
        format!("{}{s}", character.repeat(want - n))
    }
    #[op]
    pub fn rpad(s: &str, min_length: i64, #[default(" ")] character: &str) -> String {
        let n = s.chars().count();
        let want = min_length.max(0) as usize;
        if n >= want {
            return s.to_string();
        }
        format!("{s}{}", character.repeat(want - n))
    }
    #[op]
    pub fn c_escape(s: &str) -> String {
        ops::c_escape(s)
    }
    #[op]
    pub fn c_unescape(s: &str) -> String {
        super::c_unescape(s)
    }
    #[op]
    pub fn json_escape(s: &str) -> String {
        ops::c_escape(s).replace("\\'", "'")
    }
    #[op]
    pub fn quote(s: &str, #[default("\"")] quotechar: &str) -> String {
        format!("{quotechar}{s}{quotechar}")
    }
    #[op]
    pub fn unquote(s: &str) -> String {
        if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
            s[1..s.len() - 1].to_string()
        } else {
            s.to_string()
        }
    }
    #[op]
    pub fn unicode_at(s: &str, at: i64) -> R<i64> {
        s.chars().nth(at.max(0) as usize).map(|c| c as i64).ok_or_else(|| err(format!("Index p_idx = {at} is out of bounds.")))
    }
    #[op]
    pub fn hash(s: &str) -> i64 {
        let mut h: u32 = 5381;
        for c in s.chars() {
            h = h.wrapping_mul(33).wrapping_add(c as u32);
        }
        h as i64
    }
    #[op]
    pub fn get_slice(s: &str, delimiter: &str, slice: i64) -> String {
        if delimiter.is_empty() {
            return s.to_string();
        }
        s.split(delimiter).nth(slice.max(0) as usize).unwrap_or("").to_string()
    }
    #[op]
    pub fn get_slice_count(s: &str, delimiter: &str) -> i64 {
        if delimiter.is_empty() {
            return 0;
        }
        s.split(delimiter).count() as i64
    }
    #[op]
    pub fn casecmp_to(s: &str, to: &str) -> i64 {
        match s.cmp(to) {
            std::cmp::Ordering::Less => -1,
            std::cmp::Ordering::Equal => 0,
            std::cmp::Ordering::Greater => 1,
        }
    }
    #[op]
    pub fn nocasecmp_to(s: &str, to: &str) -> i64 {
        casecmp_to(&s.to_lowercase(), &to.to_lowercase())
    }
    #[op]
    pub fn naturalnocasecmp_to(s: &str, to: &str) -> i64 {
        casecmp_to(&s.to_lowercase(), &to.to_lowercase())
    }
    #[op]
    pub fn is_subsequence_of(s: &str, text: &str) -> bool {
        let mut it = text.chars();
        s.chars().all(|c| it.any(|d| d == c))
    }
    #[op(name = "match")]
    pub fn match_(s: &str, expr: &str) -> bool {
        wildcard(&super::chars(expr), &super::chars(s), true)
    }
    #[op]
    pub fn matchn(s: &str, expr: &str) -> bool {
        wildcard(&super::chars(expr), &super::chars(s), false)
    }
    #[op]
    pub fn get_extension(s: &str) -> String {
        let f = s.rsplit('/').next().unwrap_or(s);
        match f.rfind('.') {
            Some(i) => f[i + 1..].to_string(),
            None => String::new(),
        }
    }
    #[op]
    pub fn get_basename(s: &str) -> String {
        let slash = s.rfind('/').map_or(0, |i| i + 1);
        match s[slash..].rfind('.') {
            Some(i) => s[..slash + i].to_string(),
            None => s.to_string(),
        }
    }
    #[op]
    pub fn get_file(s: &str) -> String {
        s.rsplit('/').next().unwrap_or(s).to_string()
    }
    #[op]
    pub fn get_base_dir(s: &str) -> String {
        match s.rfind('/') {
            Some(i) => {
                let d = &s[..i];
                if d.ends_with(':') || d.ends_with(":/") {
                    s[..=i].to_string()
                } else {
                    d.to_string()
                }
            }
            None => String::new(),
        }
    }
    #[op]
    pub fn path_join(s: &str, file: &str) -> String {
        if s.is_empty() {
            return file.to_string();
        }
        if s.ends_with('/') || file.starts_with('/') {
            format!("{s}{file}")
        } else {
            format!("{s}/{file}")
        }
    }
    #[op]
    pub fn is_absolute_path(s: &str) -> bool {
        s.starts_with('/') || s.contains("://") || s.chars().nth(1) == Some(':')
    }
    #[op]
    pub fn is_relative_path(s: &str) -> bool {
        !is_absolute_path(s)
    }
    #[op]
    pub fn indent(s: &str, prefix: &str) -> String {
        s.split('\n').map(|l| if l.is_empty() { l.to_string() } else { format!("{prefix}{l}") }).collect::<Vec<_>>().join("\n")
    }
    #[op]
    pub fn dedent(s: &str) -> String {
        lumen_common::dedent::dedent(s)
    }
    #[op]
    pub fn similarity(s: &str, text: &str) -> f64 {
        if s == text {
            return 1.0;
        }
        let bigrams = |x: &str| -> Vec<(char, char)> {
            let cs: Vec<char> = x.chars().collect();
            cs.windows(2).map(|w| (w[0], w[1])).collect()
        };
        let (a, b) = (bigrams(s), bigrams(text));
        if a.is_empty() || b.is_empty() {
            return 0.0;
        }
        let inter = a.iter().filter(|x| b.contains(x)).count();
        2.0 * inter as f64 / (a.len() + b.len()) as f64
    }
    #[op]
    pub fn format(rt: &mut GdCtx, s: &str, values: &Value, #[default("{_}")] placeholder: &str) -> String {
        let mut out = s.to_string();
        match values {
            Value::Dict(g) => {
                for (k, v) in ops::dict_entries(g) {
                    let key = ops::stringify(rt, &k);
                    let val = ops::stringify(rt, &v);
                    out = out.replace(&placeholder.replace('_', &key), &val);
                }
            }
            Value::Array(g) => {
                let items = ops::with_array(g, |a| a.items.clone());
                for (i, v) in items.iter().enumerate() {
                    let val = ops::stringify(rt, v);
                    out = out.replace(&placeholder.replace('_', &i.to_string()), &val);
                }
            }
            _ => {}
        }
        out
    }
    #[op]
    pub fn to_utf8_buffer(s: &str) -> Value {
        ops::new_packed(PackedObj { data: PackedData::Byte(s.as_bytes().to_vec()) })
    }
    #[op]
    pub fn to_ascii_buffer(s: &str) -> Value {
        ops::new_packed(PackedObj { data: PackedData::Byte(s.chars().map(|c| if c.is_ascii() { c as u8 } else { b'?' }).collect()) })
    }
}

fn regex_lite_ci(what: &str) -> String {
    what.to_lowercase()
}


/// `String` static functions (`String.num`, `String.chr`).
#[lumen_bind::module(name = "String.static")]
pub mod string_statics {
    use super::*;

    #[op]
    pub fn num(number: f64, #[default(-1)] decimals: i64) -> String {
        if decimals < 0 {
            let s = ops::fmt_float(number);
            return s.strip_suffix(".0").map(str::to_string).unwrap_or(s);
        }
        ops::fmt_decimals(number, decimals as usize)
    }
    #[op]
    pub fn num_int64(number: i64, #[default(10)] base: i64, #[default(false)] capitalize_hex: bool) -> String {
        let neg = number < 0;
        let mut n = number.unsigned_abs();
        let base = base.clamp(2, 36) as u64;
        let mut digits = Vec::new();
        loop {
            let d = (n % base) as u32;
            let c = std::char::from_digit(d, base as u32).unwrap_or('0');
            digits.push(if capitalize_hex { c.to_ascii_uppercase() } else { c });
            n /= base;
            if n == 0 {
                break;
            }
        }
        if neg {
            digits.push('-');
        }
        digits.iter().rev().collect()
    }
    #[op]
    pub fn num_uint64(number: i64, #[default(10)] base: i64, #[default(false)] capitalize_hex: bool) -> String {
        num_int64(number, base, capitalize_hex)
    }
    #[op]
    pub fn num_scientific(number: f64) -> String {
        format!("{number:e}")
    }
    #[op]
    pub fn chr(code: i64) -> String {
        char::from_u32(code as u32).map(|c| c.to_string()).unwrap_or_default()
    }
}
