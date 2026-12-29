//! JS object shapes: the property-key policy for `lumen_vm::table`'s generic shapes (interned
//! `Rc<str>` keys, `length` / `prototype` as the memoized special keys, each key's shared string
//! value), the per-heap shape table, prototype epochs, and common property keys.
use crate::value::{Gc, GcState};
use lumen_common::float::IntegerBuffer;
use lumen_vm::table::ShapeKeys;
use std::rc::Rc;

pub(super) use lumen_vm::table::shapes::{NO_BASE, OWNED_THRESHOLD, SHAPE_EMPTY};
/// Set in a map's shape id ([`Props::shape`](super::Props::shape)) unless the id alone says that
/// its object is ordinary (`Kinds::ORDINARY`, `Object::ic_plain`) and that every named entry is a
/// writable data property of its own. Once set it stays.
pub(crate) const SHAPE_ODD: u32 = 1 << 30;
/// What a map's shape id says of where its entries are: [`SHAPE_NEAR`], one of [`split_mark`], or
/// nothing, as with [`SHAPE_ODD`] unless that is of a [`PLAIN_ARRAY_SHAPE`].
pub(crate) const SHAPE_PLACE: u32 = 0b111 << PLACE_SHIFT;
const PLACE_SHIFT: u32 = 27;
/// All are in the slots of the object's own box.
pub(crate) const SHAPE_NEAR: u32 = 1 << PLACE_SHIFT;
use lumen_vm::table::shapes::SHAPE_MARKS;
const _: () = assert!(SHAPE_ODD | SHAPE_PLACE == SHAPE_MARKS);

/// The slots of the boxes whose entries may be split: the box is full and the other ones are elsewhere.
const SPLIT: [usize; 5] = [2, 4, 6, 8, 12];
const _: () = assert!(SPLIT[SPLIT.len() - 1] <= lumen_vm::table::entry_vec::NEAR_MAX);

/// The mark for entries of which the first `near` are in the box.
#[inline]
pub(crate) fn split_mark(near: usize) -> Option<u32> {
    SPLIT.iter().position(|&n| n == near).map(|k| (k as u32 + 2) << PLACE_SHIFT)
}

/// Whether the shape id `shape` says that the entry at `slot` is in the box.
#[cfg(feature = "jit")]
pub(crate) fn slot_in_box(shape: u32, slot: u32) -> bool {
    match (shape & SHAPE_PLACE) >> PLACE_SHIFT {
        _ if shape & SHAPE_ODD != 0 => false,
        0 => false,
        1 => true,
        k => (slot as usize) < SPLIT[k as usize - 2],
    }
}
/// Whether objects of the shape `shape` are those of `usual` with fewer entries in their boxes, as the first
/// ones have that are made at a place.
#[cfg(feature = "jit")]
pub(crate) fn is_early(shape: u32, usual: u32) -> bool {
    let near = |shape: u32| match (shape & SHAPE_PLACE) >> PLACE_SHIFT {
        1 => u32::MAX,
        k => k,
    };
    (shape | usual) & SHAPE_ODD == 0 && (shape ^ usual) & !SHAPE_PLACE == 0 && near(shape) < near(usual)
}

/// The shape id of a typed array without a named property of its own. No shape in the table has it. It
/// says nothing of the names a typed array answers itself (see [`answers`]).
pub(crate) const SHAPE_VIEW: u32 = lumen_vm::table::shapes::SHAPE_NONE;

/// Whether a typed array may answer `name` itself, without a property of that name.
pub(crate) fn answers(name: &str) -> bool {
    matches!(name, "Infinity" | "NaN" | "length")
        || name.as_bytes().first().is_none_or(|b| b.is_ascii_digit() || matches!(b, b'-' | 0))
}
pub use lumen_vm::table::ShapeTableCensus;

/// `Shape::special` index of the `length` key's slot (read by compiled code).
pub(super) const LENGTH: usize = 0;
/// `Shape::special` index of the `prototype` key's slot.
pub(super) const PROTOTYPE: usize = 1;

/// The name where one was taken out. It is a private one, which nothing lists.
pub(super) const GAP: &str = "#\u{0}gap";

/// The JS property-key policy (see [`ShapeKeys`]).
pub(crate) struct JsKeys;

impl ShapeKeys for JsKeys {
    type Key = Rc<str>;
    type Ref = str;
    /// The string value handed out for an interned key (by key address), shared by every
    /// enumeration of it instead of one copy per object.
    type Side = crate::fasthash::FastMap<usize, crate::lstr::LStr>;
    /// The prototype of the objects, if they have one.
    type Base = Option<crate::value::WeakGc>;

