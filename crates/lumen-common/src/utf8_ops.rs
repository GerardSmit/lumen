//! Operations on UTF-8 byte strings with one based, signed positions: encoding
//! of any value up to U+10FFFF (surrogates included), counting, decoding a
//! range, stepping by characters and iteration.
use crate::utf::{step_utf8, Step};
use alloc::vec::Vec;

pub const MAX_CODE_POINT: i64 = 0x10FFFF;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Utf8Error {
    /// The start position of a count is outside the string.
    InitialOutOfString,
    /// The end position of a count is outside the string.
    FinalOutOfString,
    /// A range of code points starts or ends outside the string.
    StartOutOfRange,
    EndOutOfRange,
    /// The position given to `offset` is outside the string.
    OffsetOutOfRange,
    /// A character step starts on a continuation byte.
    ContinuationStart,
    /// The bytes are not a character.
    InvalidCode,
}

impl Utf8Error {
    pub const fn message(self) -> &'static str {
        match self {
            Self::InitialOutOfString => "initial position out of string",
            Self::FinalOutOfString => "final position out of string",
            Self::StartOutOfRange | Self::EndOutOfRange => "out of range",
            Self::OffsetOutOfRange => "position out of range",
            Self::ContinuationStart => "initial position is a continuation byte",
            Self::InvalidCode => "invalid UTF-8 code",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Length {
    Count(usize),
    /// The one based position of the first malformed byte.
    Invalid(usize),
}

fn decode(s: &[u8], pos: usize) -> Option<(u32, usize)> {
    match step_utf8(s, pos, true) {
        Step::Char(c, n) => Some((c, pos + n)),
        _ if s.get(pos) == Some(&0) => Some((0, pos + 1)),
        _ => None,
    }
}

fn is_continuation(s: &[u8], i: i64) -> bool {
    usize::try_from(i).ok().and_then(|i| s.get(i)).is_some_and(|&b| b & 0xC0 == 0x80)
}

/// A position counted from the end when negative. Out of range negatives give 0.
pub fn relative(pos: i64, len: usize) -> i64 {
    if pos >= 0 {
        pos
    } else if pos.unsigned_abs() as usize > len {
        0
    } else {
        len as i64 + pos + 1
    }
}

/// Append the encoding of `x` (up to 0x7FFFFFFF), surrogates included.
pub fn encode(out: &mut Vec<u8>, x: u32) {
    if x < 0x80 {
        out.push(x as u8);
        return;
    }
    let mut buf = [0u8; 8];
    let mut n = 1;
    let mut x = x;
    let mut first_byte_max = 0x3fu32;
    loop {
        buf[8 - n] = 0x80 | (x & 0x3f) as u8;
        n += 1;
        x >>= 6;
        first_byte_max >>= 1;
        if x <= first_byte_max {
            break;
        }
    }
    buf[8 - n] = ((!first_byte_max << 1) | x) as u8;
    out.extend_from_slice(&buf[8 - n..]);
}

/// The number of characters between positions `i` and `j`.
pub fn length(s: &[u8], i: i64, j: i64) -> Result<Length, Utf8Error> {
    let l = s.len() as i64;
    let mut start = relative(i, s.len()) - 1;
    let end = relative(j, s.len()) - 1;
    if !(0 <= start && start <= l) {
        return Err(Utf8Error::InitialOutOfString);
    }
    if end >= l {
        return Err(Utf8Error::FinalOutOfString);
    }
    let mut n = 0;
    while start <= end {
        match decode(s, start as usize) {
            Some((_, next)) => start = next as i64,
            None => return Ok(Length::Invalid(start as usize + 1)),
        }
        n += 1;
    }
    Ok(Length::Count(n))
}

/// The code points of the characters starting between positions `i` and `j`.
pub fn code_points(s: &[u8], i: i64, j: i64) -> Result<Vec<u32>, Utf8Error> {
    let first = relative(i, s.len());
    let last = relative(j, s.len());
    if first < 1 {
        return Err(Utf8Error::StartOutOfRange);
    }
    if last > s.len() as i64 {
        return Err(Utf8Error::EndOutOfRange);
    }
    let mut out = Vec::new();
    let mut p = first as usize - 1;
    while (p as i64) < last {
        let (c, next) = decode(s, p).ok_or(Utf8Error::InvalidCode)?;
        out.push(c);
        p = next;
    }
    Ok(out)
}

/// The one based position of the `n`th character from position `i`, or None.
pub fn offset(s: &[u8], n: i64, i: Option<i64>) -> Result<Option<usize>, Utf8Error> {
    let len = s.len() as i64;
    let mut n = n;
    let default = if n >= 0 { 1 } else { len + 1 };
    let mut pos = relative(i.unwrap_or(default), s.len()) - 1;
    if !(0 <= pos && pos <= len) {
        return Err(Utf8Error::OffsetOutOfRange);
    }
    if n == 0 {
        while pos > 0 && is_continuation(s, pos) {
            pos -= 1;
        }
    } else {
        if is_continuation(s, pos) {
            return Err(Utf8Error::ContinuationStart);
        }
        if n < 0 {
            while n < 0 && pos > 0 {
                loop {
                    pos -= 1;
                    if !(pos > 0 && is_continuation(s, pos)) {
                        break;
                    }
                }
                n += 1;
            }
        } else {
            n -= 1;
            while n > 0 && pos < len {
                loop {
                    pos += 1;
                    if !is_continuation(s, pos) {
                        break;
                    }
                }
                n -= 1;
            }
        }
    }
    Ok((n == 0).then_some(pos as usize + 1))
}

/// The character after the one at one based position `previous` (0 starts):
/// its position and code point, or None at the end.
pub fn next_character(s: &[u8], previous: i64) -> Result<Option<(usize, u32)>, Utf8Error> {
    let len = s.len() as i64;
    let mut n = previous - 1;
    if n < 0 {
        n = 0;
    } else if n < len {
        n += 1;
        while is_continuation(s, n) {
            n += 1;
        }
    }
    if n >= len {
        return Ok(None);
    }
    match decode(s, n as usize) {
        Some((code, next)) if !is_continuation(s, next as i64) => Ok(Some((n as usize + 1, code))),
        _ => Err(Utf8Error::InvalidCode),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_decodes_and_steps() {
        let s = "aé€".as_bytes();
        assert_eq!(length(s, 1, -1), Ok(Length::Count(3)));
        assert_eq!(code_points(s, 1, -1), Ok(alloc::vec![97, 233, 0x20AC]));
        assert_eq!(offset(s, 3, None), Ok(Some(4)));
        assert_eq!(offset(s, -1, None), Ok(Some(4)));
        assert_eq!(next_character(s, 0), Ok(Some((1, 97))));
        assert_eq!(next_character(s, 2), Ok(Some((4, 0x20AC))));
        assert_eq!(length(&[0xff], 1, -1), Ok(Length::Invalid(1)));
        let mut out = Vec::new();
        encode(&mut out, 0x20AC);
        assert_eq!(out, "€".as_bytes());
    }
}
