//! Named property maps and their shared dense side storage. The containers themselves (entry
//! vector, shapes, packed and classic element storage) are `lumen_vm::table`'s; this module
//! holds the JS semantics on top (attributes, accessors, array `length`, canonical-index keys).
use crate::value::{PackedValue, PropRef, Property, Value};
use shapes::SHAPE_EMPTY;
pub(crate) use shapes::{PLAIN_ARRAY_SHAPE, SHAPE_NEAR, SHAPE_ODD, SHAPE_PLACE, SHAPE_VIEW};
#[cfg(feature = "jit")]
pub(crate) use shapes::{expect_value, expect_writes, expects_writes, slot_in_box};
use std::rc::Rc;
mod access;
mod array_builder;
mod elements;
mod mirror;
mod mutation;
mod record;
mod seen;
mod shapes;
#[cfg(test)]
mod tests;
#[cfg(feature = "jit")]
pub(crate) use seen::Seen;
pub(crate) use access::Names;
pub(in crate::value) use shapes::{Shape, ShapeTable, array_length_shape, exec_result_shape};
pub(crate) use shapes::{bump_proto_epoch, fn_key, proto_epoch, shape_table_census};
pub(crate) use shapes::{answers as view_answers, SHAPE_VIEW as VIEW_SHAPE};
pub(crate) use shapes::{index_text, intern_key, key_value};
#[cfg(feature = "jit")]
pub(crate) use shapes::{jit_shared_shape, proto_epoch_addr};
#[cfg(feature = "jit")]
pub(crate) use shapes::{is_early, jit_bare_shape, jit_shape_on, shape_names, told_proto};
pub(in crate::value) use shapes::end_base;
/// Sizes for a heap census (`LUMEN_HEAP_CENSUS`): entries used / reserved, how many of them are
/// named (shape-keyed), whether a dense sidecar exists, and whether the shape is owned by this
/// object alone (its key list is then per-object memory).
pub struct PropsCensus {
    pub entries_len: usize,
    /// Owned capacity; zero for a map sharing a template's entry block.
    pub entries_cap: usize,
    /// Cells of a word that an entry takes: its value, and its attributes when those of one are unusual.
    pub entry_cells: usize,
    pub entries_shared: bool,
    /// The entries live in the object's own box (their capacity is a slot class, not a heap block).
    pub entries_inline: bool,
    pub named_len: usize,
    pub has_sidecar: bool,
    pub owned_shape_keys: usize,
}

/// Realm-neutral per-function closure templates (see `ast::Function::fn_maps`).
/// Legacy accessor slots are placeholders; actual closure objects receive
/// their own realm's canonical getters before becoming observable.
#[derive(Clone)]
pub struct FnMaps {
    /// The function object's map: `length`, `name` and, for generators, a `prototype`
    /// placeholder patched per closure. Without the placeholder its entries are a shared block
    /// every closure of the function references (see [`EntryVec`]). For an ordinary function
    /// this is the map of a closure whose `.prototype` is still lazy (see
    /// `Interp::materialize`).
    pub(crate) fn_map: Props,
    /// An ordinary function's map with the `prototype` placeholder: what a lazy closure's map
    /// becomes once its `.prototype` exists.
    pub(crate) eager_map: Option<Props>,
    /// The fresh `.prototype` object's map (`constructor` placeholder), for prototype-bearing
    /// kinds.
    pub(crate) proto_map: Option<Props>,
    /// `fn_map` with the one inferred name NamedEvaluation gave a closure of this function, so
    /// every later closure named the same way (the usual case: one site, one name) shares
    /// again instead of copying its entries out to overwrite `name`.
    pub(crate) named: std::cell::OnceCell<Box<(Rc<str>, Props)>>,
}

