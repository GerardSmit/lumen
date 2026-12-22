//! Binding maps with generation-checked entry addresses.
use super::Binding;
use std::rc::Rc;

/// One scope's binding map, wrapping the raw hash map so every *structural* mutation — anything
/// that can move entries or change what a name resolves to (insert, remove, clear) — bumps a
/// generation counter. The bytecode tier's per-site name caches hold a raw `&Binding` pointer
/// plus the generation they resolved it at (see `bytecode::NameIc`): a matching generation
/// proves the map hasn't changed shape since, so the pointer is still valid *and* still the
/// right resolution. In-place binding writes (`get_mut`) intentionally don't bump — they can't
/// move entries, and a cache read-through observes the new value, which is exactly correct.
/// Reads pass through via `Deref`; mutations only exist as the inherent methods below, so a new
/// mutation site can't forget the bump (it won't compile).
pub struct VarMap {
    map: VarStorage,
    generation: std::cell::Cell<u32>,
    /// Set once a per-site name resolution walked through this map (see
    /// `interpreter::name_cache`): from then on its structural mutations bump the scope epoch.
    observed: std::cell::Cell<u8>,
    /// The owning scope's flags (`interpreter::SCOPE_*`), here to share this struct's padding.
    scope_flags: u8,
    /// The cycle collector's per-scope scratch (see `Interp::gc_collect`), in the padding.
    gc: std::cell::Cell<u16>,
}

const _: () = assert!(std::mem::size_of::<VarMap>() <= 32);

/// Bit of [`VarMap::observed`]: a cached name resolution walked through the map.
const WALKED: u8 = 1;
/// Bit of [`VarMap::observed`]: compiled code takes for given that the generation stays.
#[cfg(feature = "jit")]
const RELIED: u8 = 2;

const SMALL_VAR_MAP_CAPACITY: usize = 8;

enum VarStorage {
    Small(Vec<(std::rc::Rc<str>, Binding)>),
    Large(Box<crate::fasthash::FastMap<std::rc::Rc<str>, Binding>>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VarStorage>() == 24);
#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<VarMap>() == 32);

impl Default for VarMap {
    fn default() -> Self {
        Self::from_storage(VarStorage::Small(Vec::new()), 0)
    }
}

pub enum VarIter<'a> {
    Small(std::slice::Iter<'a, (std::rc::Rc<str>, Binding)>),
    Large(std::collections::hash_map::Iter<'a, std::rc::Rc<str>, Binding>),
}

impl<'a> Iterator for VarIter<'a> {
    type Item = (&'a std::rc::Rc<str>, &'a Binding);
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            VarIter::Small(iter) => iter.next().map(|(name, binding)| (name, binding)),
            VarIter::Large(iter) => iter.next(),
        }
    }
}

pub enum VarKeys<'a> {
    Small(std::slice::Iter<'a, (std::rc::Rc<str>, Binding)>),
    Large(std::collections::hash_map::Keys<'a, std::rc::Rc<str>, Binding>),
}

impl<'a> Iterator for VarKeys<'a> {
    type Item = &'a std::rc::Rc<str>;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            VarKeys::Small(iter) => iter.next().map(|(name, _)| name),
            VarKeys::Large(iter) => iter.next(),
        }
    }
}

pub enum VarValues<'a> {
    Small(std::slice::Iter<'a, (std::rc::Rc<str>, Binding)>),
    Large(std::collections::hash_map::Values<'a, std::rc::Rc<str>, Binding>),
}

impl<'a> Iterator for VarValues<'a> {
    type Item = &'a Binding;
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            VarValues::Small(iter) => iter.next().map(|(_, binding)| binding),
            VarValues::Large(iter) => iter.next(),
        }
    }
}

impl VarMap {
    fn from_storage(map: VarStorage, generation: u32) -> Self {
        Self {
            map,
            generation: std::cell::Cell::new(generation),
            observed: std::cell::Cell::new(0),
            scope_flags: 0,
            gc: std::cell::Cell::new(0),
        }
    }

