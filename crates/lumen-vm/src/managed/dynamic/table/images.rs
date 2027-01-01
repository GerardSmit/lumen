//! Images of objects by number, from which compiled code makes others like them in free slots of the heap (see
//! [`abi::Birth`]): of closures, by how many captures they have, and of the records that a program writes with the
//! same names or as short lists, by the number that the compiler gave those names, or the kind and length.
use super::births::{marks, t_image, t_list_image, Image};
use super::*;
#[cfg(target_pointer_width = "64")]
use crate::table::ordered_map::Places;
use core::mem::ManuallyDrop;

#[derive(Default)]
pub(in crate::managed::dynamic) struct Images { records: Vec<abi::Birth>, images: Vec<Image>, holds: Vec<Holds> }

/// The prototype of the objects of an image, and how many with another one it could have been of since.
#[derive(Default)]
struct Holds { proto: Value, wanted: u32 }

impl Images {
    pub(super) fn has(&self, n: usize) -> bool { self.records.get(n).is_some_and(|r| r.image != 0) }

    pub(super) fn records(&self) -> &[abi::Birth] { &self.records }

    /// Keep `image` at `n`, that of `object`, whose words past [`abi::Birth::HEAD`] lie at the offset `at` of
    /// its slot. There are at least `room` records after that. Whether it was kept.
    pub(super) fn keep(&mut self, n: usize, room: usize, most: u32, object: &Value, image: Image, at: usize) -> bool {
        let Some(handle) = object.handle() else { return false };
        // SAFETY: the value counts an owner of the object, and this handle counts none.
        let source = Gc::slot_source(&ManuallyDrop::new(unsafe { Gc::from_raw(handle) }));
        if source.free == 0 || source.link != abi::VIEW_OFFSET as i32 { return false; }
        let more = room.max(n + 1).saturating_sub(self.records.len());
        if self.records.try_reserve(more).is_err() || self.images.try_reserve(more).is_err() || self.holds.try_reserve(more).is_err() { return false; }
        for _ in 0..more {
            self.records.push(abi::Birth::default());
            self.images.push(Image::new());
            self.holds.push(Holds::default());
        }
        let shape = object.read_table(|t| t.fixed.as_ref().filter(|f| !f.slots.is_empty()).map_or(0, |f| f.shape.address())).unwrap_or(0);
        let (marks, mark_bits, line) = marks(&source);
        let (chunk, used_at) = source.used.unwrap_or((0, 0));
        self.records[n] = abi::Birth {
            image: image.as_ptr() as usize as u64, at: at as u32, rest: image.len() as u32 - abi::Birth::MOVED - abi::Birth::HEAD, line,
            free: source.free as u64, left: source.left as u64, due: source.due as u64, most: u64::from(most),
            marks: marks as u64, mark_bits: mark_bits as u64, chunk: chunk as u64, used_at: used_at as u64, shape,
            ..abi::Birth::default()
        };
        self.images[n] = image;
        true
    }

    /// Objects like the one with the number `n` wait where `shape` says (see [`abi::Birth::shape`]).
    fn waits_at(&mut self, n: usize, shape: u64) { self.records[n].shape = shape; }

    /// Whether the next object with the number `n`, whose prototype is `proto` when it has one, is to be kept. Where two
    /// prototypes take turns, most of them are not.
    fn wants(&mut self, n: usize, proto: Option<&Value>) -> bool {
        if !self.has(n) { return true; }
        let Some(proto) = proto else { return false };
        let held = &mut self.holds[n];
        if held.proto.same(proto) { return false; }
        held.wanted += 1;
        held.wanted % 16 == 0
    }

    /// Objects that inherit from `proto` get more room from now on.
    pub(super) fn forget(&mut self, proto: &Value) {
        let Some(proto) = proto.handle() else { return };
        for record in self.records.iter_mut().filter(|r| r.proto == proto as usize as u64) { record.image = 0; }
    }

    /// The image kept at `n` is of objects with the prototype `proto`. Gives the one of those before.
    fn inherits(&mut self, n: usize, proto: &Value) -> Value {
        self.records[n].proto = proto_key(proto);
        core::mem::replace(&mut self.holds[n], Holds { proto: proto.clone(), wanted: 0 }).proto
    }
}

