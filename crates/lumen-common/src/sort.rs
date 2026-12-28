//! Stable ordering for callbacks that can fail or have observable effects.

/// Apply a permutation of the indices: destination `j` takes the old
/// `items[order[j]]`. Following each cycle consumes it, leaving the identity.
pub fn apply_order<T>(items: &mut [T], order: &mut [usize]) {
    assert_eq!(items.len(), order.len());
    for start in 0..order.len() {
        let mut at = start;
        while order[at] != at {
            let from = core::mem::replace(&mut order[at], at);
            if from == start { break; }
            items.swap(at, from);
            at = from;
        }
    }
}

/// Lists of up to this many elements are sorted without memory of their own.
const FEW: usize = 32;

/// Sort using a fallible "left goes after right" comparison. Equivalent
/// elements keep their relative order. No total order is required for safety.
/// On the first error, stop comparing and leave the slice as it was.
pub fn try_sort_by<T, E>(
    items: &mut [T],
    mut greater: impl FnMut(&T, &T) -> Result<bool, E>,
) -> Result<(), E> {
    let n = items.len();
    let (mut few, mut many);
    let order = if n <= FEW {
        few = [0; FEW];
        &mut few[..n]
    } else {
        many = alloc::vec![0; n];
        &mut many[..]
    };
    arrange(order, |a, b| greater(&items[a], &items[b]))?;
    apply_order(items, order);
    Ok(())
}

/// The positions of `n` elements in the order that [`try_sort_by`] gives them. `greater` compares
/// the elements at two positions.
pub fn try_order<E>(n: usize, greater: impl FnMut(usize, usize) -> Result<bool, E>) -> Result<alloc::vec::Vec<usize>, E> {
    let mut order = alloc::vec![0; n];
    arrange(&mut order, greater)?;
    Ok(order)
}

