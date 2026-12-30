//! Named lookup, slot access, and ordered reflection.
use super::shapes::{Shape, index_key};
use super::{NO_SLOT, Props};
use crate::value::{PROP_ACCESSOR, PROP_WRITABLE, PackedValue, PropRef, Property, Value, canonical_index};
use std::mem::ManuallyDrop;
use std::rc::Rc;

/// See [`Props::names`]. Maps of the same [`Props::shape`] have these while one is held.
#[derive(Clone)]
pub(crate) struct Names(Rc<Shape>);

impl std::ops::Deref for Names {
    type Target = [Rc<str>];
    fn deref(&self) -> &[Rc<str>] {
        self.0.keys()
    }
}

impl Props {
    /// The named-entry slot for `key`: a scan of the shape's key list for small shapes (≤
    /// [`lumen_vm::table::shapes::INDEX_THRESHOLD`] keys — most objects), else the shape's shared hash
    /// index. Never finds an element-region entry — those are keyed by the dense sidecar (see
    /// [`Props::slot_of`]).
    #[inline(always)]
    pub(super) fn find(&self, key: &str) -> Option<usize> {
        self.shape_rc.as_ref()?.find(key).map(|s| s as usize)
    }

    /// The classic dense-map slot of canonical index `n` (packed storage has no slots).
    #[inline]
    fn element_slot(&self, n: u32) -> Option<usize> {
        if self.elems.packed_is_some() {
            return None;
        }
        let slot = *self.elems.get(n as usize)?;
        (slot != NO_SLOT).then_some(slot as usize)
    }

