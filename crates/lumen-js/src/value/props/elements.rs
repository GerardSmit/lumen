//! Dense element storage and array length access.

use super::{MIRROR_HOLE, MIRROR_NO_HOLES, MIRROR_OK, NO_SLOT, Props};
use crate::value::{PackedValue, PropRef, Property, Value};

impl Props {
    /// Reserve the exact backing storage for a dense array whose initial length is known.
    /// `entries` needs one additional slot for the array's own `length` property. Small literals
    /// use the keyless packed representation: it avoids allocating/cloning one decimal string key
    /// per element, while all indexed/reflection paths already understand packed properties.
    /// Larger numeric arrays retain the raw-f64 mirror.
    pub(crate) fn reserve_dense_exact(&mut self, len: usize, numeric: bool) {
        if (1..=32).contains(&len) {
            self.entries.reserve_exact(1); // own `length`
            self.elems
                .install_packed(super::PackedVec::with_capacity(len));
        } else {
            self.entries.reserve_exact(len.saturating_add(1));
            self.elems.reserve_exact(len);
        }
        if numeric && !self.elems.packed_is_some() {
            self.elems.mirror_reserve_exact(len);
        }
    }

    /// Install `elems` as the packed dense elements `0..elems.len()` of a map that has no index yet: a
    /// split view materializing in place (see `crate::split_view`), or an `arguments` object. The same
    /// storage a compact builtin array of that length gets.
    pub(crate) fn adopt_packed_elements(&mut self, elems: Vec<PackedValue>) {
        debug_assert!(self.elems.packed_ref().is_none_or(|p| p.is_empty()) && self.elems.len() == 0 && !self.has_far.get());
        if elems.is_empty() {
            return;
        }
        self.elem_mode.set(true);
        self.elems.install_packed(super::PackedVec::from(elems));
    }

    /// Mark this map as an array's (see `elem_mode`). One-way, set when the owning object
    /// becomes `Exotic::Array`.
    #[inline]
    pub(crate) fn mark_array(&self) {
        self.elem_mode.set(true);
    }

    /// The own `length` slot, resolved through the shape's memo on arrays with more named properties.
    #[inline]
    fn length_slot(&self) -> Option<usize> {
        if self.is_plain_array() {
            return Some(0);
        }
        self.find("length")
    }