/// A property map. Keys live in the [`Shape`], values here.
///
/// `entries` has two regions. The slots
/// `0..shape.len()` hold the *named* properties, in shape key
/// order (`entries[i]` is the value of `shape.keys[i]`, so a (shape, slot) pair recorded by an
/// inline cache from one object is valid on every object of that shape); slots past the named
/// prefix hold array *elements* (canonical-index keys that skipped the shape transition — see
/// `elem_mode`), each addressed only through the dense sidecar `elems[n] = slot`. Inserting a
/// named key while elements exist moves the element at the new named slot to the end, so the
/// named prefix stays contiguous. It keeps a word for each and nothing else as long as all are
/// writable, enumerable and configurable data properties.
#[repr(C)]
pub struct Props {
    /// The shape holding this map's ordered named keys (`None` = the empty shape). See
    /// [`shapes::Shape`] for shared vs owned.
    pub(in crate::value) shape_rc: Option<Rc<Shape>>,
    /// One nullable cold-sidecar pointer shared by the packed elements, dense slot map,
    /// numeric mirror and its flags. Ordinary named-property objects allocate none of it. Within the sidecar,
    /// `elems[n]` is the `entries` slot of canonical-index key `n`, or `NO_SLOT`; see
    /// `note_inserted` and `get_index`.
    pub(in crate::value) elems: DenseStorage,
    /// This object serves (or once served) as some object's prototype: structural changes to it
    /// bump the global [`proto_epoch`], invalidating every property-*creation* inline cache
    /// (their fill-time chain walks proved "no hop shadows this name" — see
    /// [`crate::bytecode::IC_CREATE`]). Set by the creation-IC fill walk itself, one-way. The byte
    /// has [`RELIED`] as well.
    pub(in crate::value) proto_flag: std::cell::Cell<u8>,
    /// The raw-f64 read mirror of the dense elements lives in the sidecar too. While
    /// `mirror_flags & MIRROR_OK`: `mirror.len() == elems.len()`, and for every `n`:
    /// `mirror[n]` is [`MIRROR_HOLE`] exactly when `elems[n]` names no element, else the element
    /// is a plain writable data property whose value is `Num(mirror[n])`. Element reads become
    /// one indexed load (no entry chase, no tag check), and `MIRROR_ALL_I32` lets int loops skip
    /// the exactness guard entirely. Entries stay authoritative: fast writers
    /// dual-store through [`Props::set_index_value`]; any foreign `&mut` escape (`get_index_mut`,
    /// `get_mut` / `entry_at_mut` on an index key) invalidates the mirror instead of tracking it.
    /// Some canonical-index key lives ONLY as a named (shape) key (inserted too far past the
    /// dense frontier — see `note_inserted`): `elems` coverage is no longer proof of element
    /// absence, so the dense append/pop fast paths stand down. Only a truncation that leaves no
    /// such key ends it (sparse arrays are rare and stay sparse).
    pub(in crate::value) has_far: std::cell::Cell<bool>,
    /// This `Props` belongs to an `Exotic::Array` object, or got a property under an index:
    /// canonical-index key inserts skip the shape transition and land in the element region. The
    /// shape encodes the *named*-key sequence only — elements must not churn it: a stable shape is
    /// what lets `arr.push(..)`/`arr.length` sites cache at all.
    pub(in crate::value) elem_mode: std::cell::Cell<bool>,
    /// The number of the site that makes the object (see [`super::heap::Rooms`]), zero for none. Of a
    /// template, and of a constructor, that of the objects made of it. Lives in the map's padding byte.
    pub(in crate::value) site: std::cell::Cell<u8>,
    /// The shape's id, duplicated from `shape_rc` for the inline caches (a 32-bit compare), or while
    /// that is `None` the id of the shape without keys that goes with the object's prototype (see
    /// [`Props::settle`]), with [`SHAPE_ODD`] or one of [`SHAPE_PLACE`] where
    /// that applies. Bumped to a child on new-key
    /// insert, to a fresh owned id on a structural removal or an owned-shape mutation. Only
    /// consulted for named keys — shapes encode the named-key sequence only, so a shape match never
    /// says anything about elements.
    pub(in crate::value) shape: std::cell::Cell<u32>,
    pub(in crate::value) entries: EntryVec,
}

/// Bit of [`Props::proto_flag`]: the object is or was a prototype.
const PROTO: u8 = 1;
/// Bit of [`Props::proto_flag`]: compiled code takes something about the properties for given
/// (`super::facts`), so that none is added in a way that tells nobody.
#[cfg(feature = "jit")]
const RELIED: u8 = 2;
/// Bit of [`Props::proto_flag`]: the map is of no object. What it holds tells nothing of the values that
/// objects like it have.
const TEMPLATE: u8 = 4;

