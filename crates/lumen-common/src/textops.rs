//! Character-position text operations: slicing by count, comparing, validating, padding and
//! naming conventions.
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::cmp::Ordering;

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

fn take(cs: &[char], from: usize, len: usize) -> String {
    cs.iter().skip(from).take(len).collect()
}

fn byte_at(s: &str, i: usize) -> usize {
    s.char_indices().nth(i).map_or(s.len(), |(b, _)| b)
}

/// The first `length` characters, or all but the last `-length` for a negative length.
pub fn left(s: &str, length: i64) -> String {
    let cs = chars(s);
    let n = if length < 0 { (cs.len() as i64 + length).max(0) } else { length } as usize;
    take(&cs, 0, n)
}

/// The last `length` characters, or all but the first `-length` for a negative length.
pub fn right(s: &str, length: i64) -> String {
    let cs = chars(s);
    let n = if length < 0 { (cs.len() as i64 + length).max(0) } else { length.min(cs.len() as i64) } as usize;
    take(&cs, cs.len() - n, n)
}

/// The code point at a character position.
pub fn code_point_at(s: &str, at: i64) -> Option<i64> {
    s.chars().nth(at.max(0) as usize).map(|c| c as i64)
}

fn order(o: Ordering) -> i64 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// -1, 0 or 1 by code point order.
pub fn compare(a: &str, b: &str) -> i64 {
    order(a.cmp(b))
}

/// As [`compare`] with both texts lowercased.
pub fn compare_ignoring_case(a: &str, b: &str) -> i64 {
    compare(&a.to_lowercase(), &b.to_lowercase())
}

fn unsigned_digits(s: &str) -> &str {
    s.strip_prefix(['-', '+']).unwrap_or(s)
}

/// An optional sign followed by decimal digits.
pub fn is_integer(s: &str) -> bool {
    let t = unsigned_digits(s);
    !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())
}

/// An optional sign and a decimal number with an optional fraction and exponent.
pub fn is_real(s: &str) -> bool {
    let t = unsigned_digits(s);
    !t.is_empty()
        && t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | 'e' | 'E' | '-' | '+'))
        && t.parse::<f64>().is_ok()
}

/// A letter or underscore followed by letters, digits and underscores.
pub fn is_identifier(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c == '_' || c.is_alphabetic()) && cs.all(|c| c == '_' || c.is_alphanumeric())
}