    fn gone(proto: &Self::Base) -> bool {
        proto.as_ref().is_some_and(|proto| proto.strong_count() == 0)
    }

    #[inline(always)]
    fn special(key: &str) -> Option<usize> {
        // `length` and `prototype` are the hottest keys in array-heavy / allocation-heavy code
        // (every push/pop/length read; every `new`).
        if key == "length" {
            Some(LENGTH)
        } else if key == "prototype" {
            Some(PROTOTYPE)
        } else {
            None
        }
    }

    fn hidden(key: &str) -> bool {
        crate::interpreter::Interp::is_private_key(key)
    }

    #[inline]
    fn hash(key: &str) -> u64 {
        match crate::value::canonical_index(key) {
            Some(n) => hash_index(n),
            None => crate::fasthash::hash_bytes(key.as_bytes()),
        }
    }

    /// Pointer-equal (interned) or equal.
    #[inline(always)]
    fn key_eq(k: &Rc<str>, key: &str) -> bool {
        (k.as_ptr() == key.as_ptr() && k.len() == key.len()) || &**k == key
    }

    fn make(key: &str) -> Rc<str> {
        Rc::from(key)
    }

    fn placeholder() -> Rc<str> {
        Rc::from("")
    }

    fn gap() -> Option<Rc<str>> {
        thread_local!(static GAP_KEY: Rc<str> = Rc::from(GAP));
        Some(GAP_KEY.with(Rc::clone))
    }

    #[inline]
    fn is_gap(key: &str) -> bool {
        key == GAP
    }

    fn referenced_elsewhere(k: &Rc<str>) -> bool {
        Rc::strong_count(k) > 1
    }

    fn evict(side: &mut Self::Side, k: &Rc<str>) {
        side.remove(&(k.as_ptr() as usize));
    }
}

pub(crate) type Shape = lumen_vm::table::Shape<JsKeys>;

/// [`Shape::base`] of the shapes that tell their objects to have no prototype. No object is there.
const NO_PROTO: usize = 1;

/// [`Shape::base`] of the shapes that tell their objects to have the prototype `proto`.
#[inline(always)]
pub(super) fn base_at(proto: &Option<Gc>) -> usize {
    proto.as_ref().map_or(NO_PROTO, |proto| Gc::as_ptr(proto) as usize)
}

/// The id of the shape without keys of objects with the prototype `proto`.
#[inline(always)]
pub(super) fn root_shape(state: &GcState, proto: &Option<Gc>) -> u32 {
    let hold = || proto.as_ref().map(Gc::downgrade);
    state.shapes.borrow_mut().tree.root_of(base_at(proto), hold)
}

/// `shape` for an object whose shape without keys is that of id `root`.
pub(super) fn shape_on(mut shape: Rc<Shape>, root: u32) -> Rc<Shape> {
    with_shapes(|t| {
        let base = t.tree.base_of(root);
        if shape.base() == base {
            return shape;
        }
        if !shape.owned() {
            if let Some(there) = t.tree.rebased(&shape, base) {
                return there;
            }
        }
        // The object it was made for keeps it.
        if !shape.owned() || Rc::strong_count(&shape) != 1 {
            shape = t.tree.owned_from(Some(&shape), root);
        }
        let own = Rc::get_mut(&mut shape).expect("it has one owner");
        own.set_base(base);
        own.id = t.tree.fresh_owned_id();
        shape
    })
}

/// The object at the address `at` died: no shape tells of it any more.
pub(in crate::value) fn end_base(at: usize) {
    crate::value::try_with_gc_state(|state| {
        // Otherwise the next sweep finds it.
        if let Ok(mut t) = state.shapes.try_borrow_mut() {
            t.tree.end_base(at);
        }
    });
}

/// The prototype of the objects of the shape `shape`, if that tells of one: `Some(None)` when they have
/// none.
#[cfg(feature = "jit")]
pub(crate) fn told_proto(shape: u32) -> Option<Option<Gc>> {
    with_shapes(|t| {
        let base = t.tree.by_id(shape & !SHAPE_MARKS)?.base();
        match t.tree.base(base)? {
            Some(proto) => proto.upgrade().map(Some),
            None => Some(None),
        }
    })
}

