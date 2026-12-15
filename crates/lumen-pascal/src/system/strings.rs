//! String functions. Positions are UTF-16 units counted from 1.

use lumen_bind::{EnumSet, Var};
use lumen_common::smuggle::{smuggle, smuggled, utf16_units};

use crate::ops::{self, R};
use crate::system::{custom, out_of_range, rd, wr};

#[lumen_bind::enumeration(name = "TReplaceFlag")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum ReplaceFlag {
    rfReplaceAll = 0,
    rfIgnoreCase = 1,
}

fn unit_of_byte(s: &str, b: usize) -> usize {
    ops::str_len(&s[..b])
}

/// The byte offset of the UTF-16 unit `u` (counted from 0), clamped to the end.
fn byte_of_unit(s: &str, u: usize) -> usize {
    if s.is_ascii() {
        return u.min(s.len());
    }
    let mut n = 0;
    for (i, c) in s.char_indices() {
        if n >= u {
            return i;
        }
        n += if smuggled(c).is_some() { 1 } else { c.len_utf16() };
    }
    s.len()
}

fn pos_from(sub: &str, s: &str, offset: usize) -> i32 {
    if sub.is_empty() {
        return 0;
    }
    let start = byte_of_unit(s, offset);
    match s[start..].find(sub) {
        Some(b) => unit_of_byte(s, start + b) as i32 + 1,
        None => 0,
    }
}

fn unit_at(s: &str, i: i32) -> R<u16> {
    if i >= 1 {
        let n = (i - 1) as usize;
        let u = if s.is_ascii() { s.as_bytes().get(n).map(|b| *b as u16) } else { utf16_units(s).get(n).copied() };
        if let Some(u) = u {
            return Ok(u);
        }
    }
    Err(out_of_range("Out of string range"))
}

fn char_of_unit(u: u16) -> char {
    char::from_u32(u as u32).unwrap_or_else(|| smuggle(u))
}

fn set_unit(s: &str, c: char, i: i32) -> R<String> {
    unit_at(s, i)?;
    let unit = smuggled(c).unwrap_or_else(|| c.encode_utf16(&mut [0; 2])[0]);
    let mut units = utf16_units(s);
    units[(i - 1) as usize] = unit;
    Ok(ops::chars_to_string(&units))
}

fn pad(s: &str, n: i32, fill: char, left: bool) -> String {
    let len = ops::str_len(s) as i32;
    if n <= len {
        return s.to_string();
    }
    let fill = fill.to_string().repeat((n - len) as usize);
    if left {
        fill + s
    } else {
        s.to_string() + &fill
    }
}

fn compare_units(a: &str, b: &str) -> i32 {
    let (mut x, mut y) = (utf16_units(a).into_iter(), utf16_units(b).into_iter());
    loop {
        match (x.next(), y.next()) {
            (None, None) => return 0,
            (Some(p), Some(q)) if p != q => return p as i32 - q as i32,
            (Some(_), Some(_)) => {}
            (Some(_), None) => return 1 + x.count() as i32,
            (None, Some(_)) => return -(1 + y.count() as i32),
        }
    }
}

fn fold(s: &str) -> String {
    s.to_uppercase()
}

fn is_blank(c: char) -> bool {
    c <= ' '
}

