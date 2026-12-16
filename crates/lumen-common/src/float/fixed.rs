//! Allocation-free decimal text for small fixed-point numbers.

/// Format an exact integer without an intermediate String. Both signed
/// zeros print as "0". Languages that preserve the sign can write it
/// separately and pass the absolute value.
#[derive(Default)]
pub struct IntegerBuffer(itoa::Buffer);

impl IntegerBuffer {
    /// Include the endpoints of the interval of consecutive integers that
    /// binary64 can represent. Larger values need a shortest-digit policy.
    #[inline]
    pub fn exact(&mut self, n: f64) -> Option<&str> {
        if n.abs() > 9_007_199_254_740_992.0 {
            return None;
        }
        let v = n as i64;
        if v as f64 != n {
            return None;
        }
        Some(self.0.format(v))
    }
}

/// Powers of ten exactly representable as f64.
const POW10: [f64; 23] = [
    1e0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16,
    1e17, 1e18, 1e19, 1e20, 1e21, 1e22,
];

/// Append the shortest fixed-point form of `n` when it is an integer of
/// magnitude at most 2^53 or a
/// fraction whose shortest round-tripping decimal form has a small, unique fixed-point spelling.
/// Other inputs return false with the output unchanged. Fractions smaller
/// than 1e-6 are left to the caller, as are non-finite numbers.
///
/// For the fraction case: the first `p` with an integer `m` (< 2^53) such that
/// `m / 10^p == n` gives a decimal with the fewest fractional digits that converts back to `n`
/// (the division of two exact doubles is correctly rounded, exactly as parsing `m e-p` is). With
/// the integer part fixed, fewest fractional digits is fewest significant digits; requiring
/// that no other integer near `n·10^p` also round-trips makes the candidate the unique shortest, so
/// no language-specific tie breaker is needed.
pub fn push_short_fixed(n: f64, out: &mut String) -> bool {
    if let Some(text) = IntegerBuffer::default().exact(n) {
        out.push_str(text);
        return true;
    }
    let a = n.abs();
    // Limit the search to short decimals with a significand of at most 53 bits.
    if !(1e-6..1e15).contains(&a) {
        return false;
    }
    for (p, &scale) in POW10.iter().enumerate().skip(1) {
        let scaled = a * scale;
        if scaled >= 9_007_199_254_740_992.0 {
            return false;
        }
        // The product may be off by an ulp, so the nearest integer is m or a neighbour.
        let m0 = scaled.round();
        let mut found = None;
        for c in [m0 - 1.0, m0, m0 + 1.0] {
            if c > 0.0 && c / scale == a {
                if found.is_some() {
                    return false; // several candidates: leave the tie-break to the caller
                }
                found = Some(c);
            }
        }
        if let Some(m) = found {
            let mut buf = itoa::Buffer::new();
            let digits = buf.format(m as u64);
            if n < 0.0 {
                out.push('-');
            }
            if digits.len() <= p {
                out.push_str("0.");
                out.extend(core::iter::repeat_n('0', p - digits.len()));
                out.push_str(digits);
            } else {
                let (whole, fraction) = digits.split_at(digits.len() - p);
                out.push_str(whole);
                out.push('.');
                out.push_str(fraction);
            }
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{push_short_fixed, IntegerBuffer};

    #[test]
    fn exact_boundaries_and_partial_output() {
        let mut buf = IntegerBuffer::default();
        for n in [
            0.0,
            -0.0,
            1.0,
            -1.0,
            1e15,
            -1e15,
            9007199254740992.0,
            -9007199254740992.0,
        ] {
            assert_eq!(buf.exact(n).unwrap(), (n as i64).to_string());
        }
        for n in [
            9007199254740994.0,
            -9007199254740994.0,
            0.1,
            0.5,
            1e-7,
            f64::NAN,
            f64::INFINITY,
        ] {
            assert!(buf.exact(n).is_none());
        }
        let mut s = String::from("prefix");
        for n in [f64::NAN, f64::INFINITY, 1e-7, 1e21, -1e21] {
            assert!(!push_short_fixed(n, &mut s));
            assert_eq!(s, "prefix");
        }
        for n in [0.000001, -0.004, 1.5, -0.0] {
            assert!(push_short_fixed(n, &mut s));
        }
        assert_eq!(s, "prefix0.000001-0.0041.50");
    }

    #[test]
    fn agrees_with_shortest_round_trip() {
        let mut x: u64 = 0x2545_F491_4F6C_DD1D;
        let mut checked = 0;
        for k in 0..400_000u32 {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            let n = match k % 4 {
                0 => f64::from_bits(x),
                1 => (x % 10_000_000) as f64 / 10f64.powi((x >> 40) as i32 % 9),
                2 => (x >> 11) as f64 / (1u64 << 53) as f64 * 1000.0,
                _ => ((x % 2_000_000) as f64 - 1_000_000.0) * 0.001,
            };
            if !n.is_finite() {
                continue;
            }
            let mut s = String::new();
            if push_short_fixed(n, &mut s) {
                checked += 1;
                assert_eq!(s.parse::<f64>().unwrap(), n, "{s}");
                // Rust's `{}` is the shortest round-trip too; digit strings must agree.
                let r = format!("{}", n);
                assert_eq!(s, r, "value {n:e}");
            }
        }
        assert!(checked > 100_000);
    }
}
