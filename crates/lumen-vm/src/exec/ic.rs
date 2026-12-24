//! Inline-cache cells: every cache site of a code unit has up to `WAYS` states (ways). The first of
//! each site lie next to each other, allocated when the first site of the unit runs: most sites only
//! ever have one, and a unit that runs once goes over all of them. The other ways are allocated
//! when a second state is put in. Cells never move or free while the table lives: an address stays
//! valid for references baked into JIT code and for getting from a site's first way to the others
//! ([`IcSites::ways`]).
//!
//! The cached state `S` and what a hit means belong to the language.

use std::cell::{Cell, OnceCell};

/// A cached per-site state with an empty value.
pub trait IcSlot: Copy + PartialEq {
    const EMPTY: Self;

    /// Whether this is [`IcSlot::EMPTY`].
    fn is_empty(&self) -> bool;

    /// Whether code made for a way in this state does for one in the state `now`.
    fn covers(&self, now: &Self) -> bool {
        self == now
    }

    /// Whether this state is of objects that are only laid out like the first ones of their kind, where the
    /// state `usual` is of the later ones.
    fn is_early(&self, usual: &Self) -> bool {
        let _ = usual;
        false
    }
}

#[repr(C, align(32))]
struct Site<S, const WAYS: usize> {
    first: Cell<S>,
    /// The ways by number; the one at 0 is not used.
    more: OnceCell<Box<[Cell<S>; WAYS]>>,
}

/// The cache cells of one code unit (see the module docs).
pub struct IcSites<S: IcSlot, const WAYS: usize> {
    len: u32,
    sites: OnceCell<Box<[Site<S, WAYS>]>>,
}

impl<S: IcSlot, const WAYS: usize> IcSites<S, WAYS> {
    /// Room for `len` sites, not allocated.
    pub fn new(len: usize) -> Self {
        IcSites { len: len as u32, sites: OnceCell::new() }
    }

    #[cold]
    #[inline(never)]
    fn allocate(&self) -> &[Site<S, WAYS>] {
        let site = || Site { first: Cell::new(S::EMPTY), more: OnceCell::new() };
        self.sites.get_or_init(|| (0..self.len).map(|_| site()).collect())
    }

    /// The first way of `site`. Panics when out of range.
    #[inline(always)]
    pub fn at(&self, site: usize) -> &Cell<S> {
        let sites = match self.sites.get() {
            Some(sites) => sites,
            None => self.allocate(),
        };
        &sites[site].first
    }

    /// [`IcSites::at`], `None` while no site of the unit ran.
    #[inline(always)]
    pub fn known(&self, site: usize) -> Option<&Cell<S>> {
        Some(&self.sites.get()?.get(site)?.first)
    }

    /// Heap bytes of the cells.
    pub fn heap_bytes(&self) -> usize {
        self.sites.get().map_or(0, |sites| {
            let more = sites.iter().filter(|s| s.more.get().is_some()).count();
            size_of_val(&**sites) + more * size_of::<[Cell<S>; WAYS]>()
        })
    }

    #[inline(always)]
    unsafe fn site(first: &Cell<S>) -> &Site<S, WAYS> {
        &*std::ptr::from_ref(first).cast()
    }

    /// The ways of the site whose first way is `first`, in order. The ones that are not there are
    /// left out: they are empty.
    ///
    /// # Safety
    /// `first` comes from [`IcSites::at`] or [`IcSites::known`] of an `IcSites<S, WAYS>`.
    #[inline(always)]
    pub unsafe fn ways(first: &Cell<S>) -> impl Iterator<Item = &Cell<S>> + Clone {
        let more = Self::site(first).more.get().map_or(&[][..], |w| &w[1..]);
        std::iter::once(first).chain(more)
    }

    /// Whether every way of the site holds a state.
    ///
    /// # Safety
    /// As [`IcSites::ways`].
    pub unsafe fn full(first: &Cell<S>) -> bool {
        Self::ways(first).filter(|w| !w.get().is_empty()).count() == WAYS
    }