/// The property-creation epoch (see [`Props::proto_flag`]): bumped whenever a marked prototype
/// mutates structurally, any `[[SetPrototypeOf]]` succeeds, or a `defineProperty` rewrites
/// attributes — every event that could shadow a creation IC's "the chain has no setter /
/// non-writable / own copy of this name" proof. Process-global and atomic, NOT thread-local:
/// generator/async bodies run JS on pooled worker threads sharing the same `Interp` (one thread
/// at a time via channel handoff, which also orders these accesses), so a bump from a worker
/// must be visible to caches validated on the main thread. Starts at 1; saturates at `u32::MAX`,
/// which no cache hit accepts — after ~4e9 invalidations the creation ICs simply turn off
/// instead of ABA-cycling.
static PROTO_EPOCH: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// The current creation-IC epoch. `u32::MAX` = permanently invalidated (see [`PROTO_EPOCH`]).
#[inline]
pub(crate) fn proto_epoch() -> u32 {
    PROTO_EPOCH.load(std::sync::atomic::Ordering::Relaxed)
}

/// Invalidate every property-creation inline cache (see [`PROTO_EPOCH`]).
pub(crate) fn bump_proto_epoch() {
    let _ = PROTO_EPOCH.try_update(
        std::sync::atomic::Ordering::Relaxed,
        std::sync::atomic::Ordering::Relaxed,
        |v| Some(v.saturating_add(1)),
    );
}

/// The per-heap shape transition tree (see [`lumen_vm::table::ShapeTable`]) plus the JS shapes
/// every array starts from.
///
/// Lives in the [`crate::value::GcState`] shared by a driver thread and the coroutine workers that
/// run its generator bodies: objects flow between those threads, and a worker looking up a key on
/// an object the driver built must find its shape here.
pub(crate) struct ShapeTable {
    tree: lumen_vm::table::ShapeTable<JsKeys>,
    /// Shape reached by adding the intrinsic `"length"` key to an empty map. Array literals
    /// create this same one-property named map constantly.
    array_length: Rc<Shape>,
    /// `{length, index, input, groups}`: the `RegExp.prototype.exec` match array's named map.
    exec_result: Option<Rc<Shape>>,
    #[cfg(feature = "jit")]
    slots: Slots,
}

/// Slots of shapes, by shape id without marks: compiled code takes the value in one for given, or
/// writes over that of any object of the shape without telling, but not both.
#[cfg(feature = "jit")]
#[derive(Default)]
struct Slots {
    written: lumen_common::fasthash::FastSet<(u32, u32)>,
    /// The boxes of the objects whose value there is relied on, or was.
    relied: crate::fasthash::FastMap<(u32, u32), Vec<usize>>,
}

/// The value at `slot` of the object at `at`, whose shape is `shape`, is going to be relied on.
/// `false` when code writes there.
#[cfg(feature = "jit")]
pub(crate) fn expect_value(shape: u32, slot: u32, at: usize) -> bool {
    crate::value::with_gc_state(|state| {
        let Ok(mut t) = state.shapes.try_borrow_mut() else { return false };
        let key = (shape & !SHAPE_MARKS, slot);
        if t.slots.written.contains(&key) {
            return false;
        }
        let all = t.slots.relied.entry(key).or_default();
        if !all.contains(&at) {
            all.push(at);
        }
        true
    })
}

/// Whether that was noted before ([`expect_writes`]).
#[cfg(feature = "jit")]
pub(crate) fn expects_writes(shape: u32, slot: u32) -> bool {
    with_shapes(|t| t.slots.written.contains(&(shape & !SHAPE_MARKS, slot)))
}

/// Code writes over the value at `slot` of objects of the shape `shape`.
#[cfg(feature = "jit")]
pub(crate) fn expect_writes(shape: u32, slot: u32) {
    let relied = with_shapes(|t| {
        let key = (shape & !SHAPE_MARKS, slot);
        if t.slots.written.insert(key) { t.slots.relied.remove(&key) } else { None }
    });
    for at in relied.into_iter().flatten() {
        lumen_vm::heap::end_at(at, slot);
    }
}

impl ShapeTable {
    pub(crate) fn new() -> ShapeTable {
        let mut tree = lumen_vm::table::ShapeTable::new();
        // Before all others, which gives it the same id in every table: code is not compiled on the
        // thread whose table its arrays have their shapes in.
        let empty = tree.root();
        let array_length = tree.transition(&empty, "length", false).expect("uncapped");
        debug_assert_eq!(array_length.id, ARRAY_LENGTH);
        ShapeTable {
            tree,
            array_length,
            exec_result: None,
            #[cfg(feature = "jit")]
            slots: Slots::default(),
        }
    }

