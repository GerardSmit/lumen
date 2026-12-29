//! Scalar math shared by language runtimes: floored remainders, wrapping, snapping and easing.

/// The remainder of `a / b` with the sign of `b`, or None for a zero divisor.
pub fn floor_mod_int(a: i64, b: i64) -> Option<i64> {
    if b == 0 {
        return None;
    }
    let v = a.wrapping_rem(b);
    Some(if (v < 0 && b > 0) || (v > 0 && b < 0) { v.wrapping_add(b) } else { v })
}

/// The remainder of `a / b` with the sign of `b`.
pub fn floor_mod(a: f64, b: f64) -> f64 {
    let v = crate::float::fmod(a, b);
    if (v < 0.0 && b > 0.0) || (v > 0.0 && b < 0.0) { v + b } else { v }
}

/// `value` brought into `min..max` by repeating the range.
pub fn wrap_int(value: i64, min: i64, max: i64) -> i64 {
    let range = max.wrapping_sub(min);
    if range == 0 {
        return min;
    }
    min.wrapping_add(floor_mod_int(value.wrapping_sub(min), range).unwrap_or(0))
}

/// `value` brought into `min..max` by repeating the range.
pub fn wrap(value: f64, min: f64, max: f64) -> f64 {
    let range = max - min;
    if range == 0.0 { min } else { min + floor_mod(value - min, range) }
}

/// `x` rounded to the nearest multiple of `step`; a zero step leaves it.
pub fn snap(x: f64, step: f64) -> f64 {
    if step != 0.0 { libm::floor(x / step + 0.5) * step } else { x }
}

/// Where `value` lies between `from` and `to`, as a fraction.
pub fn inverse_lerp(from: f64, to: f64, value: f64) -> f64 {
    (value - from) / (to - from)
}

/// The cubic Hermite step of `x` between two edges.
pub fn smooth_step(from: f64, to: f64, x: f64) -> f64 {
    if from == to {
        return if x < from { 0.0 } else { 1.0 };
    }
    let s = ((x - from) / (to - from)).clamp(0.0, 1.0);
    s * s * (3.0 - 2.0 * s)
}

/// `from` moved toward `to` by at most `delta`.
pub fn move_toward(from: f64, to: f64, delta: f64) -> f64 {
    if libm::fabs(to - from) <= delta {
        to
    } else {
        from + libm::copysign(1.0, to - from) * delta
    }
}

/// `x` in `0..=1` shaped by an easing curve: a positive curve eases in, a negative one in and out.
pub fn ease(x: f64, curve: f64) -> f64 {
    let x = x.clamp(0.0, 1.0);
    if curve > 0.0 {
        if curve < 1.0 { 1.0 - libm::pow(1.0 - x, 1.0 / curve) } else { libm::pow(x, curve) }
    } else if curve < 0.0 {
        if x < 0.5 {
            libm::pow(x * 2.0, -curve) * 0.5
        } else {
            (1.0 - libm::pow(1.0 - (x - 0.5) * 2.0, -curve)) * 0.5 + 0.5
        }
    } else {
        0.0
    }
}

/// `value` bouncing back and forth between 0 and `length`.
pub fn ping_pong(value: f64, length: f64) -> f64 {
    if length != 0.0 { libm::fabs(floor_mod(value - length, length * 2.0) - length) } else { 0.0 }
}

/// The cubic interpolation between `from` and `to` given the points before and after them.
pub fn cubic_interpolate(from: f64, to: f64, pre: f64, post: f64, weight: f64) -> f64 {
    0.5 * ((from * 2.0)
        + (-pre + to) * weight
        + (2.0 * pre - 5.0 * from + 4.0 * to - post) * (weight * weight)
        + (-pre + 3.0 * from - 3.0 * to + post) * (weight * weight * weight))
}

/// The smallest power of two that is at least `x`, or 0 for a number below 1.
pub fn nearest_power_of_two(x: i64) -> i64 {
    if x <= 0 { 0 } else { (x as u64).next_power_of_two() as i64 }
}

/// The number of digits after the point of a step written in decimal.
pub fn step_decimals(step: f64) -> i64 {
    let text = alloc::format!("{step}");
    match text.find('.') {
        Some(i) => (text.len() - i - 1) as i64,
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floored_remainders_follow_the_divisor() {
        assert_eq!(floor_mod_int(-1, 3), Some(2));
        assert_eq!(floor_mod_int(1, 0), None);
        assert_eq!(wrap_int(7, 0, 5), 2);
        assert_eq!(wrap(-0.5, 0.0, 5.0), 4.5);
    }

    #[test]
    fn snapping_and_easing() {
        assert_eq!(snap(7.0, 5.0), 5.0);
        assert_eq!(ping_pong(3.0, 2.0), 1.0);
        assert_eq!(step_decimals(0.25), 2);
        assert_eq!(nearest_power_of_two(5), 8);
    }
}