    /// The states of the site.
    ///
    /// # Safety
    /// As [`IcSites::ways`].
    pub unsafe fn states(first: &Cell<S>) -> impl Iterator<Item = S> + '_ {
        Self::ways(first).map(Cell::get).filter(|s| !s.is_empty())
    }

    /// Install `st` as the first way of the site, demoting the other ways one step (a site
    /// cycling through up to `WAYS` states keeps them all resident).
    ///
    /// # Safety
    /// As [`IcSites::ways`].
    #[inline]
    pub unsafe fn insert(first: &Cell<S>, st: S) {
        let old = first.replace(st);
        if !old.is_empty() && WAYS > 1 {
            Self::demote(first, old);
        }
    }

    /// Forget the states of the site.
    ///
    /// # Safety
    /// As [`IcSites::ways`].
    pub unsafe fn clear(first: &Cell<S>) {
        Self::ways(first).for_each(|w| w.set(S::EMPTY));
    }

    #[inline(never)]
    unsafe fn demote(first: &Cell<S>, old: S) {
        let more = Self::site(first).more.get_or_init(|| Box::new([const { Cell::new(S::EMPTY) }; WAYS]));
        for k in (2..WAYS).rev() {
            more[k].set(more[k - 1].get());
        }
        more[1].set(old);
    }
}

/// A site of [`IcCopies`].
#[repr(C)]
struct Copied<S, const WAYS: usize> {
    site: Site<S, WAYS>,
    of: *const Site<S, WAYS>,
    /// The site without the states that are [`IcSlot::is_early`], if it has any.
    usual: Option<Box<Copied<S, WAYS>>>,
}

/// The states the caches of a unit had, in cells of their own ([`IcSites::ways`] is for them too).
pub struct IcCopies<S: IcSlot, const WAYS: usize> {
    sites: Box<[Copied<S, WAYS>]>,
}

impl<S: IcSlot, const WAYS: usize> IcCopies<S, WAYS> {
    pub fn new(of: &IcSites<S, WAYS>) -> Self {
        let all = if of.len == 0 { &[][..] } else { of.sites.get().map_or_else(|| of.allocate(), |s| s) };
        let more = |w: &Box<[Cell<S>; WAYS]>| Box::new(std::array::from_fn(|k| Cell::new(w[k].get())));
        let copy = |s: &Site<S, WAYS>| Copied {
            site: Site {
                first: Cell::new(s.first.get()),
                more: s.more.get().map(more).map_or_else(OnceCell::new, OnceCell::from),
            },
            of: s,
            usual: s.more.get().and_then(|w| {
                let all = || std::iter::once(s.first.get()).chain(w[1..].iter().map(Cell::get)).filter(|s| !s.is_empty());
                let usual: Vec<S> = all().filter(|s| !all().any(|usual| s.is_early(&usual))).collect();
                let fewer = all().count() != usual.len() && all().count() != WAYS;
                let state = |k: usize| Cell::new(usual.get(k).copied().unwrap_or(S::EMPTY));
                let site = Site { first: state(0), more: OnceCell::from(Box::new(std::array::from_fn(state))) };
                fewer.then(|| Box::new(Copied { site, of: s, usual: None }))
            }),
        };
        IcCopies { sites: all.iter().map(copy).collect() }
    }

    /// The first way of `site`. Panics when out of range.
    pub fn at(&self, site: usize) -> &Cell<S> {
        &self.sites[site].site.first
    }

    /// [`IcCopies::at`] without the states that are [`IcSlot::is_early`], for a site that has any.
    pub fn usual(&self, site: usize) -> Option<&Cell<S>> {
        self.sites[site].usual.as_ref().map(|usual| &usual.site.first)
    }

