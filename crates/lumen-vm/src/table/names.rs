//! [`Names`]: one string object per name.

use super::OrderedMap;
use crate::string::ByteStr;
use lumen_common::fasthash::hash_bytes;

/// A handle of a string object that names something.
pub trait Name: Clone {
    fn new(text: &[u8]) -> Self;
    fn text(&self) -> &[u8];
    /// Whether another handle keeps the object too.
    fn kept(&self) -> bool;
}

/// Names of which there is one object per text, wherever they come from: the constants of different
/// functions, the members of a native module. What compares names by identity (field caches, native
/// code) then finds one that was made elsewhere. A name that nothing else keeps goes when there are
/// many.
pub struct Names<T> {
    of: OrderedMap<T, ()>,
    sweep_at: usize,
}

const SWEEP: usize = 1024;

impl<T> Default for Names<T> {
    fn default() -> Self {
        Names { of: OrderedMap::new(), sweep_at: SWEEP }
    }
}

impl<T: Name> Names<T> {
    /// The object for `text`.
    pub fn get(&mut self, text: &[u8]) -> T {
        self.find_or(text, || T::new(text))
    }

    /// The object for the text of `name`, which is `name` when there was none.
    pub fn of(&mut self, name: &T) -> T {
        self.find_or(name.text(), || name.clone())
    }

    fn find_or(&mut self, text: &[u8], make: impl FnOnce() -> T) -> T {
        let hash = hash_bytes(text);
        if let Some(at) = self.of.find(hash, |n| n.text() == text) {
            return self.of.key_at(at).expect("a name that was found").clone();
        }
        if self.of.len() >= self.sweep_at {
            self.sweep();
        }
        let name = make();
        self.of.insert_new(hash, name.clone(), ());
        name
    }

    /// The object for `text`, if there is one.
    pub fn find(&self, text: &[u8]) -> Option<&T> {
        self.of.key_at(self.of.find(hash_bytes(text), |n| n.text() == text)?)
    }

    /// Hand every name to `f`.
    pub fn each(&self, f: impl FnMut(&T)) {
        self.of.iter().map(|e| &e.key).for_each(f);
    }

    /// Give up the names that nothing else keeps.
    pub fn sweep(&mut self) {
        let all = std::mem::take(&mut self.of);
        for name in all.iter().map(|e| &e.key).filter(|n| n.kept()) {
            self.of.insert_new(hash_bytes(name.text()), name.clone(), ());
        }
        self.sweep_at = (self.of.len() * 2).max(SWEEP);
    }
}

impl Name for ByteStr {
    fn new(text: &[u8]) -> Self {
        ByteStr::from_bytes(text)
    }

    fn text(&self) -> &[u8] {
        self.as_bytes()
    }

    fn kept(&self) -> bool {
        self.strong_count() > 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_one_object_while_something_keeps_it() {
        let mut names = Names::<ByteStr>::default();
        let made = ByteStr::from_bytes(b"step");
        let kept = names.of(&made);
        assert!(ByteStr::ptr_eq(&kept, &made));
        assert!(ByteStr::ptr_eq(&names.get(b"step"), &kept) && ByteStr::ptr_eq(&names.of(&ByteStr::from_bytes(b"step")), &kept));
        for k in 0..10 * SWEEP {
            names.get(format!("n{k}").as_bytes());
        }
        assert!(names.of.len() <= SWEEP + 1);
        assert!(ByteStr::ptr_eq(&names.get(b"step"), &kept));
        let all: Vec<_> = (0..3 * SWEEP).map(|k| names.get(format!("k{k}").as_bytes())).collect();
        assert!(all.iter().all(|n| ByteStr::ptr_eq(n, &names.get(n.as_bytes()))));
    }

    #[test]
    fn each_visits_every_name_and_sweep_drops_only_those_nothing_else_keeps() {
        let visit = |names: &Names<ByteStr>| {
            let mut seen = Vec::new();
            names.each(|n| seen.push(n.as_bytes().to_vec()));
            seen.sort();
            seen
        };
        let mut names = Names::<ByteStr>::default();
        let held = names.get(b"held");
        names.get(b"loose");
        let other = names.get(b"other");
        assert_eq!(visit(&names), [&b"held"[..], b"loose", b"other"]);
        names.sweep();
        assert_eq!(visit(&names), [&b"held"[..], b"other"]);
        assert!(ByteStr::ptr_eq(&names.get(b"held"), &held));
        drop(other);
        names.sweep();
        assert_eq!(visit(&names), [b"held"]);
        assert_eq!(held.strong_count(), 2);
    }
}
