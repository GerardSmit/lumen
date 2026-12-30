//! Lone surrogates, and every other code point, carried inside Rust strings.
//!
//! A Rust `str` holds Unicode scalars only, but both languages' strings can hold lone surrogates.
//! They are *smuggled* as the plane-16 private-use scalars `U+10F800 + (unit - 0xD800)`, so any
//! string round-trips through a valid `str`. That frees the real characters U+10F800..U+10FFFF
//! of their own spelling, and each language gives them one that keeps its strings unique:
//!
//! - **UTF-16 strings** (JavaScript) are sequences of code units, so a real character there is
//!   the same string as its two surrogate units: it is stored as its smuggled surrogate *pair*,
//!   and adjacent smuggled high+low scalars always mean that character.
//! - **Code-point strings** (Python) are sequences of code points, where `chr(0x10FFFF)` and
//!   `'􏿿'` differ. Every real character of the reserved block U+10F000..U+10FFFF is
//!   stored as an *escape*: a head scalar `U+10F000 + (high - 0xDBFC)` followed by a tail scalar
//!   `U+10F400 + (low - 0xDC00)`, where high/low are the character's UTF-16 units. Heads and
//!   tails occur nowhere else, so the spelling is self-synchronizing: byte-level search, split
//!   and replace never match across an escape, and a smuggled lone surrogate never matches
//!   inside one.
//!
//! Everything that makes or reads the spelling lives here; strings never hold a reserved-block
//! scalar outside these forms.

use alloc::{borrow::Cow, string::String, vec::Vec};
use core::cmp::Ordering;

/// First smuggled scalar: encodes the lone surrogate U+D800.
pub const SMUGGLE_BASE: u32 = 0x10F800;

/// First code point a code-point string stores as an escape.
pub const RESERVED_BASE: u32 = 0x10F000;
const HEAD_BASE: u32 = 0x10F000;
const TAIL_BASE: u32 = 0x10F400;
/// The UTF-16 high unit of `RESERVED_BASE`.
const RESERVED_HIGH: u32 = 0xDBFC;

/// How a string type carries characters a Rust `str` cannot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spelling {
    /// Plain text: a lone surrogate becomes U+FFFD.
    Plain,
    /// JavaScript strings: UTF-16 strings, lone surrogates smuggled.
    Utf16,
    /// Python strings: code-point strings.
    CodePoints,
}

impl Spelling {
    /// Append code point `cp` (a scalar or a lone surrogate); whether it was a lone surrogate.
    #[inline]
    pub fn push(self, out: &mut String, cp: u32) -> bool {
        let lone = (0xD800..0xE000).contains(&cp);
        match self {
            Spelling::Plain => out.push(char::from_u32(cp).unwrap_or('\u{FFFD}')),
            Spelling::CodePoints => {
                push_code_point(out, cp);
            }
            Spelling::Utf16 => match char::from_u32(cp) {
                Some(c) => push_char_utf16(out, c),
                None => out.push(smuggle(cp as u16)),
            },
        }
        lone
    }

    /// Decoded text `s` (no lone surrogates) in this spelling.
    pub fn text(self, s: &str) -> Cow<'_, str> {
        self.try_text(s, usize::MAX).expect("text allocation failed")
    }

    /// As text(), with a limit on the internal spelling. Escaping a
    /// reserved scalar replaces its four bytes with two four-byte scalars.
    pub fn try_text(self, s: &str, limit: usize) -> Option<Cow<'_, str>> {
        if s.len() > limit { return None; }
        let base = match self {
            Spelling::Plain => return Some(Cow::Borrowed(s)),
            Spelling::Utf16 => SMUGGLE_BASE,
            Spelling::CodePoints => RESERVED_BASE,
        };
        if !may_contain(s) { return Some(Cow::Borrowed(s)); }
        let escapes = s.chars().filter(|&c| c as u32 >= base).count();
        if escapes == 0 { return Some(Cow::Borrowed(s)); }
        let bytes = s.len().checked_add(escapes.checked_mul(4)?)?;
        if bytes > limit { return None; }
        let mut out = String::new();
        out.try_reserve_exact(bytes).ok()?;
        for c in s.chars() { self.push(&mut out, c as u32); }
        Some(Cow::Owned(out))
    }
}

