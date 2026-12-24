//! Sine and cosine that a code generator can compute in place with the same bits: for angles of an
//! everyday size both are one sequence of IEEE operations for each kind of quarter, over the
//! constants here (those of FreeBSD's msun). Other angles are the `libm` crate's.

/// 2 / pi.
pub const PER_QUARTER: f64 = 6.36619772367581382433e-01;
/// The first 33 bits of pi / 2, and the rest.
pub const QUARTER: f64 = 1.57079632673412561417e+00;
pub const QUARTER_REST: f64 = 6.07710050650619224932e-11;
/// Angles from here on are not reduced in place: with fewer quarters the product with [`QUARTER`] is
/// exact.
pub const LARGE: f64 = 1048576.0;
/// What has to be left of an angle, as a part of it, for enough of its bits to be left.
pub const LEAST_LEFT: f64 = 1.0 / 16777216.0;
/// The polynomial of the sine on a quarter around zero, from the third power on.
pub const SINE: [f64; 6] = [
    -1.66666666666666324348e-01,
    8.33333333332248946124e-03,
    -1.98412698298579493134e-04,
    2.75573137070700676789e-06,
    -2.50507602534068634195e-08,
    1.58969099521155010221e-10,
];
/// That of the cosine, from the fourth power on.
pub const COSINE: [f64; 6] = [
    4.16666666666666019037e-02,
    -1.38888888888741095749e-03,
    2.48015872894767294178e-05,
    -2.75573143513906633035e-07,
    2.08757232129817482790e-09,
    -1.13596475577881948265e-11,
];

/// `x` as a number of quarter turns and what is left of it, in two parts.
#[inline(always)]
fn reduce(x: f64) -> Option<(i32, f64, f64)> {
    let n = (x * PER_QUARTER).round_ties_even();
    let r = x - n * QUARTER;
    let rest = n * QUARTER_REST;
    let y = r - rest;
    let size = x.abs();
    (size < LARGE && y.abs() >= size * LEAST_LEFT).then(|| (n as i32, y, (r - y) - rest))
}

#[inline(always)]
fn sine_part(y: f64, tail: f64) -> f64 {
    let z = y * y;
    let w = z * z;
    let r = SINE[1] + z * (SINE[2] + z * SINE[3]) + z * w * (SINE[4] + z * SINE[5]);
    let v = z * y;
    y - ((z * (0.5 * tail - v * r) - tail) - v * SINE[0])
}

#[inline(always)]
fn cosine_part(y: f64, tail: f64) -> f64 {
    let z = y * y;
    let w = z * z;
    let r = z * (COSINE[0] + z * (COSINE[1] + z * COSINE[2])) + w * w * (COSINE[3] + z * (COSINE[4] + z * COSINE[5]));
    let half = 0.5 * z;
    let one = 1.0 - half;
    one + (((1.0 - one) - half) + (z * r - y * tail))
}

/// The sine of `x` radians.
pub fn sin(x: f64) -> f64 {
    let Some((n, y, tail)) = reduce(x) else { return libm::sin(x) };
    let part = if n & 1 == 0 { sine_part(y, tail) } else { cosine_part(y, tail) };
    if n & 2 == 0 { part } else { -part }
}

/// The cosine of `x` radians.
pub fn cos(x: f64) -> f64 {
    let Some((n, y, tail)) = reduce(x) else { return libm::cos(x) };
    let part = if n & 1 == 0 { cosine_part(y, tail) } else { sine_part(y, tail) };
    if (n + 1) & 2 == 0 { part } else { -part }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn close_to_the_library_at_every_size() {
        let near = |a: f64, b: f64| (a.to_bits() as i64 - b.to_bits() as i64).abs() <= 1;
        for k in 0..200_000 {
            let x = (k as f64 - 100_000.0) * 0.013_7;
            for x in [x, x * 1e3, x * 1e-6] {
                assert!(near(sin(x), libm::sin(x)), "sin {x}");
                assert!(near(cos(x), libm::cos(x)), "cos {x}");
            }
        }
    }

    #[test]
    fn special_angles() {
        assert_eq!(sin(-0.0).to_bits(), (-0.0f64).to_bits());
        assert_eq!((sin(0.0), cos(0.0), cos(-0.0)), (0.0, 1.0, 1.0));
        assert!(sin(f64::INFINITY).is_nan() && cos(f64::NAN).is_nan());
        assert_eq!(sin(core::f64::consts::PI), libm::sin(core::f64::consts::PI));
    }
}
