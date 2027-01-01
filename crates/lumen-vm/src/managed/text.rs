//! Immutable, bounded strings. Constructors take ordinary UTF-8 for text
//! adapters, or opaque bytes for byte strings. The VM owns the spelling.
//!
//! A text may hold lone surrogates in the UTF-16 spelling: they travel as the
//! private-use scalars of [`lumen_common::smuggle`], so slicing through a
//! surrogate pair and joining the halves again is lossless.
use super::*;
use crate::string::{index, StrCore};
use alloc::{borrow::Cow, vec::Vec};
use lumen_common::smuggle::{self, Spelling};

#[derive(Clone)]
pub(super) struct Text {
    pub(super) mode: u32,
    pub(super) buffer: StrCore,
    /// A symbol: equal to the text of its characters, but its own kind of value.
    pub(super) symbol: bool,
}

/// A smuggled high surrogate ends `a`.
fn ends_high(a: &[u8]) -> bool {
    a.len() >= 4 && a[a.len() - 4] == 0xF4 && a[a.len() - 3] == 0x8F && (0xA0..0xB0).contains(&a[a.len() - 2])
}

/// A smuggled low surrogate starts `b`.
fn starts_low(b: &[u8]) -> bool {
    b.len() >= 4 && b[0] == 0xF4 && b[1] == 0x8F && (0xB0..0xC0).contains(&b[2])
}

/// Whether `b` starts with the second half of a surrogate pair, which a text before it may complete.
pub(super) fn opens_low(mode: u32, b: &[u8]) -> bool { mode == UTF16 && starts_low(b) }

/// Whether joining `a` and `b` puts the halves of a surrogate pair side by side.
pub(super) fn seam(mode: u32, a: &[u8], b: &[u8]) -> bool {
    mode == UTF16 && ends_high(a) && starts_low(b)
}


/// Whether a smuggled low surrogate starts `buffer` and a smuggled high one ends it, read from a
/// concatenation node's layer bits when it is one so a rope is never flattened for it.
pub(super) fn edges(buffer: &StrCore) -> (bool, bool) {
    #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
    if buffer.is_cons() {
        let bits = buffer.cons_layer_bits();
        return (bits & 1 != 0, bits & 2 != 0);
    }
    let bytes = buffer.as_bytes();
    (starts_low(bytes), ends_high(bytes))
}
/// The buffer for valid `bytes` in this spelling, with a pair split by an earlier slice rejoined.
pub(super) fn buffer_of(mode: u32, bytes: &[u8]) -> Option<StrCore> {
    if mode == UTF16 && bytes.contains(&lumen_common::smuggle::LEAD) {
        if let Some(fixed) = core::str::from_utf8(bytes).ok().and_then(smuggle::canonicalize_utf16) {
            return StrCore::try_from_bytes(fixed.as_bytes());
        }
    }
    StrCore::try_from_bytes(bytes)
}

fn join_buffer(mode: u32, a: &[u8], b: &[u8]) -> Option<StrCore> {
    if !seam(mode, a, b) { return StrCore::try_concat(a, b); }
    let mut joined = Vec::new();
    joined.try_reserve(a.len() + b.len()).ok()?;
    joined.extend_from_slice(a);
    joined.extend_from_slice(b);
    buffer_of(mode, &joined)
}

/// The scalar for one half of the surrogate pair spelled by `c`.
fn half(c: char, low: bool) -> char {
    let mut units = [0u16; 2];
    c.encode_utf16(&mut units);
    smuggle::smuggle(units[usize::from(low)])
}

fn push_char(out: &mut Vec<u8>, c: char) {
    out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
}

impl Text {
    /// A text from valid bytes of this spelling.
    pub(super) fn new(mode: u32, bytes: &[u8]) -> Option<Text> {
        Some(Text { mode, buffer: buffer_of(mode, bytes)?, symbol: false })
    }

    pub(super) fn bytes(&self) -> &[u8] { self.buffer.as_bytes() }

    /// The bytes this text holds of its own: a lazy concatenation only holds its two operands.
    pub(super) fn cost(&self) -> usize {
        #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
        if self.buffer.is_cons() { return 64; }
        #[cfg(feature = "aot-dynamic-base")]
        if self.buffer.is_view() { return 32; }
        self.buffer.len()
    }

