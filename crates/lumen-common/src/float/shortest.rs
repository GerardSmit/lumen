//! Shortest round-tripping decimal digits of a double, as both ECMAScript `Number::toString` and
//! CPython's `repr(float)` define them: the fewest digits that read back as the same double, and
//! among those the digit string closest to the exact value, ties to even.

/// The significant digits of a finite, nonzero double: value = 0.`digits` × 10^`decpt`.
pub struct Digits {
    buf: [u8; 32],
    len: u8,
    /// Position of the decimal point relative to the first digit (`1.5` has `decpt == 1`).
    pub decpt: i32,
}

impl Digits {
    /// ASCII digits, no leading or trailing zeros.
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len as usize]).unwrap_or("0")
    }

    pub fn len(&self) -> usize {
        self.len as usize
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }
}

/// The digits of `text`: a number with a point or an exponent, or both.
pub(super) fn digits(text: &str) -> Digits {
    let mut d = Digits { buf: [0; 32], len: 0, decpt: 0 };
    let (number, exp) = text.split_once('e').unwrap_or((text, "0"));
    let mut point = None;
    for &c in number.as_bytes() {
        match c {
            b'.' => point = Some(d.len),
            b'0' if d.len == 0 => d.decpt -= i32::from(point.is_some()),
            _ => {
                d.buf[usize::from(d.len)] = c;
                d.len += 1;
            }
        }
    }
    d.decpt += i32::from(point.unwrap_or(d.len)) + exp.parse::<i32>().unwrap_or(0);
    while d.len > 1 && d.buf[usize::from(d.len) - 1] == b'0' {
        d.len -= 1;
    }
    d
}

/// Shortest digits of `|v|` that read back as the same single-precision value; `v` must be
/// finite and nonzero.
pub fn shortest_f32(v: f32) -> Digits {
    digits(zmij::Buffer::new().format_finite(v.abs()))
}

/// Shortest digits of `|v|`; `v` must be finite and nonzero.
pub fn shortest(v: f64) -> Digits {
    digits(zmij::Buffer::new().format_finite(v.abs()))
}

/// `|v|` rounded to its first significant digits, or to nothing (no digits) when it is less than half a
/// unit of the place it is rounded at; `v` must be finite and nonzero. `places` gets where the point is
/// ([`Digits::decpt`]) and gives how many digits to keep. None when the shortest digits cannot tell.
///
/// They do whenever they are more than those, unless they end where the kept ones have a tie. If `v`
/// were on the other side of a tie or of a shorter number than its shortest digits are, that one would lie
/// between the two, and it would have been the shortest. With no more than `places` digits, `v` is less
/// than half a unit of the last place away as long as a double is exact to that many digits.
pub(super) fn rounded(v: f64, places: impl FnOnce(i32) -> i64) -> Option<Digits> {
    /// Every number of this many digits reads as a double of its own.
    const EXACT: i64 = 15;
    let mut d = shortest(v);
    let (len, places) = (i64::from(d.len), places(d.decpt));
    if places >= len {
        return (places <= EXACT && v.abs() >= f64::MIN_POSITIVE).then_some(d);
    }
    if places < 0 {
        d.len = 0;
        return Some(d);
    }
    let next = d.buf[places as usize];
    if next == b'5' && len == places + 1 {
        return None;
    }
    d.len = places as u8;
    if next < b'5' {
        while d.len > 0 && d.buf[usize::from(d.len) - 1] == b'0' {
            d.len -= 1;
        }
        return Some(d);
    }
    while d.len > 0 {
        let last = &mut d.buf[usize::from(d.len) - 1];
        if *last != b'9' {
            *last += 1;
            return Some(d);
        }
        d.len -= 1;
    }
    (d.buf[0], d.len, d.decpt) = (b'1', 1, d.decpt + 1);
    Some(d)
}

#[cfg(test)]
mod tests {
    use std::string::{String, ToString};
    use super::*;

    fn show(v: f64) -> (String, i32) {
        let d = shortest(v);
        (d.as_str().to_string(), d.decpt)
    }

    #[test]
    fn ties_go_to_even() {
        assert_eq!(show(2f64.powi(-25)), ("29802322387695312".into(), -7));
        assert_eq!(show(9.425454303262663e13), ("9425454303262662".into(), 14));
    }

    #[test]
    fn plain_values() {
        assert_eq!(show(0.1), ("1".into(), 0));
        assert_eq!(show(1.5), ("15".into(), 1));
        assert_eq!(show(-1e300), ("1".into(), 301));
        assert_eq!(show(5e-324), ("5".into(), -323));
        assert_eq!(show(f64::MAX), ("17976931348623157".into(), 309));
        assert_eq!(show(100.0), ("1".into(), 3));
    }

    /// The digits of `v` in as few as `core` finds: those next to `v`, the even ones of two as near.
    fn nearest(v: f64) -> (String, i32) {
        let read = |text: String| {
            let (number, exp) = text.split_once('e').unwrap();
            let kept: String = number.chars().filter(|c| *c != '.').collect();
            let kept = kept.trim_end_matches('0');
            (kept.to_string(), exp.parse::<i32>().unwrap() + 1)
        };
        let few = read(format!("{v:e}"));
        let near = read(format!("{:.*e}", few.0.len() - 1, v));
        let back = format!("0.{}e{}", near.0, near.1).parse::<f64>();
        if back == Ok(v) { near } else { few }
    }

    #[test]
    fn finds_what_core_finds() {
        let mut bits = 0x9E37_79B9_7F4A_7C15u64;
        for k in 0..200_000u32 {
            bits ^= bits << 13;
            bits ^= bits >> 7;
            bits ^= bits << 17;
            let all = [
                f64::from_bits(bits & !(1 << 63)),
                (bits >> 11) as f64 / (1u64 << 53) as f64,
                (bits >> 40) as f64 / 100.0,
                f64::from_bits(u64::from(k % 2047) << 52),
                f64::from_bits((u64::from(k % 2047 + 1) << 52) - 1),
                f64::from(k),
            ];
            for v in all.into_iter().filter(|v| v.is_finite() && *v != 0.0) {
                assert_eq!(show(v), nearest(v), "{v:e}");
            }
        }
    }

    #[test]
    fn single_precision() {
        let show = |v: f32| (shortest_f32(v).as_str().to_string(), shortest_f32(v).decpt);
        assert_eq!(show(0.1), ("1".into(), 0));
        assert_eq!(show(16777216.0), ("16777216".into(), 8));
        assert_eq!(show(f32::MIN_POSITIVE), ("11754944".into(), -37));
        assert_eq!(show(1e-45), ("1".into(), -44));
    }
}