    pub(crate) fn length_property(&self) -> Option<PropRef<'_>> {
        self.length_slot().map(|slot| self.entry(slot))
    }

    /// Have `length`, all that a new array has, be `len`.
    #[cfg(feature = "jit")]
    pub(crate) fn first_length(&mut self, len: u32) {
        debug_assert!(self.only_length());
        *self.entries.word_mut(0).expect("the length") = PackedValue::pack(Value::Num(len.into()));
        self.tell_length(0, len.into());
    }

    /// Whether `length` is the only named property.
    #[inline]
    pub(crate) fn only_length(&self) -> bool {
        self.named_len() == 1 && self.find("length").is_some()
    }

    /// Whether every property is a named one. Its name may be an index.
    #[inline]
    pub(crate) fn all_named(&self) -> bool {
        !self.elems.is_present() && !self.elem_mode.get()
    }

    /// Whether there is an element, that is a property that is no named one.
    #[inline]
    pub(crate) fn has_elements(&self) -> bool {
        self.entries.len() > self.named_len() || self.elems.packed_ref().is_some_and(|p| p.iter().any(|p| !p.is_hole()))
    }

    /// Whether some property is, or was, no plain data property.
    #[inline]
    pub(crate) fn is_noted(&self) -> bool {
        self.entries.is_noted()
    }

    /// Whether there is no property but named ones.
    #[inline]
    pub(crate) fn only_named(&self) -> bool {
        !self.elems.is_present() && !self.elem_mode.get() && !self.has_far.get()
    }

    /// Whether there is no property at all.
    #[inline]
    pub(crate) fn is_bare(&self) -> bool {
        self.named_len() == 0 && self.only_named()
    }

    /// Append `v` at index `length` of a plain array whose own `length` is a writable data
    /// property holding a whole number below 2^32 - 1, and bump `length`: the storage half of
    /// `push(v)` (the caller has proved extensibility and that no prototype has elements).
    /// Hands `v` back when this array isn't that simple.
    #[inline]
    pub(crate) fn push_array_element(&mut self, v: Value) -> Result<f64, Value> {
        let Some(slot) = self.length_slot() else {
            return Err(v);
        };
        let lp = self.entry(slot);
        let Some(len) = lp.num_value().and_then(crate::eval::array_index).filter(|_| lp.writable()) else {
            return Err(v);
        };
        let packed = match self.elems.packed_mut() {
            Some(p) if p.len() == len as usize && !self.has_far.get() && self.elem_mode.get() => p,
            _ => {
                if let Err(p) = self.try_append_element(len, Property::plain(v)) {
                    return Err(p.into_value());
                }
                return Ok(self.count_to(slot, len));
            }
        };
        packed.push(PackedValue::pack(v));
        self.note_structural();
        Ok(self.count_to(slot, len))
    }

    /// The number at `slot` is one more than `len` now.
    #[inline]
    fn count_to(&mut self, slot: usize, len: u32) -> f64 {
        let n = len as f64 + 1.0;
        *self.entries.word_mut(slot).expect("the length") = PackedValue::pack(Value::Num(n));
        self.tell_length(slot, n);
        n
    }

    /// The own property for canonical index `n`, without hashing. `None` only means "not in the
    /// dense map" — the caller must fall back to the string-keyed path, not conclude absence.
    #[inline]
    pub(crate) fn get_index(&self, n: u32) -> Option<PropRef<'_>> {
        if let Some(packed) = self.elems.packed_ref() {
            return packed
                .get(n as usize)
                .filter(|p| !p.is_hole())
                .map(PropRef::elem);
        }
        let slot = *self.elems.get(n as usize)?;
        if slot == NO_SLOT {
            return None;
        }
        Some(self.entry(slot as usize))
    }

    /// The own property for index `n`, `None` when there is none.
    #[inline]
    pub(crate) fn find_index(&self, n: u32) -> Option<PropRef<'_>> {
        match self.get_index(n) {
            None if self.has_far.get() => self.entry_at(self.far_slot(n)?),
            found => found,
        }
    }

    /// The slot of index `n` among the named properties.
    pub(super) fn far_slot(&self, n: u32) -> Option<usize> {
        let slot = self.shape_rc.as_ref()?.find_by(|| super::shapes::hash_index(n), |k| super::shapes::names_index(k, n));
        slot.map(|s| s as usize)
    }

    /// Overwrite the value of index `n` where it is a named property that takes any.
    pub(crate) fn set_far_value(&mut self, n: u32, v: Value) -> Result<(), Value> {
        let slot = if self.has_far.get() && self.get_index(n).is_none() { self.far_slot(n) } else { None };
        if slot.is_some_and(|slot| self.write_data_slot(slot, &v)) { Ok(()) } else { Err(v) }
    }

    /// Move packed elements to classic storage: an element is about to need descriptor bits
    /// (or a `&mut Property`) that a packed word cannot hold.
    pub(super) fn unpack_elements(&mut self) {
        let Some(packed) = self.elems.packed_mut() else {
            return;
        };
        let words = std::mem::take(packed).into_vec(0);
        self.note_structural();
        self.elems.drop_packed();
        if !self.elem_mode.get() {
            for (n, w) in words.into_iter().enumerate() {
                if !w.is_hole() {
                    self.insert(super::shapes::index_key(n), Property::from_elem(w));
                }
            }
            return;
        }
        debug_assert_eq!(self.elems.len(), 0);
        self.elems.classic_mut();
        self.elems.mirror_off();
        self.elems.reserve_exact(words.len());
        self.entries
            .reserve_exact(words.iter().filter(|w| !w.is_hole()).count());
        for w in words {
            if w.is_hole() {
                self.elems.push(NO_SLOT);
                continue;
            }
            let slot = self.entries.len();
            self.entries.push_word(w);
            self.elems.push(slot as u32);
        }
        self.note_storage();
    }

    /// Dense tail append: insert element `n` when `n` is exactly the dense frontier and no
    /// map-only ("far") canonical key exists — which together prove the key is absent, so the
    /// whole existence scan and key-string hashing of [`Props::insert`] can be skipped. Array
    /// (`elem_mode`) maps only: the shape is untouched. Returns `false` (nothing changed) when
    /// the gates don't hold; the caller runs the generic path.
    #[inline]
    pub(crate) fn try_append_element(&mut self, n: u32, prop: Property) -> Result<(), Property> {
        if let Some(packed) = self.elems.packed_ref() {
            if self.has_far.get() || !self.elem_mode.get() || n as usize != packed.len() {
                return Err(prop);
            }
            return match prop.into_elem() {
                Ok(w) => {
                    self.note_structural();
                    self.elems.packed_mut().unwrap().push(w);
                    Ok(())
                }
                Err(prop) => Err(prop),
            };
        }
        if self.has_far.get() || !self.elem_mode.get() || n as usize != self.elems.len() {
            return Err(prop);
        }
        if n == 0 && self.elementless() {
            // The first element of an elementless array: start packed storage (one growable
            // buffer; no per-index slot map or mirror bookkeeping on every later append).
            match prop.into_elem() {
                Ok(w) => {
                    self.note_structural();
                    self.install_empty_packed();
                    self.elems.packed_mut().unwrap().push(w);
                    return Ok(());
                }
                Err(p) => return self.append_classic(p),
            }
        }
        self.append_classic(prop)
    }

    fn append_classic(&mut self, prop: Property) -> Result<(), Property> {
        self.note_structural();
        let slot = self.entries.len();
        self.reserve_entry();
        self.entries.push(prop);
        self.note_storage();
        self.elems.push(slot as u32);
        self.mirror_grow(0, slot);
        Ok(())
    }

    /// Give the map of an ordinary object the plain data property `n`, an index that it does not have.
    pub(crate) fn add_index(&mut self, n: u32, v: Value) {
        if self.only_named() {
            self.elem_mode.set(true);
        }
        if let Err(word) = self.place_packed(n, PackedValue::pack(v)) {
            self.insert(super::shapes::index_key(n as usize), Property::from_elem(word));
        }
    }

    /// Insert an absent canonical index directly into the dense storage, including a bounded
    /// run of holes. The caller has already proved ordinary Array prototype semantics. This is
    /// the numeric-key counterpart of `insert`: it avoids parsing/comparing a decimal key we
    /// already know.
    pub(crate) fn try_define_dense_element(
        &mut self,
        n: u32,
        prop: Property,
    ) -> Result<(), Property> {
        if !self.elem_mode.get() || self.has_far.get() && (!self.elems.packed_is_some() || self.far_slot(n).is_some()) {
            return Err(prop);
        }
        if self.elems.packed_is_some() || self.elementless() {
            if self.elems.packed_ref().and_then(|p| p.get(n as usize)).is_some_and(|w| !w.is_hole()) {
                return Err(prop);
            }
            return self.place_packed(n, prop.into_elem()?).map_err(Property::from_elem);
        }
        let n = n as usize;
        let old_len = self.elems.len();
        if n < old_len {
            if self.elems[n] != NO_SLOT {
                return Err(prop);
            }
        } else if n > old_len + 256 {
            return Err(prop);
        }
        self.note_structural();
        let slot = self.entries.len();
        self.reserve_entry();
        self.entries.push(prop);
        self.note_storage();
        if n < old_len {
            self.elems[n] = slot as u32;
            self.mirror_sync(n, slot, true);
        } else {
            let pads = n - old_len;
            while self.elems.len() < n {
                self.elems.push(NO_SLOT);
            }
            self.elems.push(slot as u32);
            self.mirror_grow(pads, slot);
        }
        Ok(())
    }

    /// Copy the run of own plain data elements `start..end` (stopping at the first hole,
    /// accessor or index outside the dense storage) onto `out`, returning how many were copied.
    /// A caller that proved element reads unobservable replaces that many per-index
    /// HasProperty+Get steps with one pass (packed storage is one slice walk).
    pub(crate) fn copy_dense_run(&self, start: u32, end: u32, out: &mut Vec<Value>) -> u32 {
        if start >= end {
            return 0;
        }
        if let Some(packed) = self.elems.packed_ref() {
            let hi = (end as usize).min(packed.len());
            let Some(run) = packed.get(start as usize..hi) else {
                return 0;
            };
            // The run ends at the first hole; one exact-size extend copies it (each value one
            // full-width store, see `push_value`).
            let n = run
                .iter()
                .position(PackedValue::is_hole)
                .unwrap_or(run.len());
            out.extend(run[..n].iter().map(PackedValue::unpack));
            return n as u32;
        }
        let mut k = start;
        while k < end {
            match self.get_index(k) {
                Some(p) if !p.accessor() => crate::value::push_value(out, p.value()),
                _ => break,
            }
            k += 1;
        }
        k - start
    }

    /// A copy of packed elements `start..end` when every one of them is a plain data element
    /// (no holes or accessors): each property is cloned as it stands (a refcount bump at most).
    pub(in crate::value) fn clone_packed_run(
        &self,
        start: usize,
        end: usize,
    ) -> Option<super::PackedVec> {
        self.elems.packed_vec()?.copy_plain(start, end)
    }

    /// The packed element slice, when this map uses packed storage.
    #[inline]
    pub(crate) fn packed_elements(&self) -> Option<&[PackedValue]> {
        self.elems.packed_ref()
    }

    /// [`Props::packed_elements`] when none of them is a hole.
    pub(crate) fn elements_without_holes(&self) -> Option<&[PackedValue]> {
        self.elems.packed_vec().filter(|all| all.all_plain()).map(|all| &**all)
    }

    /// An array's entire run of own data elements, with no trailing holes either.
    #[inline]
    pub(crate) fn full_packed(&self) -> Option<&[PackedValue]> {
        let len = self.length_property()?.num_value()?;
        self.elements_without_holes().filter(|all| all.len() as f64 == len)
    }

    /// [`Props::full_packed`] as a part of a copy.
    pub(crate) fn full_part(&self) -> Option<lumen_vm::table::packed_vec::Part<'_, PackedValue>> {
        let n = self.full_packed()?.len();
        Some(self.elems.packed_vec()?.part(0..n))
    }

    /// [`Props::packed_elements`] when no element is kept elsewhere.
    pub(crate) fn only_packed(&self) -> Option<&[PackedValue]> {
        self.elems.packed_ref().filter(|_| self.element_region().next().is_none())
    }

    /// Put what `values` gives in the place of the packed elements from the first on, for as long as there
    /// are both; returns how many that were.
    pub(crate) fn replace_packed(&mut self, values: &mut impl Iterator<Item = Value>) -> usize {
        let Some(packed) = self.elems.packed_mut() else { return 0 };
        let mut n = 0;
        while let Some(p) = packed.get_value_mut(n).filter(|p| !p.is_hole()) {
            let Some(v) = values.next() else { break };
            *p = PackedValue::pack(v);
            n += 1;
        }
        n
    }

    /// Set the elements `from..to` of an array to `v`, overwriting packed elements and appending
    /// behind the last; returns the first index left as it is, which is `from` when one of them is
    /// a hole. `to` is at most the array's length, and the caller has proved that new indices can't
    /// reach a prototype setter and that the array is extensible.
    pub(crate) fn fill_packed(&mut self, from: u32, to: u32, v: &Value) -> u32 {
        if from >= to || self.has_far.get() || !self.elem_mode.get() {
            return from;
        }
        if from == 0 && self.elementless() {
            self.install_empty_packed();
        }
        self.note_structural();
        let Some(packed) = self.elems.packed_mut().filter(|p| p.len() >= from as usize) else {
            return from;
        };
        let word = PackedValue::pack(v.clone());
        let have = packed.len() as u32;
        let held = from as usize..to.min(have) as usize;
        if held.clone().any(|n| packed.get_value_mut(n).is_none_or(|p| p.is_hole())) {
            return from;
        }
        for n in held {
            if let Some(p) = packed.get_value_mut(n) {
                *p = word.clone();
            }
        }
        if to > have {
            packed.extend(std::iter::repeat_n(word, (to - have) as usize));
        }
        to
    }

    pub(crate) fn append_element(&mut self, n: u32, prop: Property) -> bool {
        self.try_append_element(n, prop).is_ok()
    }

    /// Dense tail pop: remove element `n` (the array's last) when it is also the last *entry*
    /// (the common stack discipline — elements are appended last) and the last dense slot, and
    /// no "far" canonical key exists. Everything is O(1) pops: no entry shift, no re-index, no
    /// shape change (`elem_mode` maps keep their shape — element keys aren't part of it).
    /// `Some(value)` = removed; `None` = gates failed, nothing changed, caller goes generic.
    pub(crate) fn pop_last_element(&mut self, n: u32) -> Option<Value> {
        if self.has_far.get() || !self.elem_mode.get() {
            return None;
        }
        if let Some(packed) = self.elems.packed_ref() {
            if n as usize + 1 != packed.len() {
                return None;
            }
            if packed.last()?.is_hole() {
                return None;
            }
            self.note_structural();
            return self
                .elems
                .packed_mut()
                .unwrap()
                .pop()
                .map(PackedValue::into_value);
        }
        if n as usize + 1 != self.elems.len() {
            return None;
        }
        let slot = self.elems[n as usize];
        // The element must be the last entry and sit in the element region (a named index key —
        // `has_far` is excluded above, but a non-array-built map could hold one — would need a
        // shape change).
        if slot == NO_SLOT
            || slot as usize + 1 != self.entries.len()
            || (slot as usize) < self.named_len()
        {
            return None;
        }
        let p = self.entry(slot as usize);
        if p.accessor() || !p.configurable() {
            return None;
        }
        self.note_structural();
        let p = self.entries.pop().unwrap();
        self.elems.pop();
        if self.elems.mirror_flags() & MIRROR_OK != 0 {
            debug_assert_eq!(self.elems.mirror_len(), self.elems.len() + 1);
            let m = self.elems.mirror_pop();
            if m.map(f64::to_bits) == Some(MIRROR_HOLE) {
                // (Unreachable while the slot was live, but keep the accounting exact.)
                let holes = self.elems.mirror_holes_mut();
                *holes -= 1;
                if *holes == 0 {
                    *self.elems.mirror_flags_mut() |= MIRROR_NO_HOLES;
                }
            }
        }
        Some(p.into_value())
    }

    /// `shift` on a packed array of `len` plain elements (no holes, accessors or read-only
    /// slots) and no far keys: the spec's move-every-element loop leaves exactly the tail's
    /// values in plain slots, so dropping the first element is the whole effect. O(1).
    /// `None` = gates failed, nothing changed.
    pub(crate) fn shift_packed(&mut self, len: u32) -> Option<Value> {
        if self.has_far.get() || !self.elem_mode.get() || len == 0 {
            return None;
        }
        if self.elems.packed_ref()?.len() != len as usize {
            return None;
        }
        let packed = self.elems.packed_mut()?;
        if !packed.all_plain() {
            return None;
        }
        self.note_structural();
        self.elems
            .packed_mut()?
            .pop_front()
            .map(PackedValue::into_value)
    }

    /// `unshift(...items)` on a packed array of `len` plain elements with no far keys. The
    /// caller has proved the new indices can't reach a prototype setter and that the array is
    /// extensible. O(items) amortized.
    pub(crate) fn unshift_packed(&mut self, len: u32, items: &[Value]) -> bool {
        if self.has_far.get() || !self.elem_mode.get() {
            return false;
        }
        match self.elems.packed_ref() {
            Some(p) if p.len() == len as usize => {}
            None if len == 0 && self.elementless() => {
                self.note_structural();
                self.install_empty_packed();
            }
            _ => return false,
        }
        let Some(packed) = self.elems.packed_mut() else {
            return false;
        };
        if !packed.all_plain() {
            return false;
        }
        self.note_structural();
        self.elems
            .packed_mut()
            .unwrap()
            .prepend(items.iter().cloned().map(PackedValue::pack));
        true
    }

    /// Storage for `splice(start, del, ...items)` on a packed array of `len` plain elements
    /// with no far keys. When the array grows the caller has proved that new indices can't
    /// reach a prototype setter and that the array is extensible.
    pub(crate) fn for_splice(
        &mut self,
        len: u32,
        start: usize,
        del: usize,
    ) -> Option<&mut super::PackedVec> {
        if self.has_far.get() || !self.elem_mode.get() || start + del > len as usize {
            return None;
        }
        if self.elems.packed_ref()?.len() != len as usize || !self.elems.packed_mut()?.all_plain() {
            return None;
        }
        self.note_structural();
        self.elems.packed_mut()
    }

    /// Append the next dense element while *building a fresh array in order*: element index ==
    /// dense slot, entry slot == the next free entry. Skips the canonical-index parse and any
    /// key allocation. Only valid on an array map whose dense elements so far are exactly
    /// 0..len.
    pub(crate) fn push_dense(&mut self, prop: Property) {
        if let Some(packed) = self.elems.packed_mut() {
            match prop.into_elem() {
                Ok(w) => return packed.push(w),
                Err(p) => {
                    self.unpack_elements();
                    return self.push_dense(p);
                }
            }
        }
        let slot = self.entries.len();
        self.reserve_entry();
        self.entries.push(prop);
        self.note_storage();
        self.elems.push(slot as u32);
        self.mirror_grow(0, slot);
    }
}
