//! Property insertion, removal, and shape maintenance.
#[cfg(feature = "compiler")]
use super::shapes::shape_by_id;
use super::shapes::{
    OWNED_THRESHOLD, SHAPE_EMPTY, SHAPE_ODD, Shape, fresh_owned_id, shape_owned_from,
    intern_key, shape_step, shape_transition, shape_without,
};
use super::{MIRROR_HOLE, MIRROR_NO_HOLES, MIRROR_OK, NO_SLOT, Props};
use crate::value::{PROP_PLAIN, PackedValue, Property, Value, canonical_index};
use std::rc::Rc;

/// What giving the same keys to objects of a few shapes did ([`Props::define_all`]).
#[derive(Default)]
pub(crate) struct Added(std::cell::RefCell<Vec<Step>>);

impl Added {
    const MOST: usize = 4;
}

struct Step {
    /// The shape before, which `to` keeps in the table: it comes from it.
    from: u32,
    to: Rc<Shape>,
    /// Where the value of each key goes; those past the end are in order.
    slots: Box<[u32]>,
}

impl Props {
    /// Replay named keys in the current heap's shape table.
    #[cfg(any(feature = "parallel", all(test, feature = "compiler")))]
    pub(in crate::value) fn remap_shape(
        &mut self,
        memo: &mut std::collections::HashMap<u32, Rc<Shape>>,
    ) {
        let Some(old) = self.shape_rc.as_ref() else {
            return;
        };
        let shape = if old.owned() {
            // Owned shapes must never become shared between objects.
            shape_owned_from(Some(old))
        } else if let Some(shape) = memo.get(&old.id) {
            shape.clone()
        } else {
            let mut next = None;
            for key in old.keys() {
                next = shape_transition(next.as_ref(), key);
                if next.is_none() {
                    self.set_shape(shape_owned_from(Some(old)));
                    return;
                }
            }
            let shape = next.expect("nonempty shape");
            memo.insert(old.id, shape.clone());
            shape
        };
        self.set_shape(shape);
    }

    /// Drop every property (used by the GC to break a garbage object's reference cycles).
    pub(crate) fn clear(&mut self) {
        self.note_structural();
        self.entries.clear();
        self.elems.clear();
        self.shape_rc = None;
        self.shape.set(self.marks() | SHAPE_EMPTY);
    }

    /// Install `shape` as this map's shape.
    #[inline]
    fn set_shape(&mut self, shape: Rc<Shape>) {
        self.shape.set(shape.id | self.marks());
        self.shape_rc = Some(shape);
    }

    /// Detach to an owned shape holding the current key list (a structural change that is not
    /// a tree transition follows).
    fn detach_shape(&mut self) -> &mut Shape {
        if !self.shape_rc.as_ref().is_some_and(|s| s.owned()) {
            let owned = shape_owned_from(self.shape_rc.as_deref());
            self.set_shape(owned);
        }
        let shape = self.shape_rc.as_mut().expect("owned shape just installed");
        Rc::get_mut(shape).expect("owned shapes have one owner")
    }

    /// Re-id an owned shape after mutating its key list, and mirror the id here.
    fn reid_owned_shape(&mut self) {
        let id = fresh_owned_id();
        let shape = self.shape_rc.as_mut().expect("owned shape");
        Rc::get_mut(shape).expect("owned shapes have one owner").id = id;
        self.shape.set(id | self.marks());
    }

    /// Add `key` to the shape: a tree transition while the shape is shared and small, else an
    /// in-place append on an owned shape (detaching first when the shared chain would grow past
    /// [`OWNED_THRESHOLD`] or the parent has too many transitions).
    fn transition_key(&mut self, key: &str) -> Rc<str> {
        let shared = self.shape_rc.as_ref().is_none_or(|s| !s.owned());
        if shared && self.named_len() < OWNED_THRESHOLD {
            if let Some(child) = shape_transition(self.shape_rc.as_ref(), key) {
                let key = child.last_key().expect("transition adds a key").clone();
                self.set_shape(child);
                return key;
            }
        }
        let key = intern_key(key);
        self.detach_shape().push_key(key.clone());
        self.reid_owned_shape();
        key
    }

