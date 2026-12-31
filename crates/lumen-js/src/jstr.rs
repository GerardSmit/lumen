//! UTF-16 string semantics over Rust strings.
//!
//! JS strings are sequences of UTF-16 code units, including lone surrogates, which a Rust `str`
//! cannot hold. Lone surrogates are *smuggled* as the plane-16 private-use scalars
//! `U+10F800 + (unit - 0xD800)` (the same trick as Python's surrogateescape), so any unit
//! sequence round-trips through `Value::Str` while remaining a valid `str`. Everything that
//! speaks spec semantics — `length`, indexing, `charCodeAt`, JSON escapes, relational
//! comparison — goes through this module. A *real* character in the smuggle range
//! (U+10F800..U+10FFFF) is itself represented as its smuggled surrogate PAIR, so the encoding is
//! total: adjacent smuggled high+low is the canonical form of those two code points' character,
//! and a solitary smuggled scalar is always a lone surrogate.

pub use lumen_common::smuggle::{
    cmp_utf16 as cmp_units, paired_char, push_char_utf16, smuggle, smuggled, smuggled_high, smuggled_low, well_formed, SMUGGLE_BASE,
};
/// String concatenation with the smuggle join fix-up (shared with every UTF-8 string layer).
pub use lumen_vm::string::concat;

/// The UTF-16 code units of `s` (smuggled scalars decode to their lone surrogates).
pub fn units(s: &str) -> Vec<u16> {
    lumen_common::smuggle::utf16_units(s)
}

/// The UTF-16 length of `s` without materializing the units.
pub fn unit_len(s: &str) -> usize {
    lumen_common::smuggle::utf16_unit_len(s)
}

/// Rebuild a string from code units: valid surrogate pairs combine into their code point, lone
/// surrogates are smuggled.
pub fn from_units(units: &[u16]) -> String {
    lumen_common::smuggle::utf16_from_units(units)
}

/// The single-unit string for one code unit.
pub fn unit_str(unit: u16) -> String {
    from_units(&[unit])
}

thread_local! {
    /// Immutable one-code-unit ASCII strings are returned constantly by `charAt`, string
    /// indexing, and string iterators. Share their buffers instead of allocating the same 128
    /// values repeatedly.
    static ASCII_UNITS: [crate::lstr::LStr; 128] =
        std::array::from_fn(|unit| unit_str(unit as u16).into());
    static EMPTY: crate::lstr::LStr = "".into();
    static METHOD_NAMES: [crate::lstr::LStr; 2] = ["toString", "valueOf"].map(Into::into);
    static TYPE_NAMES: [crate::lstr::LStr; 8] =
        ["undefined", "object", "boolean", "number", "bigint", "string", "symbol", "function"].map(Into::into);
}

/// The text of the type `name` (see `Value::type_of`), which stays.
pub(crate) fn type_name(name: &str) -> crate::lstr::LStr {
    TYPE_NAMES.with(|all| all.iter().find(|text| text.as_str() == name).cloned()).unwrap_or_else(|| name.into())
}

/// The shared text of the name of a method that converts objects.
pub(crate) fn method_name(name: &str) -> Option<crate::lstr::LStr> {
    METHOD_NAMES.with(|all| all.iter().find(|text| text.as_str() == name).cloned())
}

/// The string of no units.
pub(crate) fn empty() -> crate::lstr::LStr {
    EMPTY.with(crate::lstr::LStr::clone)
}

/// The engine string for one UTF-16 code unit, interned for ASCII.
pub fn unit_lstr(unit: u16) -> crate::lstr::LStr {
    if unit < 128 {
        ASCII_UNITS.with(|units| units[unit as usize].clone())
    } else {
        unit_str(unit).into()
    }
}

/// Iterator over `s`'s UTF-16 code units.
pub struct UnitIter<'a> {
    chars: std::str::Chars<'a>,
    trail: Option<u16>,
}

impl<'a> UnitIter<'a> {
    pub fn new(s: &'a str) -> Self {
        UnitIter {
            chars: s.chars(),
            trail: None,
        }
    }
}

impl Iterator for UnitIter<'_> {
    type Item = u16;
    fn next(&mut self) -> Option<u16> {
        if let Some(t) = self.trail.take() {
            return Some(t);
        }
        let c = self.chars.next()?;
        if let Some(u) = smuggled(c) {
            return Some(u);
        }
        let mut buf = [0u16; 2];
        let enc = c.encode_utf16(&mut buf);
        if enc.len() == 2 {
            self.trail = Some(enc[1]);
        }
        Some(enc[0])
    }
}

/// Whether `s` contains a lone surrogate: a smuggled scalar NOT part of an adjacent
/// high+low pair (which canonically encodes a real smuggle-range character).
pub fn has_lone_surrogate(s: &str) -> bool {
    // Every smuggled character starts with this byte.
    const LEAD: u8 = 0xF4;
    const _: () = assert!(SMUGGLE_BASE >= 0x100000);
    if !s.as_bytes().contains(&LEAD) {
        return false;
    }
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if smuggled_high(c).is_some() {
            if chars.peek().copied().and_then(smuggled_low).is_some() {
                chars.next();
                continue;
            }
            return true;
        }
        if smuggled(c).is_some() {
            return true;
        }
    }
    false
}

/// Canonicalize any adjacent smuggled high+low surrogate pairs inside `s` (needed after building
/// a string from independently produced pieces, e.g. `join` or `repeat`).
pub fn canonicalize(s: &str) -> Option<String> {
    lumen_common::smuggle::canonicalize_utf16(s)
}

/// The code points of `s`, with lone surrogates as their surrogate values (paired smuggled
/// high+low decode to the real character they canonically encode — see module docs).
pub fn code_points(s: &str) -> Vec<u32> {
    if s.is_ascii() {
        return s.as_bytes().iter().map(|&b| b as u32).collect();
    }
    let units = units(s);
    let mut out = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        let u = units[i] as u32;
        if (0xD800..0xDC00).contains(&u)
            && i + 1 < units.len()
            && (0xDC00..0xE000).contains(&(units[i + 1] as u32))
        {
            out.push(0x10000 + ((u - 0xD800) << 10) + (units[i + 1] as u32 - 0xDC00));
            i += 2;
        } else {
            out.push(u);
            i += 1;
        }
    }
    out
}

/// Rebuild a string from code points (surrogate values become lone surrogates).
pub fn from_code_points(cps: &[u32]) -> String {
    let mut units: Vec<u16> = Vec::with_capacity(cps.len());
    for &cp in cps {
        if cp < 0x10000 {
            units.push(cp as u16);
        } else {
            let v = cp - 0x10000;
            units.push(0xD800 + (v >> 10) as u16);
            units.push(0xDC00 + (v & 0x3FF) as u16);
        }
    }
    from_units(&units)
}

#[cfg(test)]
mod tests {
    #[test]
    fn well_formed_undoes_smuggling() {
        // U+10FFFF and U+10F800 (stored as smuggled pairs), a lone low and a lone high surrogate.
        let s = super::from_units(&[0x78, 0xDBFF, 0xDFFF, 0xDBFE, 0xDC00, 0xDC00, 0xD800, 0x79]);
        assert_eq!(
            super::well_formed(&s),
            "x\u{10FFFF}\u{10F800}\u{FFFD}\u{FFFD}y"
        );
        assert!(matches!(
            super::well_formed("plain é"),
            std::borrow::Cow::Borrowed(_)
        ));
    }
}