/// A property map's values (see [`lumen_vm::table::EntryVec`]).
pub(in crate::value) type EntryVec = lumen_vm::table::EntryVec<Property>;
/// Packed array elements: one NaN-boxed word each, plain data properties or holes.
pub(in crate::value) type PackedVec = lumen_vm::table::PackedVec<PackedValue>;
pub(in crate::value) type DenseBuffers = lumen_vm::table::DenseBuffers<PackedValue>;
pub(in crate::value) type DenseStorage = lumen_vm::table::DenseStorage<PackedValue>;
type Classic = lumen_vm::table::Classic;

// Mirror flags and hole sentinel: see `Props::mirror` and `lumen_vm::table::Classic`.
pub(crate) use lumen_vm::table::{MIRROR_ALL_I32, MIRROR_HOLE, MIRROR_NO_HOLES, MIRROR_OK};
pub(crate) use lumen_vm::table::f64_exact_i32;
// `elems` hole marker (also caps how many entries dense slots can address).
pub(super) use lumen_vm::table::NO_SLOT;

/// Byte offsets the JIT's inline element / `length` reads rely on (`bytecode::shared::emit::layout`):
/// `offset_of!` facts plus one measured `Rc<Shape>` distance (std's `Rc` layout is not public). `props_*` are relative to the `Props`, `dense_*` / `packed_*` to
/// the `DenseBuffers` the sidecar word points at, `classic_*` to its boxed classic storage.
#[cfg(feature = "jit")]
pub(crate) struct PropsLayout {
    /// `EntryVec` pointer / `u32` length / `u32` capacity and flags.
    pub entries_ptr: usize,
    pub entries_len: usize,
    pub entries_cap: usize,
    /// The `u32` shape id.
    pub shape: usize,
    /// `Option<Rc<Shape>>`: one word, null = the empty shape.
    pub shape_rc: usize,
    /// From the `Rc<Shape>` handle word to the shape's `u32` `length` slot memo (`special[LENGTH]`).
    pub shape_len_slot: usize,
    /// From the `Rc<Shape>` handle word to its strong count (a `usize`).
    pub shape_strong: usize,
    /// The byte `proto_flag`: no property is added in place where it is not 0.
    pub proto_flag: usize,
    /// The sidecar: one word, null = no `DenseBuffers`; [`elems_tag`](Self::elems_tag) bits
    /// must be masked off.
    pub elems: usize,
    pub elems_tag: usize,
    /// The `bool` bytes `elem_mode` and `has_far`.
    pub elem_mode: usize,
    pub has_far: usize,
    /// The packed elements' first-element pointer (null = not packed), `u32` length and
    /// capacity, and the `bool` byte `flat`.
    pub packed_ptr: usize,
    pub packed_len: usize,
    pub packed_cap: usize,
    pub packed_flat: usize,
    pub packed_lent: usize,
}

const _: () = {
    // Each is one nullable pointer word.
    assert!(std::mem::size_of::<Option<Rc<Shape>>>() == std::mem::size_of::<usize>());
    assert!(std::mem::size_of::<DenseStorage>() == std::mem::size_of::<usize>());
    assert!(std::mem::size_of::<Option<Box<Classic>>>() == std::mem::size_of::<usize>());
    // In-box element slots follow the buffers directly.
    assert!(std::mem::size_of::<DenseBuffers>().is_multiple_of(std::mem::align_of::<PackedValue>()));
    // The JIT reads these at fixed offsets (`bytecode::shared::emit::layout`).
    assert!(lumen_vm::table::entry_vec::ENTRY_VEC_PTR == 0);
    assert!(lumen_vm::table::entry_vec::ENTRY_VEC_LEN == std::mem::size_of::<usize>());
    assert!(lumen_vm::table::entry_vec::ENTRY_VEC_CAP == std::mem::size_of::<usize>() + 4);
    assert!(lumen_vm::table::packed_vec::PACKED_PTR == 0);
    assert!(lumen_vm::table::packed_vec::PACKED_LEN == std::mem::size_of::<usize>());
    assert!(lumen_vm::table::DENSE_BOXED == 1);
};

