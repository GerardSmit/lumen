//! What strings hold.

use super::*;
use crate::footprint::block;

/// Set in the strong count of a string that was counted already.
const SEEN: u32 = 1 << 31;
/// Set in that of a string that was handed over itself, not only found in another.
const GIVEN: u32 = 1 << 30;

impl StrCore {
    /// Whether it is a concatenation that nothing read yet.
    fn is_unread(&self) -> bool {
        // SAFETY: the flag tells of the header.
        self.is_cons() && unsafe { (*(self.p.as_ptr() as *const ConsHdr)).flat.get().is_none() }
    }
}

/// The bytes of all the strings that `walk` hands to its argument, which it does each time it is
/// called, twice in all. What several strings share (a root of views, the parts of a concatenation)
/// counts once, and in full even when others share it too. A concatenation that nothing read yet
/// counts with the room it takes then.
///
/// `walk` makes and drops no strings.
pub fn strings_held(mut walk: impl FnMut(&mut dyn FnMut(&StrCore))) -> usize {
    let mut bytes = 0;
    let mut left: Vec<NonNull<Header>> = Vec::new();
    // The second time takes the marks away again.
    for marking in [true, false] {
        // Whether the string has `mark` still to be changed.
        let turn = |h: &Header, mark: u32| {
            let strong = h.strong.get();
            let due = strong != STRONG_STICKY && (strong & mark == 0) == marking;
            if due {
                h.strong.set(strong ^ mark);
            }
            due
        };
        walk(&mut |s| {
            if s.is_unread() && turn(s.hdr(), GIVEN) {
                bytes += block(HDR + s.len());
            }
            left.push(s.p);
            while let Some(p) = left.pop() {
                // SAFETY: a string that `s` holds, as every pointer below.
                let h = unsafe { p.as_ref() };
                if !turn(h, SEEN) {
                    continue;
                }
                let cap = h.cap.get();
                bytes += if cap & VIEW != 0 {
                    // SAFETY: the flag tells of the header.
                    left.push(unsafe { (*(p.as_ptr() as *const ViewHdr)).root });
                    // With its place in the list of the root's views.
                    size_of::<ViewHdr>() + size_of::<usize>()
                } else if cap & CONS != 0 {
                    // SAFETY: as above.
                    let c = unsafe { &*(p.as_ptr() as *const ConsHdr) };
                    left.extend([&c.left, &c.right, &c.flat].into_iter().filter_map(Cell::get));
                    size_of::<ConsHdr>()
                } else {
                    block(HDR + (cap & CAP_MASK) as usize)
                };
            }
        });
    }
    // Every string was met twice.
    bytes / 2
}

#[cfg(test)]
mod tests {
    use super::*;

    fn held(strings: &[&StrCore]) -> usize {
        strings_held(|take| strings.iter().for_each(|s| take(s)))
    }

    #[test]
    fn a_string_with_many_references_counts_once() {
        let s = StrCore::from_bytes(&[b'a'; 1000]);
        let copies = vec![s.clone(); 100];
        let all: Vec<&StrCore> = copies.iter().chain([&s]).collect();
        assert_eq!(held(&all), block(HDR + 1000));
        assert_eq!(s.strong_count(), 101);
        drop(copies);
        assert_eq!(s.strong_count(), 1);
    }

    #[test]
    fn views_count_their_root_once() {
        let root = StrCore::from_bytes(&[b'a'; 1000]);
        let first = root.sub(&root.as_bytes()[10..100]);
        let second = root.sub(&root.as_bytes()[200..400]);
        let want = block(HDR + 1000) + 2 * (size_of::<ViewHdr>() + size_of::<usize>());
        assert_eq!(held(&[&first, &second]), want);
        assert_eq!(held(&[&first, &root, &second, &first]), want);
        assert_eq!(root.strong_count(), 3);
        drop((first, second));
        assert_eq!(root.strong_count(), 1);
    }

    #[test]
    fn a_doubled_concatenation_counts_its_shared_parts_once_and_leaves_no_marks() {
        let leaf = StrCore::from_bytes(&[b'x'; 128]);
        let mut s = leaf.clone();
        for _ in 0..20 {
            s = StrCore::cons(&s, &s).unwrap();
        }
        // Nothing has read it, so the room for its bytes counts too, once.
        let want = block(HDR + s.len()) + 20 * size_of::<ConsHdr>() + block(HDR + 128);
        assert_eq!(held(&[&s]), want);
        assert_eq!(held(&[&s]), want);
        assert_eq!(held(&[&s, &s.clone()]), want);
        assert_eq!((s.strong_count(), leaf.strong_count()), (1, 3));
        drop(s);
        assert_eq!(leaf.strong_count(), 1);
    }
}
