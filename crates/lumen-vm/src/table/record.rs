//! Small, fixed-layout records on top of a language's shape table.
//!
//! A layout describes the fields requested by the consumer. A shape describes where the
//! producer put them. Keep the permutation, never the object's values or a pointer into it.
//! Each cache belongs to one shape-id domain, just like a property inline cache.

use core::cell::Cell;
use core::mem::size_of;

#[cfg(feature = "hosted")]
mod numeric;
#[cfg(feature = "hosted")]
pub use numeric::{Number, NumericRecord};

/// Width of a small record in the inline tail of an entry vector, in value words.
pub const RECORD_SLOTS: usize = 4;

/// A one-byte key in the disjoint set of odd identities. Longer string keys
/// can use aligned handles. See the JIT's `record::string_identity`.
#[inline]
pub fn byte_key(byte: u8) -> usize {
    ((byte as usize) << 1) | 1
}

/// The physical layout seen by the host. A stable identity covers the *entire*
/// key-to-slot mapping, including absent keys. Dictionaries without shared shapes
/// pass `None` and resolve against the live keys. A hash is never a proof of identity.
#[derive(Clone, Copy)]
pub struct Source {
    pub shape: Option<u64>,
    pub len: usize,
    pub packed: bool,
}

/// A successful read can train future allocations and promote this object in place.
/// `specialize` is advice. The host still checks descriptors, references and borrows.
pub struct Read<const N: usize> {
    pub values: [f64; N],
    pub specialize: bool,
}

/// Only whole small records are eligible for compact storage. Wider layouts can
/// still benefit from a cached gather.
#[inline]
pub fn inline_width(n: usize) -> bool {
    (2..=RECORD_SLOTS).contains(&n)
}

#[inline]
pub fn can_append(slot: usize) -> bool {
    (2..RECORD_SLOTS).contains(&slot)
}

/// Prefix hints for dictionaries without shared shape IDs. Keep the low
/// bits for the width, so training a record cannot evict its own shorter
/// prefixes, even when the randomized key hashes have the same low bits.
/// These hints must never be passed as a `Source::shape`.
#[inline]
pub fn fingerprints(hashes: impl Iterator<Item = u32>) -> impl Iterator<Item = (usize, u32)> {
    const _: () = assert!(RECORD_SLOTS <= 4);
    hashes.enumerate().scan(0u32, |state, (i, hash)| {
        *state = state.rotate_left(7) ^ hash;
        Some((i + 1, (*state << 2) | i as u32))
    })
}

/// Per-runtime specialization feedback. Each declaration's actual field list selects
/// its plan, even when a call site changes its target. Allocation feedback is lossy:
/// a collision can change whether packing is attempted, never the meaning of a field.
#[derive(Default)]
pub struct Hints([Cell<u32>; 32]);

impl Hints {
    #[inline]
    pub fn prefers_inline(&self, key: u32) -> bool {
        key != 0 && self.0[key as usize % self.0.len()].get() == key
    }

    /// The caller supplies prefix identities (or hashes for unshaped tables).
    /// Remember the whole layout and its usable prefixes for later appends.
    #[inline]
    pub fn train(&self, prefixes: impl IntoIterator<Item = (usize, u32)>) {
        for (len, id) in prefixes {
            if inline_width(len) && id != 0 {
                self.0[id as usize % self.0.len()].set(id);
            }
        }
    }
}

/// Keep a validated output template per inline width, so e.g. a three-field and a
/// four-field result may alternate without evicting each other. Templates stay in
/// their host runtime. No VM pointer outlives that runtime.
pub struct Templates<K: 'static, T>([Option<(&'static [K], T)>; RECORD_SLOTS - 1]);

impl<K: 'static, T> Default for Templates<K, T> {
    fn default() -> Self {
        Self(core::array::from_fn(|_| None))
    }
}

impl<K: 'static, T> Templates<K, T> {
    #[inline]
    pub fn get_or_prepare(
        &mut self,
        names: &'static [K],
        prepare: impl FnOnce() -> Option<T>,
    ) -> Option<&T> {
        if !inline_width(names.len()) || size_of::<K>() == 0 {
            return None;
        }
        let entry = &mut self.0[names.len() - 2];
        if !matches!(entry, Some((old, _)) if core::ptr::eq(*old, names)) {
            #[cold]
            fn prepare_cold<T>(f: impl FnOnce() -> Option<T>) -> Option<T> {
                f()
            }
            *entry = Some((names, prepare_cold(prepare)?));
        }
        Some(&entry.as_ref()?.1)
    }
}