/// See [`PropsLayout`]. `None` when the `Rc<Shape>` probe is inconclusive.
#[cfg(feature = "jit")]
pub(crate) fn jit_props_layout() -> Option<PropsLayout> {
    use std::mem::offset_of;
    // Measure handle word → `len_slot` on a real one-key shape whose `length` sits at slot 0.
    let mut probe = Props::new();
    probe.insert("length", Property::plain(Value::Num(0.0)));
    let rc = probe.shape_rc.as_ref()?;
    if rc.special[shapes::LENGTH] != 0 {
        return None;
    }
    let word = unsafe { *(rc as *const Rc<Shape> as *const usize) };
    let shape_len_slot =
        (std::ptr::addr_of!(rc.special[shapes::LENGTH]) as usize).wrapping_sub(word);
    if shape_len_slot > 4096 {
        return None;
    }
    Some(PropsLayout {
        entries_ptr: offset_of!(Props, entries) + lumen_vm::table::entry_vec::ENTRY_VEC_PTR,
        entries_len: offset_of!(Props, entries) + lumen_vm::table::entry_vec::ENTRY_VEC_LEN,
        entries_cap: offset_of!(Props, entries) + lumen_vm::table::entry_vec::ENTRY_VEC_CAP,
        shape: offset_of!(Props, shape),
        shape_rc: offset_of!(Props, shape_rc),
        shape_len_slot,
        shape_strong: lumen_vm::bytecode::jit::rc_strong()?,
        proto_flag: offset_of!(Props, proto_flag),
        elems: offset_of!(Props, elems),
        elems_tag: lumen_vm::table::DENSE_BOXED,
        packed_ptr: offset_of!(DenseBuffers, packed) + lumen_vm::table::packed_vec::PACKED_PTR,
        packed_len: offset_of!(DenseBuffers, packed) + lumen_vm::table::packed_vec::PACKED_LEN,
        packed_cap: offset_of!(DenseBuffers, packed) + lumen_vm::table::packed_vec::PACKED_CAP,
        packed_flat: offset_of!(DenseBuffers, packed) + lumen_vm::table::packed_vec::PACKED_FLAT,
        packed_lent: offset_of!(DenseBuffers, packed) + lumen_vm::table::packed_vec::PACKED_LENT,
        elem_mode: offset_of!(Props, elem_mode),
        has_far: offset_of!(Props, has_far),
    })
}

impl std::fmt::Debug for FnMaps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FnMaps")
            .field("fn_map", &self.fn_map)
            .field("eager_map", &self.eager_map)
            .field("proto_map", &self.proto_map)
            .finish()
    }
}

impl std::fmt::Debug for Props {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Props")
            .field("entries", &self.entries.len())
            .field("named", &self.named_len())
            .field("shape", &self.shape())
            .finish()
    }
}

impl Default for Props {
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for Props {
    /// Closures clone their function's map template; literals clone per-site templates. Shared
    /// shapes are shared (one refcount bump); an owned shape is copied under a fresh id so the
    /// two objects never mutate one key list.
    fn clone(&self) -> Props {
        let shape_rc = self.clone_shape_rc();
        let copy = Props {
            entries: self.entries.clone(),
            proto_flag: std::cell::Cell::new(0),
            shape: self.id_for(&shape_rc),
            shape_rc,
            elems: self.elems.clone(),
            has_far: std::cell::Cell::new(self.has_far.get()),
            elem_mode: std::cell::Cell::new(self.elem_mode.get()),
            site: std::cell::Cell::new(0),
        };
        if self.is_template() {
            copy.tell_all();
        }
        copy
    }
}

impl Props {
    /// The shape for a copy of this map: shared shapes by reference, an owned one duplicated
    /// under a fresh id.
    fn clone_shape_rc(&self) -> Option<Rc<Shape>> {
        self.shape_rc.as_ref().map(|s| {
            if s.owned() {
                shapes::shape_owned_from(Some(s), SHAPE_EMPTY)
            } else {
                s.clone()
            }
        })
    }

