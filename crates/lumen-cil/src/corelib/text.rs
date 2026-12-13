//! UTF-8 / UTF-16 transcoding with .NET's `OperationStatus` contract (`Utf8.ToUtf16`,
//! `Utf8Utility.TranscodeToUtf16`, `Encoding.UTF8.GetString`): write as much as fits, report how far
//! the input and output got and why it stopped. Malformed UTF-8 is handled per maximal subpart (one
//! U+FFFD each), the same ranges `utf::step_utf8` reports for the other languages.

use lumen_common::utf::{step_utf8, Step};

/// `System.Buffers.OperationStatus`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Done,
    DestinationTooSmall,
    NeedMoreData,
    InvalidData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Transcoded {
    pub status: Status,
    pub read: usize,
    pub written: usize,
}

/// UTF-8 to UTF-16. With `replace`, malformed input becomes U+FFFD instead of stopping with
/// [`Status::InvalidData`] (`read` then stops before it). `is_final` false leaves a sequence cut off
/// at the end of `src` unread and reports [`Status::NeedMoreData`].
pub fn utf8_to_utf16(src: &[u8], dst: &mut [u16], replace: bool, is_final: bool) -> Transcoded {
    let (mut r, mut w) = (0, 0);
    let stop = |status, read, written| Transcoded { status, read, written };
    while r < src.len() {
        let (cp, n) = match step_utf8(src, r, is_final) {
            Step::Char(cp, n) => (cp, n),
            Step::Bad(m) if replace => (0xFFFD, m.end - m.start),
            Step::Bad(_) => return stop(Status::InvalidData, r, w),
            Step::Incomplete => return stop(Status::NeedMoreData, r, w),
        };
        let units = if cp >= 0x10000 { 2 } else { 1 };
        if dst.len() - w < units {
            return stop(Status::DestinationTooSmall, r, w);
        }
        if units == 2 {
            let v = cp - 0x10000;
            dst[w] = 0xD800 | (v >> 10) as u16;
            dst[w + 1] = 0xDC00 | (v & 0x3FF) as u16;
        } else {
            dst[w] = cp as u16;
        }
        w += units;
        r += n;
    }
    stop(Status::Done, r, w)
}

/// UTF-16 to UTF-8. A lone surrogate is [`Status::InvalidData`] or, with `replace`, U+FFFD. With
/// `is_final` false a high surrogate at the end of `src` is left unread ([`Status::NeedMoreData`]).
pub fn utf16_to_utf8(src: &[u16], dst: &mut [u8], replace: bool, is_final: bool) -> Transcoded {
    let (mut r, mut w) = (0, 0);
    let stop = |status, read, written| Transcoded { status, read, written };
    while r < src.len() {
        let u = src[r] as u32;
        let (cp, n) = match u {
            0xD800..=0xDBFF => match src.get(r + 1) {
                Some(&lo) if (0xDC00..=0xDFFF).contains(&lo) => (0x10000 + ((u - 0xD800) << 10) + (lo as u32 - 0xDC00), 2),
                None if !is_final => return stop(Status::NeedMoreData, r, w),
                _ if replace => (0xFFFD, 1),
                _ => return stop(Status::InvalidData, r, w),
            },
            0xDC00..=0xDFFF if replace => (0xFFFD, 1),
            0xDC00..=0xDFFF => return stop(Status::InvalidData, r, w),
            _ => (u, 1),
        };
        let c = char::from_u32(cp).unwrap_or('\u{FFFD}');
        if dst.len() - w < c.len_utf8() {
            return stop(Status::DestinationTooSmall, r, w);
        }
        w += c.encode_utf8(&mut dst[w..]).len();
        r += n;
    }
    stop(Status::Done, r, w)
}

/// `Utf8Utility.GetIndexOfFirstInvalidUtf8Sequence`: where `src` stops being well-formed UTF-8.
pub fn first_invalid_utf8(src: &[u8]) -> Option<usize> {
    std::str::from_utf8(src).err().map(|e| e.valid_up_to())
}

/// The UTF-16 length of well-formed UTF-8 `src`, or `None` if it is malformed.
pub fn utf16_len_of_utf8(src: &[u8]) -> Option<usize> {
    Some(std::str::from_utf8(src).ok()?.chars().map(char::len_utf16).sum())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn to16(src: &[u8], replace: bool, is_final: bool) -> (Vec<u16>, Transcoded) {
        let mut dst = vec![0u16; src.len() + 1];
        let t = utf8_to_utf16(src, &mut dst, replace, is_final);
        dst.truncate(t.written);
        (dst, t)
    }

    #[test]
    fn utf8_to_utf16_roundtrips_text() {
        let text = "a\u{e9}\u{20ac}\u{1F600}z";
        let (units, t) = to16(text.as_bytes(), false, true);
        assert_eq!(t.status, Status::Done);
        assert_eq!(units, text.encode_utf16().collect::<Vec<_>>());
        assert_eq!(utf16_len_of_utf8(text.as_bytes()), Some(units.len()));
        let mut back = vec![0u8; 16];
        let b = utf16_to_utf8(&units, &mut back, false, true);
        assert_eq!((b.status, &back[..b.written]), (Status::Done, text.as_bytes()));
    }

    #[test]
    fn malformed_utf8_replaces_per_maximal_subpart() {
        let (units, t) = to16(b"a\xE2\x82b\xFFc", true, true);
        assert_eq!(t.status, Status::Done);
        assert_eq!(String::from_utf16(&units).unwrap(), "a\u{FFFD}b\u{FFFD}c");
        let (_, t) = to16(b"ab\xC0", false, true);
        assert_eq!((t.status, t.read, t.written), (Status::InvalidData, 2, 2));
    }

    #[test]
    fn partial_input_and_small_output() {
        let (_, t) = to16(b"ab\xE2\x82", false, false);
        assert_eq!((t.status, t.read, t.written), (Status::NeedMoreData, 2, 2));
        let mut dst = [0u16; 1];
        let t = utf8_to_utf16("\u{1F600}".as_bytes(), &mut dst, false, true);
        assert_eq!((t.status, t.read, t.written), (Status::DestinationTooSmall, 0, 0));
        let mut dst = [0u8; 2];
        let t = utf16_to_utf8(&[0x61, 0x20ac], &mut dst, false, true);
        assert_eq!((t.status, t.read, t.written), (Status::DestinationTooSmall, 1, 1));
    }

    #[test]
    fn lone_surrogates() {
        let mut dst = [0u8; 8];
        let t = utf16_to_utf8(&[0x61, 0xD800, 0x62], &mut dst, false, true);
        assert_eq!((t.status, t.read, t.written), (Status::InvalidData, 1, 1));
        let t = utf16_to_utf8(&[0x61, 0xDC00], &mut dst, true, true);
        assert_eq!((t.status, &dst[..t.written]), (Status::Done, &b"a\xEF\xBF\xBD"[..]));
        let t = utf16_to_utf8(&[0x61, 0xD83D], &mut dst, false, false);
        assert_eq!((t.status, t.read, t.written), (Status::NeedMoreData, 1, 1));
    }

    #[test]
    fn first_invalid() {
        assert_eq!(first_invalid_utf8(b"abc"), None);
        assert_eq!(first_invalid_utf8(b"ab\xED\xA0\x80"), Some(2));
        assert_eq!(utf16_len_of_utf8(b"\xFF"), None);
    }
}