/// If `c` is a smuggled lone surrogate, the surrogate code unit it encodes.
#[inline]
pub fn smuggled(c: char) -> Option<u16> {
    let v = c as u32;
    if (SMUGGLE_BASE..SMUGGLE_BASE + 0x800).contains(&v) {
        Some((v - SMUGGLE_BASE + 0xD800) as u16)
    } else {
        None
    }
}

/// Smuggle a surrogate code unit (0xD800..=0xDFFF) into its private-use scalar.
#[inline]
pub fn smuggle(unit: u16) -> char {
    debug_assert!((0xD800..0xE000).contains(&(unit as u32)));
    char::from_u32(SMUGGLE_BASE + (unit as u32 - 0xD800)).unwrap()
}

/// The first byte of every smuggled or escape scalar in UTF-8, which `8F` follows.
pub const LEAD: u8 = 0xF4;

/// A string without the byte [`LEAD`] holds no smuggled or escape scalar.
#[inline]
pub fn may_contain(s: &str) -> bool {
    s.as_bytes().contains(&LEAD)
}

#[inline]
pub fn smuggled_high(c: char) -> Option<u16> {
    smuggled(c).filter(|u| (0xD800..0xDC00).contains(&(*u as u32)))
}

#[inline]
pub fn smuggled_low(c: char) -> Option<u16> {
    smuggled(c).filter(|u| (0xDC00..0xE000).contains(&(*u as u32)))
}

/// If `a` and `b` are a smuggled high+low pair, the real character they encode (UTF-16 strings).
pub fn paired_char(a: char, b: char) -> Option<char> {
    let hi = smuggled_high(a)?;
    let lo = smuggled_low(b)?;
    char::from_u32(0x10000 + ((hi as u32 - 0xD800) << 10) + (lo as u32 - 0xDC00))
}

/// Append character `c` to a UTF-16 string: a real character in U+10F800..U+10FFFF goes in as
/// its smuggled surrogate pair.
#[inline]
pub fn push_char_utf16(out: &mut String, c: char) {
    let v = c as u32;
    if v < SMUGGLE_BASE {
        out.push(c);
    } else {
        let v = v - 0x10000;
        out.push(smuggle(0xD800 + (v >> 10) as u16));
        out.push(smuggle(0xDC00 + (v & 0x3FF) as u16));
    }
}

/// The UTF-16 code units of `s` (smuggled scalars decode to their lone surrogates).
pub fn utf16_units(s: &str) -> Vec<u16> {
    if s.is_ascii() {
        return crate::scan::latin1_to_utf16(s.as_bytes());
    }
    try_utf16_units(s).expect("allocation failed")
}

/// As [`utf16_units`], with a fallible reservation before the first write.
pub fn try_utf16_units(s: &str) -> Option<Vec<u16>> {
    let mut out = Vec::new();
    out.try_reserve_exact(s.len()).ok()?;
    let mut at = 0;
    while at < s.len() {
        at += crate::scan::utf8_bmp_prefix(&s[at..], &mut out);
        if at == s.len() {
            break;
        }
        let c = s[at..].chars().next().unwrap();
        match smuggled(c) {
            Some(unit) => out.push(unit),
            None => {
                let mut buf = [0u16; 2];
                out.extend_from_slice(c.encode_utf16(&mut buf));
            }
        }
        at += c.len_utf8();
    }
    Some(out)
}

/// Code points and their boundaries in a UTF-16 subject containing surrogate pairs.
#[derive(Clone)]
pub struct Utf16Points {
    elems: Vec<u32>,
    units: Vec<u32>,
}