/// Where things lie in tables and functions, from their views.
const LAYOUT: abi::Burial = {
    use core::mem::{offset_of, size_of};
    assert!(offset_of!(Table, direct) == 0 && offset_of!(Function, captures) == 0);
    abi::Burial {
        chunk: 0, free: 0, left: 0, used: 0, pushed: 0, most: 0,
        elements: (offset_of!(Table, items) + Items::<Value>::CAPACITY) as u32,
        rest: offset_of!(Table, rest) as u32,
        extras: offset_of!(Function, extras) as u32, properties: offset_of!(Function, fields) as u32,
        captures: size_of::<Function>() as u32,
    }
};

#[cfg(all(target_pointer_width = "64", not(feature = "hosted"), not(feature = "aot-observe")))]
static BURIAL: abi::Burial = {
    let slot = crate::heap::SlotReturn::of::<Payload>();
    abi::Burial {
        chunk: slot.chunk as u64, free: slot.free as u32, left: slot.left as u32, used: slot.used as u32,
        pushed: slot.pushed as u32, most: slot.most as u32, ..LAYOUT
    }
};

/// The address of the [`abi::Burial`] for compiled code, zero where the heap keeps more about its objects than that.
pub(in crate::managed::dynamic) fn burial() -> u64 {
    if !cfg!(feature = "aot-lib-objects") { return 0; }
    #[cfg(all(target_pointer_width = "64", not(feature = "hosted"), not(feature = "aot-observe")))]
    return core::ptr::from_ref(&BURIAL) as usize as u64;
    #[cfg(not(all(target_pointer_width = "64", not(feature = "hosted"), not(feature = "aot-observe"))))]
    { let _ = LAYOUT; 0 }
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    use core::mem::{offset_of, size_of};
    /// What a variant of [`Prop`] with a value is, as its `repr` says.
    #[allow(dead_code)]
    #[repr(C)]
    struct Plain(u32, Value);
    type Held = crate::table::Entry<Value, Prop>;
    assert!(size_of::<Held>() == abi::ENTRY_BYTES as usize && offset_of!(Held, hash) == 0 && offset_of!(Held, key) == abi::ENTRY_KEY as usize);
    assert!(offset_of!(Held, val) == abi::ENTRY_KIND as usize && offset_of!(Plain, 0) == 0);
    assert!(offset_of!(Held, val) + offset_of!(Plain, 1) == abi::ENTRY_VALUE as usize);
    assert!(OrderedMap::<Value, Prop>::STATE_BITS == !(abi::ENTRY_GONE - 1));
    assert!(OrderedMap::<Value, Prop>::PLACES_OFFSET == 0 && size_of::<Places>() == size_of::<abi::Index>());
    assert!(offset_of!(Places, groups) == offset_of!(abi::Index, groups) && offset_of!(Places, mask) == offset_of!(abi::Index, mask));
    assert!(offset_of!(Places, entries) == offset_of!(abi::Index, entries));
    assert!(Places::GROUP_BYTES == abi::GROUP_BYTES as usize && Places::CONTROL == abi::GROUP_MARKS as usize);
};

/// See [`abi::CallStack::prototype`].
pub(in crate::managed::dynamic) const PROTOTYPE: u64 = core::mem::offset_of!(Table, proto) as u64;
/// See [`abi::CallStack::kind`].
pub(in crate::managed::dynamic) const KIND: u64 = (core::mem::offset_of!(Table, kind) as u64).wrapping_sub(PROTOTYPE);

/// Where compiled code finds the entries of a map or set.
pub(in crate::managed::dynamic) fn walk() -> abi::Walk {
    if cfg!(not(target_pointer_width = "64")) { return abi::Walk::default(); }
    let [numbers, gaps, first, count] = OrderedMap::<Value, Prop>::walk_offsets().map(|at| at as u32);
    let (cursor, place) = OrderedMap::<Value, Prop>::HINT_OFFSETS;
    abi::Walk {
        elements: LAYOUT.elements, table: offset_of!(Table, map) as u32, first, count, gaps, numbers,
        base: OrderedMap::<Value, Prop>::CURSOR_OFFSETS.0 as u32, cursor: cursor as u32, place: place as u32,
        live: OrderedMap::<Value, Prop>::LIVE_OFFSET as u32,
    }
}