fn arrange<E>(order: &mut [usize], mut greater: impl FnMut(usize, usize) -> Result<bool, E>) -> Result<(), E> {
    let n = order.len();
    for (at, place) in order.iter_mut().enumerate() { *place = at; }
    if n < 2 {
        return Ok(());
    }
    // Keep natural runs whole and extend only short ones by binary insertion.
    // A descending run must be strict: reversing equal neighbors would lose stability.
    const MIN_RUN: usize = 16;
    let mut ends = alloc::vec::Vec::new();
    let mut start = 0;
    while start < n {
        let mut next = start + 1;
        if next < n {
            let descending = greater(start, next)?;
            next += 1;
            while next < n && greater(next - 1, next)? == descending {
                next += 1;
            }
            if descending {
                order[start..next].reverse();
            }
        }
        let end = next.max(start.saturating_add(MIN_RUN).min(n));
        for j in next..end {
            // Find the insertion point: after every element <= the one at j (stability).
            let (mut lo, mut hi) = (start, j);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if greater(order[mid], j)? {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            order.copy_within(lo..j, lo + 1);
            order[lo] = j;
        }
        if start == 0 && end == n { return Ok(()); }
        ends.push(end);
        start = end;
    }
    let mut left = alloc::vec::Vec::new();
    while ends.len() > 1 {
        let mut lo = 0;
        let mut written = 0;
        for pair in (0..ends.len()).step_by(2) {
            let mid = ends[pair];
            let hi = ends.get(pair + 1).copied().unwrap_or(n);
            // Already ordered across the seam: nothing to merge.
            if mid < hi && greater(order[mid - 1], order[mid])? {
                left.clear();
                left.extend_from_slice(&order[lo..mid]);
                let (mut a, mut b, mut k) = (0, mid, lo);
                while a < left.len() && b < hi {
                    let (x, y) = (left[a], order[b]);
                    // Which side comes next cannot be predicted, so nothing jumps by it.
                    let right = greater(x, y)?;
                    order[k] = if right { y } else { x };
                    a += usize::from(!right);
                    b += usize::from(right);
                    k += 1;
                }
                let rest = &left[a..];
                order[k..k + rest.len()].copy_from_slice(rest);
            }
            ends[written] = hi;
            written += 1;
            lo = hi;
        }
        ends.truncate(written);
    }
    Ok(())
}

/// A number that is in the same order for two integers as their decimal texts are. Covers the integers that a
/// double holds exactly.
pub fn digits_order(n: i64) -> u64 {
    const MOST: u32 = 16;
    let size = n.unsigned_abs();
    debug_assert!(size <= 1 << 53);
    let digits = size.checked_ilog10().unwrap_or(0) + 1;
    // The first digit decides, then the next. Of two texts that begin alike the shorter comes first, and a minus
    // comes before every digit.
    u64::from(n >= 0) << 63 | size * 10u64.pow(MOST - digits) << 5 | u64::from(digits)
}

#[cfg(test)]
mod tests {
    use super::try_sort_by;
    use alloc::vec::Vec;

    #[test]
    fn a_sorted_order_moves_each_cycle_once() {
        for n in 0..140 {
            let mut items: Vec<_> = (0..n).collect();
            let mut order = items.clone();
            order.sort_by_key(|i| (i * 13 + 7) % 11);
            let expected = order.clone();
            super::apply_order(&mut items, &mut order);
            assert_eq!(items, expected);
            assert!(order.iter().copied().eq(0..n));
        }
    }

    #[test]
    fn one_comparison_per_neighbor_for_a_single_run() {
        for mut items in [(0..1000).collect::<Vec<_>>(), (0..1000).rev().collect(), alloc::vec![3; 1000]] {
            let mut calls = 0;
            try_sort_by(&mut items, |a, b| {
                calls += 1;
                Ok::<_, ()>(a > b)
            }).unwrap();
            assert_eq!(calls, items.len() - 1);
            assert!(items.is_sorted());
        }
    }

    #[test]
    fn equal_neighbors_end_descending_runs_without_reversing_ties() {
        let mut items: Vec<_> = (0..171).map(|i| (100 - i / 37 * 11 - (i % 37).min(35), i)).collect();
        let mut expected = items.clone();
        expected.sort_by_key(|v| v.0);
        try_sort_by(&mut items, |a, b| Ok::<_, ()>(a.0 > b.0)).unwrap();
        assert_eq!(items, expected);
    }

    #[test]
    fn equal_keys_stay_in_order_across_partial_runs() {
        for n in 0..140 {
            let mut items: Vec<_> = (0..n).map(|i| ((i * 13 + 7) % 11, i)).collect();
            let mut expected = items.clone();
            expected.sort_by_key(|pair| pair.0);
            try_sort_by(&mut items, |a, b| Ok::<_, ()>(a.0 > b.0)).unwrap();
            assert_eq!(items, expected);
        }
    }

    #[test]
    fn an_error_at_any_comparison_leaves_the_items_as_they_were() {
        struct Item(usize);
        for fail in 1..1000 {
            let before: Vec<_> = (1..=35).map(|i| i * 19 % 35 + 1).collect();
            let mut items: Vec<_> = before.iter().map(|&i| Item(i)).collect();
            let mut count = 0;
            let result = try_sort_by(&mut items, |a, b| {
                count += 1;
                if count == fail {
                    Err(count)
                } else {
                    Ok(a.0 > b.0)
                }
            });
            let values: Vec<_> = items.iter().map(|x| x.0).collect();
            if result.is_ok() {
                assert_eq!(values, (1..=35).collect::<Vec<_>>());
                return;
            }
            assert_eq!(result, Err(fail));
            assert_eq!(count, fail);
            assert_eq!(values, before);
        }
        panic!("no complete sort");
    }

    #[test]
    fn inconsistent_comparison_is_bounded_and_keeps_a_permutation() {
        let mut items: Vec<_> = (0..73).collect();
        let mut calls = 0;
        try_sort_by(&mut items, |_, _| {
            calls += 1;
            Ok::<_, ()>(calls % 3 != 0)
        })
        .unwrap();
        assert!(calls < 1000);
        items.sort_unstable();
        assert_eq!(items, (0..73).collect::<Vec<_>>());
    }

    #[test]
    fn an_order_of_positions_sorts_what_they_stand_for() {
        let words = ["b", "a", "c", "a"];
        assert_eq!(super::try_order(4, |a, b| Ok::<_, ()>(words[a] > words[b])), Ok(alloc::vec![1, 3, 0, 2]));
    }

    #[test]
    fn integers_are_in_the_order_of_their_digits() {
        const MOST: i64 = 1 << 53;
        let mut numbers = alloc::vec![0, 1, 9, 10, 11, 100, 101, 12, 2, 20, 99, 999, MOST, MOST - 1, 900, 9_007];
        numbers.extend(numbers.clone().iter().map(|n| -n));
        for &a in &numbers {
            for &b in &numbers {
                assert_eq!(super::digits_order(a).cmp(&super::digits_order(b)), alloc::format!("{a}").cmp(&alloc::format!("{b}")), "{a} {b}");
            }
        }
    }
}
