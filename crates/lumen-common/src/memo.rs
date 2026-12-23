//! What was made of a word last, for things that take long to make.

use alloc::boxed::Box;

/// Results by the word they were made of. Each has one place, which the last one there keeps. There
/// are more places while results push each other out.
pub struct Memo<T> {
    places: Box<[Option<(u64, T)>]>,
    lost: usize,
}

impl<T> Default for Memo<T> {
    fn default() -> Memo<T> {
        Memo::new()
    }
}

impl<T> Memo<T> {
    const LEAST: usize = 256;
    const MOST: usize = 1 << 14;

    pub fn new() -> Memo<T> {
        Memo { places: Self::blank(Self::LEAST), lost: 0 }
    }

    fn blank(n: usize) -> Box<[Option<(u64, T)>]> {
        core::iter::repeat_with(|| None).take(n).collect()
    }

    #[inline(always)]
    fn place(word: u64, places: usize) -> usize {
        (word.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> (64 - places.trailing_zeros())) as usize
    }

    #[inline]
    pub fn get(&self, word: u64) -> Option<&T> {
        match &self.places[Self::place(word, self.places.len())] {
            Some((of, made)) if *of == word => Some(made),
            _ => None,
        }
    }

    /// Keep `made` as what `word` gives.
    pub fn put(&mut self, word: u64, made: T) -> &T {
        let n = self.places.len();
        if self.places[Self::place(word, n)].as_ref().is_some_and(|(of, _)| *of != word) {
            self.lost += 1;
            if self.lost > n && n < Self::MOST {
                self.lost = 0;
                let old = core::mem::replace(&mut self.places, Self::blank(4 * n));
                for (of, kept) in old.into_vec().into_iter().flatten() {
                    self.places[Self::place(of, 4 * n)] = Some((of, kept));
                }
            }
        }
        let at = Self::place(word, self.places.len());
        &self.places[at].insert((word, made)).1
    }
}

/// Tells what comes back soon, by a word that stands for it, from what comes once.
pub struct Repeats {
    seen: Box<[u32; Repeats::PLACES]>,
}

impl Default for Repeats {
    fn default() -> Repeats {
        Repeats { seen: Box::new([0; Repeats::PLACES]) }
    }
}

impl Repeats {
    const PLACES: usize = 1 << 12;

    /// Whether `word` was here before and nothing took its place since.
    #[inline]
    pub fn again(&mut self, word: u64) -> bool {
        let mixed = word.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let (place, tag) = ((mixed >> (64 - Repeats::PLACES.trailing_zeros())) as usize, mixed as u32 | 1);
        core::mem::replace(&mut self.seen[place], tag) == tag
    }
}

#[cfg(test)]
mod tests {
    use super::Memo;

    #[test]
    fn keeps_more_when_much_is_lost() {
        let mut memo = Memo::new();
        for round in 0..8 {
            for word in 0..2000u64 {
                if memo.get(word).is_none() {
                    memo.put(word, word * 3);
                }
                assert_eq!(memo.get(word), Some(&(word * 3)), "round {round}");
            }
        }
        assert!((0..2000).filter(|&word| memo.get(word).is_some()).count() > 1500);
    }
}