/// Collect an eligible literal once, in evaluation order. On the first failed
/// conversion the caller gets all original values back, including the prefix.
/// `unpack` must invert `pack` exactly for accepted values. It never sees unused
/// slots or the value that failed conversion.
#[inline]
pub fn literal<V, W: Copy + Default>(
    mut values: impl ExactSizeIterator<Item = V>,
    pack: impl Fn(&V) -> Option<W>,
    unpack: impl Fn(W) -> V,
) -> Result<[W; RECORD_SLOTS], impl ExactSizeIterator<Item = V>> {
    let n = values.len();
    assert!(inline_width(n));
    let mut words = [W::default(); RECORD_SLOTS];
    for i in 0..n {
        let v = values.next().expect("literal arity");
        if let Some(word) = pack(&v) {
            words[i] = word;
        } else {
            let mut fields: [Option<V>; RECORD_SLOTS] =
                core::array::from_fn(|j| (j < i).then(|| unpack(words[j])));
            fields[i] = Some(v);
            for (dst, v) in fields[i + 1..n].iter_mut().zip(values) {
                *dst = Some(v);
            }
            return Err(fields.into_iter().take(n).map(Option::unwrap));
        }
    }
    Ok(words)
}

const WIDTH: usize = u8::BITS as usize; // one bit per field in Plan::missing
const WAYS: usize = 16;

#[derive(Clone, Copy, Default)]
struct Plan {
    layout: usize,
    shape: u64,
    len: u8,
    missing: u8,
    // Live inline slots covered by the consumer, independent of aliases.
    covered: u8,
    slots: [u8; WIDTH],
}

impl Plan {
    #[inline]
    fn matches(self, shape: u64, layout: usize, len: usize) -> bool {
        self.layout == layout && self.shape == shape && self.len as usize == len
    }
}

/// Bounded, allocation-free cache of record field offsets. The host must give a new shape
/// id to a changed key-to-slot mapping and check values and attributes on every read.
#[derive(Default)]
pub struct RecordCache([Cell<Plan>; WAYS]);

