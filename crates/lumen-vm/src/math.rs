//! Optional freestanding math wrappers. Each symbol can be discarded separately.
//! The compiler reads the same names and arities without linking the library.
//! LLVM libcalls on the program object use this private prefix too. The host
//! SDK keeps its own math ABI.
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
    (@body $name:ident($($x:ident),+)) => { libm::$name($($x),+) };
}

math!(double, "aot-math", f64, floor(x), ceil(x), roundeven(x), round(x), trunc(x), sqrt(x),
      fabs(x), fmod(x, y), remainder(x, y), pow(x, y), sin(x), cos(x),
      tan(x), asin(x), acos(x), atan(x), atan2(x, y), exp(x), log(x),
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
      round_half_up(x) => ecma_math::round(x, libm::floor),
      sign(x) => ecma_math::sign(x),
      clz32(x) => ecma_math::clz32(x),
      imul(x, y) => ecma_math::imul(x, y),
      hypot_scaled(x, y) => ecma_math::hypot(&[x, y], libm::sqrt),
      pow_indefinite(x, y) => ecma_math::pow(x, y, libm::pow));
