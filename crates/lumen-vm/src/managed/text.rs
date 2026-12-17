//! Immutable, bounded strings. Constructors take ordinary UTF-8 for text
//! adapters, or opaque bytes for byte strings. The VM owns the spelling.
use super::*;
use crate::string::{index, StrCore};
use lumen_common::smuggle::{self, Spelling};

const MAX_STRING_BYTES: usize = 512;

#[derive(Clone)]
pub(super) struct Text {
    mode: u32,
    buffer: StrCore,
}

impl Text {
    fn units(&self) -> u32 {
        let n = match self.mode {
            BYTES => self.buffer.len(),
            UTF16 => index::unit_len::<index::Utf16>(self.text()),
            _ => index::unit_len::<index::CodePoints>(self.text()),
        };
        n as u32
    }

    fn text(&self) -> &str {
        debug_assert_ne!(self.mode, BYTES);
        // SAFETY: a text buffer comes only from validated input or the
        // concatenation of two valid buffers in the same spelling.
        unsafe { core::str::from_utf8_unchecked(self.buffer.as_bytes()) }
    }

    fn at(&self, pos: usize) -> u32 {
        match self.mode {
            BYTES => self.buffer.as_bytes()[pos] as u32,
            UTF16 => {
                let s = self.text();
                let (byte, mid) = index::locate_scan::<index::Utf16>(s, pos);
                u32::from(index::utf16_unit_at_pos(s, byte, mid))
            }
            _ => {
                let s = self.text();
                let (byte, _) = index::locate_scan::<index::CodePoints>(s, pos);
                smuggle::decode_at(s, byte).0
            }
        }
    }
}

impl Context {
    unsafe fn text(&self, handle: Handle) -> Result<Text, u32> {
        if !self.owns(handle) { return Err(INVALID); }
        match &(*handle).borrow().kind {
            Kind::Text(t) => Ok(t.clone()),
            _ => Err(self.fail(EXCEPTION, TYPE)),
        }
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
    if length as usize > MAX_STRING_BYTES { return ctx.fail(RESOURCE, ALLOCATION); }
    let input = if length == 0 { &[][..] } else { core::slice::from_raw_parts(bytes, length as usize) };
    ctx.construct(length, 0, out, |_| {
        let fail = || ctx.fail(RESOURCE, ALLOCATION);
        let buffer = if mode == BYTES {
            StrCore::try_from_bytes(input)
        } else {
            let input = core::str::from_utf8(input).map_err(|_| ctx.fail(EXCEPTION, ENCODING))?;
            let spelling = if mode == UTF16 { Spelling::Utf16 } else { Spelling::CodePoints };
            let encoded = spelling.try_text(input, MAX_STRING_BYTES).ok_or_else(fail)?;
            StrCore::try_from_bytes(encoded.as_bytes())
        }.ok_or_else(fail)?;
        Ok(Kind::Text(Text { mode, buffer }))
    })
}

/// # Safety
/// Borrow a live string and a separate writable u32.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_len(raw: *mut Context, handle: Handle, out: *mut u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() { return INVALID; }
    match ctx.text(handle) {
        Ok(t) => { out.write_unaligned(t.units()); OK }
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
    let Some(pos) = position(policy, index, t.units()) else { return ctx.fail(EXCEPTION, BOUNDS) };
    out.write_unaligned(t.at(pos as usize));
    OK
}

/// # Safety
/// Both handles are live borrows. No split surrogate pair can arise here
/// because this constructor accepts whole scalars only.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_string_concat(
    raw: *mut Context, a: Handle, b: Handle, out: *mut Handle,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let (a, b) = match ctx.pair(a, b) { Ok(pair) => pair, Err(status) => return status };
    let length = a.buffer.len() + b.buffer.len();
    if length > MAX_STRING_BYTES { return ctx.fail(RESOURCE, ALLOCATION); }
    ctx.construct(length as u32, 0, out, |_| {
        let buffer = StrCore::try_concat(a.buffer.as_bytes(), b.buffer.as_bytes())
            .ok_or_else(|| ctx.fail(RESOURCE, ALLOCATION))?;
        Ok(Kind::Text(Text { mode: a.mode, buffer }))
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
            let bad = [0xff; MAX_STRING_BYTES + 1];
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