    /// Let go of the prototypes, before the heap they are in goes elsewhere.
    #[cfg(feature = "parallel")]
    pub(in crate::value) fn end_bases(&mut self) {
        self.tree.end_bases();
    }
}

fn with_shapes<R>(f: impl FnOnce(&mut ShapeTable) -> R) -> R {
    crate::value::with_gc_state(|state| f(&mut state.shapes.borrow_mut()))
}

/// The interned key for `key`'s content.
pub(crate) fn intern_key(key: &str) -> Rc<str> {
    with_shapes(|t| t.tree.intern(key))
}

/// The string value for property key `key`: one shared string per interned key.
pub(crate) fn key_value(key: &Rc<str>) -> crate::lstr::LStr {
    with_shapes(|t| {
        let ptr = key.as_ptr() as usize;
        if let Some(v) = t.tree.side().get(&ptr) {
            return v.clone();
        }
        let v = crate::lstr::LStr::from(&**key);
        if t.tree.interned(key).is_some_and(|k| Rc::ptr_eq(k, key)) {
            t.tree.side_mut().insert(ptr, v.clone());
        }
        v
    })
}

/// The string value for the index `n`.
pub(crate) fn index_text(n: usize) -> crate::lstr::LStr {
    if n < SMALL_INDICES {
        return INDEX_TEXTS.with(|k| k[n].clone());
    }
    crate::lstr::LStr::from(IntegerBuffer::default().signed(n as i64))
}

/// Whether `key` already has a transition out of shape `parent` (so `parent` lacks it).
fn has_transition(parent: u32, key: &str) -> bool {
    with_shapes(|t| t.tree.has_transition(parent, key))
}

/// [`Shape::find_for_insert`], proving absence through this heap's transitions.
#[inline]
pub(super) fn find_for_insert(shape: &Shape, key: &str) -> Option<u32> {
    shape.find_for_insert(key, has_transition)
}

/// The child shape reached by adding `key` to shared shape `parent` (memoized so it is shared).
/// `None` parent = the shape without keys of id `root`. `None` result: `parent` has too many
/// transitions (see [`lumen_vm::table::shapes::MAX_TRANSITIONS`]) and the object should detach to an
/// owned shape.
pub(super) fn shape_transition(parent: Option<&Rc<Shape>>, root: u32, key: &str) -> Option<Rc<Shape>> {
    with_shapes(|t| t.tree.transition_from(parent, root, key))
}

/// See [`lumen_vm::table::ShapeTable::root_id`].
pub(super) fn root_id(shape: &Shape) -> u32 {
    with_shapes(|t| t.tree.root_id(shape))
}

/// The child of the shared shape `parent` by `key`, which it lacks then, when that is known without a
/// search (see [`lumen_vm::table::ShapeTable::step`]).
#[inline]
pub(super) fn shape_step(parent: u32, key: &str) -> Option<Rc<Shape>> {
    with_shapes(|t| t.tree.step(parent, key).cloned())
}

/// The shape of the keys of `from` without the one at `slot` (see
/// [`lumen_vm::table::ShapeTable::without`]). `None`: the object detaches to an owned shape.
pub(super) fn shape_without(from: &Rc<Shape>, slot: usize) -> Option<Rc<Shape>> {
    with_shapes(|t| t.tree.without(from, slot))
}

/// The shared shape with id `id` as its `Rc` handle word and key count, for compiled code that
/// switches an object to it. The shape is pinned: the code embeds the handle, so the table must
/// keep it for the heap's lifetime. `None` for an owned or reclaimed id.
#[cfg(any(feature = "jit", test))]
pub(crate) fn jit_shared_shape(id: u32) -> Option<(usize, u32)> {
    with_shapes(|t| {
        let s = t.tree.pin(id & !SHAPE_MARKS)?;
        Some((unsafe { *(s as *const Rc<Shape> as *const usize) }, s.len() as u32))
    })
}

/// The id of the shape with the names of the shape `id` for objects with the prototype `proto`, and what
/// [`jit_shared_shape`] gives for that.
#[cfg(feature = "jit")]
pub(crate) fn jit_shape_on(id: u32, proto: &Gc) -> Option<(u32, (usize, u32))> {
    let to = shape_on(shape_by_id(id)?, jit_bare_shape(proto)).id;
    Some((to, jit_shared_shape(to)?))
}

/// The id of the shape of objects without named properties that have the prototype `proto`.
#[cfg(feature = "jit")]
pub(crate) fn jit_bare_shape(proto: &Gc) -> u32 {
    crate::value::with_gc_state(|state| root_shape(state, &Some(proto.clone())))
}