    pub fn census(&self) -> PropsCensus {
        PropsCensus {
            entries_len: self.entries.len(),
            entries_cap: self.entries.capacity(),
            entry_cells: 1 + usize::from(self.entries.is_noted()),
            entries_shared: self.entries.is_shared(),
            entries_inline: self.entries.is_inline_storage(),
            named_len: self.named_len(),
            has_sidecar: self.elems.is_present(),
            owned_shape_keys: self
                .shape_rc
                .as_ref()
                .filter(|s| s.owned())
                .map_or(0, |s| s.len()),
        }
    }

    pub(crate) fn new() -> Props {
        Self::with_capacity(0)
    }

    pub(crate) fn with_capacity(capacity: usize) -> Props {
        Props {
            entries: EntryVec::with_capacity(capacity),
            shape: std::cell::Cell::new(SHAPE_EMPTY),
            shape_rc: None,
            elems: DenseStorage::default(),
            proto_flag: std::cell::Cell::new(0),
            has_far: std::cell::Cell::new(false),
            elem_mode: std::cell::Cell::new(false),
            site: std::cell::Cell::new(0),
        }
    }

    /// Instantiate a compiler-proved plain-data object template with its final values.
    ///
    /// Cloning the whole template would clone every placeholder [`crate::value::PackedValue`] and then drop it
    /// again as the caller overwrote each slot. Object-heavy parsers do this millions of times.
    /// The shape is the reusable part; plain property descriptors are cheaper and safer to
    /// construct directly around the moved values.
    pub(crate) fn instantiate_plain<I>(&self, mut values: I) -> Props
    where
        I: ExactSizeIterator<Item = Value>,
    {
        assert_eq!(values.len(), self.entries.len(), "object-template arity");
        let mut entries = EntryVec::with_capacity(self.entries.len());
        entries.extend_words(values.by_ref().map(PackedValue::pack));
        debug_assert!(values.next().is_none());
        let shape_rc = self.clone_shape_rc();
        let made = Props {
            entries,
            proto_flag: std::cell::Cell::new(0),
            shape: self.id_for(&shape_rc),
            shape_rc,
            elems: self.elems.clone(),
            has_far: std::cell::Cell::new(self.has_far.get()),
            elem_mode: std::cell::Cell::new(self.elem_mode.get()),
            site: self.site.clone(),
        };
        made.tell_all();
        made
    }

    /// Whether [`crate::value::Object::new_from_template`] may build an instance of this
    /// template in an object's inline slots: a plain named map with no element sidecar.
    #[inline]
    pub(crate) fn can_instantiate_inline(&self) -> bool {
        !self.elems.is_present() && !self.elem_mode.get()
    }

    /// An instance of this template with its shape but no entries yet (see
    /// [`Props::fill_plain`]).
    #[inline]
    pub(crate) fn instantiate_shell(&self) -> Props {
        let shape_rc = self.clone_shape_rc();
        Props {
            entries: EntryVec::new(),
            proto_flag: std::cell::Cell::new(0),
            shape: self.id_for(&shape_rc),
            shape_rc,
            elems: DenseStorage::default(),
            has_far: std::cell::Cell::new(self.has_far.get()),
            elem_mode: std::cell::Cell::new(false),
            site: self.site.clone(),
        }
    }

    /// Whether [`crate::value::Object::alloc_from_template`] can instantiate this template:
    /// a plain named map with no element sidecar, a shared (or empty) shape, and at most
    /// `inline` entries.
    #[inline]
    pub(crate) fn fast_template(&self, inline: usize) -> bool {
        self.entries.len() <= inline
            && !self.elems.is_present()
            && !self.elem_mode.get()
            && !self.shape_rc.as_ref().is_some_and(|s| s.owned())
    }

