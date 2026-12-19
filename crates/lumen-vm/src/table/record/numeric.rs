//! Compact layout for hosts with distinct integer and floating-point values and
//! no shared shape table. The live prefix of the keys proves presence. The integer
//! mask distinguishes an exact i64 from an f64 with the same bits.

use crate::table::entry_vec::{InlineRecord, RECORD_SLOTS};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Number {
    Int(i64),
    Float(f64),
}

impl Number {
    #[inline]
    pub fn to_f64(self) -> f64 {
        match self {
            Self::Int(i) => i as f64,
            Self::Float(f) => f,
        }
    }
}

/// Values are consecutive words independent of the host's key representation.
/// Slots own no references. The keys retain their original identities and order.
#[repr(C)]
#[derive(Clone)]
pub struct NumericRecord<K> {
    words: InlineRecord,
    keys: [Option<K>; RECORD_SLOTS],
    // A nonzero, exact host identity for native comparison. This can be an
    // interned handle or a collision-free encoding of a small key. Never a hash.
    identities: [usize; RECORD_SLOTS],
    int_mask: u8,
    len: u8,
}

impl<K> Default for NumericRecord<K> {
    fn default() -> Self {
        Self {
            words: [0; RECORD_SLOTS],
            keys: std::array::from_fn(|_| None),
            identities: [0; RECORD_SLOTS],
            int_mask: 0,
            len: 0,
        }
    }
}

impl<K> NumericRecord<K> {
    pub const WORDS_OFFSET: usize = std::mem::offset_of!(Self, words);
    pub const IDENTITIES_OFFSET: usize = std::mem::offset_of!(Self, identities);
    pub const INT_MASK_OFFSET: usize = std::mem::offset_of!(Self, int_mask);
    pub const LEN_OFFSET: usize = std::mem::offset_of!(Self, len);

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn key(&self, slot: usize) -> Option<&K> {
        self.keys.get(slot)?.as_ref()
    }

    /// Look up a proven identity. A miss may still require ordinary equality.
    #[inline]
    pub fn find_identity(&self, id: usize) -> Option<usize> {
        if id == 0 {
            return None;
        }
        self.identities.iter().position(|&i| i == id)
    }

    #[inline]
    pub fn keys(&self) -> impl ExactSizeIterator<Item = &K> {
        self.keys[..self.len()].iter().map(|k| k.as_ref().unwrap())
    }

    #[inline]
    pub fn get(&self, slot: usize) -> Option<Number> {
        if slot >= self.len() {
            return None;
        }
        let bits = self.words[slot];
        Some(if self.int_mask & (1 << slot) != 0 {
            Number::Int(bits as i64)
        } else {
            Number::Float(f64::from_bits(bits))
        })
    }

    #[inline]
    pub fn set(&mut self, slot: usize, value: Number) -> bool {
        if slot >= self.len() {
            return false;
        }
        self.words[slot] = match value {
            Number::Int(i) => {
                self.int_mask |= 1 << slot;
                i as u64
            }
            Number::Float(f) => {
                self.int_mask &= !(1 << slot);
                f.to_bits()
            }
        };
        true
    }

    /// The caller has proved the key absent. Equal nonzero identities must
    /// imply equal keys. Unequal identities may still need a slow comparison.
    #[inline]
    pub fn push(&mut self, key: K, identity: usize, value: Number) -> Option<usize> {
        if identity == 0 {
            return None;
        }
        let slot = self.len();
        *self.identities.get_mut(slot)? = identity;
        self.keys[slot] = Some(key);
        self.len += 1;
        self.set(slot, value);
        Some(slot)
    }

    /// Instantiate the same key layout with fresh floating-point values.
    /// No name lookup, hash or previous payload participates in the result.
    #[inline]
    pub fn with_floats<const N: usize>(&self, values: [f64; N]) -> Option<Self>
    where
        K: Clone,
    {
        if N != self.len() {
            return None;
        }
        let mut words = [0; RECORD_SLOTS];
        words[..N].copy_from_slice(&values.map(f64::to_bits));
        Some(Self {
            words,
            keys: self.keys.clone(),
            identities: self.identities,
            int_mask: 0,
            len: self.len,
        })
    }

    /// Move keys and values back to the ordinary table in insertion order.
    pub fn into_fields(mut self) -> impl Iterator<Item = (K, Number)> {
        (0..self.len()).map(move |i| (self.keys[i].take().unwrap(), self.get(i).unwrap()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_preserves_key_identities_and_resets_numeric_tags() {
        let mut row = NumericRecord::default();
        assert!(row.push("missing", 0, Number::Int(3)).is_none());
        row.push("width", 2, Number::Int(123)).unwrap();
        row.push("height", 4, Number::Int(-1)).unwrap();
        let other = row.with_floats([2., -0.]).unwrap();
        assert!(row.with_floats([1.]).is_none());
        assert_eq!(other.find_identity(0), None);
        assert_eq!(other.find_identity(4), Some(1));
        assert_eq!(other.key(0), Some(&"width"));
        assert_eq!(other.get(0), Some(Number::Float(2.)));
        assert_eq!(other.int_mask, 0);
        assert_eq!(other.words[1], (-0f64).to_bits());
        assert_eq!(other.get(2), None);
        assert_eq!(row.get(0), Some(Number::Int(123)));
    }

    #[test]
    fn exact_words_survive_updates_and_expansion() {
        let mut r = NumericRecord::default();
        let nan = f64::from_bits(0xfff8_1234_5678_9001);
        assert_eq!(r.push("a", 1, Number::Int(i64::MAX)), Some(0));
        assert_eq!(r.push("b", 2, Number::Float(-0.)), Some(1));
        assert_eq!(r.push("c", 3, Number::Int(0)), Some(2));
        assert!(r.set(2, Number::Float(nan)));
        assert_eq!(r.get(3), None);
        assert!(!r.set(3, Number::Int(1)));
        assert_eq!(r.push("d", 4, Number::Float(1.)), Some(3));
        assert!(r.set(3, Number::Int(i64::MIN)));
        assert!(r.push("e", 5, Number::Int(2)).is_none());
        let mut fields = r.into_fields();
        assert_eq!(fields.next(), Some(("a", Number::Int(i64::MAX))));
        assert_eq!(
            fields.next().unwrap().1.to_f64().to_bits(),
            (-0.0f64).to_bits()
        );
        assert_eq!(fields.next().unwrap().1.to_f64().to_bits(), nan.to_bits());
        assert_eq!(fields.next(), Some(("d", Number::Int(i64::MIN))));
        assert_eq!(fields.next(), None);
    }
}