impl Context {
    /// Let compiled code make the next records with the names that have the number `n`, like `made`, which got them
    /// with `count` values and the prototype `proto` just now and which nothing else knows of.
    pub(super) fn t_keep_literal(&self, n: usize, made: &Value, count: usize, proto: Option<&Value>) {
        if cfg!(not(target_pointer_width = "64")) || cfg!(feature = "aot-observe") || n >= abi::LITERALS as usize { return; }
        let mut images = self.state().literals.borrow_mut();
        if !images.wants(n, proto) || made.read_table(|t| t.proto.same(proto.unwrap_or(&Value::NIL))) != Some(true) { return; }
        let listed = matches!(made.table_kind(), Some(abi::LIST | abi::TUPLE));
        let Some(image) = (if listed { t_list_image(made, count) } else { t_image(made, count) }) else { return };
        if !images.keep(n, 0, self.limits.0, made, image, 0) { return; }
        if listed { images.waits_at(n, self.t_lists_like(made)); }
        let old = proto.map(|proto| images.inherits(n, proto));
        self.state().activations.set_literals(images.records());
        drop(images);
        // The last owner of an object can run code.
        drop(old);
    }
}

#[cfg(all(test, target_pointer_width = "64", not(feature = "aot-observe")))]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn rules() -> Rules { Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD) }

    /// What the service makes of the names `keys`, all with the value `value`.
    fn make(ctx: &Context, keys: &[u32], value: &Value) -> Value {
        let mut cells: Vec<Value> = keys.iter().flat_map(|&k| [ctx.constant(k).clone(), value.clone()]).collect();
        // SAFETY: the words outlive the use of the registers.
        let r = unsafe { Regs::new(cells.as_mut_ptr().cast()) };
        ctx.t_new_shaped(abi::OBJECT, keys.len(), &r, 0).unwrap().unwrap()
    }

    /// The word at `offset` from the view of the object `v`.
    fn behind(v: &Value, offset: u32) -> u64 {
        let view = v.payload().unwrap().borrow().view;
        // SAFETY: a word of the table or the function of a live object.
        unsafe { ((view as usize + offset as usize) as *const u64).read() }
    }

    #[test]
    fn what_makes_an_object_more_than_a_record_shows_where_compiled_code_looks() {
        with_names(rules(), &["x", "y"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let more = |v: &Value| [LAYOUT.elements, LAYOUT.rest].map(|at| behind(v, at) != 0);
            assert_eq!(more(&on), [false; 2]);
            ctx.t_set_prototype(&on, proto.clone()).unwrap();
            let at = core::mem::offset_of!(Table, proto) as u32;
            assert_eq!((behind(&on, at) as u32, behind(&on, at + abi::BITS_OFFSET)), (abi::REF, proto.word().bits));
            on.with_table(|t| t.weak = WEAK_KEYS).unwrap();
            assert_eq!(more(&on), [false, true]);
            let named = ctx.new_list(abi::LIST, vec![Value::int(1)]).unwrap();
            ctx.t_define(&named, ctx.constant(0), Value::int(2), false).unwrap();
            assert!(more(&named)[0]);
            let other = make(ctx, &[0], &Value::int(1));
            ctx.t_hide(&other, ctx.constant(0), true).unwrap();
            assert!(more(&other)[1]);

            let f = ctx.new_function(0, 1, ExtrasBox::default()).unwrap();
            assert_eq!(behind(&f, LAYOUT.extras), 0);
            assert_eq!(f.with_function(|g| g.captures.data), Some(f.payload().unwrap().borrow().view + u64::from(LAYOUT.captures)));
            f.change_function(|g| { g.fields = proto.clone(); g.defaults.push(Value::int(1)); }).unwrap();
            assert_ne!(behind(&f, LAYOUT.extras), 0);
            assert_eq!(behind(&f, LAYOUT.properties + abi::BITS_OFFSET), proto.word().bits);
        });
    }

    #[test]
    fn the_entries_of_a_map_lie_where_compiled_code_looks() {
        with_names(Rules::default(), &[], |ctx| {
            let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
            let walk = walk();
            assert_eq!([walk.elements, walk.table].map(|at| behind(&map, at)), [0; 2]);
            for n in 0..3 { ctx.raw_set(&map, Value::num(f64::from(n) + 0.5), Value::num(f64::from(n) + 7.0)).unwrap(); }
            assert_eq!(behind(&map, walk.elements), 0);
            assert_eq!(map.read_table(|t| t.direct.shape), Some(abi::library_shape(abi::MAP, false, false)));
            let own = behind(&map, walk.table) as usize;
            // SAFETY: words of the map, which is not changed before the next call.
            let word = |at: usize| unsafe { (at as *const u64).read() };
            let entry = |n: usize| word(own + walk.first as usize) as usize + n * abi::ENTRY_BYTES as usize;
            assert_eq!([walk.count, walk.base, walk.gaps].map(|at| word(own + at as usize)), [3, 0, 0]);
            for n in 0..3 {
                assert!(word(entry(n)) < abi::ENTRY_GONE && word(entry(n) + abi::ENTRY_KIND as usize) as u32 == 0);
                assert_eq!(word(entry(n) + abi::ENTRY_KEY as usize + abi::BITS_OFFSET as usize), (n as f64 + 0.5).to_bits());
                assert_eq!(word(entry(n) + abi::ENTRY_VALUE as usize + abi::BITS_OFFSET as usize), (n as f64 + 7.0).to_bits());
            }
            ctx.remove(&map, &Value::num(1.5)).unwrap();
            assert!(word(entry(1)) >= abi::ENTRY_GONE && word(entry(2)) < abi::ENTRY_GONE);
            for n in 3..40 { ctx.raw_set(&map, Value::num(f64::from(n) + 0.5), Value::num(f64::from(n) + 7.0)).unwrap(); }
            assert!(word(own + walk.gaps as usize) == word(own + walk.count as usize));
            // SAFETY: as above.
            let number = |n: usize| unsafe { (word(own + walk.numbers as usize) as *const u32).add(n).read() };
            assert_eq!([number(0), number(1), number(38)], [0, 2, 39]);
            let mut cursor = 0;
            map.read_table(|t| for _ in 0..2 { t.entry_at(&mut cursor).unwrap(); }).unwrap();
            assert_eq!([walk.cursor, walk.place].map(|at| word(own + at as usize)), [cursor, 2]);
            let get = Value::NIL;
            ctx.t_accessors(&map, &Value::num(2.5), Some(get), None).unwrap();
            let own = behind(&map, walk.table) as usize;
            let last = word(own + walk.first as usize) as usize + abi::ENTRY_BYTES as usize;
            assert_ne!(word(last + abi::ENTRY_KIND as usize) as u32, 0);
        });
    }

    #[test]
    fn a_record_is_kept_by_the_number_of_its_names() {
        with_names(rules(), &["x", "y"], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            let image = |n: usize| ctx.state().literals.borrow().records().get(n).map(|r| r.image);
            ctx.t_keep_literal(3, &make(ctx, &[0, 1], &item), 2, None);
            // The image owns nothing of what the record held.
            assert_eq!(owners(), before);
            assert_eq!((image(0), image(4)), (Some(0), None));
            let kept = image(3).unwrap();
            assert_ne!(kept, 0);
            ctx.t_keep_literal(3, &make(ctx, &[0, 1], &Value::int(1)), 2, None);
            assert_eq!(image(3), Some(kept));
            // The empty record is one, too.
            ctx.t_keep_literal(0, &make(ctx, &[], &item), 0, None);
            assert_ne!(image(0), Some(0));
        });
    }

    #[test]
    fn short_lists_are_kept_by_their_kind_and_length() {
        with_names(rules(), &["x"], |ctx| {
            let has = |n| ctx.state().literals.borrow().has(n);
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            for (n, kind) in [abi::LIST, abi::TUPLE].into_iter().enumerate() {
                let make = |count: usize| ctx.new_list_of(kind, (0..count).map(|_| item.clone())).unwrap();
                let one = make(2);
                assert_eq!(t_list_image(&one, 2).unwrap().len() as u32, abi::Birth::MOVED + abi::Birth::HEAD);
                ctx.t_keep_literal(n, &one, 3, None);
                assert!(!has(n));
                ctx.t_keep_literal(n, &one, 2, None);
                assert!(has(n));
            }
            assert_eq!(owners(), before);
            let refused = |list: Value, count| { ctx.t_keep_literal(9, &list, count, None); assert!(!has(9)); };
            refused(ctx.new_list_of(abi::LIST, (0..17).map(|n: i32| Value::int(n.into()))).unwrap(), 17);
            refused(ctx.new_list(abi::LIST, alloc::vec![Value::int(1)]).unwrap(), 1);
            let named = ctx.new_list_of(abi::LIST, [Value::int(1)].into_iter()).unwrap();
            ctx.t_define(&named, ctx.constant(0), Value::int(1), false).unwrap();
            refused(named, 1);
            let frozen = ctx.new_list_of(abi::LIST, [Value::int(1)].into_iter()).unwrap();
            frozen.with_table(Table::freeze).unwrap();
            refused(frozen, 1);
        });
    }

    #[test]
    fn an_image_of_an_instance_is_for_one_prototype_at_a_time() {
        with_names(rules(), &["x"], |ctx| {
            let of = |proto: &Value| {
                let made = ctx.t_object_of(None, proto, 0, 1).unwrap();
                ctx.raw_set(&made, ctx.constant(0).clone(), Value::int(1)).unwrap();
                made
            };
            let protos: [Value; 2] = core::array::from_fn(|_| ctx.new_table(Table::new(abi::OBJECT)).unwrap());
            let kept = || ctx.state().literals.borrow().records().first().map_or(0, |r| r.proto);
            let address = |v: &Value| v.handle().unwrap() as usize as u64;
            let owners = |v: &Value| v.payload().unwrap().strong();
            let before = owners(&protos[0]);
            ctx.t_keep_literal(0, &of(&protos[1]), 1, Some(&protos[0]));
            assert_eq!(kept(), 0);
            ctx.t_keep_literal(0, &of(&protos[0]), 1, Some(&protos[0]));
            assert_eq!((kept(), owners(&protos[0])), (address(&protos[0]), before + 1));
            for turn in 1..=16 {
                assert_eq!(kept(), address(&protos[0]), "{turn}");
                ctx.t_keep_literal(0, &of(&protos[1]), 1, Some(&protos[1]));
            }
            assert_eq!((kept(), owners(&protos[0])), (address(&protos[1]), before));
        });
    }

    #[test]
    fn what_is_no_new_record_with_all_its_names_is_not_kept() {
        with_names(rules(), &["x", "y"], |ctx| {
            let has = |n| ctx.state().literals.borrow().has(n);
            let item = Value::int(1);
            // A name was given twice.
            ctx.t_keep_literal(0, &make(ctx, &[0], &item), 2, None);
            let shared = make(ctx, &[0], &item);
            let _second = shared.clone();
            ctx.t_keep_literal(0, &shared, 1, None);
            let inherits = make(ctx, &[0], &item);
            ctx.t_set_prototype(&inherits, ctx.new_table(Table::new(abi::OBJECT)).unwrap()).unwrap();
            ctx.t_keep_literal(0, &inherits, 1, None);
            let closed = make(ctx, &[0], &item);
            closed.with_table(Table::freeze).unwrap();
            ctx.t_keep_literal(0, &closed, 1, None);
            ctx.t_keep_literal(0, &ctx.new_list(abi::LIST, vec![]).unwrap(), 0, None);
            assert!(!has(0));
            ctx.t_keep_literal(abi::LITERALS as usize, &make(ctx, &[0], &item), 1, None);
            assert!(!has(abi::LITERALS as usize));
        });
    }
}