    #[inline]
    pub(crate) fn gc_scratch(&self) -> &std::cell::Cell<u16> {
        &self.gc
    }

    #[inline]
    pub(crate) fn scope_flags(&self) -> u8 {
        self.scope_flags
    }

    pub(crate) fn set_scope_flags(&mut self, flags: u8) {
        self.scope_flags = flags;
    }

    /// (bindings, reserved slots, mode) for a heap census.
    pub(crate) fn census(&self) -> (usize, usize, &'static str) {
        match &self.map {
            VarStorage::Small(v) => (v.len(), v.capacity(), "small"),
            VarStorage::Large(m) => (m.len(), m.capacity(), "large"),
        }
    }

    pub(crate) fn with_capacity(capacity: usize) -> VarMap {
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Scopes);
        Self::from_storage(
            if capacity <= SMALL_VAR_MAP_CAPACITY {
                VarStorage::Small(Vec::with_capacity(capacity))
            } else {
                VarStorage::Large(Box::new(
                    crate::fasthash::FastMap::with_capacity_and_hasher(
                        capacity,
                        Default::default(),
                    ),
                ))
            },
            0,
        )
    }

    /// The structural generation (name-cache validation token).
    #[inline]
    #[cfg(any(test, feature = "compiler"))]
    pub(crate) fn generation(&self) -> u32 {
        self.generation.get()
    }
    /// Where [`generation`](Self::generation) lives, for native code that checks it.
    #[inline]
    #[cfg(feature = "jit")]
    pub(crate) fn generation_ptr(&self) -> *const u32 {
        self.generation.as_ptr()
    }
    #[inline]
    fn bump(&self) {
        if self.observed.get() != 0 {
            crate::value::bump_scope_epoch();
            #[cfg(feature = "jit")]
            if self.observed.get() & RELIED != 0 {
                self.observed.set(WALKED);
                lumen_vm::heap::changed_at(self.generation.as_ptr() as usize);
            }
        }
        // Zero is reserved for pristine compiled layouts. Once structural mutation has
        // invalidated an activation's native binding base, wrapping must never revive it.
        self.generation
            .set(self.generation.get().wrapping_add(1).max(1));
    }
    pub fn insert(&mut self, k: impl Into<std::rc::Rc<str>>, v: Binding) -> Option<Binding> {
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Scopes);
        self.bump();
        let k = k.into();
        match &mut self.map {
            VarStorage::Small(entries) => {
                if let Some((_, old)) = entries.iter_mut().find(|(name, _)| **name == *k) {
                    return Some(std::mem::replace(old, v));
                }
                if entries.len() < SMALL_VAR_MAP_CAPACITY {
                    // Grow by exactly what is needed: a scope's bindings are declared once, at
                    // entry, and closures keep tens of thousands of these vectors alive, so the
                    // doubling policy's slack is real memory, not amortisation.
                    if entries.len() == entries.capacity() {
                        entries.reserve_exact(1);
                    }
                    entries.push((k, v));
                    return None;
                }
                let mut large = crate::fasthash::FastMap::with_capacity_and_hasher(
                    entries.len() + 1,
                    Default::default(),
                );
                for (name, binding) in std::mem::take(entries) {
                    large.insert(name, binding);
                }
                let old = large.insert(k, v);
                self.map = VarStorage::Large(Box::new(large));
                old
            }
            VarStorage::Large(entries) => entries.insert(k, v),
        }
    }
    pub fn remove(&mut self, k: &str) -> Option<Binding> {
        self.bump();
        match &mut self.map {
            VarStorage::Small(entries) => entries
                .iter()
                .position(|(name, _)| &**name == k)
                .map(|index| entries.swap_remove(index).1),
            VarStorage::Large(entries) => entries.remove(k),
        }
    }
    pub fn clear(&mut self) {
        self.bump();
        match &mut self.map {
            VarStorage::Small(entries) => entries.clear(),
            VarStorage::Large(entries) => entries.clear(),
        }
    }
    /// In-place binding write: entries don't move, so the generation stays (see the type docs).
    pub fn get_mut(&mut self, k: &str) -> Option<&mut Binding> {
        match &mut self.map {
            VarStorage::Small(entries) => entries
                .iter_mut()
                .find(|(name, _)| &**name == k)
                .map(|(_, binding)| binding),
            VarStorage::Large(entries) => entries.get_mut(k),
        }
    }
    pub fn get(&self, k: &str) -> Option<&Binding> {
        match &self.map {
            VarStorage::Small(entries) => entries
                .iter()
                .find(|(name, _)| &**name == k)
                .map(|(_, binding)| binding),
            VarStorage::Large(entries) => entries.get(k),
        }
    }
    /// [`VarMap::get`] by the interned name the binding was declared with: a pointer
    /// comparison per entry first, the string comparison only on a miss.
    #[inline]
    pub fn get_rc(&self, k: &Rc<str>) -> Option<&Binding> {
        match &self.map {
            VarStorage::Small(entries) => {
                if let Some((_, b)) = entries.iter().find(|(name, _)| Rc::ptr_eq(name, k)) {
                    return Some(b);
                }
            }
            VarStorage::Large(_) => {}
        }
        self.get(k)
    }
    /// [`VarMap::get_mut`] by the interned name (see [`VarMap::get_rc`]).
    #[inline]
    pub fn get_rc_mut(&mut self, k: &Rc<str>) -> Option<&mut Binding> {
        match &mut self.map {
            VarStorage::Small(entries) => {
                let i = entries
                    .iter()
                    .position(|(name, _)| Rc::ptr_eq(name, k))
                    .or_else(|| entries.iter().position(|(name, _)| **name == **k))?;
                Some(&mut entries[i].1)
            }
            VarStorage::Large(entries) => entries.get_mut(&**k),
        }
    }
    /// Mark this map as walked by a cached name resolution (see the `observed` field).
    #[inline]
    pub(crate) fn observe(&self) {
        self.observed.set(self.observed.get() | WALKED);
    }
    /// Have `flag` read 0 once the generation changes; `false` when it does too often.
    #[cfg(feature = "jit")]
    pub(crate) fn rely(&self, flag: &lumen_vm::heap::Flag) -> bool {
        self.observed.set(self.observed.get() | RELIED);
        lumen_vm::heap::rely_at(self.generation.as_ptr() as usize, flag)
    }
    /// The address of `k`'s binding (see [`VarMap::entry_ptrs`]).
    pub(crate) fn binding_ptr(&mut self, k: &str) -> Option<*mut Binding> {
        self.get_mut(k).map(|binding| binding as *mut Binding)
    }
    /// The addresses of `k`'s key and binding, for a per-site name cache. They stay valid until
    /// the next structural mutation of this map, which bumps the scope epoch.
    pub(crate) fn entry_ptrs(&mut self, k: &str) -> Option<(*const Rc<str>, *mut Binding)> {
        match &mut self.map {
            VarStorage::Small(entries) => entries
                .iter_mut()
                .find(|(name, _)| &**name == k)
                .map(|(name, binding)| (name as *const Rc<str>, binding as *mut Binding)),
            VarStorage::Large(entries) => {
                let name = entries.get_key_value(k)?.0 as *const Rc<str>;
                Some((name, entries.get_mut(k)? as *mut Binding))
            }
        }
    }
    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    pub fn iter(&self) -> VarIter<'_> {
        match &self.map {
            VarStorage::Small(entries) => VarIter::Small(entries.iter()),
            VarStorage::Large(entries) => VarIter::Large(entries.iter()),
        }
    }
    pub fn keys(&self) -> VarKeys<'_> {
        match &self.map {
            VarStorage::Small(entries) => VarKeys::Small(entries.iter()),
            VarStorage::Large(entries) => VarKeys::Large(entries.keys()),
        }
    }
    pub fn values(&self) -> VarValues<'_> {
        match &self.map {
            VarStorage::Small(entries) => VarValues::Small(entries.iter()),
            VarStorage::Large(entries) => VarValues::Large(entries.values()),
        }
    }
}
