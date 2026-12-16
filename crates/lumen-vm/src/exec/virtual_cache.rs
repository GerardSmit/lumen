//! Bounded polymorphic dispatch shared by call sites with the same selector.
//! The selector chooses a set, never a target. Every hit checks both the
//! original selector and the receiver's full dispatch identity.

use std::rc::Rc;

struct Way<R, T>(u32, R, T);
type Set<R, T, const WAYS: usize> = [Option<Way<R, T>>; WAYS];
type Pages<R, T, const WAYS: usize> = Box<[Option<Box<Set<R, T, WAYS>>>]>;

/// A runtime-owned cache of successful virtual method lookups. `R` is a shape
/// or type identity, `T` a stable method handle plus any argument adjustments.
/// Include the method-table version in `R` or call [Self::clear] before changing
/// dispatch rules. Cache handles, not borrowed pointers into movable tables.
///
/// No storage is allocated until the first insertion. Colliding selectors and
/// polymorphic receivers share the ways of their set, newest insertion first.
pub struct VirtualCache<R, T, const SETS: usize = 64, const WAYS: usize = 4> {
    // These pages need no stable cell addresses for JIT code. Exclusive
    // insertion lets us own keys (including names) without cloning on hits.
    pages: Option<Pages<R, T, WAYS>>,
}

impl<R, T, const SETS: usize, const WAYS: usize> Default for VirtualCache<R, T, SETS, WAYS> {
    fn default() -> Self {
        const { assert!(SETS > 0 && WAYS > 0 && SETS <= usize::MAX / WAYS) }
        Self { pages: None }
    }
}

impl<R: Eq, T: Copy, const SETS: usize, const WAYS: usize> VirtualCache<R, T, SETS, WAYS> {
    #[inline]
    pub fn get(&self, selector: u32, receiver: R) -> Option<T> {
        self.lookup(selector, |r| *r == receiver)
    }

    #[inline]
    fn lookup(&self, selector: u32, matches: impl Fn(&R) -> bool) -> Option<T> {
        let set = self.pages.as_ref()?[selector as usize % SETS].as_ref()?;
        for entry in set.iter() {
            let Way(s, r, value) = entry.as_ref()?;
            if *s == selector && matches(r) {
                return Some(*value);
            }
        }
        None
    }

    pub fn insert(&mut self, selector: u32, receiver: R, target: T) {
        let pages = self
            .pages
            .get_or_insert_with(|| (0..SETS).map(|_| None).collect());
        let set = pages[selector as usize % SETS]
            .get_or_insert_with(|| Box::new(std::array::from_fn(|_| None)));
        let last = set
            .iter()
            .position(|e| {
                e.as_ref()
                    .is_none_or(|Way(s, r, _)| *s == selector && *r == receiver)
            })
            .unwrap_or(WAYS - 1);
        set[..=last].rotate_right(1);
        set[0] = Some(Way(selector, receiver, target));
    }

    /// The table and allocated sets, excluding any shared data a key refers to.
    pub fn heap_bytes(&self) -> usize {
        self.pages.as_deref().map_or(0, |pages| {
            size_of_val(pages) + pages.iter().flatten().count() * size_of::<Set<R, T, WAYS>>()
        })
    }

    pub fn clear(&mut self) {
        self.pages = None;
    }
}

/// A runtime-owned named property cache. A hash collision or the reuse of
/// a former compilation unit's name allocation must never select a slot.
/// A language still validates the live descriptors and prototype chain.
pub type FieldCache<T, const SETS: usize = 1024, const WAYS: usize = 4> =
    VirtualCache<(u32, Rc<str>), T, SETS, WAYS>;

impl<T: Copy, const SETS: usize, const WAYS: usize> FieldCache<T, SETS, WAYS> {
    #[inline]
    fn field_selector(shape: u32, name: &str) -> Option<u32> {
        // Bound memory retained after a compilation unit is discarded.
        if name.len() > 256 {
            return None;
        }
        Some(shape ^ lumen_common::fasthash::hash_bytes(name.as_bytes()) as u32)
    }

    #[inline]
    pub fn get_field(&self, shape: u32, name: &str) -> Option<T> {
        self.lookup(Self::field_selector(shape, name)?, |(id, key)| {
            *id == shape && &**key == name
        })
    }

    pub fn insert_field(&mut self, shape: u32, name: &Rc<str>, target: T) {
        if let Some(selector) = Self::field_selector(shape, name) {
            self.insert(selector, (shape, name.clone()), target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn field_keys_outlive_the_site_and_compare_the_entire_name() {
        let mut cache = FieldCache::<u32, 1, 2>::default();
        assert_eq!(cache.heap_bytes(), 0);
        let x: Rc<str> = "x".into();
        let same_text: Rc<str> = "x".into();
        cache.insert_field(3, &x, 17);
        let old = Rc::downgrade(&x);
        drop(x);
        assert!(cache.heap_bytes() > 0);
        assert_eq!(cache.get_field(3, &same_text), Some(17));
        assert_eq!(cache.get_field(3, "xy"), None);
        assert_eq!(cache.get_field(4, "x"), None);
        cache.insert_field(3, &"xy".into(), 18);
        cache.insert_field(4, &"x".into(), 19);
        assert!(old.upgrade().is_none());
        assert_eq!(cache.get_field(3, "x"), None);
        assert_eq!(cache.get_field(3, "xy"), Some(18));
        assert_eq!(cache.get_field(4, "x"), Some(19));
        cache.clear();
        assert_eq!(cache.heap_bytes(), 0);
    }

    #[test]
    fn checks_shape_version_and_selector_even_on_collisions() {
        let mut cache = VirtualCache::<(u32, u32), u32, 2, 3>::default();
        assert_eq!(cache.get(0, (0, 0)), None);
        assert!(cache.pages.is_none());
        cache.insert(0, (0, 0), 0);
        cache.insert(0, (1, 0), 1);
        cache.insert(2, (0, 0), 2);
        assert_eq!(cache.get(0, (0, 0)), Some(0));
        assert_eq!(cache.get(0, (1, 1)), None);
        assert_eq!(cache.get(2, (1, 0)), None);
        cache.insert(0, (1, 0), 3);
        assert_eq!(cache.get(0, (1, 0)), Some(3));
        assert_eq!(cache.get(2, (0, 0)), Some(2));
        assert_eq!(cache.get(0, (0, 0)), Some(0));
        cache.insert(0, (1, 1), 4);
        assert_eq!(cache.get(0, (0, 0)), None);
        assert_eq!(cache.get(0, (1, 1)), Some(4));
        cache.clear();
        assert_eq!(cache.get(0, (1, 1)), None);
    }
}
