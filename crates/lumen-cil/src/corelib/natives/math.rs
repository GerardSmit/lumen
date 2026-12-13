//! `Math` and `MathF` FCalls of CoreLib as `lumen_bind` natives over `corelib::math`.

use super::super::math as m;
use crate::bind::Addr;

#[lumen_bind::module(name = "System.Math")]
pub mod math {
    use super::*;

    #[op(rename(cil = "System.Math::Acos(r8)"))]
    pub fn acos_math(x: f64) -> f64 {
        m::acos(x)
    }

    #[op(rename(cil = "System.Math::Acosh(r8)"))]
    pub fn acosh_math(x: f64) -> f64 {
        m::acosh(x)
    }

    #[op(rename(cil = "System.Math::Asin(r8)"))]
    pub fn asin_math(x: f64) -> f64 {
        m::asin(x)
    }

    #[op(rename(cil = "System.Math::Asinh(r8)"))]
    pub fn asinh_math(x: f64) -> f64 {
        m::asinh(x)
    }

    #[op(rename(cil = "System.Math::Atan(r8)"))]
    pub fn atan_math(x: f64) -> f64 {
        m::atan(x)
    }

    #[op(rename(cil = "System.Math::Atanh(r8)"))]
    pub fn atanh_math(x: f64) -> f64 {
        m::atanh(x)
    }

    #[op(rename(cil = "System.Math::Cbrt(r8)"))]
    pub fn cbrt_math(x: f64) -> f64 {
        m::cbrt(x)
    }

    #[op(rename(cil = "System.Math::Ceiling(r8)"))]
    pub fn ceil_math(x: f64) -> f64 {
        m::ceil(x)
    }

    #[op(rename(cil = "System.Math::Cos(r8)"))]
    pub fn cos_math(x: f64) -> f64 {
        m::cos(x)
    }

    #[op(rename(cil = "System.Math::Cosh(r8)"))]
    pub fn cosh_math(x: f64) -> f64 {
        m::cosh(x)
    }

    #[op(rename(cil = "System.Math::Exp(r8)"))]
    pub fn exp_math(x: f64) -> f64 {
        m::exp(x)
    }

    #[op(rename(cil = "System.Math::Floor(r8)"))]
    pub fn floor_math(x: f64) -> f64 {
        m::floor(x)
    }

    #[op(rename(cil = "System.Math::Log(r8)"))]
    pub fn log_math(x: f64) -> f64 {
        m::log(x)
    }

    #[op(rename(cil = "System.Math::Log10(r8)"))]
    pub fn log10_math(x: f64) -> f64 {
        m::log10(x)
    }

    #[op(rename(cil = "System.Math::Log2(r8)"))]
    pub fn log2_math(x: f64) -> f64 {
        m::log2(x)
    }

    #[op(rename(cil = "System.Math::Sin(r8)"))]
    pub fn sin_math(x: f64) -> f64 {
        m::sin(x)
    }

    #[op(rename(cil = "System.Math::Sinh(r8)"))]
    pub fn sinh_math(x: f64) -> f64 {
        m::sinh(x)
    }

    #[op(rename(cil = "System.Math::Sqrt(r8)"))]
    pub fn sqrt_math(x: f64) -> f64 {
        m::sqrt(x)
    }

    #[op(rename(cil = "System.Math::Tan(r8)"))]
    pub fn tan_math(x: f64) -> f64 {
        m::tan(x)
    }

    #[op(rename(cil = "System.Math::Tanh(r8)"))]
    pub fn tanh_math(x: f64) -> f64 {
        m::tanh(x)
    }

    #[op(rename(cil = "System.Math::Atan2(r8,r8)"))]
    pub fn atan2_math(y: f64, x: f64) -> f64 {
        m::atan2(y, x)
    }

    #[op(rename(cil = "System.Math::Pow(r8,r8)"))]
    pub fn pow_math(y: f64, x: f64) -> f64 {
        m::pow(y, x)
    }

    #[op(rename(cil = "System.Math::FusedMultiplyAdd(r8,r8,r8)"))]
    pub fn fma_math(x: f64, y: f64, z: f64) -> f64 {
        m::fma(x, y, z)
    }

    #[op(rename(cil = "System.Math::ModF(r8,r8*)"))]
    pub fn modf_math(x: f64, int_part: Addr) -> f64 {
        let (frac, int) = m::modf(x);
        // SAFETY: the managed signature passes a pointer to a writable f64.
        unsafe { crate::corelib::mem::write::<f64>(int_part.0, int) };
        frac
    }

    #[op(rename(cil = "System.Math::SinCos(r8,r8*,r8*)"))]
    pub fn sincos_math(x: f64, sin: Addr, cos: Addr) {
        let (s, c) = m::sincos(x);
        // SAFETY: the managed signature passes pointers to writable f64s.
        unsafe {
            crate::corelib::mem::write::<f64>(sin.0, s);
            crate::corelib::mem::write::<f64>(cos.0, c);
        }
    }

    #[op(rename(cil = "System.Math::ReciprocalEstimate(r8)"))]
    pub fn reciprocal_math(x: f64) -> f64 {
        1.0 / x
    }

    #[op(rename(cil = "System.Math::ReciprocalSqrtEstimate(r8)"))]
    pub fn reciprocal_sqrt_math(x: f64) -> f64 {
        1.0 / m::sqrt(x)
    }

