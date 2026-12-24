//! Short runs of bytes, such as the pieces of a text.

/// `copy_nonoverlapping` that takes no call for the short runs that texts are mostly built of.
///
/// # Safety
/// As `core::ptr::copy_nonoverlapping`.
#[inline(always)]
pub unsafe fn copy_short(from: *const u8, to: *mut u8, n: usize) {
    use core::ptr::copy_nonoverlapping as copy;
    match n {
        0 => {}
        1 => *to = *from,
        2..=3 => {
            copy(from, to, 2);
            copy(from.add(n - 2), to.add(n - 2), 2);
        }
        4..=7 => {
            copy(from, to, 4);
            copy(from.add(n - 4), to.add(n - 4), 4);
        }
        8..=16 => {
            copy(from, to, 8);
            copy(from.add(n - 8), to.add(n - 8), 8);
        }
        17..=32 => {
            copy(from, to, 16);
            copy(from.add(n - 16), to.add(n - 16), 16);
        }
        _ => copy(from, to, n),
    }
}

/// Up to `N` bytes, one run after another.
pub struct ShortBytes<const N: usize> {
    bytes: [core::mem::MaybeUninit<u8>; N],
    len: usize,
}

impl<const N: usize> Default for ShortBytes<N> {
    #[inline(always)]
    fn default() -> Self {
        ShortBytes { bytes: [const { core::mem::MaybeUninit::uninit() }; N], len: 0 }
    }
}

impl<const N: usize> ShortBytes<N> {
    /// Add `run`. None, with nothing added, when there is no room for it.
    #[inline(always)]
    pub fn push(&mut self, run: &[u8]) -> Option<()> {
        if run.len() > N - self.len {
            return None;
        }
        // SAFETY: there is room behind the bytes that are there.
        unsafe { copy_short(run.as_ptr(), self.bytes.as_mut_ptr().add(self.len).cast(), run.len()) };
        self.len += run.len();
        Some(())
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: the first `len` bytes were written.
        unsafe { core::slice::from_raw_parts(self.bytes.as_ptr().cast(), self.len) }
    }
}

#[cfg(test)]
mod tests {
    use super::ShortBytes;

    #[test]
    fn runs_of_every_length_follow_each_other() {
        let all: [u8; 40] = core::array::from_fn(|k| k as u8);
        for first in 0..=40 {
            for second in 0..=40 {
                let mut out = ShortBytes::<64>::default();
                assert!(out.push(&all[..first]).is_some());
                let fits = first + second <= 64;
                assert_eq!(out.push(&all[..second]).is_some(), fits);
                assert_eq!(&out.as_bytes()[..first], &all[..first]);
                assert_eq!(&out.as_bytes()[first..], if fits { &all[..second] } else { &[] });
            }
        }
    }
}
