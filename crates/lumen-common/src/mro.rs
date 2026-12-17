//! C3 linearisation of a class hierarchy, independent of how classes are represented.
use alloc::{vec, vec::Vec};

/// The method resolution order of `head`, given the `direct` bases in declaration order and the
/// linearisation of each. `same` decides whether two entries are one class. None when the bases
/// admit no consistent order.
pub fn c3<T: Clone>(
    head: T, direct: &[T], linearised: &[Vec<T>], same: impl Fn(&T, &T) -> bool,
) -> Option<Vec<T>> {
    let mut seqs: Vec<Vec<T>> = linearised.to_vec();
    seqs.push(direct.to_vec());
    let mut result = vec![head];
    loop {
        seqs.retain(|s| !s.is_empty());
        if seqs.is_empty() {
            return Some(result);
        }
        let candidate = seqs.iter().map(|s| &s[0])
            .find(|c| !seqs.iter().any(|t| t[1..].iter().any(|x| same(x, c))))?
            .clone();
        for s in seqs.iter_mut() {
            if same(&s[0], &candidate) {
                s.remove(0);
            }
        }
        result.push(candidate);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eq(a: &u32, b: &u32) -> bool { a == b }

    #[test]
    fn diamond_puts_the_shared_base_last() {
        let b = vec![2, 1, 0];
        let c = vec![3, 1, 0];
        assert_eq!(c3(4, &[2, 3], &[b, c], eq), Some(vec![4, 2, 3, 1, 0]));
    }

    #[test]
    fn inconsistent_order_is_rejected() {
        let x = vec![1, 2];
        let y = vec![2, 1];
        assert_eq!(c3(9, &[1, 2], &[x, y], eq), None);
    }

    #[test]
    fn no_bases_is_just_the_head() {
        assert_eq!(c3(7, &[], &[], eq), Some(vec![7]));
    }
}
