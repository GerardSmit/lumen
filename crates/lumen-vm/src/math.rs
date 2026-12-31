//! Optional freestanding math wrappers. Each symbol can be discarded separately.
//! The compiler reads the same names and arities without linking the library.
//! LLVM libcalls on the program object use this private prefix too. The host
//! SDK keeps its own math ABI.

/// The functions of the `libm` crate, or those of the platform's own library where every program is linked with
/// that anyway: they are faster, and give what the interpreter gives there. All code of the runtime takes them
/// from here, so that a function has the same result however it is called.
pub mod functions {
    pub use libm::*;
    #[cfg(feature = "aot-number-math")]
    pub use lumen_common::arithmetic::fmod;

    macro_rules! system {
        ($($name:ident, $single:ident ($($x:ident),+);)+) => {
            #[cfg(target_vendor = "apple")]
            pub use system::{$($name, $single),+};

            #[cfg(target_vendor = "apple")]
            mod system {
                mod c {
                    unsafe extern "C" {
                        $(pub safe fn $name($($x: f64),+) -> f64; pub safe fn $single($($x: f32),+) -> f32;)+
                    }
                }
                $(
                    #[inline(always)]
                    pub fn $name($($x: f64),+) -> f64 { c::$name($($x),+) }
                    #[inline(always)]
                    pub fn $single($($x: f32),+) -> f32 { c::$single($($x),+) }
                )+
            }
        };
    }

    system! {
        sin, sinf(x); cos, cosf(x); tan, tanf(x); asin, asinf(x); acos, acosf(x); atan, atanf(x);
        atan2, atan2f(y, x); sinh, sinhf(x); cosh, coshf(x); tanh, tanhf(x);
        asinh, asinhf(x); acosh, acoshf(x); atanh, atanhf(x);
        exp, expf(x); exp2, exp2f(x); expm1, expm1f(x); log, logf(x); log2, log2f(x); log10, log10f(x); log1p, log1pf(x);
        pow, powf(x, y); cbrt, cbrtf(x); hypot, hypotf(x, y);
    }
}

macro_rules! math {
    ($group:ident, $feature:literal, $ty:ty,
     $($name:ident ($($x:ident),+) $(=> $body:expr)?),+ $(,)?) => {
        $(
            #[cfg(feature = $feature)]
            #[export_name = concat!("lumen_math_", stringify!($name))]
            pub extern "C" fn $name($($x: $ty),+) -> $ty {
                math!(@body $name($($x),+) $(=> $body)?)
            }
        )+

    };
    (@body $name:ident($($x:ident),+) => $body:expr) => { $body };
    (@body $name:ident($($x:ident),+)) => { functions::$name($($x),+) };
}

math!(double, "aot-math", f64, floor(x), ceil(x), roundeven(x), round(x), trunc(x), sqrt(x),
      fabs(x), fmod(x, y), remainder(x, y), pow(x, y), sin(x), cos(x),
      tan(x), asin(x), acos(x), atan(x), atan2(x, y),
      // The usual algorithm misses the last bit of this one.
      exp(x) => if x == 1.0 { core::f64::consts::E } else { functions::exp(x) }, log(x),
      log2(x), log10(x), copysign(x, y), fmin(x, y), fmax(x, y),
      expm1(x), log1p(x), cbrt(x), sinh(x), cosh(x), tanh(x),
      asinh(x), acosh(x), atanh(x), hypot(x, y),
      minimum(x, y) => crate::numeric::Extremum::Min.ieee_f64(x, y),
      maximum(x, y) => crate::numeric::Extremum::Max.ieee_f64(x, y));
math!(single, "aot-math", f32, floorf(x), ceilf(x), roundevenf(x), roundf(x), truncf(x), sqrtf(x),
      fabsf(x), fmodf(x, y), remainderf(x, y), powf(x, y), sinf(x), cosf(x),
      tanf(x), asinf(x), acosf(x), atanf(x), atan2f(x, y), expf(x), logf(x),
      log2f(x), log10f(x), copysignf(x, y), fminf(x, y), fmaxf(x, y));

#[cfg(feature = "aot-number-math")]
use lumen_common::ecma_math;

math!(number, "aot-number-math", f64,
      round_half_up(x) => ecma_math::round(x, functions::floor),
      sign(x) => ecma_math::sign(x),
      clz32(x) => ecma_math::clz32(x),
      imul(x, y) => ecma_math::imul(x, y),
      hypot_scaled(x, y) => ecma_math::hypot(&[x, y], functions::sqrt),
      pow_indefinite(x, y) => ecma_math::pow(x, y, functions::pow));
math!(time, "aot-time-math", f64,
      time_field(time, which) => lumen_common::time_value::numbered_field(time, which));
