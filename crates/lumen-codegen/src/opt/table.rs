//! Values by key, for a walk of the dominator tree that has a block before those below it: an entry holds
//! in the block that makes it and those below, and nothing has to be taken out on the way back.

use crate::ir::Value;
use lumen_common::fasthash::FastBuild;
use std::hash::{BuildHasher, Hasher};

pub(super) type Key = [u64; 3];

struct Entry {
    key: Key,
    value: Value,
    /// The number of the first block after those it holds in ([`crate::cfg::Cfg::dom_span`]).
    end: u32,
}

pub(super) struct Table {
    /// By hash, one more than the number of an entry; 0 for none. At least half are free.
    slots: Vec<u32>,
    entries: Vec<Entry>,
    build: FastBuild,
}

impl Table {
    pub(super) fn with_room(entries: usize) -> Table {
        let slots = (2 * entries).next_power_of_two().max(16);
        Table { slots: vec![0; slots], entries: Vec::with_capacity(entries), build: FastBuild::default() }
    }

    /// The number of the entry for `key`, or the slot for a new one.
    #[inline]
    fn find(&self, key: &Key) -> Result<usize, usize> {
        let mut h = self.build.build_hasher();
        key.iter().for_each(|&part| h.write_u64(part));
        let last = self.slots.len() - 1;
        let mut at = h.finish() as usize & last;
        loop {
            match self.slots[at] as usize {
                0 => return Err(at),
                n if self.entries[n - 1].key == *key => return Ok(n - 1),
                _ => at = (at + 1) & last,
            }
        }
    }

    /// What `key` stands for in the block with the number `now`.
    pub(super) fn get(&self, key: &Key, now: u32) -> Option<Value> {
        let entry = &self.entries[self.find(key).ok()?];
        (now < entry.end).then_some(entry.value)
    }

    /// What `key` stands for in the block of `span`. When there is nothing it is `value` from here on.
    #[inline]
    pub(super) fn get_or_insert(&mut self, key: Key, value: Value, (now, end): (u32, u32)) -> Option<Value> {
        match self.find(&key) {
            Ok(n) => {
                let entry = &mut self.entries[n];
                if now < entry.end {
                    return Some(entry.value);
                }
                (entry.value, entry.end) = (value, end);
            }
            Err(slot) => self.add(slot, Entry { key, value, end }),
        }
        None
    }

    /// `key` stands for `value` from here on, in the block of `span` and those below.
    pub(super) fn set(&mut self, key: Key, value: Value, (_, end): (u32, u32)) {
        match self.find(&key) {
            Ok(n) => (self.entries[n].value, self.entries[n].end) = (value, end),
            Err(slot) => self.add(slot, Entry { key, value, end }),
        }
    }

    fn add(&mut self, slot: usize, entry: Entry) {
        self.entries.push(entry);
        self.slots[slot] = self.entries.len() as u32;
        if 2 * self.entries.len() > self.slots.len() {
            self.slots = vec![0; 2 * self.slots.len()];
            for n in 0..self.entries.len() {
                if let Err(slot) = self.find(&self.entries[n].key) {
                    self.slots[slot] = n as u32 + 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_entry_holds_below_its_block_and_through_growth() {
        let mut t = Table::with_room(0);
        assert_eq!(t.get_or_insert([1, 2, 3], Value(1), (2, 5)), None);
        assert_eq!(t.get_or_insert([1, 2, 3], Value(2), (4, 5)), Some(Value(1)));
        for k in 0..1000 {
            assert_eq!(t.get_or_insert([k, 0, 0], Value(k as u32), (4, 5)), None);
        }
        assert_eq!(t.get(&[1, 2, 3], 4), Some(Value(1)));
        assert_eq!(t.get(&[999, 0, 0], 4), Some(Value(999)));
        assert_eq!(t.get(&[1, 2, 3], 5), None);
        assert_eq!(t.get_or_insert([1, 2, 3], Value(3), (5, 9)), None);
        assert_eq!(t.get(&[1, 2, 3], 8), Some(Value(3)));
        t.set([1, 2, 3], Value(4), (8, 9));
        assert_eq!(t.get(&[1, 2, 3], 8), Some(Value(4)));
    }
}
