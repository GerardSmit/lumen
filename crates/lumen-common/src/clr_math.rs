//! The `Math` / `MathF` internal calls of a .NET runtime (`System.Private.CoreLib`), in Rust.
//!
//! CoreLib implements most of `Math` in IL and leaves these 24 functions per width to the runtime
//! (Mono: `[MethodImpl(InternalCall)]`, CoreCLR: JIT intrinsics that fall back to the C runtime).
//! They go through `libm`, so a game script gets the same bits on every host, unlike a call into the
//! host's C library; specials follow C99 (`pow(1, NaN) == 1`, `atan2(±0, -0) == ±π`), as .NET Core
//! 3.0 and later do. `fmod` is what the IL `rem` opcode computes on floats.

macro_rules! unary {
    ($($doc:literal $name:ident $namef:ident $f:expr, $ff:expr;)*) => {$(
        #[doc = $doc]
        #[inline]
        pub fn $name(x: f64) -> f64 { $f(x) }
        #[doc = $doc]
        #[inline]
        pub fn $namef(x: f32) -> f32 { $ff(x) }
    )*};
}

unary! {
    "`Math.Acos` / `MathF.Acos`." acos acosf libm::acos, libm::acosf;
    "`Math.Acosh` / `MathF.Acosh`." acosh acoshf libm::acosh, libm::acoshf;
    "`Math.Asin` / `MathF.Asin`." asin asinf libm::asin, libm::asinf;
    "`Math.Asinh` / `MathF.Asinh`." asinh asinhf libm::asinh, libm::asinhf;
    "`Math.Atan` / `MathF.Atan`." atan atanf libm::atan, libm::atanf;
    "`Math.Atanh` / `MathF.Atanh`." atanh atanhf libm::atanh, libm::atanhf;
    "`Math.Cbrt` / `MathF.Cbrt`." cbrt cbrtf libm::cbrt, libm::cbrtf;
    "`Math.Ceiling` / `MathF.Ceiling`." ceil ceilf f64::ceil, f32::ceil;
    "`Math.Cos` / `MathF.Cos`." cos cosf libm::cos, libm::cosf;
    "`Math.Cosh` / `MathF.Cosh`." cosh coshf libm::cosh, libm::coshf;
    "`Math.Exp` / `MathF.Exp`." exp expf libm::exp, libm::expf;
    "`Math.Floor` / `MathF.Floor`." floor floorf f64::floor, f32::floor;
    "`Math.Log` / `MathF.Log`." log logf libm::log, libm::logf;
    "`Math.Log10` / `MathF.Log10`." log10 log10f libm::log10, libm::log10f;
    "`Math.Log2` / `MathF.Log2`." log2 log2f libm::log2, libm::log2f;
    "`Math.Sin` / `MathF.Sin`." sin sinf libm::sin, libm::sinf;
    "`Math.Sinh` / `MathF.Sinh`." sinh sinhf libm::sinh, libm::sinhf;
    "`Math.Sqrt` / `MathF.Sqrt`." sqrt sqrtf f64::sqrt, f32::sqrt;
    "`Math.Tan` / `MathF.Tan`." tan tanf libm::tan, libm::tanf;
    "`Math.Tanh` / `MathF.Tanh`." tanh tanhf libm::tanh, libm::tanhf;
    "`Math.Round(double)` with `MidpointRounding.ToEven` (C `rint`)." rint rintf libm::rint, libm::rintf;
}

/// `Math.Atan2(y, x)`.
#[inline]
pub fn atan2(y: f64, x: f64) -> f64 {
    libm::atan2(y, x)
}

/// `MathF.Atan2(y, x)`.
#[inline]
pub fn atan2f(y: f32, x: f32) -> f32 {
    libm::atan2f(y, x)
}

/// `Math.Pow(x, y)`.
#[inline]
pub fn pow(x: f64, y: f64) -> f64 {
    libm::pow(x, y)
}

/// `MathF.Pow(x, y)`.
#[inline]
pub fn powf(x: f32, y: f32) -> f32 {
    libm::powf(x, y)
}

/// `Math.FusedMultiplyAdd(x, y, z)`: `x * y + z` with a single rounding.
#[inline]
pub fn fma(x: f64, y: f64, z: f64) -> f64 {
    libm::fma(x, y, z)
}

/// `MathF.FusedMultiplyAdd(x, y, z)`.
#[inline]
pub fn fmaf(x: f32, y: f32, z: f32) -> f32 {
    libm::fmaf(x, y, z)
}