    pub(crate) fn get(&self, key: &str) -> Option<PropRef<'_>> {
        if let Some(n) = canonical_index(key) {
            if let Some(p) = self.get_index(n) {
                return Some(p);
            }
            // Every canonical index is recorded in the dense sidecar unless a deliberately
            // sparse, far-ahead insertion has ever occurred. With no such insertion, a dense
            // miss proves absence; scanning the shape's keys is both redundant and especially
            // costly for a hole read from a large array.
            if !self.has_far.get() {
                return None;
            }
        }
        self.entry_at(self.find(key)?)
    }

    /// The memoized own `prototype` slot, for guarded constructor fast paths.
    #[inline]
    pub(crate) fn prototype_slot(&self) -> Option<u32> {
        self.find("prototype").map(|slot| slot as u32)
    }

    pub(crate) fn get_mut(&mut self, key: &str) -> Option<PropMut<'_>> {
        if let Some(n) = canonical_index(key) {
            if self
                .elems
                .packed_ref()
                .and_then(|p| p.get(n as usize))
                .is_some_and(|p| !p.is_hole())
            {
                self.unpack_elements();
            }
        }
        if key.as_bytes().first().is_some_and(|b| b.is_ascii_digit()) {
            self.mirror_invalidate(); // could be an element (see `mirror`)
        }
        let i = self.slot_of(key)?;
        PropMut::new(self, i)
    }

    /// Overwrite the value of own data property `key`, keeping its attributes (a packed
    /// element stays packed, where [`get_mut`](Props::get_mut) would unpack). `false` when
    /// there is no such property.
    pub(crate) fn set_existing_value(&mut self, key: &str, v: Value) -> bool {
        if let Some(n) = canonical_index(key) {
            if let Some(packed) = self.elems.packed_mut() {
                if packed.get(n as usize).is_some_and(|w| !w.is_hole()) {
                    packed.replace(n as usize, PackedValue::pack(v));
                    return true;
                }
            }
        }
        match self.get_mut(key) {
            Some(mut p) => {
                p.set_value(v);
                true
            }
            None => false,
        }
    }

    /// Whether the property at `slot` has a getter or a setter instead of a value.
    #[inline(always)]
    pub(super) fn computed(&self, slot: usize) -> bool {
        self.entries.note(slot).is_some_and(|n| n.0 & PROP_ACCESSOR != 0)
    }

    pub(crate) fn contains(&self, key: &str) -> bool {
        self.get(key).is_some()
    }

    /// The `entries` slot for `key` (named or classic element), or `None`. Backs the bytecode
    /// property inline cache: a hit records the slot so the next access can skip the lookup (see
    /// `Interp::try_ic_get`); only named slots (`< named_len`) are ever recorded.
    #[inline]
    pub(crate) fn slot_of(&self, key: &str) -> Option<usize> {
        self.slot_of_by(key, Shape::find)
    }

    /// [`Props::slot_of`] for the existence check before an insert (see
    /// [`super::shapes::find_for_insert`]).
    #[inline]
    pub(super) fn slot_of_for_insert(&self, key: &str) -> Option<usize> {
        self.slot_of_by(key, super::shapes::find_for_insert)
    }

    #[inline(always)]
    fn slot_of_by(&self, key: &str, find: impl Fn(&Shape, &str) -> Option<u32>) -> Option<usize> {
        if let Some(n) = canonical_index(key) {
            if let Some(slot) = self.element_slot(n) {
                return Some(slot);
            }
            if !self.has_far.get() {
                return None;
            }
        }
        find(self.shape_rc.as_deref()?, key).map(|s| s as usize)
    }

    /// The property at `slot`, or `None` if out of range. A cached slot is only trusted after
    /// the shape matched — the named prefix of `entries` is pinned by the shape.
    #[inline]
    pub(crate) fn entry_at(&self, slot: usize) -> Option<PropRef<'_>> {
        self.entries.peek(slot).map(PropRef::of)
    }

    /// Borrow the word of a data property while its holder cannot change.
    #[inline(always)]
    pub(crate) fn data_packed(&self, slot: usize) -> Option<&PackedValue> {
        let word = self.entries.word(slot)?;
        (!self.computed(slot)).then_some(word)
    }

    /// The value of the data property in `slot`.
    #[inline(always)]
    pub(crate) fn data_at(&self, slot: usize) -> Option<Value> {
        self.data_packed(slot).map(PackedValue::unpack)
    }

    /// [`Props::data_at`] as the word it is kept as.
    #[inline(always)]
    pub(crate) fn data_word(&self, slot: usize) -> Option<u64> {
        self.data_packed(slot).map(PackedValue::bits)
    }

    /// Where the word of the writable data property at `slot` is for as long as the map only changes in
    /// its values. `None` for entries that the next write moves.
    #[cfg(feature = "jit")]
    pub(in crate::value) fn place_of(&self, slot: usize) -> Option<usize> {
        let open = self.entries.note(slot).is_none_or(|n| n.0 & (PROP_ACCESSOR | PROP_WRITABLE) == PROP_WRITABLE);
        let word = self.entries.word(slot).filter(|_| open && !self.entries.is_shared())?;
        Some(std::ptr::from_ref(word) as usize)
    }

    /// Element `n` in packed storage.
    #[inline(always)]
    pub(crate) fn packed_at(&self, n: usize) -> Option<Value> {
        let item = self.elems.packed_item(n)?;
        (!item.is_hole()).then(|| item.unpack())
    }

    /// Mutable [`entry_at`], for the property write inline cache.
    #[inline]
    pub(crate) fn entry_at_mut(&mut self, slot: usize) -> Option<PropMut<'_>> {
        self.leave_mirror(slot);
        PropMut::new(self, slot)
    }

    /// Give the writable data property at `slot` the value `value`; `false` when it is none.
    #[inline]
    pub(crate) fn write_data_slot(&mut self, slot: usize, value: &Value) -> bool {
        let open = self.entries.note(slot).is_none_or(|n| n.0 & (PROP_ACCESSOR | PROP_WRITABLE) == PROP_WRITABLE);
        if !open || slot >= self.entries.len() {
            return false;
        }
        self.leave_mirror(slot);
        let was = self.bit_at(slot);
        *self.entries.word_mut(slot).expect("below the length") = PackedValue::pack(value.clone());
        self.tell(slot, was);
        true
    }

    /// Give the property at `slot`, a number that may be written, the value `n`; `false`, with nothing changed, when
    /// it is no number or may have a mirror.
    #[inline(always)]
    pub(crate) fn renumber(&mut self, slot: usize, n: f64) -> bool {
        let number = !self.elems.is_present() && self.entries.word(slot).is_some_and(|word| word.as_num().is_some());
        if number {
            let word = self.entries.word_mut(slot).expect("below the length");
            std::mem::forget(std::mem::replace(word, PackedValue::pack(Value::Num(n))));
        }
        number
    }

    /// The property at `slot` changes without its mirror.
    #[inline]
    fn leave_mirror(&mut self, slot: usize) {
        // A mirror lives in the sidecar: without one there is nothing to invalidate, and the
        // key check (a walk of a shared shape's chain) is skipped for every plain object.
        if self.elems.is_present()
            && (slot >= self.named_len()
                || self.shape_rc.as_ref().is_some_and(|s| {
                    s.key_at(slot)
                        .as_bytes()
                        .first()
                        .is_some_and(|b| b.is_ascii_digit())
                }))
        {
            self.mirror_invalidate(); // could be an element (see `mirror`)
        }
    }

    /// Canonical indices of the element-region entries (slots past the named prefix), ascending,
    /// with their slots.
    pub(super) fn element_region(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        let named = self.named_len();
        let has_region = self.entries.len() > named;
        (0..if has_region { self.elems.len() } else { 0 }).filter_map(move |n| {
            let slot = *self.elems.get(n)? as usize;
            (slot != NO_SLOT as usize && slot >= named).then_some((n, slot))
        })
    }

    /// Keys in insertion order for named keys; packed and element-region keys ascending first.
    /// Private-name slots (`#x`) are never enumerable/observable, so they are excluded here (and
    /// from [`ordered_keys`]); private access reads them via [`get`] directly.
    pub(crate) fn keys(&self) -> Vec<Rc<str>> {
        self.elems
            .packed_ref()
            .into_iter()
            .flat_map(|p| p.iter().enumerate())
            .filter(|(_, p)| !p.is_hole())
            .map(|(n, _)| index_key(n))
            .chain(self.element_region().map(|(n, _)| index_key(n)))
            .chain(self.shape_keys().iter().cloned())
            .filter(|k| !crate::interpreter::Interp::is_private_key(k))
            .collect()
    }

    /// Keys in spec [[OwnPropertyKeys]] order: array-index keys ascending, then other string keys
    /// in insertion order, then symbol keys in insertion order.
    pub(crate) fn ordered_keys(&self) -> Vec<Rc<str>> {
        let mut ints: Vec<(u32, Rc<str>)> = Vec::new();
        let mut strs: Vec<Rc<str>> = Vec::new();
        let mut syms: Vec<Rc<str>> = Vec::new();
        if let Some(packed) = self.elems.packed_ref() {
            ints.extend(
                packed
                    .iter()
                    .enumerate()
                    .filter(|(_, p)| !p.is_hole())
                    .map(|(n, _)| (n as u32, index_key(n))),
            );
        }
        ints.extend(self.element_region().map(|(n, _)| (n as u32, index_key(n))));
        let mut named_ints = false;
        for k in self.shape_keys() {
            if crate::interpreter::Interp::is_private_key(k) {
                continue; // private-element slot — not an observable own key
            }
            if crate::interpreter::Interp::is_sym_key(k) {
                syms.push(k.clone());
            } else if let Some(n) = canonical_index(k) {
                ints.push((n, k.clone()));
                named_ints = true;
            } else {
                strs.push(k.clone());
            }
        }
        if named_ints {
            ints.sort_by_key(|(n, _)| *n);
        }
        ints.into_iter()
            .map(|(_, k)| k)
            .chain(strs)
            .chain(syms)
            .collect()
    }

    /// The names of a map of enumerable properties without elements, when the map shares its shape.
    pub(crate) fn names(&self) -> Option<Names> {
        let shape = self.shape_rc.as_ref().filter(|s| !s.owned() && s.len() > 0 && !s.hides)?;
        let shown = |slot| self.entry_at(slot).is_some_and(|p| p.enumerable());
        (self.only_named() && (!self.entries.is_noted() || (0..shape.len()).all(shown))).then(|| Names(shape.clone()))
    }

    /// Every property: named keys in slot order, then the elements ascending.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (Rc<str>, PropRef<'_>)> {
        let packed = self.packed().iter().enumerate();
        self.iter_unpacked().chain(packed.filter(|(_, word)| !word.is_hole()).map(|(n, word)| (index_key(n), PropRef::elem(word))))
    }

    /// [`Props::iter`] without those in [`Props::packed`].
    pub(crate) fn iter_unpacked(&self) -> impl Iterator<Item = (Rc<str>, PropRef<'_>)> {
        self.shape_keys()
            .iter()
            .cloned()
            .zip(self.all_entries())
            .filter(|(k, _)| &**k != super::shapes::GAP)
            .chain(
                self.element_region()
                    .map(|(n, slot)| (index_key(n), self.entry(slot))),
            )
    }

    /// The elements from 0 on that are ordinary values, and holes.
    pub(crate) fn packed(&self) -> &[PackedValue] {
        self.elems.packed_ref().unwrap_or(&[])
    }

    /// Named (shape-keyed) entries only, in slot order, borrowing the keys. Private names are there too,
    /// and with them the one of a place where a property was taken out.
    pub(crate) fn iter_named(&self) -> impl Iterator<Item = (&Rc<str>, PropRef<'_>)> {
        self.shape_keys().iter().zip(self.all_entries())
    }

    #[inline]
    pub(super) fn all_entries(&self) -> impl Iterator<Item = PropRef<'_>> {
        self.entries.entries().map(PropRef::of)
    }

    /// Every live property value, including keyless packed elements (for GC tracing).
    pub(crate) fn values(&self) -> impl Iterator<Item = PropRef<'_>> {
        self.elems
            .packed_ref()
            .into_iter()
            .flat_map(|p| p.iter())
            .filter(|p| !p.is_hole())
            .map(PropRef::elem)
            .chain(self.all_entries())
    }

    pub(crate) fn highest_nonconfig_index_from(&self, from: usize) -> Option<usize> {
        // Packed elements are all configurable.
        let region = self
            .element_region()
            .filter(|&(n, slot)| n >= from && !self.entry(slot).configurable())
            .map(|(n, _)| n);
        let named = self.iter_named().filter_map(|(k, p)| {
            (!p.configurable())
                .then(|| canonical_index(k).map(|n| n as usize))
                .flatten()
                .filter(|&n| n >= from)
        });
        region.chain(named).max()
    }

    /// No property that has a name can be deleted any more, nor written if `freeze`.
    pub(crate) fn restrict(&mut self, freeze: bool) {
        for slot in 0..self.named_len() {
            if self.shape_keys().get(slot).is_some_and(|k| crate::interpreter::Interp::is_private_key(k)) {
                continue;
            }
            let Some(mut p) = self.entry_at_mut(slot) else { continue };
            p.set_configurable(false);
            if freeze && !p.accessor() {
                p.set_writable(false);
            }
        }
        self.mark_odd();
        self.note_structural();
    }

    pub(crate) fn integrity_ok(&self, frozen: bool) -> bool {
        let valid = |p: &Property| !p.configurable() && (!frozen || p.accessor() || !p.writable());
        let named = self.named_len();
        // A packed element is configurable: only holes pass.
        self.elems
            .packed_ref()
            .is_none_or(|p| p.iter().all(PackedValue::is_hole))
            && self.all_entries().skip(named).all(|p| valid(&p))
            && self
                .iter_named()
                .all(|(k, p)| crate::interpreter::Interp::is_private_key(k) || valid(&p))
    }
}

