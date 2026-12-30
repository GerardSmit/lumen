//! Byte-string search for both languages' strings and byte buffers, over the `memchr` crate's
//! vectorized scans. UTF-8 and the smuggled spellings are self-synchronizing, so byte matches in
//! text are character matches.

/// Index of the first `b` in `hay`.
#[inline]
pub fn memchr(b: u8, hay: &[u8]) -> Option<usize> {
    memchr::memchr(b, hay)
}

/// Index of the last `b` in `hay`.
#[inline]
pub fn memrchr(b: u8, hay: &[u8]) -> Option<usize> {
    memchr::memrchr(b, hay)
}

/// Index of the first occurrence of `needle` in `hay` (0 for an empty needle).
#[inline]
pub fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    // Setting up a search takes longer than one through a short text.
    const SHORT: usize = 256;
    match needle {
        [one] => memchr::memchr(*one, hay),
        [first, second, rest @ ..] if hay.len() <= SHORT => find_near(hay, [*first, *second], rest),
        _ => find_far(hay, needle),
    }
}

// Apart, as it takes much of the stack.
#[inline(never)]
fn find_far(hay: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::find(hay, needle)
}

/// Index of the first `first` in `hay` with `second` and `rest` behind it.
fn find_near(hay: &[u8], [first, second]: [u8; 2], rest: &[u8]) -> Option<usize> {
    let starts = hay.len().checked_sub(rest.len() + 1)?;
    let mut from = 0;
    while let Some(k) = memchr::memchr(first, &hay[from..starts]) {
        let at = from + k;
        if hay[at + 1] == second && (rest.is_empty() || hay[at + 2..at + 2 + rest.len()] == *rest) {
            return Some(at);
        }
        from = at + 1;
    }
    None
}

/// Index of the last occurrence of `needle` in `hay` (`hay.len()` for an empty needle).
///
/// Text that is a `str` searches faster backwards with `str::rfind` (std's Two-Way adds a
/// byte-set skip that `memchr`'s reverse search lacks).
#[inline]
pub fn rfind(hay: &[u8], needle: &[u8]) -> Option<usize> {
    memchr::memmem::rfind(hay, needle)
}

/// The first index at or after `from` where `needle` occurs in `hay`.
pub fn find_from(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    Some(find(hay.get(from..)?, needle)? + from)
}

/// The last index at or before `from` where `needle` occurs in `hay`.
pub fn rfind_upto(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    let end = from.min(hay.len().checked_sub(needle.len())?) + needle.len();
    rfind(&hay[..end], needle)
}

/// Index of the first `a` or `b` in `hay`.
#[inline]
pub fn memchr2(a: u8, b: u8, hay: &[u8]) -> Option<usize> {
    memchr::memchr2(a, b, hay)
}

/// Index of the first `a`, `b` or `c` in `hay`.
#[inline]
pub fn memchr3(a: u8, b: u8, c: u8, hay: &[u8]) -> Option<usize> {
    memchr::memchr3(a, b, c, hay)
}

/// Index of the last `a` or `b` in `hay`.
#[inline]
pub fn memrchr2(a: u8, b: u8, hay: &[u8]) -> Option<usize> {
    memchr::memrchr2(a, b, hay)
}

/// Index of the last `a`, `b` or `c` in `hay`.
#[inline]
pub fn memrchr3(a: u8, b: u8, c: u8, hay: &[u8]) -> Option<usize> {
    memchr::memrchr3(a, b, c, hay)
}

/// Every index of `b` in `hay`.
pub fn places(b: u8, hay: &[u8]) -> impl Iterator<Item = usize> + '_ {
    memchr::memchr_iter(b, hay)
}

/// Where `needle` occurs in `hay`, each time behind the end of the one before. An empty one is everywhere.
pub fn matches<'a>(hay: &'a [u8], needle: &'a [u8]) -> impl Iterator<Item = usize> + 'a {
    memchr::memmem::find_iter(hay, needle)
}

/// The number of non-overlapping occurrences of `needle` in `hay`, up to `max`.
pub fn count(hay: &[u8], needle: &[u8], max: usize) -> usize {
    if needle.is_empty() {
        return (hay.len() + 1).min(max);
    }
    memchr::memmem::find_iter(hay, needle).take(max).count()
}

/// A text to look for again and again, also among elements wider than its bytes.
#[cfg(any(feature = "hosted", feature = "portable-regex"))]
pub struct Needle {
    finder: memchr::memmem::Finder<'static>,
    /// Which of its bytes texts have the least.
    rare: usize,
}

/// The bytes that texts have, from the most common on.
#[cfg(any(feature = "hosted", feature = "portable-regex"))]
const COMMON: &[u8] =
    b" etaoinsrhldcumfpgwybv0123456789kxjqz.,-_\"'/:;=()<>{}[]\n\t\rTSAECIRNODLMPFBUGHWVYKJXQZ#$%&*+!?@|\\^~`\0";

/// An element of a text that is wider than a byte.
pub trait Wide: Copy + Into<u32> {}
impl Wide for u16 {}
impl Wide for u32 {}
impl Wide for char {}

#[cfg(any(feature = "hosted", feature = "portable-regex"))]
impl Needle {
    /// `text` is not empty.
    pub fn new(text: &[u8]) -> Needle {
        let order = |b: u8| COMMON.iter().position(|&c| c == b).unwrap_or(COMMON.len());
        let rare = (0..text.len()).max_by_key(|&k| order(text[k])).expect("a text to look for");
        Needle { finder: memchr::memmem::Finder::new(text).into_owned(), rare }
    }

    pub fn text(&self) -> &[u8] {
        self.finder.needle()
    }