    /// The characters of a text spelled in UTF-8, or None for bytes.
    pub(super) fn str(&self) -> Option<&str> { (self.mode != BYTES).then(|| self.text()) }

    /// Whether every byte is one unit.
    pub(super) fn ascii(&self) -> bool {
        if self.buffer.ascii_hint() { return true; }
        let ascii = self.buffer.as_bytes().is_ascii();
        if ascii { self.buffer.mark_ascii(); }
        ascii
    }

    pub(super) fn units(&self) -> usize {
        if self.mode == BYTES || self.ascii() { return self.buffer.len(); }
        units_in(self.mode, self.buffer.as_bytes())
    }

    fn text(&self) -> &str {
        debug_assert_ne!(self.mode, BYTES);
        // SAFETY: a text buffer comes only from validated input or the
        // concatenation of two valid buffers in the same spelling.
        unsafe { core::str::from_utf8_unchecked(self.buffer.as_bytes()) }
    }

    /// The byte holding unit `unit` (at most the length), and whether the unit is the
    /// second half of a surrogate pair.
    pub(super) fn locate(&self, unit: usize) -> (usize, bool) {
        if self.mode == BYTES || self.ascii() { return (unit, false); }
        match self.mode {
            UTF16 => index::locate_scan::<index::Utf16>(self.text(), unit),
            _ => index::locate_scan::<index::CodePoints>(self.text(), unit),
        }
    }

    /// The unit offset of a character boundary.
    pub(super) fn unit_of_byte(&self, byte: usize) -> usize {
        if self.mode == BYTES || self.ascii() { return byte; }
        match self.mode {
            UTF16 => index::unit_of_byte_scan::<index::Utf16>(self.text(), byte),
            _ => index::unit_of_byte_scan::<index::CodePoints>(self.text(), byte),
        }
    }

    pub(super) fn at(&self, pos: usize) -> u32 {
        match self.mode {
            BYTES => self.buffer.as_bytes()[pos] as u32,
            UTF16 => {
                let s = self.text();
                let (byte, mid) = self.locate(pos);
                u32::from(index::utf16_unit_at_pos(s, byte, mid))
            }
            _ => {
                let s = self.text();
                let (byte, _) = self.locate(pos);
                smuggle::decode_at(s, byte).0
            }
        }
    }

    /// The units `from..to`, clamped. A cut through a surrogate pair keeps the half as a
    /// smuggled lone surrogate.
    pub(super) fn slice(&self, from: usize, to: usize) -> Cow<'_, [u8]> {
        let to = to.min(self.units());
        if from >= to { return Cow::Borrowed(&[]); }
        self.between(self.locate(from), self.locate(to))
    }

    /// Two ordered, distinct unit positions located in this text.
    pub(super) fn between(&self, (b0, m0): (usize, bool), (b1, m1): (usize, bool)) -> Cow<'_, [u8]> {
        let bytes = self.bytes();
        if !m0 && !m1 { return Cow::Borrowed(&bytes[b0..b1]); }
        let s = self.text();
        let mut out = Vec::new();
        let mut start = b0;
        if m0 {
            if let Some(c) = s[b0..].chars().next() {
                push_char(&mut out, half(c, true));
                start = b0 + c.len_utf8();
            }
        }
        if start < b1 { out.extend_from_slice(&bytes[start..b1]); }
        if m1 {
            if let Some(c) = s[b1..].chars().next() { push_char(&mut out, half(c, false)); }
        }
        Cow::Owned(out)
    }
}

impl Context {
    /// The longest text, in bytes.
    pub(super) fn text_budget(&self) -> usize { self.limits.1 }

    unsafe fn text(&self, handle: Handle) -> Result<Text, u32> {
        if !self.owns(handle) { return Err(INVALID); }
        let text = match &(*handle).borrow().kind {
            Kind::Text(t) => t.clone(),
            _ => return Err(self.fail(EXCEPTION, TYPE)),
        };
        #[cfg(any(feature = "hosted", feature = "aot-dynamic-base"))]
        self.try_storage(|| text.buffer.try_flatten().then_some(()))?;
        Ok(text)
    }

