//! Span search and comparison kernels with the semantics of CoreLib's `SpanHelpers`.
//!
//! The interpreter runs `SpanHelpers`' scalar fallback loops (`Vector128.IsHardwareAccelerated` is
//! false), so a CIL runtime replaces the hot ones by these. They take slices; the runtime hands them
//! views of its arrays. Bytes go through `search` (memchr) and `scan`, `char` through `scan`'s
//! UTF-16 kernels; the other widths use the compiler's iterator loops. Results are positions
//! (`None` is .NET's -1).

use lumen_common::search;

/// An element type `SpanHelpers` is instantiated over (`byte`, `char`, `int`, ...).
pub trait Elem: Copy + Eq + Ord {
    fn find(hay: &[Self], v: Self) -> Option<usize> {
        hay.iter().position(|x| *x == v)
    }

    fn rfind(hay: &[Self], v: Self) -> Option<usize> {
        hay.iter().rposition(|x| *x == v)
    }

    /// `CompareTo` of two elements as .NET computes it: the difference for types narrower than
    /// `int`, the sign for the others.
    fn diff(a: Self, b: Self) -> i32;

    fn find2(hay: &[Self], a: Self, b: Self) -> Option<usize> {
        hay.iter().position(|x| *x == a || *x == b)
    }

    fn find3(hay: &[Self], a: Self, b: Self, c: Self) -> Option<usize> {
        hay.iter().position(|x| *x == a || *x == b || *x == c)
    }

    fn rfind2(hay: &[Self], a: Self, b: Self) -> Option<usize> {
        hay.iter().rposition(|x| *x == a || *x == b)
    }

    fn rfind3(hay: &[Self], a: Self, b: Self, c: Self) -> Option<usize> {
        hay.iter().rposition(|x| *x == a || *x == b || *x == c)
    }

    /// A non-empty `needle` in `hay`.
    fn find_seq(hay: &[Self], needle: &[Self]) -> Option<usize> {
        let (&first, rest) = needle.split_first()?;
        let last_start = hay.len().checked_sub(needle.len())?;
        let mut from = 0;
        while from <= last_start {
            let at = from + Self::find(&hay[from..=last_start], first)?;
            if hay[at + 1..at + needle.len()] == *rest {
                return Some(at);
            }
            from = at + 1;
        }
        None
    }

    fn common_prefix(a: &[Self], b: &[Self]) -> usize {
        a.iter().zip(b).take_while(|(x, y)| x == y).count()
    }
}

macro_rules! elem_narrow {
    ($($t:ty),*) => {$(impl Elem for $t { fn diff(a: Self, b: Self) -> i32 { a as i32 - b as i32 } })*};
}
macro_rules! elem_wide {
    ($($t:ty),*) => {$(impl Elem for $t { fn diff(a: Self, b: Self) -> i32 { (a > b) as i32 - (a < b) as i32 } })*};
}
elem_narrow!(i8, i16);

impl Elem for u16 {
    fn find(hay: &[u16], v: u16) -> Option<usize> {
        lumen_common::scan::utf16_find(hay, &[v])
    }

    fn find_seq(hay: &[u16], needle: &[u16]) -> Option<usize> {
        lumen_common::scan::utf16_find(hay, needle)
    }

    fn diff(a: u16, b: u16) -> i32 {
        a as i32 - b as i32
    }
}
elem_wide!(u32, u64, i32, i64);

impl Elem for u8 {
    fn find(hay: &[u8], v: u8) -> Option<usize> {
        search::memchr(v, hay)
    }

    fn rfind(hay: &[u8], v: u8) -> Option<usize> {
        search::memrchr(v, hay)
    }

    fn diff(a: u8, b: u8) -> i32 {
        a as i32 - b as i32
    }

    fn find2(hay: &[u8], a: u8, b: u8) -> Option<usize> {
        search::memchr2(a, b, hay)
    }

    fn find3(hay: &[u8], a: u8, b: u8, c: u8) -> Option<usize> {
        search::memchr3(a, b, c, hay)
    }

    fn rfind2(hay: &[u8], a: u8, b: u8) -> Option<usize> {
        search::memrchr2(a, b, hay)
    }

    fn rfind3(hay: &[u8], a: u8, b: u8, c: u8) -> Option<usize> {
        search::memrchr3(a, b, c, hay)
    }

    fn find_seq(hay: &[u8], needle: &[u8]) -> Option<usize> {
        search::find(hay, needle)
    }

    fn common_prefix(a: &[u8], b: &[u8]) -> usize {
        lumen_common::scan::common_prefix(a, b)
    }
}

pub fn index_of<T: Elem>(hay: &[T], v: T) -> Option<usize> {
    T::find(hay, v)
}

pub fn last_index_of<T: Elem>(hay: &[T], v: T) -> Option<usize> {
    T::rfind(hay, v)
}

pub fn contains<T: Elem>(hay: &[T], v: T) -> bool {
    T::find(hay, v).is_some()
}

pub fn count<T: Elem>(hay: &[T], v: T) -> usize {
    hay.iter().filter(|x| **x == v).count()
}

pub fn index_of_any2<T: Elem>(hay: &[T], a: T, b: T) -> Option<usize> {
    T::find2(hay, a, b)
}

pub fn index_of_any3<T: Elem>(hay: &[T], a: T, b: T, c: T) -> Option<usize> {
    T::find3(hay, a, b, c)
}

pub fn last_index_of_any2<T: Elem>(hay: &[T], a: T, b: T) -> Option<usize> {
    T::rfind2(hay, a, b)
}

pub fn last_index_of_any3<T: Elem>(hay: &[T], a: T, b: T, c: T) -> Option<usize> {
    T::rfind3(hay, a, b, c)
}

