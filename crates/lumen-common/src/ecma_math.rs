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

/// A NaN exponent produces NaN even for base 1. Unit magnitude raised
/// to an infinite exponent is also NaN, unlike the usual library power.
#[inline]
pub fn pow(x: f64, y: f64, powf: impl FnOnce(f64, f64) -> f64) -> f64 {
    if y.is_nan() || (x.abs() == 1.0 && y.is_infinite()) {
        f64::NAN
    } else {
        powf(x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