    /// Whether code made for these states does for the ones the sites of `of`, which they were copied from,
    /// are in now.
    pub fn covers(&self, of: &IcSites<S, WAYS>) -> bool {
        let same = |(then, now): (&Copied<S, WAYS>, &Site<S, WAYS>)| {
            let more = |s: &Site<S, WAYS>, k: usize| s.more.get().map_or(S::EMPTY, |w| w[k].get());
            then.site.first.get().covers(&now.first.get())
                && (then.site.more.get().is_none() && now.more.get().is_none() || (1..WAYS).all(|k| more(&then.site, k).covers(&more(now, k))))
        };
        self.sites.iter().zip(of.sites.get().map_or(&[][..], |s| s)).all(same)
    }

    /// The cell that way `k` of the site whose first way is `first` was copied from.
    ///
    /// # Safety
    /// `first` comes from [`IcCopies::at`] or [`IcCopies::usual`], the unit it is of still has its caches, and the site has
    /// way `k`.
    pub unsafe fn original(first: *const Cell<S>, k: usize) -> *const Cell<S> {
        let of = (*first.cast::<Copied<S, WAYS>>()).of;
        match k {
            0 => &raw const (*of).first,
            k => (*of).more.get().map_or(std::ptr::null(), |w| &w[k]),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct Shape(u32);

    impl IcSlot for Shape {
        const EMPTY: Shape = Shape(u32::MAX);

        fn is_empty(&self) -> bool {
            *self == Self::EMPTY
        }
    }

    type Toy = IcSites<Shape, 4>;

    /// The way of `site` holding `shape`.
    fn probe(t: &Toy, site: usize, shape: u32) -> Option<usize> {
        unsafe { Toy::ways(t.at(site)) }.position(|w| w.get() == Shape(shape))
    }

    #[test]
    fn sites_allocate_lazily_and_stay_put() {
        let t = Toy::new(3);
        assert_eq!(t.heap_bytes(), 0);
        assert!(t.known(1).is_none());
        let c = t.at(1) as *const Cell<Shape>;
        assert_eq!(t.heap_bytes(), 3 * 32);
        for s in 1..=4 {
            unsafe { Toy::insert(t.at(1), Shape(s)) };
        }
        assert!(std::ptr::eq(c, t.known(1).unwrap()));
        assert!(t.known(3).is_none());
        assert_eq!(t.heap_bytes(), 3 * 32 + 4 * size_of::<Shape>());
    }

    #[test]
    fn ways_probe_and_demote() {
        let t = Toy::new(2);
        let first = t.at(1);
        for s in 1..=4 {
            assert!(unsafe { !Toy::full(first) });
            unsafe { Toy::insert(first, Shape(s)) };
        }
        assert!(unsafe { Toy::full(first) });
        assert_eq!(probe(&t, 1, 4), Some(0));
        assert_eq!(probe(&t, 1, 1), Some(3));
        // A fifth state evicts the oldest way.
        unsafe { Toy::insert(first, Shape(5)) };
        assert_eq!(probe(&t, 1, 1), None);
        assert_eq!(probe(&t, 1, 2), Some(3));
        // A copy has the same, and knows whose.
        let copy = IcCopies::new(&t);
        let states = |c: &Cell<Shape>| unsafe { Toy::ways(c) }.map(Cell::get).collect::<Vec<_>>();
        assert_eq!(states(copy.at(1)), states(first));
        for (k, way) in unsafe { Toy::ways(first) }.enumerate() {
            assert!(std::ptr::eq(way, unsafe { IcCopies::<Shape, 4>::original(copy.at(1), k) }));
        }
        assert!(copy.covers(&t));
        unsafe { Toy::insert(t.at(0), Shape(1)) };
        assert!(!copy.covers(&t));
        unsafe { Toy::clear(t.at(0)) };
        assert!(copy.covers(&t));
        unsafe { Toy::ways(first) }.nth(2).unwrap().set(Shape(9));
        assert!(!copy.covers(&t));
        // The other site has nothing.
        assert_eq!(unsafe { Toy::ways(t.at(0)) }.map(Cell::get).collect::<Vec<_>>(), [Shape::EMPTY]);
    }
}