/// Hexadecimal digits after an optional minus and, when required, a `0x` prefix.
pub fn is_hex_number(s: &str, with_prefix: bool) -> bool {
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

fn radix_value(s: &str, prefix: &str, radix: u32) -> i64 {
    let (neg, t) = match s.strip_prefix('-') {
        Some(x) => (true, x),
        None => (false, s),
    };
    let t = t.strip_prefix(prefix).unwrap_or(t);
    let v = i64::from_str_radix(t, radix).unwrap_or(0);
    if neg { -v } else { v }
}

/// The value of hexadecimal text with an optional `0x`, or 0 when malformed.
pub fn hex_value(s: &str) -> i64 {
    radix_value(s, "0x", 16)
}

/// The value of binary text with an optional `0b`, or 0 when malformed.
pub fn binary_value(s: &str) -> i64 {
    radix_value(s, "0b", 2)
}

fn words(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let cs = chars(s);
    for (i, &c) in cs.iter().enumerate() {
        if c == '_' || c == ' ' || c == '-' {
            if !cur.is_empty() {
                out.push(core::mem::take(&mut cur));
            }
            continue;
        }
        let boundary = i > 0
            && ((c.is_uppercase() && (cs[i - 1].is_lowercase() || cs[i - 1].is_ascii_digit()))
                || (c.is_uppercase() && i + 1 < cs.len() && cs[i + 1].is_lowercase() && cs[i - 1].is_uppercase())
                || (c.is_ascii_digit() && cs[i - 1].is_alphabetic())
                || (c.is_alphabetic() && cs[i - 1].is_ascii_digit()));
        if boundary && !cur.is_empty() {
            out.push(core::mem::take(&mut cur));
        }
        cur.push(c);
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

fn capitalized(w: &str) -> String {
    let mut cs = w.chars();
    match cs.next() {
        Some(f) => f.to_uppercase().collect::<String>() + &cs.as_str().to_lowercase(),
        None => String::new(),
    }
}

/// Words split at case changes, digits and separators, each capitalized, joined by spaces.
pub fn capitalize(s: &str) -> String {
    words(s).iter().map(|w| capitalized(w)).collect::<Vec<_>>().join(" ")
}

/// `snake_case`.
pub fn snake_case(s: &str) -> String {
    words(s).iter().map(|w| w.to_lowercase()).collect::<Vec<_>>().join("_")
}

/// `camelCase`.
pub fn camel_case(s: &str) -> String {
    words(s).iter().enumerate().map(|(i, w)| if i == 0 { w.to_lowercase() } else { capitalized(w) }).collect()
}

/// `PascalCase`.
pub fn pascal_case(s: &str) -> String {
    words(s).iter().map(|w| capitalized(w)).collect()
}

/// The integer part of a number text left-padded with zeros to `digits` characters.
pub fn pad_zeros(s: &str, digits: i64) -> String {
    let (sign, t) = match s.strip_prefix('-') {
        Some(x) => ("-", x),
        None => ("", s),
    };
    let int_len = t.find('.').unwrap_or(t.len());
    let pad = (digits.max(0) as usize).saturating_sub(int_len);
    alloc::format!("{sign}{}{t}", "0".repeat(pad))
}

/// The fraction of a number text cut or padded with zeros to `digits` characters.
pub fn pad_decimals(s: &str, digits: i64) -> String {
    let digits = digits.max(0) as usize;
    match s.find('.') {
        Some(i) => {
            let dec = &s[i + 1..];
            if dec.len() >= digits {
                if digits == 0 { s[..i].to_string() } else { s[..i + 1 + digits].to_string() }
            } else {
                alloc::format!("{s}{}", "0".repeat(digits - dec.len()))
            }
        }
        None if digits == 0 => s.to_string(),
        None => alloc::format!("{s}.{}", "0".repeat(digits)),
    }
}

/// `s` with `fill` repeated in front until it is `min_length` characters long.
pub fn pad_start(s: &str, min_length: i64, fill: &str) -> String {
    let want = min_length.max(0) as usize;
    let n = s.chars().count();
    if n >= want { s.to_string() } else { alloc::format!("{}{s}", fill.repeat(want - n)) }
}

/// `s` with `fill` repeated after it until it is `min_length` characters long.
pub fn pad_end(s: &str, min_length: i64, fill: &str) -> String {
    let want = min_length.max(0) as usize;
    let n = s.chars().count();
    if n >= want { s.to_string() } else { alloc::format!("{s}{}", fill.repeat(want - n)) }
}

/// `s` without `count` characters from `position`.
pub fn erase(s: &str, position: i64, count: i64) -> String {
    let cs = chars(s);
    let p = (position.max(0) as usize).min(cs.len());
    let e = p.saturating_add(count.max(0) as usize).min(cs.len());
    cs[..p].iter().chain(cs[e..].iter()).collect()
}

/// `s` with `what` inserted before a character position.
pub fn insert(s: &str, position: i64, what: &str) -> String {
    let b = byte_at(s, position.max(0) as usize);
    alloc::format!("{}{}{}", &s[..b], what, &s[b..])
}

/// The piece at `index` of `s` split by a delimiter, or empty text.
pub fn slice_at(s: &str, delimiter: &str, index: i64) -> String {
    if delimiter.is_empty() {
        return s.to_string();
    }
    s.split(delimiter).nth(index.max(0) as usize).unwrap_or("").to_string()
}

/// The number of pieces of `s` split by a delimiter.
pub fn slice_count(s: &str, delimiter: &str) -> i64 {
    if delimiter.is_empty() { 0 } else { s.split(delimiter).count() as i64 }
}

/// `s` between two copies of a quote text.
pub fn quote(s: &str, quote: &str) -> String {
    alloc::format!("{quote}{s}{quote}")
}

/// `s` without a pair of matching surrounding quotes.
pub fn unquote(s: &str) -> String {
    if s.len() >= 2 && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\''))) {
        s[1..s.len() - 1].to_string()
    } else {
        s.to_string()
    }
}

/// `s` without control characters.
pub fn strip_controls(s: &str) -> String {
    s.chars().filter(|c| (*c as u32) >= 32).collect()
}