impl Utf16Points {
    /// No map is needed when every unit is one point. The outer None means
    /// the positions or the buffers did not fit.
    pub fn try_new(units: &[u16]) -> Option<Option<Self>> {
        let pairs = units.windows(2).filter(|p| (0xD800..0xDC00).contains(&p[0]) && (0xDC00..0xE000).contains(&p[1])).count();
        if pairs == 0 { return Some(None); }
        let count = units.len() - pairs;
        let len = u32::try_from(units.len()).ok()?;
        let (mut elems, mut starts) = (Vec::new(), Vec::new());
        elems.try_reserve_exact(count).ok()?;
        starts.try_reserve_exact(count + 1).ok()?;
        let mut at = 0;
        for c in char::decode_utf16(units.iter().copied()) {
            let (cp, width) = c.map_or_else(|e| (u32::from(e.unpaired_surrogate()), 1), |c| (c as u32, c.len_utf16() as u32));
            elems.push(cp);
            starts.push(at);
            at += width;
        }
        starts.push(len);
        Some(Some(Self { elems, units: starts }))
    }

    pub fn elements(&self) -> &[u32] { &self.elems }

    /// The first unit of this point, or the end of the subject.
    pub fn unit_of(&self, at: usize) -> usize { self.units[at.min(self.elems.len())] as usize }

    /// Both halves of a surrogate pair belong to the same point.
    pub fn element_of(&self, at: usize) -> usize { self.units.partition_point(|&u| u as usize <= at) - 1 }
}

/// Recombine smuggled surrogate pairs formed by adjacent literal/escaped UTF-16 halves.
pub fn canonicalize_utf16(s: &str) -> Option<String> {
    let mut prev_high=false;
    for c in s.chars() {
        if prev_high && smuggled_low(c).is_some() {return Some(utf16_from_units(&utf16_units(s)));}
        prev_high=smuggled_high(c).is_some();
    }
    None
}

/// A UTF-16 string as others get it: each lone surrogate becomes U+FFFD and a smuggled pair its real character.
pub fn well_formed(s: &str) -> Cow<'_, str> {
    if !may_contain(s) { return Cow::Borrowed(s); }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if let Some(real) = chars.peek().and_then(|&n| paired_char(c, n)) {
            out.push(real);
            chars.next();
        } else if smuggled(c).is_some() {
            out.push('\u{FFFD}');
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Compare UTF-16 strings by their code units without allocating.
pub fn cmp_utf16(a: &str, b: &str) -> Ordering {
    fn units(s: &str) -> impl Iterator<Item = u16> + '_ {
        s.chars().flat_map(|c| {
            if let Some(unit) = smuggled(c) {
                [Some(unit), None]
            } else {
                let mut encoded = [0; 2];
                let count = c.encode_utf16(&mut encoded).len();
                [Some(encoded[0]), (count == 2).then_some(encoded[1])]
            }
        }).flatten()
    }
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let at = crate::scan::common_prefix(x, y);
    let (Some(p), Some(q)) = (x.get(at), y.get(at)) else { return x.len().cmp(&y.len()) };
    // An ASCII character is less than every other one in bytes and in units.
    if p.is_ascii() || q.is_ascii() { return p.cmp(q); }
    // Both strings start a character here or are within one with the same lead byte.
    let mut lead = at;
    while !a.is_char_boundary(lead) { lead -= 1; }
    units(&a[lead..]).cmp(units(&b[lead..]))
}

/// The UTF-16 code-unit length of `s` without materializing the units.
pub fn utf16_unit_len(s: &str) -> usize {
    if s.is_ascii() {
        return s.len();
    }
    s.chars()
        .map(|c| {
            if smuggled(c).is_some() {
                1
            } else {
                c.len_utf16()
            }
        })
        .sum()
}

