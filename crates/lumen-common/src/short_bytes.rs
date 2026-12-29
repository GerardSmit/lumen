//! Short runs of bytes, such as the pieces of a text.

/// `copy_nonoverlapping` that takes no call for the short runs that texts are mostly built of.
///
/// # Safety
/// As `core::ptr::copy_nonoverlapping`.
#[inline(always)]
pub unsafe fn copy_short(from: *const u8, to: *mut u8, n: usize) {
    // SAFETY: the unchecked mode only copies, including any uninitialized bytes.
    unsafe { transfer::<false>(from, to, n) };
}

/// Copy a string and report whether it is ASCII. For short strings the same loads do both.
///
/// # Safety
/// `to` must be writable for `bytes.len()` bytes and must not overlap `bytes`.
#[inline(always)]
pub unsafe fn copy_and_is_ascii(bytes: &[u8], to: *mut u8) -> bool {
    // SAFETY: the slice supplies initialized bytes, and the caller supplies the destination.
    unsafe { transfer::<true>(bytes.as_ptr(), to, bytes.len()) }
}

/// As for `copy_short`; with `CHECK`, the source must also be initialized.
#[inline(always)]
unsafe fn transfer<const CHECK: bool>(from: *const u8, to: *mut u8, n: usize) -> bool {
    use core::ptr::copy_nonoverlapping as copy;
    // The two words cover the entire run. Their overlap changes neither the copy nor the
    // high-bit test, and the mask is the same in either byte order.
    macro_rules! ends {
        ($word:ty) => {{
            const WIDTH: usize = core::mem::size_of::<$word>();
            let last = n - WIDTH;
            if CHECK {
                let a = from.cast::<$word>().read_unaligned();
                let b = from.add(last).cast::<$word>().read_unaligned();
                to.cast::<$word>().write_unaligned(a);
                to.add(last).cast::<$word>().write_unaligned(b);
                (a | b) & <$word>::from_ne_bytes([0x80; WIDTH]) == 0
            } else {
                copy(from, to, WIDTH);
                copy(from.add(last), to.add(last), WIDTH);
                true
            }
        }};
    }
    // SAFETY: each width fits in the run and the destination is disjoint from the source.
    // Only CHECK reads the source as initialized integers.
    unsafe {
        match n {
            0 => true,
            1 => {
                let ascii = !CHECK || *from < 0x80;
                copy(from, to, 1);
                ascii
            }
            2..=3 => ends!(u16),
            4..=7 => ends!(u32),
            8..=16 => ends!(u64),
            17..=32 => ends!(u128),
            _ => {
                let ascii = !CHECK || core::slice::from_raw_parts(from, n).is_ascii();
                copy(from, to, n);
                ascii
            }
        }
    }
}

/// Runs of bytes that follow each other in memory that may hold nothing yet.
pub struct Room<'a> {
    room: &'a mut [core::mem::MaybeUninit<u8>],
    len: usize,
    ascii: bool,
}

impl<'a> Room<'a> {
    #[inline(always)]
    pub fn new(room: &'a mut [core::mem::MaybeUninit<u8>]) -> Self {
        Room { room, len: 0, ascii: true }
    }

    /// Add `run`. None, with nothing added, when there is no room for it.
    #[inline(always)]
    pub fn push(&mut self, run: &[u8]) -> Option<()> {
        let to = self.room.get_mut(self.len..)?;
        if run.len() > to.len() {
            return None;
        }
        // SAFETY: there is room behind the bytes that are there.
        self.ascii &= unsafe { copy_and_is_ascii(run, to.as_mut_ptr().cast()) };
        self.len += run.len();
        Some(())
    }

    /// How many more bytes there is room for.
    #[inline(always)]
    pub fn left(&self) -> usize {
        self.room.len() - self.len
    }

    #[inline(always)]
    pub fn is_ascii(&self) -> bool {
        self.ascii
    }

    #[inline(always)]
    pub fn as_bytes(&self) -> &[u8] {
        // SAFETY: the first `len` bytes were written.
        unsafe { core::slice::from_raw_parts(self.room.as_ptr().cast(), self.len) }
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
    use super::{Room, ShortBytes, copy_and_is_ascii};

    #[test]
    fn a_run_that_does_not_fit_leaves_the_room_as_it_is() {
        let mut memory = [core::mem::MaybeUninit::uninit(); 5];
        let mut room = Room::new(&mut memory);
        assert!(room.push(b"abc").is_some() && room.is_ascii());
        assert!(room.push("é!".as_bytes()).is_none());
        assert_eq!((room.as_bytes(), room.left(), room.is_ascii()), (&b"abc"[..], 2, true));
        assert!(room.push("é".as_bytes()).is_some() && room.push(b"").is_some());
        assert_eq!((room.as_bytes(), room.left(), room.is_ascii()), ("abcé".as_bytes(), 0, false));
    }

    #[test]
    fn copying_checks_every_high_bit_and_only_the_requested_range() {
        for n in 0..=48 {
            for high in 0..=n {
                let mut src = [0xff; 52];
                for k in 0..n {
                    src[k + 1] = (k as u8).wrapping_mul(17) & 0x7f;
                }
                // At high == n the high bit is just outside the ASCII slice.
                src[high + 1] |= 0x80;
                let bytes = &src[1..1 + n];
                let mut out = [0xcc; 52];
                // SAFETY: distinct arrays with room even at the largest offset.
                let ascii = unsafe { copy_and_is_ascii(bytes, out.as_mut_ptr().add(3)) };
                assert_eq!(ascii, bytes.is_ascii(), "len {n}, high bit at {high}");
                assert_eq!(&out[3..3 + n], bytes);
                assert!(out[..3].iter().chain(&out[3 + n..]).all(|&b| b == 0xcc));
            }
        }
    }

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