    /// The first index from `from` on where it is in `hay`.
    #[inline]
    pub fn find(&self, hay: &[u8], from: usize) -> Option<usize> {
        Some(self.finder.find(hay.get(from..)?)? + from)
    }

    /// [`Needle::find`], each element of `hay` standing for a byte of it.
    pub fn find_wide<T: Wide>(&self, hay: &[T], from: usize) -> Option<usize> {
        let (text, width) = (self.text(), size_of::<T>());
        let low = if cfg!(target_endian = "big") { width - 1 } else { 0 };
        let last = hay.len().checked_sub(text.len())?;
        // SAFETY: each byte of these elements has a value.
        let bytes = unsafe { core::slice::from_raw_parts(hay.as_ptr().cast::<u8>(), size_of_val(hay)) };
        let mut next = (from + self.rare) * width;
        loop {
            let at = next + memchr(text[self.rare], bytes.get(next..)?)?;
            let start = at / width - self.rare;
            if start > last {
                return None;
            }
            if at % width == low && text.iter().zip(&hay[start..]).all(|(&b, &c)| u32::from(b) == c.into()) {
                return Some(start);
            }
            next = at + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_needle_is_found_in_elements_of_every_width() {
        let texts: [&[u32]; 5] = [
            &[],
            &[0x61, 0x62, 0x61, 0x62, 0x63],
            &[0x6100, 0x61, 0x6261, 0x62, 0x63, 0x61, 0x62, 0x63],
            &[0x20, 0x20, 0x7A, 0x20, 0x7A7A, 0x7A, 0x7A, 0x20],
            &[0xE9, 0x61, 0xE9, 0x62, 0xE961, 0xE9, 0xE9],
        ];
        for text in texts {
            let twos: Vec<u16> = text.iter().map(|&c| c as u16).collect();
            let bytes: Vec<u8> = text.iter().map(|&c| c as u8).collect();
            for needle in [&b"a"[..], b"ab", b"abc", b"zz", b"z ", b"\xE9", b"\xE9\xE9", b"abcabcabc"] {
                let look = Needle::new(needle);
                let is_at = |k: usize| needle.iter().enumerate().all(|(j, &b)| text.get(k + j) == Some(&u32::from(b)));
                for from in 0..=text.len() {
                    let first = (from..text.len()).find(|&k| is_at(k));
                    assert_eq!(look.find_wide(text, from), first, "{text:X?} {needle:X?} {from}");
                    assert_eq!(look.find_wide(&twos, from), first, "{text:X?} {needle:X?} {from}");
                    let first = (from..=text.len()).find(|&k| bytes[k..].starts_with(needle));
                    assert_eq!(look.find(&bytes, from), first, "{text:X?} {needle:X?} {from}");
                }
            }
        }
    }

    fn naive(h: &[u8], n: &[u8]) -> Option<usize> {
        (0..=h.len().checked_sub(n.len())?).find(|&i| &h[i..i + n.len()] == n)
    }

    fn naive_r(h: &[u8], n: &[u8]) -> Option<usize> {
        (0..=h.len().checked_sub(n.len())?)
            .rev()
            .find(|&i| &h[i..i + n.len()] == n)
    }

    #[test]
    fn agrees_with_a_naive_search() {
        let hays: [&[u8]; 6] = [
            b"",
            b"a",
            b"abracadabra",
            b"aaaaaaaaaaaaaaaaaaaab",
            b"xyzxyzxyzxy\x00\xffzz",
            b"mississippi river",
        ];
        let needles: [&[u8]; 12] = [
            b"", b"a", b"b", b"ab", b"abra", b"cad", b"aab", b"aaaaab", b"xyzxy", b"\xffz", b"ssi",
            b"issip",
        ];
        for h in hays {
            for n in needles {
                if !n.is_empty() {
                    assert_eq!(find(h, n), naive(h, n), "{h:?} {n:?}");
                    assert_eq!(rfind(h, n), naive_r(h, n), "{h:?} {n:?}");
                }
            }
        }
        assert_eq!(find(b"abc", b""), Some(0));
        assert_eq!(rfind(b"abc", b""), Some(3));
        assert_eq!(count(b"aaaa", b"aa", usize::MAX), 2);
        assert_eq!(count(b"abc", b"", usize::MAX), 4);
        assert_eq!(find_from(b"abcabc", b"abc", 1), Some(3));
        assert_eq!(find_from(b"abc", b"", 2), Some(2));
        assert_eq!(find_from(b"abc", b"", 4), None);
        assert_eq!(rfind_upto(b"abcabc", b"abc", 6), Some(3));
        assert_eq!(rfind_upto(b"abcabc", b"abc", 2), Some(0));
        assert_eq!(rfind_upto(b"abc", b"", 9), Some(3));
        assert_eq!(rfind_upto(b"ab", b"abc", 9), None);
    }

    #[test]
    fn random_small_alphabets() {
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut next = |m: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % m
        };
        for _ in 0..20000 {
            let k = next(3) + 2;
            let len = if next(2) == 0 { 40 } else { 900 };
            let h: Vec<u8> = (0..next(len)).map(|_| b'a' + next(k) as u8).collect();
            let n: Vec<u8> = (0..next(6) + 1).map(|_| b'a' + next(k) as u8).collect();
            assert_eq!(find(&h, &n), naive(&h, &n), "{h:?} {n:?}");
            assert_eq!(rfind(&h, &n), naive_r(&h, &n), "{h:?} {n:?}");
        }
    }

    #[test]
    fn byte_scans() {
        let h: Vec<u8> = (0..100u8).collect();
        for b in [0u8, 7, 8, 63, 99, 200] {
            assert_eq!(memchr(b, &h), h.iter().position(|&x| x == b));
            assert_eq!(memrchr(b, &h), h.iter().rposition(|&x| x == b));
        }
    }
}
