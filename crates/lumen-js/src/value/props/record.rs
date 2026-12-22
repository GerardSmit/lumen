//! Numeric records have the usual shape and identity. The shape identifies which keys
//! exist. The tail holds packed numbers or immediates in shape order, with implicit
//! ordinary data attributes. Thus an own undefined slot differs from an absent key.
//! References and non-default descriptors expand to full entries before the operation.

#[cfg(feature = "embed")]
use super::NO_SLOT;
use super::{EntryVec, Property, Props, Value};
use crate::value::{PackedValue, PropRef};
#[cfg(feature = "embed")]
use lumen_vm::table::entry_vec::RECORD_SLOTS;
use lumen_vm::table::record;

#[cfg(all(test, feature = "embed", feature = "compiler"))]
mod tests;

impl Props {
    /// A literal made before tier-up, or the first argument of a previously unseen
    /// shape. Keep the existing box, only replacing default numeric data entries.
    #[cfg(feature = "embed")]
    pub(crate) fn pack_numbers(&mut self) {
        if !self.entries.is_inline_storage() || !self.float_template(self.entries.len()) {
            return;
        }
        let mut words = [0; RECORD_SLOTS];
        for (word, entry) in words.iter_mut().zip(self.entries.iter()) {
            if entry.meta != super::super::PROP_PLAIN || entry.num_value().is_none() {
                return;
            }
            *word = entry.packed.bits();
        }
        self.entries.pack_inline(words);
    }

    #[inline(always)]
    pub(crate) fn packed_record(&self) -> bool {
        cfg!(feature = "embed") && self.entries.is_packed_record()
    }

    #[cfg(feature = "embed")]
    #[inline]
    pub(crate) fn float_at(&self, slot: usize) -> Option<f64> {
        if self.packed_record() {
            return self.record_slots().get(slot)?.as_num();
        }
        self.entries.get(slot)?.num_value()
    }

    #[cfg(feature = "embed")]
    #[inline]
    pub(crate) fn field_count(&self) -> usize {
        self.named_len()
    }

    /// Train future allocations, including the shape of a literal which acquires a
    /// final coordinate by assignment. These are only hints: each allocation checks
    /// the actual values and template again.
    #[cfg(feature = "embed")]
    pub(crate) fn train_record(&self, hints: &record::Hints) {
        if let Some(s) = &self.shape_rc {
            if !hints.prefers_inline(s.id) {
                hints.train(s.chain().map(|(p, _)| (p.len(), p.id)));
            }
        }
    }

    #[cfg(feature = "embed")]
    pub(crate) fn float_template(&self, n: usize) -> bool {
        record::inline_width(n)
            && self.entries.len() == n
            && self.fast_template(RECORD_SLOTS)
            && !self.has_far.get()
            && self
                .shape_rc
                .as_ref()
                .is_some_and(|s| s.special == [NO_SLOT; 2])
    }

    #[inline]
    pub(super) fn expanded_record(&self) -> Option<EntryVec> {
        self.packed_record().then(|| {
            self.record_slots()
                .iter()
                .cloned()
                .map(Property::from_elem)
                .collect()
        })
    }

    #[inline]
    pub(super) fn expand_record(&mut self) {
        if self.packed_record() {
            self.expand_record_slow();
        }
    }

    #[cold]
    fn expand_record_slow(&mut self) {
        self.entries = self.expanded_record().unwrap();
    }

    /// Slot `slot` of [`Props::record_slots`].
    #[inline(always)]
    pub(super) fn record_at(&self, slot: usize) -> Option<&PackedValue> {
        if !cfg!(feature = "embed") {
            return None;
        }
        let word = self.entries.record_words()?.get(slot)?;
        // SAFETY: as in `record_slots`.
        (slot < self.named_len()).then(|| unsafe { &*std::ptr::from_ref(word).cast() })
    }

    #[inline]
    pub(super) fn record_slots(&self) -> &[PackedValue] {
        if !cfg!(feature = "embed") {
            return &[];
        }
        let Some(a) = self.entries.record_words() else {
            return &[];
        };
        let words = &a[..self.named_len()];
        // SAFETY: PackedValue is transparent over u64. Allocation, append_number,
        // write_data_slot and the JIT's plain stores write only packed numbers or
        // immediates. No handle or hole can enter the inline tail.
        unsafe { std::slice::from_raw_parts(words.as_ptr().cast(), words.len()) }
    }

    #[inline]
    pub(super) fn all_entries(&self) -> impl Iterator<Item = PropRef<'_>> {
        self.entries
            .iter()
            .map(PropRef::of)
            .chain(self.record_slots().iter().map(PropRef::elem))
    }

    /// Like `entry_at_mut` followed by a writable-data check and assignment. Avoid
    /// expanding an inline record when the new value still needs no reference.
    #[inline]
    pub(crate) fn write_data_slot(&mut self, slot: usize, value: &Value) -> bool {
        if self.packed_record()
            && slot < self.named_len()
            && matches!(
                value,
                Value::Num(_) | Value::Undefined | Value::Bool(_) | Value::Null
            )
        {
            self.entries.record_words_mut().unwrap()[slot] =
                PackedValue::pack(value.clone()).bits();
            return true;
        }
        match self.entry_at_mut(slot) {
            Some(p) if !p.accessor() && p.writable() => {
                p.set_value(value.clone());
                true
            }
            _ => false,
        }
    }

    fn record_key(key: &str) -> bool {
        !matches!(key, "length" | "prototype") && crate::value::canonical_index(key).is_none()
    }

    /// Checked once at compilation. The creation cache pins this shared child shape
    /// and guards the old shape, the exact transition and the prototype at run time.
    #[cfg(feature = "jit")]
    pub(crate) fn jit_record_append(child: u32, slot: u32) -> bool {
        cfg!(feature = "embed")
            && super::shapes::shape_by_id(child).is_some_and(|s| {
                s.len().checked_sub(1) == Some(slot as usize)
                    && s.last_key().is_some_and(|k| Self::record_key(k))
            })
    }

    /// Keep a numeric prefix compact when a further plain number is appended.
    pub(super) fn append_number(&mut self, key: &str, prop: &Property) -> bool {
        let n = self.named_len();
        if !record::can_append(n) || prop.meta != super::super::PROP_PLAIN || !Self::record_key(key)
        {
            return false;
        }
        if prop.num_value().is_none() {
            return false;
        }
        self.entries.record_words_mut().unwrap()[n] = prop.packed.bits();
        true
    }
}