    unsafe fn pair(&self, a: Handle, b: Handle) -> Result<(Text, Text), u32> {
        let (a, b) = (self.text(a)?, self.text(b)?);
        if a.mode != b.mode { return Err(self.fail(EXCEPTION, TYPE)); }
        Ok((a, b))
    }
}

/// # Safety
/// The input is readable for length bytes during the call. Null is valid
/// for an empty range. The result is a new independent owner.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_new(
    raw: *mut Context, mode: u32, bytes: *const u8, length: u32, out: *mut Handle,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if mode > CODE_POINTS || (bytes.is_null() && length != 0) || out.is_null() { return INVALID; }
    let budget = ctx.text_budget();
    if length as usize > budget { return ctx.fail(RESOURCE, ALLOCATION); }
    let input = if length == 0 { &[][..] } else { core::slice::from_raw_parts(bytes, length as usize) };
    ctx.construct(length, 0, out, |_| {
        let buffer = if mode == BYTES {
            ctx.try_storage(|| StrCore::try_from_bytes(input))?
        } else {
            let input = core::str::from_utf8(input).map_err(|_| ctx.fail(EXCEPTION, ENCODING))?;
            let spelling = if mode == UTF16 { Spelling::Utf16 } else { Spelling::CodePoints };
            let encoded = ctx.try_storage(|| spelling.try_text(input, budget))?;
            ctx.try_storage(|| StrCore::try_from_bytes(encoded.as_bytes()))?
        };
        Ok(Kind::Text(Text { mode, buffer, symbol: false }))
    })
}

/// # Safety
/// Borrow a live string and a separate writable u32.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_len(raw: *mut Context, handle: Handle, out: *mut u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    match ctx.text(handle) {
        Ok(t) => { out.write_unaligned(t.units() as u32); OK }
        Err(status) => status,
    }
}

/// # Safety
/// The index is a signed i32 passed as bits. The caller chooses how to
/// handle an absent unit. This checked primitive reports a bounds failure.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_unit(
    raw: *mut Context, handle: Handle, policy: u32, index: u32, out: *mut u32,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || policy > ONE_BASED { return INVALID; }
    let t = match ctx.text(handle) { Ok(t) => t, Err(status) => return status };
    let Some(pos) = position(policy, index, t.units() as u32) else { return ctx.fail(EXCEPTION, BOUNDS) };
    out.write_unaligned(t.at(pos as usize));
    OK
}

/// # Safety
/// Both handles are live borrows. A smuggled surrogate pair split between
/// the operands is joined into its character.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_concat(
    raw: *mut Context, a: Handle, b: Handle, out: *mut Handle,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let (a, b) = match ctx.pair(a, b) { Ok(pair) => pair, Err(status) => return status };
    let length = a.buffer.len() + b.buffer.len();
    if length > ctx.text_budget() { return ctx.fail(RESOURCE, ALLOCATION); }
    ctx.construct(length as u32, 0, out, |_| {
        let buffer = ctx.try_storage(|| join_buffer(a.mode, a.buffer.as_bytes(), b.buffer.as_bytes()))?;
        Ok(Kind::Text(Text { mode: a.mode, buffer, symbol: false }))
    })
}

/// # Safety
/// The result is one for equal strings in the same spelling and zero for
/// unequal strings. A spelling mismatch requires an explicit conversion.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_equal(
    raw: *mut Context, a: Handle, b: Handle, out: *mut u32,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    let (a, b) = match ctx.pair(a, b) { Ok(pair) => pair, Err(status) => return status };
    out.write_unaligned(u32::from(a.buffer == b.buffer));
    OK
}