/// Rebuild a UTF-16 string from code units, smuggling lone surrogates into valid UTF-8.
pub fn utf16_from_units(units: &[u16]) -> String {
    if let Some(text) = crate::scan::utf16_to_ascii(units) {
        return text;
    }
    let mut out = String::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        i += crate::scan::utf16_bmp_prefix(&units[i..], &mut out);
        if i == units.len() {
            break;
        }
        let unit = units[i] as u32;
        if (0xD800..0xDC00).contains(&unit)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&(units[i + 1] as u32))
        {
            let code_point = 0x10000 + ((unit - 0xD800) << 10) + (units[i + 1] as u32 - 0xDC00);
            if code_point < SMUGGLE_BASE {
                out.push(char::from_u32(code_point).unwrap());
            } else {
                // A real character in the smuggle range is stored as its surrogate pair.
                out.push(smuggle(units[i]));
                out.push(smuggle(units[i + 1]));
            }
            i += 2;
            continue;
        }
        if (0xD800..0xE000).contains(&unit) {
            out.push(smuggle(units[i]));
        } else {
            out.push(char::from_u32(unit).unwrap());
        }
        i += 1;
    }
    out
}

/// Decoded text (no lone surrogates) as a UTF-16 string.
pub fn utf16_text(s: &str) -> Cow<'_, str> {
    Spelling::Utf16.text(s)
}

/// [`utf16_text`] on an owned string.
pub fn utf16_text_owned(s: String) -> String {
    match utf16_text(&s) {
        Cow::Borrowed(_) => s,
        Cow::Owned(o) => o,
    }
}

// ---- code-point strings ----

#[inline]
fn is_tail(v: u32) -> bool {
    (TAIL_BASE..TAIL_BASE + 0x400).contains(&v)
}

#[inline]
fn is_head(v: u32) -> bool {
    (HEAD_BASE..HEAD_BASE + 4).contains(&v)
}

/// Append code point `cp` (lone surrogates included) to a code-point string; `false` above
/// U+10FFFF.
#[inline]
pub fn push_code_point(out: &mut String, cp: u32) -> bool {
    if cp < 0xD800 || (0xE000..RESERVED_BASE).contains(&cp) {
        out.push(char::from_u32(cp).unwrap_or('\u{fffd}'));
    } else if cp < 0xE000 {
        out.push(smuggle(cp as u16));
    } else if cp <= 0x10FFFF {
        push_escape(out, cp);
    } else {
        return false;
    }
    true
}

#[cold]
fn push_escape(out: &mut String, cp: u32) {
    let v = cp - 0x10000;
    let head = HEAD_BASE + (0xD800 + (v >> 10) - RESERVED_HIGH);
    let tail = TAIL_BASE + (v & 0x3FF);
    out.push(char::from_u32(head).unwrap_or('\u{fffd}'));
    out.push(char::from_u32(tail).unwrap_or('\u{fffd}'));
}

/// The one-code-point string for `cp`; `None` above U+10FFFF.
pub fn code_point_str(cp: u32) -> Option<String> {
    let mut s = String::with_capacity(8);
    push_code_point(&mut s, cp).then_some(s)
}

/// A code-point string holding the characters of decoded text `s` (no lone surrogates): the
/// reserved-block characters are escaped.
pub fn escape_text(s: &str) -> Cow<'_, str> {
    Spelling::CodePoints.text(s)
}

/// [`escape_text`] on an owned string.
pub fn escape_text_owned(s: String) -> String {
    match escape_text(&s) {
        Cow::Borrowed(_) => s,
        Cow::Owned(o) => o,
    }
}

/// The inverse of [`escape_text`]: escapes become their characters (lone surrogates stay
/// smuggled, having no UTF-8 form).
pub fn unescape_text(s: &str) -> Cow<'_, str> {
    if !may_contain(s) || !s.chars().any(|c| is_head(c as u32)) {
        return Cow::Borrowed(s);
    }
    let mut out = String::with_capacity(s.len());
    let mut it = code_points(s);
    let mut at = 0;
    while let Some(cp) = it.next() {
        match char::from_u32(cp) {
            Some(c) if cp >= RESERVED_BASE => out.push(c),
            _ => out.push_str(&s[at..it.offset()]),
        }
        at = it.offset();
    }
    Cow::Owned(out)
}