/// Whether the characters of `s` occur in `text` in order.
pub fn is_subsequence(s: &str, text: &str) -> bool {
    let mut it = text.chars();
    s.chars().all(|c| it.any(|d| d == c))
}

/// The multiplicative hash of the code points, seeded with 5381.
pub fn hash(s: &str) -> i64 {
    let mut h: u32 = 5381;
    for c in s.chars() {
        h = h.wrapping_mul(33).wrapping_add(c as u32);
    }
    i64::from(h)
}

/// The text of a code point, empty when it is no character.
pub fn from_code_point(code: i64) -> String {
    u32::try_from(code).ok().and_then(char::from_u32).map(|c| c.to_string()).unwrap_or_default()
}

fn wildcard_chars(pat: &[char], s: &[char], case: bool) -> bool {
    match (pat.first(), s.first()) {
        (None, None) => true,
        (Some('*'), _) => wildcard_chars(&pat[1..], s, case) || (!s.is_empty() && wildcard_chars(pat, &s[1..], case)),
        (Some('?'), Some(_)) => wildcard_chars(&pat[1..], &s[1..], case),
        (Some(p), Some(c)) => {
            let eq = if case { p == c } else { p.to_lowercase().eq(c.to_lowercase()) };
            eq && wildcard_chars(&pat[1..], &s[1..], case)
        }
        _ => false,
    }
}

/// Whether `s` matches a pattern with `*` and `?` wildcards.
pub fn wildcard_match(pattern: &str, s: &str, case_sensitive: bool) -> bool {
    wildcard_chars(&chars(pattern), &chars(s), case_sensitive)
}

/// The share of two-character pairs that two texts have in common, from 0 to 1.
pub fn similarity(s: &str, text: &str) -> f64 {
    if s == text {
        return 1.0;
    }
    let bigrams = |x: &str| -> Vec<(char, char)> {
        let cs = chars(x);
        cs.windows(2).map(|w| (w[0], w[1])).collect()
    };
    let (a, b) = (bigrams(s), bigrams(text));
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.iter().filter(|x| b.contains(x)).count();
    2.0 * inter as f64 / (a.len() + b.len()) as f64
}

/// The extension of the last path component, without the dot.
pub fn path_extension(s: &str) -> String {
    let f = s.rsplit('/').next().unwrap_or(s);
    match f.rfind('.') {
        Some(i) => f[i + 1..].to_string(),
        None => String::new(),
    }
}

/// The path without its extension.
pub fn path_stem(s: &str) -> String {
    let slash = s.rfind('/').map_or(0, |i| i + 1);
    match s[slash..].rfind('.') {
        Some(i) => s[..slash + i].to_string(),
        None => s.to_string(),
    }
}

/// The last path component.
pub fn path_file(s: &str) -> String {
    s.rsplit('/').next().unwrap_or(s).to_string()
}

/// The path without its last component.
pub fn path_directory(s: &str) -> String {
    match s.rfind('/') {
        Some(i) => {
            let d = &s[..i];
            if d.ends_with(':') || d.ends_with(":/") { s[..=i].to_string() } else { d.to_string() }
        }
        None => String::new(),
    }
}

/// Two path parts joined by one slash.
pub fn path_join(s: &str, file: &str) -> String {
    if s.is_empty() {
        file.to_string()
    } else if s.ends_with('/') || file.starts_with('/') {
        alloc::format!("{s}{file}")
    } else {
        alloc::format!("{s}/{file}")
    }
}

/// Whether the path starts at a root, a scheme or a drive.
pub fn is_absolute_path(s: &str) -> bool {
    s.starts_with('/') || s.contains("://") || s.chars().nth(1) == Some(':')
}

/// `s` with a prefix on every non-empty line.
pub fn indent(s: &str, prefix: &str) -> String {
    s.split('\n').map(|l| if l.is_empty() { l.to_string() } else { alloc::format!("{prefix}{l}") }).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_characters() {
        assert_eq!(left("héllo", 2), "hé");
        assert_eq!(right("héllo", -2), "llo");
        assert_eq!(erase("abcd", 1, 2), "ad");
        assert_eq!(snake_case("HelloWorld"), "hello_world");
    }
}
