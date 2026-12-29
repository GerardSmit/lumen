//! The answers kept by shape and name (see [`abi::Lookup`]): each has two places next to each other, and the table
//! grows while ones that still hold push each other out. An object without a shape is known by the token of its
//! version, which it loses with the next change of what it holds or inherits from.
use super::*;

/// How many places there are at first, and at most. Powers of two.
const FIRST: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Standard => 1024,
    crate::heap::Profile::Embedded => 128,
    crate::heap::Profile::Minimal => 16,
};
const MOST: usize = match crate::heap::PROFILE {
    crate::heap::Profile::Standard => 8192,
    crate::heap::Profile::Embedded => 512,
    crate::heap::Profile::Minimal => 16,
};
const _: () = assert!(FIRST.is_power_of_two() && MOST.is_power_of_two() && FIRST <= MOST);

#[derive(Default)]
pub(in crate::managed::dynamic) struct Lookups {
    sites: Vec<LookupSite>,
    /// How many that still held were pushed out of a table of this size.
    lost: usize,
    /// How often what tells an instance was looked for.
    asked: u32,
}

/// What stands for the shape of `t`, the table of `on`, in the key of an answer. Zero when nothing does.
pub(super) fn identity(on: &Value, t: &Table) -> u64 {
    if t.direct.shape != 0 { return t.direct.shape; }
    #[cfg(target_pointer_width = "64")]
    if t.kind == abi::CLASS { return itself(on); }
    #[cfg(target_pointer_width = "64")]
    if t.kind == abi::OBJECT {
        return if t.direct.own_native != 0 { abi::Lookup::TOKEN | u64::from(t.direct.own_native) } else { itself(on) };
    }
    let _ = on;
    0
}

/// What stands for the shape in the key of an answer for `on` alone.
pub(super) fn itself(on: &Value) -> u64 { on.handle().map_or(0, |at| abi::Lookup::ITSELF | at as usize as u64) }

impl Lookups {
    /// Whether what was found for an instance is worth its place: not often for a program that changes what it is
    /// read from all the time.
    pub(super) fn asks(&mut self) -> bool {
        self.asked = self.asked.wrapping_add(1);
        self.asked <= 4 * FIRST as u32 || self.asked % 16 == 0
    }

    fn places(&self, shape: u64, key: u64) -> Option<[usize; 2]> {
        let mask = self.sites.len().checked_sub(1)? as u64;
        let at = abi::Lookup::index(shape, key, mask);
        Some([at as usize, abi::Lookup::beside(at, mask) as usize])
    }

    pub(super) fn find(&self, shape: u64, key: u64) -> Option<&LookupSite> {
        if shape == 0 { return None; }
        self.places(shape, key)?.into_iter().map(|at| &self.sites[at]).find(|s| s.shape == shape && s.key == key)
    }

    /// Put `entry` in one of its places. Gives what was there, and whether that still held.
    fn put(&mut self, entry: LookupSite, changes: u32) -> (LookupSite, bool) {
        let Some(places) = self.places(entry.shape, entry.key) else { return (entry, false) };
        let same = places.into_iter().find(|&at| (self.sites[at].shape, self.sites[at].key) == (entry.shape, entry.key));
        // A slot of a shape holds forever, and all else until something changes.
        let over = |s: &LookupSite| s.shape == 0 || s.kind != abi::LOOKUP_SLOT && s.changes != changes;
        let free = same.or_else(|| places.into_iter().find(|&at| over(&self.sites[at])));
        let at = free.unwrap_or(places[self.lost % 2]);
        (core::mem::replace(&mut self.sites[at], entry), free.is_none())
    }

