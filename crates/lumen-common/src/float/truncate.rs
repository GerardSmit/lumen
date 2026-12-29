//! Exact and truncating conversions and remainders for machine arithmetic.

/// The exact unsigned integer represented by `n`. Both signed zeros map
/// to 0. Callers apply their own array limits and zero- or one-based rules.
#[inline(always)]
pub fn exact_u32(n: f64) -> Option<u32> {
    if cfg!(target_arch = "x86_64") {
        // Binary64 has unit spacing throughout [2^52, 2^53). Adding 2^52
        // puts an in-range integer in the low word. Check the high word
        // for range, then undo the addition to reject any rounding. This
        // avoids a saturating unsigned conversion on baseline x86-64.
        const BIAS: f64 = 4_503_599_627_370_496.0;
        let shifted = n + BIAS;
        let bits = shifted.to_bits();
        (bits >> 32 == BIAS.to_bits() >> 32 && shifted - BIAS == n).then_some(bits as u32)
    } else {
        let i = n as u32;
        (i as f64 == n).then_some(i)
    }
}

/// Truncate toward zero and keep the low 32 bits. Non-finite inputs
/// give zero. Casting the result to u32 gives the unsigned conversion.
#[inline]
pub fn trunc_i32_wrapping(n: f64) -> i32 {
    let magnitude = n.abs();
    if magnitude < 2_147_483_648.0 {
        return n as i32;
    }
    if magnitude < 9_223_372_036_854_775_808.0 {
        return n as i64 as i32;
    }
    large_i32(n)
}

#[cold]
fn large_i32(n: f64) -> i32 {
    // At |n| >= 2^63, all representable finite inputs are integral and
    // the implicit leading bit lies above the 32 bits we need. At 2^84
    // even the last significand bit has shifted out. NaNs and infinities
    // also have exponents above this cutoff.
    let bits = n.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as u32;
    if exponent >= 1023 + 84 {
        return 0;
    }
    let low = (bits as i32) << (exponent - (1023 + 52));
    if n.is_sign_negative() {
        low.wrapping_neg()
    } else {
        low
    }
}

/// Whether the machine divides and multiplies doubles itself.
const FLOATS: bool = cfg!(any(target_arch = "aarch64", target_arch = "x86_64", target_arch = "wasm32"));

/// C `fmod`, with the dividend's sign even for a zero remainder. A quotient below 2^53 gives the
/// remainder in one step, everything else is the platform's.
#[inline]
pub fn fmod(x: f64, y: f64) -> f64 {
    let (a, b) = (x.abs(), y.abs());
    if a < b {
        return x;
    }
    const MAX_EXACT: f64 = 9_007_199_254_740_992.0;
    if FLOATS {
        let quotient = a / b;
        if quotient < MAX_EXACT && splits(a) && splits(b) {
            // The rounded quotient is at most one too large. What is left is a multiple of the last place of `b`
            // and not above it, so it is a double, as is the sum that corrects it.
            let left = less_product(a, quotient as i64 as f64, b);
            return if left < 0.0 { left + b } else { left }.copysign(x);
        }
    } else if a <= MAX_EXACT && b <= MAX_EXACT {
        let (a, b) = (x as i64, y as i64);
        if b != 0 && a as f64 == x && b as f64 == y {
            return ((a % b) as f64).copysign(x);
        }
    }
    x % y
}

/// Whether [`less_product`] is exact for a number of this size.
#[inline(always)]
fn splits(magnitude: f64) -> bool {
    const LEAST: f64 = f64::from_bits((1023 - 900) << 52);
    const MOST: f64 = f64::from_bits((1023 + 900) << 52);
    cfg!(target_arch = "aarch64") || (LEAST..MOST).contains(&magnitude)
}

