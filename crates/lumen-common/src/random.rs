//! The subtractive generator behind .NET's seeded `System.Random`.

/// Fifty-six words, then the two cursors.
pub const STATE: usize = 58;
const MSEED: i32 = 161_803_398;

pub fn seeded(seed: i32) -> [i32; STATE] {
    let mut a = [0i32; STATE];
    let subtraction = if seed == i32::MIN { i32::MAX } else { seed.abs() };
    let mut mj = MSEED - subtraction;
    a[55] = mj;
    let mut mk = 1i32;
    let mut ii = 0usize;
    for _ in 1..55 {
        ii += 21;
        if ii >= 55 { ii -= 55; }
        a[ii] = mk;
        mk = mj.wrapping_sub(mk);
        if mk < 0 { mk = mk.wrapping_add(i32::MAX); }
        mj = a[ii];
    }
    for _ in 1..5 {
        for i in 1..56 {
            let mut n = i + 30;
            if n >= 55 { n -= 55; }
            a[i] = a[i].wrapping_sub(a[1 + n]);
            if a[i] < 0 { a[i] = a[i].wrapping_add(i32::MAX); }
        }
    }
    a[56] = 0;
    a[57] = 21;
    a
}

pub fn internal_sample(s: &mut [i32; STATE]) -> i32 {
    let mut next = s[56] + 1;
    if next >= 56 { next = 1; }
    let mut nextp = s[57] + 1;
    if nextp >= 56 { nextp = 1; }
    let mut value = s[next as usize].wrapping_sub(s[nextp as usize]);
    if value == i32::MAX { value -= 1; }
    if value < 0 { value = value.wrapping_add(i32::MAX); }
    s[next as usize] = value;
    s[56] = next;
    s[57] = nextp;
    value
}

pub fn sample(s: &mut [i32; STATE]) -> f64 {
    f64::from(internal_sample(s)) * (1.0 / f64::from(i32::MAX))
}

fn large_range_sample(s: &mut [i32; STATE]) -> f64 {
    let mut result = internal_sample(s);
    if internal_sample(s) % 2 == 0 { result = -result; }
    (f64::from(result) + f64::from(i32::MAX - 1)) / (2.0 * f64::from(i32::MAX as u32) - 1.0)
}

/// `Next(min, max)` for `min <= max`.
pub fn between(s: &mut [i32; STATE], min: i32, max: i32) -> i32 {
    let range = i64::from(max) - i64::from(min);
    if range <= i64::from(i32::MAX) {
        (sample(s) * range as f64) as i32 + min
    } else {
        (large_range_sample(s) * range as f64) as i64 as i32 + min
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_sequence() {
        let mut s = seeded(42);
        assert_eq!(internal_sample(&mut s), 1_434_747_710);
    }
}
