//! Floating-point algorithms whose results the languages specify more tightly than the platform
//! libm does: shortest round-trip and correctly rounded fixed-precision formatting, exact summation, Euclidean norms, gamma and the error
//! functions. Without `hosted` only the text formatting and integer helpers remain.

#[cfg(feature = "hosted")]
pub mod complex;
#[cfg(any(feature = "hosted", feature = "portable-special"))]
mod erf;
mod fixed;
pub mod format;
#[cfg(any(feature = "hosted", feature = "portable-library"))]
mod fsum;
mod neumaier;
pub mod hexfloat;
#[cfg(any(feature = "hosted", feature = "portable-special"))]
mod gamma;
#[cfg(all(feature = "portable-special", not(feature = "hosted")))]
mod rmath;
#[cfg(feature = "hosted")]
mod norm;
#[cfg(feature = "hosted")]
mod normal;
mod shortest;
#[cfg(feature = "hosted")]
pub mod trig;
#[cfg(any(feature = "printf", feature = "portable-numbers-text"))]
pub mod text;

#[cfg(any(feature = "hosted", feature = "portable-special"))]
pub use erf::{erf, erfc};
pub use crate::integer::IntegerBuffer;
pub use fixed::push_short_fixed;
#[cfg(any(feature = "hosted", feature = "portable-library"))]
pub use fsum::{fsum, Fsum, FsumError};
pub use neumaier::Neumaier;
#[cfg(any(feature = "hosted", feature = "portable-special"))]
pub use gamma::{lgamma, sinpi, tgamma};
#[cfg(feature = "hosted")]
pub use norm::{frexp, frexp_exp, hypot, ldexp, vector_norm};
#[cfg(feature = "hosted")]
pub use normal::normal_inv_cdf;
pub use shortest::{shortest, shortest_f32, Digits};
pub use crate::arithmetic::{exact_u32, fmod, trunc_i32_wrapping};

/// Why a math function has no finite result (C's `EDOM` / `ERANGE`).
#[cfg(any(feature = "hosted", feature = "portable-special"))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathError {
    Domain,
    Range,
}

/// IEEE 754 remainder `x - n*y` with `n` the integer nearest `x/y` (ties to even), computed
/// exactly (CPython's `m_remainder`); NaN for an infinite `x` or a zero `y`.
#[cfg(any(feature = "hosted", feature = "portable-library"))]
pub fn remainder(x: f64, y: f64) -> f64 {
    if x.is_finite() && y.is_finite() {
        if y == 0.0 {
            return f64::NAN;
        }
        let (absx, absy) = (x.abs(), y.abs());
        let m = absx % absy;
        let c = absy - m;
        let r = if m < c {
            m
        } else if m > c {
            -c
        } else {
            // Halfway: choose the even multiple. `0.5 * (absx - m)` is exact here.
            m - 2.0 * ((0.5 * (absx - m)) % absy)
        };
        return 1f64.copysign(x) * r;
    }
    if x.is_nan() {
        return x;
    }
    if y.is_nan() {
        return y;
    }
    if x.is_infinite() {
        return f64::NAN;
    }
    x
}

#[cfg(all(unix, feature = "hosted"))]
mod sys {
    extern "C" {
        pub fn asinh(x: f64) -> f64;
        pub fn acosh(x: f64) -> f64;
        pub fn atanh(x: f64) -> f64;
    }
}

// Rust's std computes the inverse hyperbolics with its own short formulas (hundreds of ulps off
// near |x| = 1 for atanh); C and CPython use the platform libm, which std links on Unix.

#[cfg(feature = "hosted")]
pub fn asinh(x: f64) -> f64 {
    #[cfg(unix)]
    // SAFETY: a pure C math function on a plain double.
    return unsafe { sys::asinh(x) };
    #[cfg(not(unix))]
    return x.asinh();
}

#[cfg(feature = "hosted")]
pub fn acosh(x: f64) -> f64 {
    #[cfg(unix)]
    // SAFETY: a pure C math function on a plain double.
    return unsafe { sys::acosh(x) };
    #[cfg(not(unix))]
    return x.acosh();
}

#[cfg(feature = "hosted")]
pub fn atanh(x: f64) -> f64 {
    #[cfg(unix)]
    // SAFETY: a pure C math function on a plain double.
    return unsafe { sys::atanh(x) };
    #[cfg(not(unix))]
    return fdlibm_atanh(x);
}

/// fdlibm's `atanh`, accurate where `log1p` is.
#[cfg(feature = "hosted")]
#[cfg_attr(unix, allow(dead_code))]
fn fdlibm_atanh(x: f64) -> f64 {
    let ax = x.abs();
    if ax > 1.0 {
        return f64::NAN;
    }
    let t = if ax < 0.5 {
        let t = ax + ax;
        0.5 * (t + t * ax / (1.0 - ax)).ln_1p()
    } else {
        0.5 * ((ax + ax) / (1.0 - ax)).ln_1p()
    };
    if x < 0.0 {
        -t
    } else if x == 0.0 {
        x
    } else {
        t
    }
}

#[cfg(all(test, feature = "hosted"))]
mod tests {
    use super::*;

    #[test]
    fn inverse_hyperbolics() {
        assert_eq!(atanh(-0.9999999999999999), -18.714973875118524);
        // Both go through the platform libm (`log1p` for fdlibm's), and glibc and Apple's differ
        // by an ulp here.
        assert!((atanh(-0.5) - -0.5493061443340549).abs() <= f64::EPSILON);
        assert!((fdlibm_atanh(-0.5) - -0.5493061443340549).abs() <= f64::EPSILON);
        assert_eq!(atanh(1.0), f64::INFINITY);
        assert!(atanh(1.5).is_nan());
        assert_eq!(asinh(-0.0).to_bits(), (-0.0f64).to_bits());
        assert_eq!(acosh(1.0), 0.0);
    }

    #[test]
    fn remainders() {
        assert_eq!(remainder(5.0, 2.0), 1.0);
        assert_eq!(remainder(7.0, 2.0), -1.0);
        assert_eq!(remainder(-7.0, 2.0), 1.0);
        assert_eq!(remainder(1e308, 3.0), 1e308 % 3.0 - 3.0);
        assert!(remainder(f64::INFINITY, 1.0).is_nan());
        assert_eq!(remainder(1.0, f64::INFINITY), 1.0);
    }
}
