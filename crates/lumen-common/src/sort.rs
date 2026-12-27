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

/// Sort using a fallible "left goes after right" comparison. Equivalent
/// elements keep their relative order. No total order is required for safety.
/// On the first error, stop comparing and leave every element in the slice,
/// possibly in a different order. No element is cloned. `Default` supplies
/// a temporary placeholder while moving a run to the merge buffer.
pub fn try_sort_by<T: Default, E>(
    items: &mut [T],
    mut greater: impl FnMut(&T, &T) -> Result<bool, E>,
) -> Result<(), E> {
    let n = items.len();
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
            let descending = greater(&items[start], &items[next])?;
            next += 1;
            while next < n && greater(&items[next - 1], &items[next])? == descending {
                next += 1;
            }
            if descending {
                items[start..next].reverse();
            }
        }
        let end = next.max(start.saturating_add(MIN_RUN).min(n));
        for j in next..end {
            // Find the insertion point: after every element <= items[j] (stability).
            let (mut lo, mut hi) = (start, j);
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if greater(&items[mid], &items[j])? {
                    hi = mid;
                } else {
                    lo = mid + 1;
                }
            }
            items[lo..=j].rotate_right(1);
        }
        if start == 0 && end == n { return Ok(()); }
        ends.push(end);
        start = end;
    }
    let mut buf = alloc::vec::Vec::new();
    while ends.len() > 1 {
        let mut lo = 0;
        let mut written = 0;
        for pair in (0..ends.len()).step_by(2) {
            let mid = ends[pair];
            let hi = ends.get(pair + 1).copied().unwrap_or(n);
            // Already ordered across the seam: nothing to merge.
            if mid < hi && greater(&items[mid - 1], &items[mid])? {
                // Elements are moved, never cloned: the left run goes to `buf` (leaving
                // a placeholder), and `items[lo..b]` always has room for what is left of it.
                buf.clear();
                buf.extend(items[lo..mid].iter_mut().map(core::mem::take));
                let (mut a, mut b, mut k) = (0usize, mid, lo);
                let res = (|| -> Result<(), E> {
                    while a < buf.len() && b < hi {
                        if greater(&buf[a], &items[b])? {
                            items[k] = core::mem::take(&mut items[b]);
                            b += 1;
                        } else {
                            items[k] = core::mem::take(&mut buf[a]);
                            a += 1;
                        }
                        k += 1;
                    }
                    Ok(())
                })();
                // There are exactly as many vacancies as there are
                // unconsumed values from the left. Restore them before
                // propagating an error so the input remains a permutation.
                while a < buf.len() {
                    items[k] = core::mem::take(&mut buf[a]);
                    a += 1;
                    k += 1;
                }
                res?;
            }
            ends[written] = hi;
            written += 1;
            lo = hi;
        }
        ends.truncate(written);
    }
    Ok(())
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
    fn error_at_every_comparison_keeps_all_the_values() {
        // Non-Clone, with a sentinel default that must never reach the callback.
        #[derive(Default)]
        struct Item(usize);
        for fail in 1..1000 {
            let mut items: Vec<_> = (1..=35).map(|i| Item(i * 19 % 35 + 1)).collect();
            let mut count = 0;
            let result = try_sort_by(&mut items, |a, b| {
                assert_ne!(a.0 * b.0, 0);
                count += 1;
                if count == fail {
                    Err(count)
                } else {
                    Ok(a.0 > b.0)
                }
            });
            let mut values: Vec<_> = items.iter().map(|x| x.0).collect();
            if result.is_ok() {
                assert_eq!(values, (1..=35).collect::<Vec<_>>());
                return;
            }
            assert_eq!(result, Err(fail));
            assert_eq!(count, fail);
            values.sort_unstable();
            assert_eq!(values, (1..=35).collect::<Vec<_>>());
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
}