    /// An instance map of a [`fast_template`](Props::fast_template) whose `len` entries are
    /// already written at `buf` (a new box's cells, `cap` of them). Built by value
    /// inside the box write, so every field is one direct store.
    ///
    /// # Safety
    /// As [`EntryVec::inline_raw`]; `len` must equal this template's entry count.
    #[inline(always)]
    pub(in crate::value) unsafe fn instantiate_inline_raw(
        &self,
        buf: *mut PackedValue,
        len: usize,
        cap: usize,
    ) -> Props {
        Props {
            entries: EntryVec::inline_raw(buf, len, cap, false),
            proto_flag: std::cell::Cell::new(0),
            shape: std::cell::Cell::new(match self.shape.get() {
                odd if odd & SHAPE_ODD != 0 => odd,
                id => id | SHAPE_NEAR,
            }),
            shape_rc: self.shape_rc.clone(),
            elems: DenseStorage::default(),
            has_far: std::cell::Cell::new(self.has_far.get()),
            elem_mode: std::cell::Cell::new(false),
            site: self.site.clone(),
        }
    }

    /// Complete an [`instantiate_shell`](Props::instantiate_shell) map with its values, in
    /// shape order.
    #[inline]
    pub(crate) fn fill_plain<I>(&mut self, values: I)
    where
        I: ExactSizeIterator<Item = Value>,
    {
        assert_eq!(values.len(), self.named_len(), "object-template arity");
        assert_eq!(self.entries.len(), 0, "template instance already filled");
        self.entries.extend_words(values.map(PackedValue::pack));
        self.note_storage();
        self.tell_all();
    }

    /// Complete an [`instantiate_shell`](Props::instantiate_shell) map of `template` with copies of
    /// its properties, the first of which get `values`.
    pub(in crate::value) fn fill_like<const N: usize>(&mut self, template: &Props, values: [Value; N]) {
        let mut values = values.into_iter();
        self.entries.extend_exact(template.entries.entries().map(|p| {
            let mut p = Property::clone(&p);
            if let Some(value) = values.next() {
                p.set_value(value);
            }
            p
        }));
        self.note_storage();
        self.tell_all();
    }

    /// The property at `slot`, which there is.
    #[inline(always)]
    pub(in crate::value) fn entry(&self, slot: usize) -> PropRef<'_> {
        PropRef::of(self.entries.peek(slot).expect("entry index out of bounds"))
    }

    /// Have the entries, or room for them, in the `cap` cells at `buf`.
    ///
    /// # Safety
    /// As [`EntryVec::move_to_inline`].
    #[inline(always)]
    pub(in crate::value) unsafe fn settle_in_box(&mut self, buf: *mut PackedValue, cap: usize) {
        self.entries.move_to_inline(buf, cap);
        self.note_storage();
    }

    /// Number this template as a site of its own (see [`super::heap::Rooms`]).
    pub(crate) fn number_site(&self) {
        self.site.set(super::with_gc_state(|state| state.rooms.site()));
    }

    /// The number [`Props::number_site`] gave this template, and how many properties its objects get in the
    /// end as far as that was seen.
    #[cfg(feature = "jit")]
    pub(crate) fn room(&self) -> (u8, usize) {
        let (site, n) = (self.site(), self.named_len());
        (site, super::with_gc_state(|state| state.rooms.seen(site, n)))
    }

    /// A map without entries of the shape `id` with the handle `handle`.
    ///
    /// # Safety
    /// [`jit_shared_shape`] gave them.
    #[cfg(feature = "jit")]
    pub(in crate::value) unsafe fn shaped((id, handle): (u32, usize)) -> Props {
        let shape = std::mem::ManuallyDrop::new(std::mem::transmute::<usize, Rc<Shape>>(handle));
        Props { shape_rc: Some(Rc::clone(&shape)), shape: std::cell::Cell::new(id), ..Props::new() }
    }

    /// Say that an ordinary object was made at the place `site` stands for, or that those of this
    /// constructor are.
    #[inline]
    pub(crate) fn set_site(&self, site: u8) {
        self.site.set(site);
    }

    /// The number [`Props::set_site`] or [`Props::number_site`] gave.
    #[inline(always)]
    pub(crate) fn site(&self) -> u8 {
        self.site.get()
    }

    /// The object has no slot for its property number `n` where they are now.
    #[cold]
    #[inline(never)]
    pub(super) fn outgrow(&self, n: usize) {
        // A constructor is no object of its site.
        if self.site() != 0 && !self.elem_mode.get() && self.odd() == 0 {
            super::with_gc_state(|state| state.rooms.outgrown(self.site(), n));
        }
    }