fn quoted(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

fn replace_text(s: &str, old: &str, new: &str, all: bool, ignore_case: bool) -> String {
    if old.is_empty() {
        return s.to_string();
    }
    let norm = |c: char| if ignore_case { c.to_lowercase().next().unwrap_or(c) } else { c };
    let hay: Vec<char> = s.chars().collect();
    let pat: Vec<char> = old.chars().map(norm).collect();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut done = false;
    while i < hay.len() {
        let hit = !done && i + pat.len() <= hay.len() && hay[i..i + pat.len()].iter().zip(&pat).all(|(a, b)| norm(*a) == *b);
        if hit {
            out.push_str(new);
            i += pat.len();
            done = !all;
        } else {
            out.push(hay[i]);
            i += 1;
        }
    }
    out
}

pub(crate) fn parse_bool(s: &str) -> Option<bool> {
    let t = s.trim();
    if t.eq_ignore_ascii_case("true") {
        return Some(true);
    }
    if t.eq_ignore_ascii_case("false") {
        return Some(false);
    }
    t.parse::<f64>().ok().filter(|x| x.is_finite()).map(|x| x != 0.0)
}

#[lumen_bind::module(name = "strutils")]
pub mod fns {
    use super::*;

    #[op(only(pascal), name = "!copystr")]
    pub fn copy_str(s: &str, from: i32, count: i32) -> String {
        ops::str_slice(s, from as i64, count as i64)
    }

    #[op(only(pascal))]
    pub fn pos(sub: &str, s: &str) -> i32 {
        pos_from(sub, s, 0)
    }

    #[op(only(pascal))]
    pub fn pos_ex(sub: &str, s: &str, offset: Option<i32>) -> i32 {
        pos_from(sub, s, (offset.unwrap_or(1).max(1) - 1) as usize)
    }

    #[op(only(pascal))]
    pub fn delete(s: &mut Var<String>, from: i32, count: i32) {
        let cur = rd(s);
        let len = ops::str_len(&cur) as i64;
        let (from, count) = (from as i64, count as i64);
        if from < 1 || from > len || count < 1 {
            return;
        }
        let end = (from - 1 + count).min(len);
        let a = byte_of_unit(&cur, (from - 1) as usize);
        let b = byte_of_unit(&cur, end as usize);
        wr(s, format!("{}{}", &cur[..a], &cur[b..]));
    }

    #[op(only(pascal))]
    pub fn insert(sub: &str, s: &mut Var<String>, pos: i32) {
        let cur = rd(s);
        let len = ops::str_len(&cur) as i64;
        let at = (pos as i64).clamp(1, len + 1);
        let b = byte_of_unit(&cur, (at - 1) as usize);
        wr(s, format!("{}{}{}", &cur[..b], sub, &cur[b..]));
    }

    #[op(only(pascal))]
    pub fn str_get(s: &mut Var<String>, i: i32) -> R<char> {
        unit_at(&rd(s), i).map(char_of_unit)
    }

    #[op(only(pascal), name = "StrGet2")]
    pub fn str_get2(s: &str, i: i32) -> R<char> {
        unit_at(s, i).map(char_of_unit)
    }

    #[op(only(pascal))]
    pub fn str_set(c: char, i: i32, s: &mut Var<String>) -> R<()> {
        let n = set_unit(&rd(s), c, i)?;
        wr(s, n);
        Ok(())
    }

    #[op(only(pascal), name = "WStrGet")]
    pub fn wstr_get(s: &mut Var<String>, i: i32) -> R<char> {
        unit_at(&rd(s), i).map(char_of_unit)
    }

    #[op(only(pascal), name = "WStrSet")]
    pub fn wstr_set(c: char, i: i32, s: &mut Var<String>) -> R<()> {
        let n = set_unit(&rd(s), c, i)?;
        wr(s, n);
        Ok(())
    }

    #[op(only(pascal))]
    pub fn ansi_upper_case(s: &str) -> String {
        s.to_uppercase()
    }

    #[op(only(pascal))]
    pub fn ansi_lower_case(s: &str) -> String {
        s.to_lowercase()
    }

    #[op(only(pascal))]
    pub fn upper_case(s: &str) -> String {
        s.to_uppercase()
    }

    #[op(only(pascal))]
    pub fn lower_case(s: &str) -> String {
        s.to_lowercase()
    }

    #[op(only(pascal))]
    pub fn trim(s: &str) -> String {
        s.trim_matches(is_blank).to_string()
    }

    #[op(only(pascal))]
    pub fn trim_left(s: &str) -> String {
        s.trim_start_matches(is_blank).to_string()
    }

    #[op(only(pascal))]
    pub fn trim_right(s: &str) -> String {
        s.trim_end_matches(is_blank).to_string()
    }

    #[op(only(pascal))]
    pub fn pad_l(s: &str, n: i32) -> String {
        pad(s, n, ' ', true)
    }

    #[op(only(pascal))]
    pub fn pad_r(s: &str, n: i32) -> String {
        pad(s, n, ' ', false)
    }

    #[op(only(pascal))]
    pub fn pad_z(s: &str, n: i32) -> String {
        pad(s, n, '0', true)
    }

    #[op(only(pascal))]
    pub fn replicate(c: char, n: i32) -> String {
        c.to_string().repeat(n.max(0) as usize)
    }

    #[op(only(pascal))]
    pub fn string_of_char(c: char, n: i32) -> String {
        c.to_string().repeat(n.max(0) as usize)
    }

    #[op(only(pascal))]
    pub fn string_replace(s: &str, old: &str, new: &str, flags: EnumSet<ReplaceFlag>) -> String {
        replace_text(s, old, new, flags.contains(ReplaceFlag::rfReplaceAll), flags.contains(ReplaceFlag::rfIgnoreCase))
    }

    #[op(only(pascal))]
    pub fn compare_str(a: &str, b: &str) -> i32 {
        compare_units(a, b)
    }

    #[op(only(pascal))]
    pub fn compare_text(a: &str, b: &str) -> i32 {
        compare_units(&fold(a), &fold(b))
    }

    #[op(only(pascal))]
    pub fn same_text(a: &str, b: &str) -> bool {
        fold(a) == fold(b)
    }

    #[op(only(pascal))]
    pub fn ansi_compare_str(a: &str, b: &str) -> i32 {
        compare_units(a, b)
    }

    #[op(only(pascal))]
    pub fn ansi_compare_text(a: &str, b: &str) -> i32 {
        compare_units(&fold(a), &fold(b))
    }

    #[op(only(pascal))]
    pub fn quoted_str(s: &str) -> String {
        quoted(s)
    }

    #[op(only(pascal))]
    pub fn last_delimiter(delims: &str, s: &str) -> i32 {
        s.char_indices().rev().find(|(_, c)| delims.contains(*c)).map_or(0, |(b, _)| unit_of_byte(s, b) as i32 + 1)
    }

    #[op(only(pascal))]
    pub fn reverse_string(s: &str) -> String {
        s.chars().rev().collect()
    }

    #[op(only(pascal))]
    pub fn dupe_string(s: &str, n: i32) -> String {
        s.repeat(n.max(0) as usize)
    }

    #[op(only(pascal))]
    pub fn ansi_contains_text(text: &str, sub: &str) -> bool {
        !sub.is_empty() && fold(text).contains(&fold(sub))
    }

    #[op(only(pascal))]
    pub fn contains_text(text: &str, sub: &str) -> bool {
        !sub.is_empty() && fold(text).contains(&fold(sub))
    }

    #[op(only(pascal))]
    pub fn ansi_starts_text(sub: &str, text: &str) -> bool {
        !sub.is_empty() && fold(text).starts_with(&fold(sub))
    }

    #[op(only(pascal))]
    pub fn starts_text(sub: &str, text: &str) -> bool {
        !sub.is_empty() && fold(text).starts_with(&fold(sub))
    }

    #[op(only(pascal))]
    pub fn ansi_ends_text(sub: &str, text: &str) -> bool {
        !sub.is_empty() && fold(text).ends_with(&fold(sub))
    }

    #[op(only(pascal))]
    pub fn ends_text(sub: &str, text: &str) -> bool {
        !sub.is_empty() && fold(text).ends_with(&fold(sub))
    }

    #[op(only(pascal))]
    pub fn left_str(s: &str, n: i32) -> String {
        ops::str_slice(s, 1, n as i64)
    }

    #[op(only(pascal))]
    pub fn right_str(s: &str, n: i32) -> String {
        let len = ops::str_len(s) as i64;
        let n = (n as i64).max(0);
        ops::str_slice(s, (len - n + 1).max(1), n)
    }

    #[op(only(pascal))]
    pub fn mid_str(s: &str, from: i32, count: i32) -> String {
        ops::str_slice(s, from as i64, count as i64)
    }

    #[op(only(pascal))]
    pub fn bool_to_str(b: bool, use_strs: Option<bool>) -> String {
        match (b, use_strs.unwrap_or(false)) {
            (true, true) => "True",
            (false, true) => "False",
            (true, false) => "-1",
            (false, false) => "0",
        }
        .into()
    }

    #[op(only(pascal))]
    pub fn str_to_bool(s: &str) -> R<bool> {
        parse_bool(s).ok_or_else(|| custom(format!("{} is not a valid boolean value", quoted(s))))
    }

    #[op(only(pascal))]
    pub fn str_to_bool_def(s: &str, default: bool) -> bool {
        parse_bool(s).unwrap_or(default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn positions() {
        assert_eq!(pos_from("lo", "hello", 0), 4);
        assert_eq!(pos_from("lo", "hello", 4), 0);
        assert_eq!(pos_from("b", "\u{1F600}ab", 0), 4);
        assert_eq!(byte_of_unit("a\u{1F600}b", 3), 5);
    }

    #[test]
    fn compare() {
        assert_eq!(compare_units("abc", "abd"), -1);
        assert_eq!(compare_units("abc", "ab"), 1);
        assert_eq!(compare_units("ab", "abcd"), -2);
    }

    #[test]
    fn replace() {
        assert_eq!(replace_text("aAa", "a", "x", true, true), "xxx");
        assert_eq!(replace_text("aAa", "a", "x", false, false), "xAa");
        assert_eq!(replace_text("aAa", "a", "x", true, false), "xAx");
    }

    #[test]
    fn bools() {
        assert_eq!(parse_bool(" TRUE "), Some(true));
        assert_eq!(parse_bool("0"), Some(false));
        assert_eq!(parse_bool("x"), None);
    }
}