    /// Make room for a new named property at slot `named_len` (the end of the named prefix):
    /// an element sitting there moves to the end of `entries`. Returns the slot.
    fn open_named_slot(&mut self, prop: Property) -> usize {
        let slot = self.named_len();
        self.reserve_entry();
        if slot < self.entries.len() {
            let displaced = self.entries.replace(slot, prop);
            self.entries.push(displaced);
            let moved_to = (self.entries.len() - 1) as u32;
            if self.elems.is_present() {
                for e in self.elems.iter_mut() {
                    if *e == slot as u32 {
                        *e = moved_to;
                        break;
                    }
                }
            }
        } else {
            self.entries.push(prop);
        }
        slot
    }

    /// Insert a key *known to be absent* (the caller shape-validated the map), landing on a
    /// *known* child shape: skips both the existence scan and the transition-table lookup that
    /// [`Props::insert`] pays. `new_shape` must be the memoized `shape_transition(shape, key)`
    /// result recorded when this (shape, key) pair was first inserted the slow way — a shared
    /// shape id (see [`Props::shape_is_shared`]). Returns `false` when that shape had been
    /// reclaimed and the insert took the ordinary transition instead (the caller's recorded id is
    /// stale; see [`Props::shape`] for the one the map landed on).
    #[cfg(feature = "compiler")]
    pub(crate) fn append_new(&mut self, key: Rc<str>, prop: Property, new_shape: u32) -> bool {
        self.note_structural();
        self.note_entry(&prop);
        let Some(child) = shape_by_id(new_shape) else {
            let slot = self.open_named_slot(prop);
            self.transition_key(&key);
            self.note_inserted(slot, &key);
            return false;
        };
        debug_assert_eq!(child.last_key().map(|k| &**k), Some(&*key));
        debug_assert_eq!(child.len(), self.named_len() + 1);
        let slot = self.open_named_slot(prop);
        self.set_shape(child);
        self.note_inserted(slot, &key);
        true
    }

    /// [`Props::insert`] of a key that a shape step taken before proves absent; gives `prop` back
    /// when none does.
    #[inline]
    fn insert_step(&mut self, key: &str, prop: Property) -> Result<(), Property> {
        if key.as_bytes().first().is_none_or(u8::is_ascii_digit)
            || self.named_len() >= OWNED_THRESHOLD
            || !self.shape_is_shared()
        {
            return Err(prop);
        }
        let Some(child) = shape_step(self.shape_of_keys() & !SHAPE_ODD, key) else { return Err(prop) };
        self.note_structural();
        self.note_entry(&prop);
        self.open_named_slot(prop);
        self.set_shape(child);
        Ok(())
    }

    pub(crate) fn insert(&mut self, key: impl AsRef<str>, prop: Property) {
        let key = key.as_ref();
        let prop = match self.insert_step(key, prop) {
            Ok(()) => return,
            Err(prop) => prop,
        };
        let index = canonical_index(key);
        if let Some(n) = index.filter(|_| self.elem_mode.get() && !self.has_far.get()) {
            self.unpack_for_sparse_fill(n);
        }
        self.note_entry(&prop);
        let mut prop = prop;
        if let (Some(n), Some(packed)) = (index, self.elems.packed_ref()) {
            let n = n as usize;
            let near = n < packed.len() || (!self.has_far.get() && n <= packed.len() + 256);
            match prop.into_elem() {
                Ok(w) if near => {
                    self.note_structural();
                    let packed = self.elems.packed_mut().unwrap();
                    if n < packed.len() {
                        packed[n] = w;
                    } else {
                        packed.resize_with(n, || PackedValue::pack(Value::Empty));
                        packed.push(w);
                    }
                    return;
                }
                Ok(w) => {
                    prop = Property::from_elem(w);
                    self.has_far.set(true);
                }
                Err(p) => {
                    prop = p;
                    if near {
                        self.unpack_elements();
                    } else {
                        self.has_far.set(true);
                    }
                }
            }
        }
        if let Some(i) = self.slot_of_for_insert(key) {
            drop(self.entries.replace(i, prop));
            self.note_storage();
            if self.elems.mirror_flags() & MIRROR_OK != 0
                && key.as_bytes().first().is_some_and(|b| b.is_ascii_digit())
            {
                match index {
                    Some(n) if (n as usize) < self.elems.mirror_len() => {
                        // Replacing an existing entry: position n already had the element.
                        self.mirror_sync(n as usize, i, false)
                    }
                    // A far/map-only index entry stays outside the mirror's range: fine.
                    Some(_) => {}
                    None => self.mirror_invalidate(), // "007"-style: not canonical, be safe
                }
            }
            return;
        }
        self.note_structural();
        let dense_element = self.elem_mode.get()
            && !self.elems.packed_is_some()
            && index.is_some_and(|n| n as usize <= self.elems.len() + 256);
        let slot = if dense_element {
            // An array element: no shape transition, element region (after the named prefix).
            // Farther-out indices become named keys (`has_far`) so they stay reachable by name.
            self.reserve_entry();
            self.entries.push(prop);
            self.entries.len() - 1
        } else {
            let slot = self.open_named_slot(prop);
            self.transition_key(key);
            slot
        };
        self.note_inserted(slot, key);
    }