    /// Grow tiny property maps exactly: `Vec`'s default first allocation has room for four
    /// entries, while one- and two-property objects dominate real heaps. Past two entries
    /// resume geometric growth so larger maps retain amortized insertion.
    #[inline]
    pub(super) fn reserve_entry(&mut self) {
        if self.entries.len() == self.entries.capacity() {
            self.outgrow(self.entries.len() + 1);
            let additional = if self.entries.len() < 2 {
                1
            } else {
                self.entries.len()
            };
            self.make_room(additional);
        }
    }

    /// Slots for `more` entries. Those of an ordinary object that are in its box stay there.
    pub(super) fn make_room(&mut self, more: usize) {
        if !self.elem_mode.get() && shapes::split_mark(self.entries.capacity()).is_some() {
            self.entries.reserve_beside(more);
        } else {
            self.entries.reserve_exact(more);
        }
    }

    /// Turn the entries into a shared block (see [`EntryVec::make_shared`]): clones then share
    /// it and copy on their first write through this type. Only for templates whose entries
    /// are non-writable data — inline-cached stores write a writable slot in place after the
    /// shape check alone — and hold no object references, since the cycle collector counts
    /// each map's values as that object's own edges. Accessors are allowed: their getter and
    /// setter already live in a box every copy of the property shares, so the collector sees
    /// the same edges whether the entries are copied or shared.
    pub(crate) fn share_entries(&mut self) {
        debug_assert!(
            self.entries
                .entries()
                .all(|p| !p.writable() && !matches!(p.value(), Value::Obj(_)))
        );
        self.entries.make_shared();
        self.note_storage();
    }

    /// Whether this map still holds `template`'s shared entry block untouched.
    pub(crate) fn shares_entries_with(&self, template: &Props) -> bool {
        self.entries.shares_with(&template.entries)
    }

    /// This map as one that objects are made after (see [`TEMPLATE`]).
    pub(crate) fn as_template(self) -> Props {
        self.proto_flag.set(self.proto_flag.get() | TEMPLATE);
        self
    }

    #[inline(always)]
    fn is_template(&self) -> bool {
        self.proto_flag.get() & TEMPLATE != 0
    }

    #[inline]
    pub(crate) fn is_marked_proto(&self) -> bool {
        self.proto_flag.get() & PROTO != 0
    }

    /// Mark this object as a live prototype (see `proto_flag`).
    #[inline]
    pub(crate) fn mark_proto(&self) {
        self.proto_flag.set(self.proto_flag.get() | PROTO);
        self.end_plain_array();
    }

    /// See [`RELIED`].
    #[cfg(feature = "jit")]
    pub(in crate::value) fn is_relied(&self) -> bool {
        self.proto_flag.get() & RELIED != 0
    }

    #[cfg(feature = "jit")]
    pub(in crate::value) fn mark_relied(&self) {
        self.proto_flag.set(self.proto_flag.get() | RELIED);
        self.end_plain_array();
    }

    /// Bump the creation-IC epoch if this object is a marked prototype (called by every
    /// structural mutation).
    #[inline]
    pub(super) fn note_structural(&self) {
        if self.is_marked_proto() {
            bump_proto_epoch();
        }
    }

    /// This map's shape id — the inline cache's structural validation token (see the `shape` field).
    #[inline]
    pub(crate) fn shape(&self) -> u32 {
        self.shape.get()
    }

    /// [`Props::shape`] without what it says of where the entries are, to compare the keys of objects.
    #[inline]
    pub(crate) fn shape_of_keys(&self) -> u32 {
        self.shape.get() & !SHAPE_PLACE
    }

    /// This is the map of a new array, of the prototype that arrays have (see [`PLAIN_ARRAY_SHAPE`]).
    #[inline]
    pub(in crate::value) fn mark_plain_array(&self) {
        debug_assert!(self.entries.len() == 1 && self.entries.is_inline_storage());
        debug_assert!(self.elem_mode.get() && !self.has_far.get() && self.proto_flag.get() == 0);
        self.shape.set(PLAIN_ARRAY_SHAPE);
    }

    #[inline]
    pub(in crate::value) fn is_plain_array(&self) -> bool {
        self.shape.get() == PLAIN_ARRAY_SHAPE
    }

