//! The libm functions the special functions use, spelled as the `std` methods. Where there is no
//! `std` they come from the `libm` crate, so one body serves hosted and freestanding builds.

pub(super) trait Libm: Sized {
    fn exp(self) -> f64;
    fn ln(self) -> f64;
    fn powf(self, exponent: f64) -> f64;
    fn sin(self) -> f64;
    fn cos(self) -> f64;
    fn floor(self) -> f64;
    fn round(self) -> f64;
    fn mul_add(self, a: f64, b: f64) -> f64;
    fn copysign(self, sign: f64) -> f64;
    fn abs(self) -> f64;
}

impl Libm for f64 {
    fn exp(self) -> f64 { libm::exp(self) }
    fn ln(self) -> f64 { libm::log(self) }
    fn powf(self, exponent: f64) -> f64 { libm::pow(self, exponent) }
    fn sin(self) -> f64 { libm::sin(self) }
    fn cos(self) -> f64 { libm::cos(self) }
    fn floor(self) -> f64 { libm::floor(self) }
    fn round(self) -> f64 { libm::round(self) }
    fn mul_add(self, a: f64, b: f64) -> f64 { libm::fma(self, a, b) }
    fn copysign(self, sign: f64) -> f64 { libm::copysign(self, sign) }
    fn abs(self) -> f64 { libm::fabs(self) }
}