    /// Whether every property is a plain data property under a name that is no index.
    pub(crate) fn all_plain(&self) -> bool {
        !self.elems.is_present()
            && !self.elem_mode.get()
            && !self.has_far.get()
            && (!self.entries.is_noted() || (0..self.entries.len()).all(|slot| self.plain_at(slot)))
    }

    /// Whether what is at `slot` is a writable, enumerable and configurable data property.
    #[inline]
    fn plain_at(&self, slot: usize) -> bool {
        self.entries.note(slot).is_none_or(|n| n.0 == PROP_PLAIN)
    }

    /// Whether there is no property, and nothing depends on that.
    pub(crate) fn is_blank(&self) -> bool {
        self.named_len() == 0
            && self.entries.is_empty()
            && !self.elems.is_present()
            && !self.elem_mode.get()
            && !self.proto_flag.get()
    }

    /// Give this blank map of an ordinary object the properties of `from` but those named in
    /// `left_out`. `false`, and nothing is done, unless all are plain data properties under names.
    pub(crate) fn fill_from<K: AsRef<str>>(&mut self, from: &Props, left_out: &[K]) -> bool {
        debug_assert!(self.is_blank());
        if !from.all_plain() {
            return false;
        }
        let mut gone: Vec<usize> = left_out.iter().filter_map(|k| from.find(k.as_ref())).collect();
        gone.sort_unstable();
        gone.dedup();
        let mut shape_rc = from.clone_shape_rc();
        for &slot in gone.iter().rev() {
            let shape = shape_rc.take().expect("it has the key");
            let rest = if shape.owned() { None } else { shape_without(&shape, slot) };
            shape_rc = Some(rest.unwrap_or_else(|| {
                let mut own = shape_owned_from(Some(&shape));
                Rc::get_mut(&mut own).expect("just made").remove_key(slot);
                own
            }));
        }
        let shape_rc = shape_rc.filter(|s| s.len() != 0);
        let n = from.named_len() - gone.len();
        if self.entries.capacity() < n {
            self.outgrow(n);
            self.make_room(n);
        }
        let mut words = from.entries.words();
        if gone.is_empty() {
            self.entries.extend_words(words.cloned());
        } else {
            for slot in 0..from.named_len() {
                let word = words.next().expect("one for each name");
                if gone.binary_search(&slot).is_err() {
                    self.entries.push_word(word.clone());
                }
            }
        }
        self.shape.set(shape_rc.as_ref().map_or(SHAPE_EMPTY, |s| s.id) | self.marks());
        self.shape_rc = shape_rc;
        true
    }

