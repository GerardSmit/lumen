//! ECMAScript Number operations shared by hosted JavaScript and
//! freestanding native imports. The caller supplies its math library.
use crate::arithmetic::trunc_i32_wrapping;

/// Halfway cases round towards positive infinity. Computing the fraction
/// separately avoids rounding up the predecessor of 0.5 or large odd integers.
#[inline]
pub fn round(x: f64, floor: impl FnOnce(f64) -> f64) -> f64 {
    if !x.is_finite() || x == 0.0 {
        return x;
    }
    let f = floor(x);
    let r = if x - f >= 0.5 { f + 1.0 } else { f };
    if r == 0.0 && x < 0.0 {
        -0.0
    } else {
        r
    }
}

#[inline]
pub fn sign(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        x
    } else {
        x.signum()
    }
}

#[inline]
pub fn clz32(x: f64) -> f64 {
    trunc_i32_wrapping(x).leading_zeros() as f64
}

#[inline]
pub fn imul(x: f64, y: f64) -> f64 {
    trunc_i32_wrapping(x).wrapping_mul(trunc_i32_wrapping(y)) as f64
}

/// The usual algorithm misses the last bit of the power every program can check, `exp(1)`.
#[inline]
pub fn exp(x: f64, exp: impl FnOnce(f64) -> f64) -> f64 {
    if x == 1.0 { core::f64::consts::E } else { exp(x) }
}

/// A NaN exponent produces NaN even for base 1. Unit magnitude raised
/// to an infinite exponent is also NaN, unlike the usual library power. A square is a product.
#[inline]
pub fn pow(x: f64, y: f64, powf: impl FnOnce(f64, f64) -> f64) -> f64 {
    if y.is_nan() || (x.abs() == 1.0 && y.is_infinite()) {
        f64::NAN
    } else if y == 2.0 {
        x * x
    } else {
        powf(x, y)
    }
}

/// JavaScript's scaled Euclidean length. All conversions have already
/// run, in order. Normalize by the largest magnitude before squaring
/// to avoid overflow and underflow. The two-coordinate operation takes
/// a single division and retains the rounding of the normalized sum.
#[inline]
pub fn hypot(values: &[f64], sqrt: impl FnOnce(f64) -> f64) -> f64 {
    if let &[x, y] = values {
        let (x, y) = (x.abs(), y.abs());
        if x.is_infinite() || y.is_infinite() { return f64::INFINITY; }
        if x.is_nan() || y.is_nan() { return f64::NAN; }
        let (large, small) = if x < y { (y, x) } else { (x, y) };
        if small == 0.0 { return large; }
        let part = small / large;
        return sqrt(1.0 + part * part) * large;
    }
    let mut scale = 0.0_f64;
    let mut nan = false;
    for &value in values {
        nan |= value.is_nan();
        scale = scale.max(value.abs());
    }
    if scale.is_infinite() { return scale; }
    if nan { return f64::NAN; }
    if scale == 0.0 { return 0.0; }
    let (mut sum, mut correction) = (0.0, 0.0);
    for &value in values {
        let part = value / scale;
        let term = part * part - correction;
        let next = sum + term;
        correction = (next - sum) - term;
        sum = next;
    }
    sqrt(sum) * scale
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_norm_preserves_zero_infinity_precedence_and_fractional_steps() {
        for xs in [&[][..], &[-0.0], &[-0.0, 0.0], &[0.0, -0.0, -0.0]] {
            assert_eq!(hypot(xs, f64::sqrt).to_bits(), 0);
        }
        let nan = f64::NAN;
        let inf = f64::INFINITY;
        assert!(hypot(&[nan, 0.0], f64::sqrt).is_nan());
        assert_eq!(hypot(&[-inf, nan], f64::sqrt), inf);
        assert_eq!(hypot(&[nan, 1.0, -inf], f64::sqrt), inf);
        assert_eq!(hypot(&[-0.7, 0.7], f64::sqrt), 0.9899494936611666);
        assert_eq!(hypot(&[9.0, -10.0], f64::sqrt), 13.453624047073712);
        assert_eq!(hypot(&[3.0, -4.0, 12.0], f64::sqrt), 13.0);
        assert_eq!(hypot(&[f64::MAX, 1.0], f64::sqrt), f64::MAX);
        assert_eq!(hypot(&[f64::from_bits(1), f64::from_bits(1)], f64::sqrt).to_bits(), 1);
    }

    #[test]
    fn signs_and_tie_boundaries() {
        for x in [-0.0_f64, 0.0, f64::INFINITY, f64::NEG_INFINITY, f64::NAN] {
            assert_eq!(round(x, |_| panic!()).to_bits(), x.to_bits());
        }
        for (x, expected) in [
            (-0.5, -0.0_f64),
            ((-0.5_f64).next_down(), -1.0),
            (0.5_f64.next_down(), 0.0),
            (0.5, 1.0),
            (-1.5, -1.0),
            (4_503_599_627_370_497.0, 4_503_599_627_370_497.0),
        ] {
            assert_eq!(round(x, f64::floor).to_bits(), expected.to_bits());
        }
        assert_eq!(sign(-0.0).to_bits(), (-0.0_f64).to_bits());
        assert_eq!(sign(f64::NEG_INFINITY), -1.0);
        assert!(sign(f64::NAN).is_nan());
    }

    #[test]
    fn integer_conversions_and_exceptional_powers() {
        assert_eq!(clz32(-1.5), 0.0);
        assert_eq!(clz32(4_294_967_296.0), 32.0);
        assert_eq!(clz32(f64::NAN), 32.0);
        assert_eq!(imul(0x80000001_u32 as f64, -2.0), -2.0);
        assert_eq!(imul(4_294_967_297.5, -1.9), -1.0);
        assert_eq!(imul(f64::INFINITY, 2.0), 0.0);
        for (a, b) in [
            (1.0, f64::NAN),
            (1.0, f64::INFINITY),
            (-1.0, f64::NEG_INFINITY),
        ] {
            assert!(pow(a, b, |_, _| panic!()).is_nan());
        }
        assert_eq!(pow(3.0, 2.0, f64::powf), 9.0);
    }
}