/// The names of the properties of the shared shape `id`.
#[cfg(feature = "jit")]
pub(crate) fn shape_names(id: u32) -> Option<Vec<Rc<str>>> {
    Some(shape_by_id(id)?.keys().iter().map(|key| Rc::from(&**key)).collect())
}

/// The address of the creation-IC epoch (a `u32`, see [`PROTO_EPOCH`]), for compiled code.
#[cfg(feature = "jit")]
pub(crate) fn proto_epoch_addr() -> usize {
    PROTO_EPOCH.as_ptr() as usize
}

/// The shared shape with id `id` (a creation IC's recorded child), or `None` once it has been
/// reclaimed. The fills that record ids only ever record shared ones.
#[cfg(any(test, feature = "compiler"))]
pub(super) fn shape_by_id(id: u32) -> Option<Rc<Shape>> {
    with_shapes(|t| t.tree.by_id(id & !SHAPE_MARKS).cloned())
}

/// A fresh owned shape holding `keys` (the object detaches from the tree), or without any the one of an
/// object whose shape without keys is that of id `root`.
pub(super) fn shape_owned_from(keys: Option<&Shape>, root: u32) -> Rc<Shape> {
    with_shapes(|t| t.tree.owned_from(keys, root))
}

/// A fresh id for an owned shape that just mutated structurally.
pub(super) fn fresh_owned_id() -> u32 {
    with_shapes(|t| t.tree.fresh_owned_id())
}

/// The `{length}` shape every array's named map starts from.
pub(in crate::value) fn array_length_shape(state: &GcState) -> Rc<Shape> {
    state.shapes.borrow().array_length.clone()
}

const ARRAY_LENGTH: u32 = SHAPE_EMPTY + 1;

/// The shape id of the usual arrays: extensible ones of the prototype that this heap's arrays have
/// ([`GcState::arrays_have`]), whose one named property is the writable `length`, in the first slot of
/// their own box. They are no prototype, nothing relies on what they hold, and each element is among
/// their `elems`. Whatever ends one of these ends the mark ([`Props::end_plain_array`]).
///
/// [`Props::end_plain_array`]: super::Props::end_plain_array
pub(crate) const PLAIN_ARRAY_SHAPE: u32 = ARRAY_LENGTH | SHAPE_ODD | SHAPE_NEAR;

/// The `{length, index, input, groups}` shape of a `RegExp.prototype.exec` match array (the
/// array's own `length`, then the three data properties RegExpBuiltinExec creates in order).
pub(in crate::value) fn exec_result_shape(state: &GcState) -> Rc<Shape> {
    if let Some(s) = &state.shapes.borrow().exec_result {
        return s.clone();
    }
    let t = &mut *state.shapes.borrow_mut();
    let mut s = t.array_length.clone();
    for key in ["index", "input", "groups"] {
        s = t.tree.transition(&s, key, false).expect("uncapped");
    }
    t.exec_result = Some(s.clone());
    s
}

/// Shared-shape table sizes for the heap census (`LUMEN_HEAP_CENSUS`).
pub(crate) fn shape_table_census() -> ShapeTableCensus {
    with_shapes(|t| t.tree.census())
}

const SMALL_INDICES: usize = 64;

thread_local! {
    /// Interned key strings for small array indices — every dense array element key "0".."63"
    /// shares one allocation per thread instead of allocating per element.
    static INDEX_KEYS: Vec<Rc<str>> = (0..SMALL_INDICES).map(|i| Rc::from(i.to_string().as_str())).collect();
    static INDEX_TEXTS: Vec<crate::lstr::LStr> = (0..SMALL_INDICES).map(|i| crate::lstr::LStr::from(i.to_string().as_str())).collect();
    /// Interned keys for the properties every function object carries — closure creation in a
    /// hot loop would otherwise allocate each key string per closure.
    static FN_KEYS: [Rc<str>; 4] = [
        Rc::from("length"),
        Rc::from("name"),
        Rc::from("prototype"),
        Rc::from("constructor"),
    ];
}

/// [`ShapeKeys::hash`] of the name of index `n`.
#[inline]
pub(super) fn hash_index(n: u32) -> u64 {
    crate::fasthash::hash_bytes(&n.to_le_bytes())
}

/// Whether `key` is the name of index `n`.
#[inline]
pub(super) fn names_index(key: &str, n: u32) -> bool {
    crate::value::canonical_index(key) == Some(n)
}