/// The code point starting at byte `i` of a code-point string and its length in bytes.
#[inline]
pub fn decode_at(s: &str, i: usize) -> (u32, usize) {
    let c = s[i..].chars().next().map_or(0, |c| c as u32);
    if c < 0x80 {
        return (c, 1);
    }
    if c < SMUGGLE_BASE - 0x800 {
        return (c, char_len(c));
    }
    decode_slow(s, i, c)
}

#[inline]
fn char_len(c: u32) -> usize {
    if c < 0x800 {
        2
    } else if c < 0x10000 {
        3
    } else {
        4
    }
}

#[cold]
fn decode_slow(s: &str, i: usize, c: u32) -> (u32, usize) {
    if c >= SMUGGLE_BASE {
        return (c - SMUGGLE_BASE + 0xD800, 4);
    }
    if is_head(c) {
        if let Some(t) = s[i + 4..]
            .chars()
            .next()
            .map(|t| t as u32)
            .filter(|&t| is_tail(t))
        {
            let high = c - HEAD_BASE + RESERVED_HIGH;
            let low = t - TAIL_BASE + 0xDC00;
            return (0x10000 + ((high - 0xD800) << 10) + (low - 0xDC00), 8);
        }
    }
    (c, 4)
}

/// The code points of a code-point string.
pub fn code_points(s: &str) -> CodePoints<'_> {
    CodePoints { s, i: 0 }
}

/// Iterator over a code-point string's code points; [`CodePoints::offset`] is the byte position
/// of the next one.
#[derive(Clone)]
pub struct CodePoints<'a> {
    s: &'a str,
    i: usize,
}

impl CodePoints<'_> {
    pub fn offset(&self) -> usize {
        self.i
    }
}

impl Iterator for CodePoints<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        if self.i >= self.s.len() {
            return None;
        }
        let (cp, n) = decode_at(self.s, self.i);
        self.i += n;
        Some(cp)
    }
}

/// Code points in a code-point string.
pub fn count_code_points(s: &str) -> usize {
    let n = s.chars().count();
    if !may_contain(s) {
        return n;
    }
    n - s.chars().filter(|&c| is_tail(c as u32)).count()
}

/// Byte offset of code point `idx` (the length when `idx` is past the end).
pub fn code_point_offset(s: &str, idx: usize) -> usize {
    if !may_contain(s) {
        return s.char_indices().nth(idx).map_or(s.len(), |(i, _)| i);
    }
    let mut it = code_points(s);
    for _ in 0..idx {
        if it.next().is_none() {
            return s.len();
        }
    }
    it.offset()
}

/// Code-point order (CPython's string comparison). Byte order except where the first difference
/// falls in an `F4`-led character, which may be smuggled or escaped.
pub fn cmp_code_points(a: &str, b: &str) -> Ordering {
    let (ab, bb) = (a.as_bytes(), b.as_bytes());
    let Some(i) = ab.iter().zip(bb).position(|(x, y)| x != y) else {
        return ab.len().cmp(&bb.len());
    };
    // With a common prefix, the difference starts a character in both strings or falls inside
    // one character that both share the lead byte of.
    let mut lead = i;
    while lead > 0 && ab[lead] & 0xC0 == 0x80 {
        lead -= 1;
    }
    if ab[lead] != LEAD && bb[lead] != LEAD {
        return ab[i].cmp(&bb[i]);
    }
    code_points(a).cmp(code_points(b))
}