    /// Give an ordinary extensible object the plain data property `key`, in place of one of its own
    /// if that is as plain. `false`: `key` may be an index, or the property is another kind.
    pub(crate) fn define_plain(&mut self, key: &str, value: &Value) -> bool {
        if key.as_bytes().first().is_none_or(u8::is_ascii_digit) {
            return false;
        }
        if self.insert_step(key, Property::plain(value.clone())).is_ok() {
            return true;
        }
        match self.find(key) {
            Some(slot) if !self.plain_at(slot) => false,
            Some(slot) => self.write_data_slot(slot, value),
            None => {
                self.insert(key, Property::plain(value.clone()));
                true
            }
        }
    }

    /// [`Props::define_plain`] of each of `keys`, which are different, with its value. `added` keeps
    /// what that did.
    pub(crate) fn define_all<'a>(&mut self, keys: &[Rc<str>], values: impl Iterator<Item = &'a Value>, added: &Added) -> bool {
        let before = self.shape_of_keys();
        let plain = before & SHAPE_ODD == 0
            && self.shape_is_shared()
            && !self.entries.is_noted()
            && self.entries.len() == self.named_len()
            && !self.elems.is_present()
            && !self.elem_mode.get();
        if !plain {
            return keys.iter().zip(values).all(|(key, value)| self.define_plain(key, value));
        }
        let known = added.0.borrow();
        let Some(step) = known.iter().find(|s| s.from == before) else {
            drop(known);
            if !keys.iter().zip(values).all(|(key, value)| self.define_plain(key, value)) {
                return false;
            }
            let slots: Option<Box<[u32]>> = keys.iter().map(|key| self.find(key).map(|slot| slot as u32)).collect();
            if let (Some(slots), Some(to), true) = (slots, &self.shape_rc, self.shape_is_shared() && self.odd() == 0) {
                let mut known = added.0.borrow_mut();
                known.truncate(Added::MOST - 1);
                known.insert(0, Step { from: before, to: to.clone(), slots });
            }
            return true;
        };
        self.note_structural();
        let need = step.to.len();
        if self.entries.capacity() < need {
            self.outgrow(need);
            self.make_room(need - self.entries.len());
        }
        for (&slot, value) in step.slots.iter().zip(values) {
            let word = PackedValue::pack(value.clone());
            match self.entries.word_mut(slot as usize) {
                Some(old) => *old = word,
                None => self.entries.push_word(word),
            }
        }
        self.set_shape(step.to.clone());
        true
    }

    /// Remove `entries[slot]`, shifting later slots down and repointing the dense map. The
    /// shape is the caller's business.
    fn remove_slot(&mut self, slot: usize) -> Property {
        let removed = self.entries.remove(slot);
        // Dense slots shift down past the removed entry; the removed key's own slot holes.
        if self.elems.is_present() {
            for e in self.elems.iter_mut() {
                if *e == NO_SLOT {
                    continue;
                }
                match (*e as usize).cmp(&slot) {
                    std::cmp::Ordering::Equal => *e = NO_SLOT,
                    std::cmp::Ordering::Greater => *e -= 1,
                    std::cmp::Ordering::Less => {}
                }
            }
        }
        removed
    }

    /// Leave no more than `len` of the elements of an array that has nothing but packed ones and a
    /// writable `length`. `false`, and nothing is done, for any other map, and for one not that long.
    pub(crate) fn shorten(&mut self, len: usize) -> bool {
        let bare = self.only_length() && self.elems.packed_is_some() && !self.proto_flag.get();
        let writable = |p: &Property| p.meta.0 & crate::value::PROP_FLAG_MASK == crate::value::PROP_WRITABLE;
        if !bare || !writable(&self.entry(0)) || !self.entry(0).num_value().is_some_and(|n| n >= len as f64) {
            return false;
        }
        if let Some(packed) = self.elems.packed_mut() {
            packed.truncate(len);
        }
        self.write_data_slot(0, &Value::Num(len as f64))
    }

    /// Remove every canonical-index key `>= from` in one pass — array truncation
    /// (`arr.length = n`). Entries compact and the dense map rebuilds once: O(n) total, where
    /// the per-key [`Props::remove`] loop it replaces was O(n) *per key*.
    pub(crate) fn remove_indices_from(&mut self, from: usize) {
        let packed_remove = self
            .elems
            .packed_ref()
            .is_some_and(|p| p.len() > from && p[from..].iter().any(|p| !p.is_hole()));
        let named = self.named_len();
        // Slot → canonical index for every dense-mapped entry (element region and named index
        // keys alike).
        let mut slot_index: Vec<u32> = vec![NO_SLOT; self.entries.len()];
        if !self.elems.packed_is_some() {
            for n in 0..self.elems.len() {
                let slot = self.elems[n];
                if slot != NO_SLOT {
                    slot_index[slot as usize] = n as u32;
                }
            }
        }
        let keep: Vec<bool> = {
            let keys = self.shape_keys();
            (0..self.entries.len())
                .map(|slot| {
                    if slot < named {
                        !canonical_index(&keys[slot]).is_some_and(|n| n as usize >= from)
                    } else {
                        slot_index[slot] == NO_SLOT || (slot_index[slot] as usize) < from
                    }
                })
                .collect()
        };
        let any_named = keep[..named].iter().any(|k| !k);
        let any_entry = keep.iter().any(|k| !k);
        if !packed_remove && !any_entry {
            return;
        }
        self.note_structural();
        if let Some(packed) = self.elems.packed_mut() {
            packed.truncate(from);
        }
        if !any_entry {
            return;
        }
        self.entries.retain(|slot| keep[slot]);
        // Element-region entries need their index back once the dense map is rebuilt.
        let mut kept_indices: Vec<(usize, u32)> = Vec::new();
        let mut new_slot = 0;
        for (old_slot, &k) in keep.iter().enumerate() {
            if k {
                if old_slot >= named && slot_index[old_slot] != NO_SLOT {
                    kept_indices.push((new_slot, slot_index[old_slot]));
                }
                new_slot += 1;
            }
        }
        if any_named {
            // A removal shifts named slots: not a tree transition, so detach to an owned shape.
            let keep_named = &keep[..named];
            self.detach_shape().retain_keys(|slot, _| keep_named[slot]);
            self.reid_owned_shape();
        }
        self.elems.clear_elems();
        self.elems.mirror_reset();
        for slot in 0..self.named_len() {
            let key = self.shape_rc.as_ref().expect("named keys").key_at(slot);
            if let Some(n) = canonical_index(key) {
                self.note_index_inserted(slot, n);
            }
        }
        for (slot, n) in kept_indices {
            self.note_index_inserted(slot, n);
        }
    }

    pub(crate) fn remove(&mut self, key: &str) -> bool {
        let index = canonical_index(key);
        if let (Some(n), Some(packed)) = (index, self.elems.packed_ref()) {
            if packed.get(n as usize).is_some_and(|p| !p.is_hole()) {
                self.note_structural();
                self.elems.packed_mut().unwrap()[n as usize] = PackedValue::pack(Value::Empty);
                return true;
            }
        }
        let Some(i) = self.slot_of(key) else {
            return false;
        };
        self.note_structural();
        if self.elems.mirror_flags() & MIRROR_OK != 0 {
            if let Some(n) = index {
                if (n as usize) < self.elems.mirror_len()
                    && self.elems.mirror_get(n as usize).unwrap().to_bits() != MIRROR_HOLE
                {
                    *self.elems.mirror_get_mut(n as usize).unwrap() = f64::from_bits(MIRROR_HOLE);
                    *self.elems.mirror_flags_mut() &= !MIRROR_NO_HOLES;
                    *self.elems.mirror_holes_mut() += 1;
                }
            }
        }
        let named = i < self.named_len();
        self.remove_slot(i);
        if named {
            // (Element region removals leave the shape alone: array shapes track named keys only.)
            match self.shape_rc.as_ref().filter(|s| !s.owned()).and_then(|s| shape_without(s, i)) {
                Some(rest) if rest.len() == 0 => {
                    self.shape_rc = None;
                    self.shape.set(self.marks() | SHAPE_EMPTY);
                }
                Some(rest) => self.set_shape(rest),
                None => {
                    self.detach_shape().remove_key(i);
                    self.reid_owned_shape();
                }
            }
        }
        true
    }
}