/// The IL `rem` opcode on floats and `Math.IEEERemainder`'s truncating cousin: C `fmod`.
#[inline]
pub fn fmod(x: f64, y: f64) -> f64 {
    x % y
}

/// `rem` on `float`.
#[inline]
pub fn fmodf(x: f32, y: f32) -> f32 {
    x % y
}

/// `Math.ModF`: the fractional part (sign of `x`) and the integral part of `x`.
pub fn modf(x: f64) -> (f64, f64) {
    if x.is_infinite() {
        return (0.0f64.copysign(x), x);
    }
    let int = x.trunc();
    (if x.is_nan() { x } else { (x - int).copysign(x) }, int)
}

/// `MathF.ModF`.
pub fn modff(x: f32) -> (f32, f32) {
    if x.is_infinite() {
        return (0.0f32.copysign(x), x);
    }
    let int = x.trunc();
    (if x.is_nan() { x } else { (x - int).copysign(x) }, int)
}

/// `Math.SinCos`.
#[inline]
pub fn sincos(x: f64) -> (f64, f64) {
    libm::sincos(x)
}

/// `MathF.SinCos`.
#[inline]
pub fn sincosf(x: f32) -> (f32, f32) {
    libm::sincosf(x)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f64::consts::PI;

    #[test]
    fn exact_cases() {
        assert_eq!(exp(0.0), 1.0);
        assert_eq!(log2(8.0), 3.0);
        assert_eq!(sqrt(2.25), 1.5);
        assert_eq!(cbrt(-8.0), -2.0);
        assert_eq!(fma(2.0, 3.0, 4.0), 10.0);
        assert_eq!(floor(-0.5).to_bits(), (-1.0f64).to_bits());
        assert_eq!(ceil(-0.5).to_bits(), (-0.0f64).to_bits());
        assert_eq!(rint(2.5), 2.0);
        assert_eq!(rint(3.5), 4.0);
        assert_eq!(rint(-0.5).to_bits(), (-0.0f64).to_bits());
    }

    #[test]
    fn transcendental_values() {
        assert!((sin(PI / 6.0) - 0.5).abs() < 1e-15);
        assert!((cos(PI / 3.0) - 0.5).abs() < 1e-15);
        assert!((atan(1.0) - PI / 4.0).abs() < 1e-15);
        assert!((log10(1000.0) - 3.0).abs() < 1e-15);
        assert!((tanh(0.5) - 0.46211715726000974).abs() < 1e-15);
        assert!((asinh(1.0) - 0.881373587019543).abs() < 1e-15);
        assert!((sinf(1.0) - 0.84147098).abs() < 1e-6);
        let (s, c) = sincos(0.75);
        assert!((s - sin(0.75)).abs() < 1e-15 && (c - cos(0.75)).abs() < 1e-15);
    }

    #[test]
    fn c99_specials() {
        assert_eq!(pow(1.0, f64::NAN), 1.0);
        assert_eq!(pow(f64::NAN, 0.0), 1.0);
        assert_eq!(pow(-8.0, 1.0 / 3.0).is_nan(), true);
        assert_eq!(pow(0.0, -1.0), f64::INFINITY);
        assert_eq!(atan2(0.0, -0.0), PI);
        assert_eq!(atan2(-0.0, -0.0), -PI);
        assert!(log(-1.0).is_nan());
        assert_eq!(log(0.0), f64::NEG_INFINITY);
        assert_eq!(exp(710.0), f64::INFINITY);
        assert!(acos(1.5).is_nan());
        assert!(sqrt(-1.0).is_nan());
        assert!(fmod(1.0, 0.0).is_nan());
        assert_eq!(fmod(-5.5, 2.0), -1.5);
        assert_eq!(powf(2.0, 10.0), 1024.0);
    }

    #[test]
    fn modf_splits_like_c() {
        assert_eq!(modf(-3.5), (-0.5, -3.0));
        assert_eq!(modf(2.0), (0.0, 2.0));
        assert_eq!(modf(f64::INFINITY), (0.0, f64::INFINITY));
        let (f, i) = modf(f64::NEG_INFINITY);
        assert_eq!((f.to_bits(), i), ((-0.0f64).to_bits(), f64::NEG_INFINITY));
        let (f, i) = modf(f64::NAN);
        assert!(f.is_nan() && i.is_nan());
        assert_eq!(modff(1.25), (0.25, 1.0));
    }
}