    /// The array is none of the usual ones from here on.
    #[inline]
    pub(crate) fn end_plain_array(&self) {
        if self.is_plain_array() {
            self.mark_odd();
        }
    }

    /// Some elements are found by their names only.
    #[inline]
    pub(super) fn go_far(&self) {
        self.has_far.set(true);
        self.end_plain_array();
    }

    /// The object is exotic, or an entry is no writable data property (see [`SHAPE_ODD`]).
    #[inline]
    pub(crate) fn mark_odd(&self) {
        self.shape.set(self.shape_of_keys() | SHAPE_ODD);
    }

    /// The marks of the next shape id (see [`SHAPE_ODD`], [`SHAPE_PLACE`]).
    #[inline]
    fn marks(&self) -> u32 {
        match self.odd() {
            0 if self.entries.is_inline_storage() => SHAPE_NEAR,
            0 => shapes::split_mark(self.entries.near_slots()).unwrap_or(0),
            odd => odd,
        }
    }

    /// The entries may be somewhere else now, under the same shape.
    #[inline]
    pub(super) fn note_storage(&self) {
        let stays = self.is_plain_array() && self.entries.len() == 1 && self.entries.is_inline_storage();
        if !stays && self.shape.get() != SHAPE_VIEW {
            self.shape.set(self.shape_of_keys() | self.marks());
        }
    }

    /// The object is a typed array now.
    #[inline]
    pub(crate) fn mark_view(&self) {
        if self.shape_rc.is_none() && self.named_len() == 0 {
            self.shape.set(SHAPE_VIEW);
        }
    }

    /// [`SHAPE_ODD`] if the next shape is to have it as well.
    #[inline]
    fn odd(&self) -> u32 {
        let id = self.shape.get();
        if id == SHAPE_VIEW { SHAPE_ODD } else { id & SHAPE_ODD }
    }

    #[inline]
    fn note_entry(&self, prop: &Property) {
        if prop.accessor() || !prop.writable() {
            self.mark_odd();
        }
    }

    /// The shape id of a copy of this map, whose shape is `shape`.
    #[inline]
    fn id_for(&self, shape: &Option<Rc<Shape>>) -> std::cell::Cell<u32> {
        std::cell::Cell::new(shape.as_ref().map_or_else(|| self.root(), |s| s.id) | self.odd())
    }

    /// Whether this map's shape is a shared (transition-tree) shape: only such shapes may be
    /// recorded as a creation IC's child, since a hit appends to the entries and switches to
    /// the recorded shape by id.
    #[inline]
    pub(crate) fn shape_is_shared(&self) -> bool {
        self.shape_rc.as_ref().is_none_or(|s| !s.owned())
    }

    /// The named keys, in slot order (materialises a shared shape's list on first use — see
    /// [`Shape::keys`]).
    #[inline]
    pub(super) fn shape_keys(&self) -> &[Rc<str>] {
        self.shape_rc.as_ref().map_or(&[], |s| s.keys())
    }

    /// Number of named (shape-keyed) entries: the length of the named prefix of `entries`.
    #[inline]
    pub(crate) fn named_len(&self) -> usize {
        self.shape_rc.as_ref().map_or(0, |s| s.len())
    }

    /// Release entry capacity a freshly constructed instance reserved from its constructor's
    /// learned (maximum) size but did not use.
    pub(crate) fn trim_construct_slack(&mut self) {
        self.entries.trim_slack(2);
        self.note_storage();
    }

    /// Shrink the entry and element buffers to their lengths, for a quiescent compaction pass.
    /// Returns the bytes given back.
    pub(crate) fn release_slack(&mut self) -> usize {
        let entries = self.entries.release_slack();
        self.note_storage();
        entries + self.elems.release_slack()
    }

    /// Final named-property count of a small ordinary instance, recorded after a successful
    /// construct so later allocations can reserve the right capacity.
    pub(crate) fn observed_instance_capacity(&self) -> usize {
        if !self.elems.is_present() && self.entries.len() <= super::heap::INLINE_PROPS_MAX {
            self.entries.len()
        } else {
            0
        }
    }
}