/// How many units of unit mode `mode` the valid text bytes `bytes` hold.
pub(crate) fn units_in(mode: u32, bytes: &[u8]) -> usize {
    if mode == BYTES || bytes.is_ascii() { return bytes.len(); }
    // SAFETY: the bytes of a text of any other mode are UTF-8.
    let s = unsafe { core::str::from_utf8_unchecked(bytes) };
    match mode {
        UTF16 => index::unit_len::<index::Utf16>(s),
        _ => index::unit_len::<index::CodePoints>(s),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn exact_units_with_zero_non_bmp_and_reserved_scalars() {
        unsafe {
            let ctx = lumen_v1_context_new(3, 1);
            let input = "a\0\u{1f642}\u{10ffff}".as_bytes();
            for (mode, expected) in [
                (UTF16, &[97u32, 0, 0xd83d, 0xde42, 0xdbff, 0xdfff][..]),
                (CODE_POINTS, &[97, 0, 0x1f642, 0x10ffff][..]),
                (BYTES, &[97, 0, 240, 159, 153, 130, 244, 143, 191, 191][..]),
            ] {
                let (mut h, mut e, mut together) = (ptr::null(), ptr::null(), ptr::null());
                assert_eq!(lumen_v1_string_new(ctx, mode, input.as_ptr(), input.len() as u32, &mut h), OK);
                assert_eq!(lumen_v1_string_new(ctx, mode, ptr::null(), 0, &mut e), OK);
                assert_eq!(lumen_v1_string_concat(ctx, e, h, &mut together), OK);
                assert_eq!(lumen_v1_poll(ctx), OK);
                let mut out = 3;
                assert_eq!(lumen_v1_string_equal(ctx, e, h, &mut out), OK);
                assert_eq!(out, 0);
                assert_eq!(lumen_v1_string_equal(ctx, h, together, &mut out), OK);
                assert_eq!(out, 1);
                assert_eq!(lumen_v1_string_len(ctx, e, &mut out), OK);
                assert_eq!(out, 0);
                assert_eq!(lumen_v1_string_len(ctx, together, &mut out), OK);
                assert_eq!(out as usize, expected.len());
                for (i, &unit) in expected.iter().enumerate() {
                    assert_eq!(lumen_v1_string_unit(ctx, h, ONE_BASED, i as u32 + 1, &mut out), OK);
                    assert_eq!(out, unit);
                }
                assert_eq!(lumen_v1_string_unit(ctx, h, FROM_END, u32::MAX, &mut out), OK);
                assert_eq!(out, *expected.last().unwrap());
                assert_eq!(lumen_v1_string_unit(ctx, e, ZERO_BASED, 0, &mut out), EXCEPTION);
                assert_eq!(out, *expected.last().unwrap());
                assert_eq!(lumen_v1_take_error(ctx), BOUNDS);
                for owner in [h, e, together] { lumen_v1_release(ctx, owner); }
            }
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }

    #[test]
    fn invalid_encoding_and_size_fail_before_publication() {
        unsafe {
            let ctx = lumen_v1_context_new(1, 1);
            let mut out = ptr::null();
            let bad = alloc::vec![0xffu8; (*ctx).text_budget() + 1];
            assert_eq!(lumen_v1_string_new(ctx, UTF16, bad.as_ptr(), 1, &mut out), EXCEPTION);
            assert_eq!(lumen_v1_take_error(ctx), ENCODING);
            assert_eq!(lumen_v1_string_new(ctx, BYTES, bad.as_ptr(), bad.len() as u32, &mut out), RESOURCE);
            assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
            assert!(out.is_null());
            assert_eq!((*ctx).heap.live_objects(), 0);
            assert_eq!(lumen_v1_string_new(ctx, BYTES, bad.as_ptr(), 1, &mut out), OK);
            lumen_v1_release(ctx, out);
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }
}

#[cfg(test)]
mod surrogate_tests {
    use super::*;

    #[test]
    fn slicing_through_a_pair_keeps_both_halves() {
        let mut text = alloc::string::String::from("a");
        text.push('\u{1f642}');
        let t = Text::new(UTF16, text.as_bytes()).unwrap();
        assert_eq!(t.units(), 3);
        let high = t.slice(1, 2).into_owned();
        let low = t.slice(2, 3).into_owned();
        assert!(ends_high(&high) && starts_low(&low));
        assert_eq!(t.slice(0, 2).len(), 5);
        let joined = join_buffer(UTF16, &high, &low).unwrap();
        assert_eq!(joined.as_bytes(), "\u{1f642}".as_bytes());
    }
}
