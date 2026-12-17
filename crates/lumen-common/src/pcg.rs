//! PCG32 with a fixed odd increment, and the ranges drawn from it.

pub const INCREMENT: u64 = 105;

pub fn next(state: &mut u64) -> u32 {
    let old = *state;
    *state = old.wrapping_mul(6364136223846793005).wrapping_add(INCREMENT | 1);
    let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
    xorshifted.rotate_right((old >> 59) as u32)
}

/// The state for a seed.
pub fn seeded(seed: u64) -> u64 {
    let mut s = 0u64;
    next(&mut s);
    s = s.wrapping_add(seed);
    next(&mut s);
    s
}

/// A double in `[0, 1)` from 64 random bits.
pub fn unit(state: &mut u64) -> f64 {
    let low = u64::from(next(state));
    let high = u64::from(next(state));
    (low | high << 32) as f64 * (1.0 / 18_446_744_073_709_551_616.0)
}

/// An integer in `1..=n` for a positive `n`.
pub fn up_to(state: &mut u64, n: u32) -> i64 {
    1 + ((u64::from(n) * u64::from(next(state))) >> 32) as i64
}

/// An integer in `low..=high`, or None when the range is empty or covers every u32.
pub fn between(state: &mut u64, low: i32, high: i32) -> Option<i32> {
    if low > high { return None; }
    let span = (high as u32).wrapping_sub(low as u32);
    if span == u32::MAX { return None; }
    let x = (u64::from(span) + 1) * u64::from(next(state));
    Some((i64::from(low) + (x >> 32) as i64) as i32)
}

/// An integer in `a..=b` or `b..=a` over the whole 64-bit range.
pub fn between_any(state: &mut u64, a: i64, b: i64) -> i64 {
    let (low, high) = if a <= b { (a, b) } else { (b, a) };
    if let (Ok(l), Ok(h)) = (i32::try_from(low), i32::try_from(high)) {
        if let Some(n) = between(state, l, h) {
            return i64::from(n);
        }
    }
    let span = (high.wrapping_sub(low) as u64).wrapping_add(1);
    let bits = u64::from(next(state)) | u64::from(next(state)) << 32;
    if span == 0 { bits as i64 } else { low.wrapping_add((bits % span) as i64) }
}

/// The position of the item drawn from `len` items, or None for no items.
pub fn pick(state: &mut u64, len: usize) -> Option<usize> {
    if len == 0 { None } else { Some(next(state) as usize % len) }
}

/// The items in a random order.
pub fn shuffle<T>(state: &mut u64, items: &mut [T]) {
    for i in (1..items.len()).rev() {
        let j = next(state) as usize % (i + 1);
        items.swap(i, j);
    }
}