    #[op(rename(cil = "System.MathF::Acos(r4)"))]
    pub fn acos_mathf(x: f32) -> f32 {
        m::acosf(x)
    }

    #[op(rename(cil = "System.MathF::Acosh(r4)"))]
    pub fn acosh_mathf(x: f32) -> f32 {
        m::acoshf(x)
    }

    #[op(rename(cil = "System.MathF::Asin(r4)"))]
    pub fn asin_mathf(x: f32) -> f32 {
        m::asinf(x)
    }

    #[op(rename(cil = "System.MathF::Asinh(r4)"))]
    pub fn asinh_mathf(x: f32) -> f32 {
        m::asinhf(x)
    }

    #[op(rename(cil = "System.MathF::Atan(r4)"))]
    pub fn atan_mathf(x: f32) -> f32 {
        m::atanf(x)
    }

    #[op(rename(cil = "System.MathF::Atanh(r4)"))]
    pub fn atanh_mathf(x: f32) -> f32 {
        m::atanhf(x)
    }

    #[op(rename(cil = "System.MathF::Cbrt(r4)"))]
    pub fn cbrt_mathf(x: f32) -> f32 {
        m::cbrtf(x)
    }

    #[op(rename(cil = "System.MathF::Ceiling(r4)"))]
    pub fn ceil_mathf(x: f32) -> f32 {
        m::ceilf(x)
    }

    #[op(rename(cil = "System.MathF::Cos(r4)"))]
    pub fn cos_mathf(x: f32) -> f32 {
        m::cosf(x)
    }

    #[op(rename(cil = "System.MathF::Cosh(r4)"))]
    pub fn cosh_mathf(x: f32) -> f32 {
        m::coshf(x)
    }

    #[op(rename(cil = "System.MathF::Exp(r4)"))]
    pub fn exp_mathf(x: f32) -> f32 {
        m::expf(x)
    }

    #[op(rename(cil = "System.MathF::Floor(r4)"))]
    pub fn floor_mathf(x: f32) -> f32 {
        m::floorf(x)
    }

    #[op(rename(cil = "System.MathF::Log(r4)"))]
    pub fn log_mathf(x: f32) -> f32 {
        m::logf(x)
    }

    #[op(rename(cil = "System.MathF::Log10(r4)"))]
    pub fn log10_mathf(x: f32) -> f32 {
        m::log10f(x)
    }

    #[op(rename(cil = "System.MathF::Log2(r4)"))]
    pub fn log2_mathf(x: f32) -> f32 {
        m::log2f(x)
    }

    #[op(rename(cil = "System.MathF::Sin(r4)"))]
    pub fn sin_mathf(x: f32) -> f32 {
        m::sinf(x)
    }

    #[op(rename(cil = "System.MathF::Sinh(r4)"))]
    pub fn sinh_mathf(x: f32) -> f32 {
        m::sinhf(x)
    }

    #[op(rename(cil = "System.MathF::Sqrt(r4)"))]
    pub fn sqrt_mathf(x: f32) -> f32 {
        m::sqrtf(x)
    }

    #[op(rename(cil = "System.MathF::Tan(r4)"))]
    pub fn tan_mathf(x: f32) -> f32 {
        m::tanf(x)
    }

    #[op(rename(cil = "System.MathF::Tanh(r4)"))]
    pub fn tanh_mathf(x: f32) -> f32 {
        m::tanhf(x)
    }

    #[op(rename(cil = "System.MathF::Atan2(r4,r4)"))]
    pub fn atan2_mathf(y: f32, x: f32) -> f32 {
        m::atan2f(y, x)
    }

    #[op(rename(cil = "System.MathF::Pow(r4,r4)"))]
    pub fn pow_mathf(y: f32, x: f32) -> f32 {
        m::powf(y, x)
    }

    #[op(rename(cil = "System.MathF::FusedMultiplyAdd(r4,r4,r4)"))]
    pub fn fma_mathf(x: f32, y: f32, z: f32) -> f32 {
        m::fmaf(x, y, z)
    }

    #[op(rename(cil = "System.MathF::ModF(r4,r4*)"))]
    pub fn modf_mathf(x: f32, int_part: Addr) -> f32 {
        let (frac, int) = m::modff(x);
        // SAFETY: the managed signature passes a pointer to a writable f32.
        unsafe { crate::corelib::mem::write::<f32>(int_part.0, int) };
        frac
    }

    #[op(rename(cil = "System.MathF::SinCos(r4,r4*,r4*)"))]
    pub fn sincos_mathf(x: f32, sin: Addr, cos: Addr) {
        let (s, c) = m::sincosf(x);
        // SAFETY: the managed signature passes pointers to writable f32s.
        unsafe {
            crate::corelib::mem::write::<f32>(sin.0, s);
            crate::corelib::mem::write::<f32>(cos.0, c);
        }
    }

    #[op(rename(cil = "System.MathF::ReciprocalEstimate(r4)"))]
    pub fn reciprocal_mathf(x: f32) -> f32 {
        1.0 / x
    }

    #[op(rename(cil = "System.MathF::ReciprocalSqrtEstimate(r4)"))]
    pub fn reciprocal_sqrt_mathf(x: f32) -> f32 {
        1.0 / m::sqrtf(x)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<math::Module>(table);
}