/// The property key for array index `n`, interned for small `n`.
pub(crate) fn index_key(n: usize) -> Rc<str> {
    if n < SMALL_INDICES {
        INDEX_KEYS.with(|k| k[n].clone())
    } else {
        Rc::from(IntegerBuffer::default().signed(n as i64))
    }
}

/// Interned `"length"` / `"name"` / `"prototype"` / `"constructor"` keys (see `FN_KEYS`).
pub(crate) fn fn_key(i: usize) -> Rc<str> {
    FN_KEYS.with(|k| k[i].clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use lumen_vm::table::shapes::MAX_TRANSITIONS;

    fn sweep() {
        with_shapes(|t| t.tree.sweep());
    }

    #[test]
    fn unreferenced_shapes_are_reclaimed_and_their_ids_never_reused() {
        std::thread::spawn(|| {
            let key = "reclaim_probe";
            let parent = shape_transition(None, SHAPE_EMPTY, key).unwrap();
            let child = shape_transition(Some(&parent), SHAPE_EMPTY, "second").unwrap();
            let (pid, cid) = (parent.id, child.id);
            drop(parent);
            sweep();
            assert!(shape_by_id(pid).is_some(), "a live child keeps its parent");
            drop(child);
            sweep();
            assert!(shape_by_id(cid).is_none() && shape_by_id(pid).is_none());
            let again = shape_transition(None, SHAPE_EMPTY, key).unwrap();
            assert!(again.id > cid, "a reclaimed id is not handed out again");
            // Compiled code embeds a pinned shape's handle: it outlives every other reference.
            let id = again.id;
            assert!(jit_shared_shape(id).is_some());
            drop(again);
            sweep();
            assert!(shape_by_id(id).is_some());
            assert!(crate::value::with_gc_state(array_length_shape).id == crate::value::with_gc_state(exec_result_shape).chain().last().unwrap().0.id);
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_shape_mints_at_most_max_transitions_children() {
        std::thread::spawn(|| {
            let parent = shape_transition(None, SHAPE_EMPTY, "cap_probe").unwrap();
            let child = |key: &str| shape_transition(Some(&parent), SHAPE_EMPTY, key);
            let held: Vec<_> = (0..MAX_TRANSITIONS).map(|i| child(&format!("c{i}")).unwrap()).collect();
            assert!(child("one_more").is_none());
            // Existing transitions still resolve.
            assert!(Rc::ptr_eq(&child("c0").unwrap(), &held[0]));
            drop(held);
            sweep();
            assert!(child("one_more").is_some());
        })
        .join()
        .unwrap();
    }

    #[test]
    fn equal_keys_share_one_allocation_and_unreferenced_ones_are_swept() {
        std::thread::spawn(|| {
            let a = intern_key("intern_probe");
            let b = intern_key(&(String::from("intern_") + "probe"));
            assert!(Rc::ptr_eq(&a, &b));
            let shape = shape_transition(None, SHAPE_EMPTY, "intern_probe_shape").unwrap();
            assert!(Rc::ptr_eq(
                shape.last_key().unwrap(),
                &intern_key("intern_probe_shape")
            ));
            let before = with_shapes(|t| t.tree.interned_len());
            for i in 0..100 {
                intern_key(&format!("transient_{i}"));
            }
            assert_eq!(with_shapes(|t| t.tree.interned_len()), before + 100);
            with_shapes(|t| t.tree.sweep_keys());
            assert_eq!(with_shapes(|t| t.tree.interned_len()), before);
            assert!(Rc::ptr_eq(&a, &intern_key("intern_probe")));
            assert!(Rc::ptr_eq(shape.last_key().unwrap(), &intern_key("intern_probe_shape")));
        })
        .join()
        .unwrap();
    }

    #[test]
    fn a_keys_string_value_is_shared_until_the_key_goes() {
        std::thread::spawn(|| {
            let k = intern_key("value_probe");
            let (v1, v2) = (key_value(&k), key_value(&k));
            assert!(crate::lstr::LStr::ptr_eq(&v1, &v2) && &*v1 == "value_probe");
            let loose: Rc<str> = Rc::from("value_probe");
            assert!(!crate::lstr::LStr::ptr_eq(&key_value(&loose), &v1));
            drop(k);
            with_shapes(|t| t.tree.sweep_keys());
            assert_eq!(with_shapes(|t| t.tree.side().len()), 0);
            assert_eq!(&*v1, "value_probe");
        })
        .join()
        .unwrap();
    }
}