/// `IndexOfAny(values)` for any number of values.
pub fn index_of_any<T: Elem>(hay: &[T], values: &[T]) -> Option<usize> {
    hay.iter().position(|x| values.contains(x))
}

pub fn last_index_of_any<T: Elem>(hay: &[T], values: &[T]) -> Option<usize> {
    hay.iter().rposition(|x| values.contains(x))
}

/// `IndexOfAnyExcept(v)`: the first element that is not `v`.
pub fn index_of_any_except<T: Elem>(hay: &[T], v: T) -> Option<usize> {
    hay.iter().position(|x| *x != v)
}

pub fn last_index_of_any_except<T: Elem>(hay: &[T], v: T) -> Option<usize> {
    hay.iter().rposition(|x| *x != v)
}

/// `IndexOfAnyInRange(low, high)`: the first element in `low..=high`.
pub fn index_of_any_in_range<T: Elem>(hay: &[T], low: T, high: T) -> Option<usize> {
    hay.iter().position(|x| *x >= low && *x <= high)
}

/// `IndexOf(span, value)` for a sequence; the empty sequence is found at 0.
pub fn index_of_seq<T: Elem>(hay: &[T], needle: &[T]) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    T::find_seq(hay, needle)
}

/// `LastIndexOf(span, value)` for a sequence; the empty sequence is found at `hay.len()`.
pub fn last_index_of_seq<T: Elem>(hay: &[T], needle: &[T]) -> Option<usize> {
    let Some((&first, rest)) = needle.split_first() else {
        return Some(hay.len());
    };
    if needle.len() > hay.len() {
        return None;
    }
    let mut end = hay.len() - needle.len() + 1;
    while end > 0 {
        let at = T::rfind(&hay[..end], first)?;
        if hay[at + 1..at + needle.len()] == *rest {
            return Some(at);
        }
        end = at;
    }
    None
}

pub fn sequence_equal<T: Elem>(a: &[T], b: &[T]) -> bool {
    a == b
}

/// The length of the common prefix of `a` and `b` (`CommonPrefixLength`).
pub fn common_prefix_len<T: Elem>(a: &[T], b: &[T]) -> usize {
    T::common_prefix(a, b)
}

/// `SequenceCompareTo`: the `CompareTo` of the first differing pair, else the length difference.
pub fn sequence_compare<T: Elem>(a: &[T], b: &[T]) -> i32 {
    let n = common_prefix_len(a, b);
    if n < a.len() && n < b.len() {
        T::diff(a[n], b[n])
    } else {
        (a.len() as i64 - b.len() as i64).clamp(i32::MIN as i64, i32::MAX as i64) as i32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn single_value_searches() {
        assert_eq!(index_of(b"hello", b'l'), Some(2));
        assert_eq!(last_index_of(b"hello", b'l'), Some(3));
        assert_eq!(index_of(&w("héllo"), 'l' as u16), Some(2));
        assert_eq!(last_index_of(&[1i32, 2, 1], 1), Some(2));
        assert!(!contains(&[1u64, 2], 3));
        assert_eq!(count(&w("banana"), 'a' as u16), 3);
        assert_eq!(index_of::<u8>(&[], 0), None);
    }

    #[test]
    fn any_and_except() {
        assert_eq!(index_of_any2(b"abcdef", b'd', b'c'), Some(2));
        assert_eq!(index_of_any3(&w("abcdef"), 'f' as u16, 'x' as u16, 'e' as u16), Some(4));
        assert_eq!(last_index_of_any2(b"abcabc", b'a', b'b'), Some(4));
        assert_eq!(last_index_of_any3(b"abcabc", b'a', b'b', b'c'), Some(5));
        assert_eq!(index_of_any(b"abc", b"zc"), Some(2));
        assert_eq!(index_of_any(b"abc", b""), None);
        assert_eq!(index_of_any_except(b"aaab", b'a'), Some(3));
        assert_eq!(last_index_of_any_except(b"baaa", b'a'), Some(0));
        assert_eq!(index_of_any_except(b"aaa", b'a'), None);
        assert_eq!(index_of_any_in_range(b"ab5cd", b'0', b'9'), Some(2));
    }

    #[test]
    fn sequence_search() {
        assert_eq!(index_of_seq(b"abcabcabd", b"abd"), Some(6));
        assert_eq!(index_of_seq(b"aaab", b"aab"), Some(1));
        assert_eq!(index_of_seq(b"abc", b""), Some(0));
        assert_eq!(index_of_seq(b"ab", b"abc"), None);
        assert_eq!(index_of_seq(&w("one two three"), &w("two")), Some(4));
        assert_eq!(last_index_of_seq(b"abcabc", b"bc"), Some(4));
        assert_eq!(last_index_of_seq(b"aaa", b"aa"), Some(1));
        assert_eq!(last_index_of_seq(b"abc", b""), Some(3));
        assert_eq!(last_index_of_seq(b"abc", b"abcd"), None);
        assert_eq!(last_index_of_seq(b"abc", b"x"), None);
    }

    #[test]
    fn comparison() {
        assert!(sequence_equal(b"ab", b"ab"));
        assert!(!sequence_equal(b"ab", b"abc"));
        assert_eq!(common_prefix_len(b"abcd", b"abXd"), 2);
        assert_eq!(sequence_compare(b"abc", b"abd"), -1);
        assert_eq!(sequence_compare(&w("b"), &w("a")), 1);
        assert_eq!(sequence_compare(&w("a\u{20ac}"), &w("a\u{e9}")), 0x20ac - 0xe9);
        assert_eq!(sequence_compare(b"ab", b"abcde"), -3);
        assert_eq!(sequence_compare(&[1i32, 9], &[1, 3]), 1);
        assert_eq!(sequence_compare::<u8>(&[], &[]), 0);
    }
}