    /// Keep `entry`. Gives what goes for it, to drop when nothing is borrowed, and whether the table is another one.
    fn keep(&mut self, entry: LookupSite, changes: u32) -> (Vec<LookupSite>, bool) {
        let mut gone = Vec::new();
        let mut moved = false;
        if self.sites.is_empty() {
            if self.sites.try_reserve_exact(FIRST).is_err() { return (gone, false); }
            self.sites.resize_with(FIRST, LookupSite::default);
            moved = true;
        }
        if self.lost > self.sites.len() / 8 && self.sites.len() < MOST {
            let mut more = Vec::new();
            if more.try_reserve_exact(self.sites.len() * 2).is_ok() {
                more.resize_with(self.sites.len() * 2, LookupSite::default);
                let old = core::mem::replace(&mut self.sites, more);
                self.lost = 0;
                moved = true;
                for site in old.into_iter().filter(|s| s.shape != 0) { gone.push(self.put(site, changes).0); }
            }
        }
        let (old, held) = self.put(entry, changes);
        self.lost += usize::from(held);
        gone.push(old);
        (gone, moved)
    }
}

impl Context {
    pub(super) fn t_keep_lookup(&self, entry: LookupSite) {
        let gone = {
            let mut lookups = self.state().lookups.borrow_mut();
            let (gone, moved) = lookups.keep(entry, table::changes());
            if moved { self.state().activations.set_lookups(&lookups.sites); }
            gone
        };
        // What goes can be the last to hold a value, whose release runs code.
        drop(gone);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(shape: u64, key: u64, kind: u32, changes: u32) -> LookupSite {
        LookupSite { shape, key, kind, changes, ..LookupSite::default() }
    }

    /// Shapes whose answers for the name 1 have the same places as that of the first one.
    fn rivals(count: usize) -> Vec<u64> {
        let at = |shape| abi::Lookup::index(shape, 1, FIRST as u64 - 1) & !1;
        (1..).map(|n| n * 64).filter(|&s| at(s) == at(64)).take(count).collect()
    }

    #[test]
    fn two_answers_share_their_places_and_a_stale_one_goes_first() {
        let shapes = rivals(3);
        let mut table = Lookups::default();
        assert!(table.find(64, 1).is_none());
        assert!(table.keep(entry(shapes[0], 1, abi::LOOKUP_VALUE, 5), 5).1);
        assert!(!table.keep(entry(shapes[1], 1, abi::LOOKUP_SLOT, 0), 5).1);
        assert!(shapes[..2].iter().all(|&s| table.find(s, 1).is_some_and(|e| e.shape == s)));
        assert!(table.find(shapes[0], 2).is_none() && table.find(0, 0).is_none());
        // The value was of an older count. The slot has none.
        table.keep(entry(shapes[2], 1, abi::LOOKUP_VALUE, 6), 6);
        assert!(table.find(shapes[0], 1).is_none() && table.find(shapes[1], 1).is_some() && table.find(shapes[2], 1).is_some());
        assert_eq!(table.lost, 0);
        table.keep(entry(shapes[0], 1, abi::LOOKUP_VALUE, 6), 6);
        assert_eq!(table.lost, 1);
        // The same answer again replaces itself.
        table.keep(entry(shapes[0], 1, abi::LOOKUP_GETTER, 6), 6);
        assert_eq!((table.lost, table.find(shapes[0], 1).unwrap().kind), (1, abi::LOOKUP_GETTER));
    }

    #[test]
    fn the_table_grows_while_answers_that_hold_push_each_other_out() {
        let mut table = Lookups::default();
        let mut grew = 0;
        for n in 1..=4 * MOST as u64 {
            let (_, moved) = table.keep(entry(n * 64, 1, abi::LOOKUP_SLOT, 0), 0);
            grew += usize::from(moved && n > 1);
            assert!(table.find(n * 64, 1).is_some());
        }
        assert_eq!((table.sites.len(), grew), (MOST, (MOST / FIRST).ilog2() as usize));
        let mut kept = 0;
        for n in 1..=4 * MOST as u64 { if let Some(e) = table.find(n * 64, 1) { assert_eq!(e.shape, n * 64); kept += 1; } }
        assert!(kept > MOST / 2);
    }
}
