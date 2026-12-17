//! Stable ordering for callbacks that can fail or have observable effects.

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
    // Binary insertion sort of small runs (fewest comparisons for short runs).
    const RUN: usize = 8;
    let mut start = 0;
    while start < n {
        let end = start.saturating_add(RUN).min(n);
        for j in start + 1..end {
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
        start = end;
    }
    let mut buf = alloc::vec::Vec::new();
    let mut width = RUN;
    while width < n {
        let mut lo = 0;
        while n - lo > width {
            let mid = lo + width;
            let hi = mid + width.min(n - mid);
            // Already ordered across the seam: nothing to merge.
            if greater(&items[mid - 1], &items[mid])? {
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
            lo = hi;
        }
        width = width.saturating_mul(2);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::try_sort_by;
    use alloc::vec::Vec;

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