/// The code point a single-scalar string element stands for (no escapes).
#[inline]
pub fn code_point(c: char) -> u32 {
    match smuggled(c) {
        Some(u) => u as u32,
        None => c as u32,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::ToString;

    #[test]
    fn bounded_spelling_checks_expansion_before_reserving() {
        for spelling in [Spelling::CodePoints, Spelling::Utf16] {
            let input = "a\0\u{10ffff}";
            assert!(spelling.try_text(input, 9).is_none());
            let stored = spelling.try_text(input, 10).unwrap();
            assert_eq!(stored.len(), 10);
            assert!(matches!(spelling.try_text("a\0", 2), Some(Cow::Borrowed(_))));
            assert!(spelling.try_text("abc", 2).is_none());
        }
        let below = "\u{10f000}";
        assert!(Spelling::Utf16.try_text(below, 4).is_some());
        assert!(Spelling::CodePoints.try_text(below, 4).is_none());
    }

    #[test]
    fn utf16_strings_are_in_the_order_of_their_units() {
        let characters = ['\0', 'a', '\u{7f}', '\u{80}', '\u{e9}', '\u{d7ff}', '\u{e000}', '\u{ffff}', '\u{10000}', '\u{1f642}', '\u{1f643}'];
        let mut all: Vec<String> = characters.iter().map(|c| c.to_string()).collect();
        all.extend([0xD800, 0xD83D, 0xDBFF, 0xDC00, 0xDFFF].map(|unit| smuggle(unit).to_string()));
        all.push(utf16_text("\u{10ffff}").into_owned());
        all.push(String::new());
        for start in ["", "a long start \u{1f642}"] {
            for (x, y) in all.iter().flat_map(|x| all.iter().map(move |y| (x, y))) {
                for end in ["", "b", "\u{ffff}"] {
                    let (x, y) = ([start, x, end].concat(), [start, y, "b"].concat());
                    assert_eq!(cmp_utf16(&x, &y), utf16_units(&x).cmp(&utf16_units(&y)), "{x:?} {y:?}");
                }
            }
        }
    }

    fn cps(s: &str) -> Vec<u32> {
        code_points(s).collect()
    }

    #[test]
    fn every_code_point_is_distinct() {
        let mut seen = std::collections::HashSet::new();
        for cp in (0xD7F0..0xE010).chain(0x10EFF0..=0x10FFFF) {
            let s = code_point_str(cp).unwrap();
            assert_eq!(cps(&s), [cp]);
            assert_eq!(count_code_points(&s), 1);
            assert!(seen.insert(s));
        }
        let pair = format!(
            "{}{}",
            code_point_str(0xDBFF).unwrap(),
            code_point_str(0xDFFF).unwrap()
        );
        assert_ne!(pair, code_point_str(0x10FFFF).unwrap());
        assert_eq!(cps(&pair), [0xDBFF, 0xDFFF]);
    }

    #[test]
    fn order_and_offsets() {
        let s: String = [0x41, 0x10FFFF, 0xDC00, 0x10F000, 0x10EFFF]
            .iter()
            .map(|&c| code_point_str(c).unwrap())
            .collect();
        assert_eq!(count_code_points(&s), 5);
        assert_eq!(
            cps(&s[code_point_offset(&s, 2)..]),
            [0xDC00, 0x10F000, 0x10EFFF]
        );
        assert_eq!(code_point_offset(&s, 9), s.len());
        let order = [
            0x41, 0xD800, 0xE000, 0xFFFF, 0x10000, 0x10EFFF, 0x10F000, 0x10F7FF, 0x10F800, 0x10FFFF,
        ];
        for w in order.windows(2) {
            let (a, b) = (code_point_str(w[0]).unwrap(), code_point_str(w[1]).unwrap());
            assert_eq!(
                cmp_code_points(&a, &b),
                Ordering::Less,
                "{:x} < {:x}",
                w[0],
                w[1]
            );
            assert_eq!(cmp_code_points(&b, &a), Ordering::Greater);
        }
        assert_eq!(cmp_code_points("ab", "abc"), Ordering::Less);
        assert_eq!(
            escape_text("x\u{10FFFF}"),
            code_point_str(0x78).unwrap() + &code_point_str(0x10FFFF).unwrap()
        );
    }
}