/// `a - q * b` where that is a double and the product is within a factor of two of `a`.
#[cfg(target_arch = "aarch64")]
#[inline(always)]
fn less_product(a: f64, q: f64, b: f64) -> f64 {
    use core::arch::aarch64::{vdup_n_f64, vfms_f64, vget_lane_f64};
    // SAFETY: every AArch64 processor has these.
    unsafe { vget_lane_f64::<0>(vfms_f64(vdup_n_f64(a), vdup_n_f64(q), vdup_n_f64(b))) }
}

/// `a - q * b` where that is a double and the product is within a factor of two of `a`. The product is the
/// sum of those of the halves of its factors (Dekker).
#[cfg(not(target_arch = "aarch64"))]
#[inline(always)]
fn less_product(a: f64, q: f64, b: f64) -> f64 {
    let halves = |x: f64| {
        let shifted = x * 134_217_729.0;
        let high = shifted - (shifted - x);
        (high, x - high)
    };
    let ((q1, q2), (b1, b2)) = (halves(q), halves(b));
    let product = q * b;
    let lost = q2 * b2 - (((product - q1 * b1) - q2 * b1) - q1 * b2);
    (a - product) - lost
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_conversion_rejects_rounding_and_out_of_range_indices() {
        let check = |n: f64| {
            let i = n as u32;
            assert_eq!(exact_u32(n), (i as f64 == n).then_some(i), "{n:?}");
        };
        for exponent in 0..=2047u64 {
            for mantissa in [0, 1, 0x1234_5678_9abc, (1 << 52) - 1] {
                let x = f64::from_bits((exponent << 52) | mantissa);
                check(x);
                check(-x);
            }
        }
        for i in [0, 1, 2, i32::MAX as u32, 1 << 31, u32::MAX - 1, u32::MAX] {
            let x = i as f64;
            for n in [x, x.next_up(), x.next_down(), x - 0.5, x + 0.5, x + 1.0] {
                check(n);
            }
        }
    }

    #[test]
    fn low_bits_match_float_reduction_at_every_exponent() {
        for exponent in 0..=2047u64 {
            for mantissa in [0, 1, 0x1234_5678_9abc, (1 << 52) - 1] {
                let x = f64::from_bits((exponent << 52) | mantissa);
                for n in [x, -x] {
                    let expected = (n.trunc() % 4_294_967_296.0) as i64 as i32;
                    assert_eq!(trunc_i32_wrapping(n), expected, "{n:?}");
                }
            }
        }
    }

    #[test]
    fn truncating_remainders_match_platform_including_negative_zero() {
        let values = [
            0.0,
            -0.0,
            1.0,
            -1.0,
            3.0,
            -7.0,
            0.5,
            1.25,
            1e-300,
            -1e-300,
            i32::MIN as f64,
            u32::MAX as f64,
            1e12,
            9_007_199_254_740_991.0,
            9_007_199_254_740_992.0,
            9_007_199_254_740_994.0,
            i64::MIN as f64,
            f64::MAX,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
        ];
        for x in values {
            for y in values {
                same_remainder(x, y);
            }
        }
    }

    fn same_remainder(x: f64, y: f64) {
        let (actual, expected) = (fmod(x, y), x % y);
        assert!(
            actual.to_bits() == expected.to_bits() || actual.is_nan() && expected.is_nan(),
            "{x:?} % {y:?} = {actual:?}, expected {expected:?}"
        );
    }

    #[test]
    fn remainders_match_the_platform_at_every_size_and_beside_multiples() {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        let mut next = || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for round in 0..400_000 {
            let y = f64::from_bits(next());
            // A dividend of the same size, up to one far beyond the quotients that are exact.
            let grown = f64::from_bits(((1023 + next() % 60) << 52) | (next() >> 12));
            let x = if round % 4 == 0 { f64::from_bits(next()) } else { y * grown };
            same_remainder(x, y);
            let multiple = y * (next() >> (11 + next() % 50)) as f64;
            for x in [multiple, multiple.next_up(), multiple.next_down(), -multiple] {
                same_remainder(x, y);
            }
        }
    }
}