/// A property of a map, to change in place: it is taken out, and put back when this goes.
pub(crate) struct PropMut<'a> {
    props: &'a mut Props,
    slot: usize,
    /// [`Props::bit_at`] the slot before.
    was: u16,
    prop: ManuallyDrop<Property>,
}

impl<'a> PropMut<'a> {
    #[inline]
    fn new(props: &'a mut Props, slot: usize) -> Option<PropMut<'a>> {
        let was = props.bit_at(slot);
        // SAFETY: the drop settles it, and the map is borrowed until then.
        let prop = ManuallyDrop::new(unsafe { props.entries.lift(slot)? });
        Some(PropMut { props, slot, was, prop })
    }
}

impl Drop for PropMut<'_> {
    #[inline]
    fn drop(&mut self) {
        let noted = self.props.entries.is_noted();
        if self.prop.accessor() || !self.prop.writable() {
            self.props.end_plain_array();
        }
        // SAFETY: lifted by `new`, and not used after this.
        unsafe { self.props.entries.settle(self.slot, ManuallyDrop::take(&mut self.prop)) };
        if noted != self.props.entries.is_noted() {
            self.props.note_storage();
        }
        self.props.tell(self.slot, self.was);
    }
}

impl std::ops::Deref for PropMut<'_> {
    type Target = Property;
    #[inline(always)]
    fn deref(&self) -> &Property {
        &self.prop
    }
}

impl std::ops::DerefMut for PropMut<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Property {
        &mut self.prop
    }
}