impl RecordCache {
    /// Gather a floating-point record into contiguous storage without running user code.
    /// `find` must describe only slots fixed by the shape. For absent slots, `defaults`
    /// receives a bit mask in declaration order. It must recheck inheritance or other
    /// dynamic lookup rules each time. Any callback can decline the fast path.
    #[inline]
    pub fn read<K: 'static, const N: usize>(
        &self,
        shape: u64,
        fields: &'static [K],
        find: impl Fn(&K) -> Option<usize>,
        read: impl Fn(usize) -> Option<f64>,
        defaults: impl FnOnce(u8) -> Option<[f64; N]>,
    ) -> Option<[f64; N]> {
        self.gather(
            Source {
                shape: Some(shape),
                len: 0,
                packed: true,
            },
            fields,
            find,
            read,
            defaults,
        )
        .map(|result| result.values)
    }

    /// Resolve a live binding layout, gather in declaration order, and decide
    /// whether the producer is a specialization candidate. Defaults are counted
    /// separately from present fields. Never train a record just because an
    /// unrelated argument satisfied a binding through its defaults.
    #[inline]
    pub fn gather<K: 'static, const N: usize>(
        &self,
        source: Source,
        fields: &'static [K],
        find: impl Fn(&K) -> Option<usize>,
        read: impl Fn(usize) -> Option<f64>,
        defaults: impl FnOnce(u8) -> Option<[f64; N]>,
    ) -> Option<Read<N>> {
        if N == 0 || N > WIDTH || fields.len() != N || size_of::<K>() == 0 {
            return None;
        }
        let layout = fields.as_ptr() as usize;
        let plan = if let Some(shape) = source.shape {
            // Two ways per set. Keep the first probe as cheap as a direct map.
            // Two declarations used together (e.g. vector and quaternion) can
            // land on the same index depending on the linker and shape order.
            // Shape addresses are aligned: fold their higher bits in.
            let id = shape as usize;
            let index = ((layout >> 4) ^ (layout >> 9) ^ id ^ (id >> 4)) % WAYS;
            let first = self.0[index].get();
            if first.matches(shape, layout, N) {
                first
            } else {
                let second = self.0[index ^ 1].get();
                if second.matches(shape, layout, N) {
                    second
                } else {
                    self.fill(index, shape, layout, fields, find)?
                }
            }
        } else {
            Self::resolve(0, layout, fields, find)?
        };
        // Most binding calls supply the complete layout. Keep that path
        // straight-line, also for hosts that support optional fields.
        let mut values;
        if plan.missing == 0 {
            values = [0.; N];
            for (value, slot) in values.iter_mut().zip(plan.slots) {
                *value = read(slot as usize)?;
            }
        } else {
            values = defaults(plan.missing)?;
            for (i, value) in values.iter_mut().enumerate() {
                if plan.missing & (1 << i) == 0 {
                    *value = read(plan.slots[i] as usize)?;
                }
            }
        }
        let specialize = !source.packed
            && inline_width(source.len)
            && source.len == N - plan.missing.count_ones() as usize
            && plan.covered == (1 << source.len) - 1;
        Some(Read { values, specialize })
    }

    #[cold]
    fn fill<K>(
        &self,
        index: usize,
        shape: u64,
        layout: usize,
        fields: &[K],
        find: impl Fn(&K) -> Option<usize>,
    ) -> Option<Plan> {
        let plan = Self::resolve(shape, layout, fields, find)?;
        let old = self.0[index].replace(plan);
        if old.len != 0 {
            self.0[index ^ 1].set(old);
        }
        Some(plan)
    }

    #[inline]
    fn resolve<K>(
        shape: u64,
        layout: usize,
        fields: &[K],
        find: impl Fn(&K) -> Option<usize>,
    ) -> Option<Plan> {
        let mut slots = [0; WIDTH];
        let mut missing = 0;
        let mut covered = 0;
        for (i, field) in fields.iter().enumerate() {
            if let Some(slot) = find(field) {
                slots[i] = slot.try_into().ok()?;
                if slot < RECORD_SLOTS {
                    covered |= 1 << slot;
                }
            } else {
                missing |= 1 << i;
            }
        }
        Some(Plan {
            layout,
            shape,
            len: fields.len() as u8,
            missing,
            covered,
            slots,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unshaped_keys_are_live_and_only_a_full_match_promotes() {
        static FIELDS: [&str; 3] = ["x", "y", "z"];
        let cache = RecordCache::default();
        for keys in [["x", "y"], ["y", "x"]] {
            let result = cache
                .gather(
                    Source {
                        shape: None,
                        len: 2,
                        packed: false,
                    },
                    &FIELDS,
                    |k| keys.iter().position(|v| v == k),
                    |slot| Some((slot + 1) as f64),
                    |mask| {
                        assert_eq!(mask, 4);
                        Some([0., 0., 5.])
                    },
                )
                .unwrap();
            assert!(result.specialize);
            assert_eq!(
                result.values,
                if keys[0] == "x" {
                    [1., 2., 5.]
                } else {
                    [2., 1., 5.]
                }
            );
        }
        let other = cache
            .gather(
                Source {
                    shape: None,
                    len: 3,
                    packed: false,
                },
                &FIELDS,
                |_| None,
                |_| unreachable!(),
                |_| Some([0.; 3]),
            )
            .unwrap();
        assert!(!other.specialize);
        let aliases = cache
            .gather(
                Source {
                    shape: None,
                    len: 3,
                    packed: false,
                },
                &FIELDS,
                |_| Some(1),
                |_| Some(7.),
                |_| None::<[f64; 3]>,
            )
            .unwrap();
        assert_eq!(aliases.values, [7.; 3]);
        assert!(!aliases.specialize);
        let packed = cache
            .gather(
                Source {
                    shape: None,
                    len: 3,
                    packed: true,
                },
                &FIELDS,
                |k| FIELDS.iter().position(|v| v == k),
                |_| Some(1.),
                |_| None::<[f64; 3]>,
            )
            .unwrap();
        assert!(!packed.specialize);
    }

    #[test]
    fn prefixes_do_not_evict_each_other_even_with_identical_hashes() {
        let hints = Hints::default();
        hints.train(fingerprints([0; 4].into_iter()));
        for (_, key) in fingerprints([0; 4].into_iter()).skip(1) {
            assert!(hints.prefers_inline(key));
        }
    }

    #[test]
    fn feedback_is_bounded_and_return_templates_are_per_layout() {
        let hints = Hints::default();
        hints.train([(0, 0), (1, 1), (2, 2), (3, 3), (4, 4), (5, 5)]);
        for n in 0..=5 {
            assert_eq!(hints.prefers_inline(n), inline_width(n as usize));
        }
        hints.train([(2, 34)]);
        assert!(!hints.prefers_inline(2));
        assert!(hints.prefers_inline(34));
        static A: [&str; 2] = ["lo", "hi"];
        static B: [&str; 2] = ["hi", "lo"];
        static C: [&str; 3] = ["r", "g", "b"];
        let mut t = Templates::default();
        assert_eq!(t.get_or_prepare(&A, || Some(1)), Some(&1));
        assert_eq!(t.get_or_prepare(&B, || None), None);
        assert_eq!(t.get_or_prepare(&C, || Some(3)), Some(&3));
        assert_eq!(t.get_or_prepare(&A, || unreachable!()), Some(&1));
        assert_eq!(t.get_or_prepare(&B, || Some(2)), Some(&2));
        assert_eq!(t.get_or_prepare(&C, || unreachable!()), Some(&3));
    }

    #[test]
    fn literal_replays_the_prefix_without_evaluating_a_value_twice() {
        let visits = Cell::new(0);
        let values = [Some(1), Some(2), None, Some(4)];
        let input = values.into_iter().inspect(|_| visits.set(visits.get() + 1));
        let result = literal(
            input,
            |x| *x,
            |x| {
                assert_ne!(x, 0, "unused word decoded");
                Some(x)
            },
        );
        assert_eq!(result.unwrap_err().collect::<Vec<_>>(), values);
        assert_eq!(visits.get(), values.len());
        let Ok(words) = literal([1, 2].into_iter(), |x| Some(*x), |x| x) else {
            panic!("numeric literal was rejected")
        };
        assert_eq!(words, [1, 2, 0, 0]);
    }

    #[test]
    fn plans_follow_layout_and_shape_but_values_are_live() {
        static FIELDS: [&str; 3] = ["x", "y", "z"];
        let cache = RecordCache::default();
        let slots = |key: &&str| ["z", "x", "y"].iter().position(|k| k == key);
        let hit = |_: &&str| panic!("should reuse the permutation");
        assert_eq!(
            cache.read(3, &FIELDS, slots, |s| Some(s as f64), |_| None),
            Some([1., 2., 0.])
        );
        assert_eq!(
            cache.read(3, &FIELDS, hit, |s| Some(-1. - s as f64), |_| None),
            Some([-2., -3., -1.])
        );
        assert_eq!(
            cache.read::<_, 3>(3, &FIELDS, hit, |_| None, |_| None),
            None
        );
        assert_eq!(
            cache.read::<_, 3>(4, &FIELDS, |_| None, |_| unreachable!(), |_| None),
            None
        );
        assert_eq!(
            cache.read(3, &FIELDS[..2], slots, |s| Some(s as f64), |_| None),
            Some([1., 2.])
        );
        assert_eq!(
            cache.read::<_, 3>(3, &FIELDS[..2], hit, |_| unreachable!(), |_| None),
            None
        );
        assert_eq!(
            cache.read::<_, 3>(5, &FIELDS, |_| Some(256), |_| unreachable!(), |_| None),
            None
        );
    }

    #[test]
    fn colliding_declarations_keep_both_permutations() {
        // The slices share a base address, and the same shape serves both.
        // This forces a collision regardless of the executable's layout.
        static FIELDS: [usize; 4] = [2, 0, 1, 3];
        let cache = RecordCache::default();
        let lookups = Cell::new(0);
        let find = |slot: &usize| {
            lookups.set(lookups.get() + 1);
            Some(*slot)
        };
        for i in 0..100 {
            let x = i as f64;
            let read = |slot| Some(x + slot as f64);
            assert_eq!(
                cache.read(7, &FIELDS[..3], find, read, |_| None),
                Some([x + 2., x, x + 1.])
            );
            assert_eq!(
                cache.read(7, &FIELDS, find, read, |_| None),
                Some([x + 2., x, x + 1., x + 3.])
            );
        }
        assert_eq!(lookups.get(), 7);
    }

    #[test]
    fn colliding_shapes_recheck_presence_after_eviction() {
        static FIELDS: [usize; 2] = [0, 1];
        let cache = RecordCache::default();
        for i in [0, 1, 0, 1, 2, 0, 2, 1, 0] {
            // Aligned like the addresses of shapes, and all in one way.
            let shape = u64::from(1 + i * WAYS as u32) << 8;
            let fields = match i {
                0 => [Some(0), Some(1)],
                1 => [Some(1), Some(0)],
                _ => [None, Some(0)],
            };
            let result = cache.read(
                shape,
                &FIELDS,
                |k| fields[*k],
                |slot| Some(3. + slot as f64),
                |mask| {
                    assert_eq!((i, mask), (2, 1));
                    Some([9., 0.])
                },
            );
            assert_eq!(
                result,
                Some(fields.map(|s| s.map_or(9., |n| 3. + n as f64)))
            );
        }
    }

    #[test]
    fn missing_fields_must_be_guarded_on_each_use() {
        static FIELDS: [&str; 3] = ["x", "y", "z"];
        let cache = RecordCache::default();
        let xy = |k: &&str| ["y", "x"].iter().position(|s| s == k);
        let read = |s| Some((s + 1) as f64);
        let first = cache.read(7, &FIELDS, xy, read, |missing| {
            assert_eq!(missing, 0b100);
            Some([9., 9., 5.])
        });
        assert_eq!(first, Some([2., 1., 5.]));
        assert_eq!(
            cache.read::<_, 3>(7, &FIELDS, |_| unreachable!(), read, |_| None),
            None
        );
    }
}
