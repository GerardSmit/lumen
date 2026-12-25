//! Where the table of an object lies: in the slot of the object itself, behind room for its first fields.
//!
//! | from the object's address | |
//! |---|---|
//! | 0 | the counts, the view and the rest of the payload |
//! | [`FIELDS_AT`] | room for fields, by the class of the slot |
//! | behind them | the [`Table`], with the [`abi::Direct`] that the view points at |
//!
//! Reading a field of an object touches the first two alone. Fields that outgrow the room move to a vector and
//! the room stays empty. The table stays where it is until the object dies, whatever becomes of its fields.
use super::*;
use crate::heap::{CHUNK_BYTES, PROFILE, Profile};
use core::mem::size_of;

/// How many fields the slots made for tables have room for, at least.
const ROOMS: [usize; 4] = [2, 4, 8, 16];
/// The slots of a class start at multiples of this, so the start of an object shares no cache line.
const ALIGN: usize = match PROFILE { Profile::Standard => 64, _ => 16 };
pub(super) const FIELDS_AT: usize = abi::RECORD_FIELDS as usize;
/// The classes of slots for payloads of other kinds come first.
const PLAIN: usize = inline::slots::<Payload>().len();

const _: () = {
    assert!(core::mem::offset_of!(Table, direct) == 0);
    assert!(size_of::<GcBox<Payload>>() <= FIELDS_AT);
    assert!(FIELDS_AT.is_multiple_of(core::mem::align_of::<Value>()) && FIELDS_AT.is_multiple_of(core::mem::align_of::<Table>()));
    assert!(size_of::<Value>().is_multiple_of(core::mem::align_of::<Table>()));
};

const fn slot_bytes(class: usize) -> usize {
    (FIELDS_AT + ROOMS[class] * size_of::<Value>() + size_of::<Table>()).next_multiple_of(ALIGN)
}

/// All the room that rounding leaves for fields in a slot of `class`.
const fn room_of(class: usize) -> usize { (slot_bytes(class) - FIELDS_AT - size_of::<Table>()) / size_of::<Value>() }

/// The bytes of the slots of every class.
pub(in crate::managed) const TABLE_SLOTS: [usize; PLAIN + ROOMS.len()] = {
    let plain = inline::slots::<Payload>();
    let mut all = [0; PLAIN + ROOMS.len()];
    let mut k = 0;
    while k < all.len() {
        all[k] = if k < PLAIN { plain[k] } else { slot_bytes(k - PLAIN) };
        k += 1;
    }
    all
};

/// The class of the smallest of the slots made for tables that has `bytes`, or of the largest one.
pub(super) const fn class_for(bytes: usize) -> usize {
    let mut class = 0;
    while class + 1 < ROOMS.len() && slot_bytes(class) < bytes { class += 1; }
    PLAIN + class
}

/// The bytes of slots for a host that gave `budget` for as many objects as it allows. It counts an object at
/// the size of a plain slot and leaves tables out, which now lie in the slots. Each class may take a chunk of its own.
pub(in crate::managed) fn slab_budget(budget: usize) -> usize {
    const TIMES: usize = TABLE_SLOTS[TABLE_SLOTS.len() - 1].div_ceil(TABLE_SLOTS[0]);
    budget.saturating_mul(TIMES).saturating_add(ROOMS.len() * CHUNK_BYTES)
}

/// What lies in the slot of the object that has this, behind its payload.
pub(in crate::managed) struct InSlot<T>(NonNull<T>);

pub(in crate::managed) type TableBox = InSlot<Table>;

impl<T> InSlot<T> {
    /// # Safety
    /// The slot of the object that gets this has a `T` there, which nothing else drops.
    pub(super) unsafe fn new(place: NonNull<T>) -> Self { Self(place) }

    /// Drop it.
    ///
    /// # Safety
    /// Nothing uses it or drops this after that.
    #[inline]
    pub(in crate::managed) unsafe fn finish(&mut self) { self.0.as_ptr().drop_in_place() }
}

impl<T> core::ops::Deref for InSlot<T> {
    type Target = T;
    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the object owns it in its slot.
        unsafe { self.0.as_ref() }
    }
}

impl<T> core::ops::DerefMut for InSlot<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: as above, borrowed uniquely.
        unsafe { self.0.as_mut() }
    }
}

impl<T> Drop for InSlot<T> {
    fn drop(&mut self) {
        // SAFETY: dropped once, here. The slot goes later than what is in it.
        unsafe { self.finish() }
    }
}

/// An object whose table nobody but its maker sees yet.
pub(in crate::managed) struct NewTable {
    root: Gc<Payload>,
    table: NonNull<Table>,
    room: usize,
}

impl core::ops::Deref for NewTable {
    type Target = Table;
    fn deref(&self) -> &Table {
        // SAFETY: `root` keeps the table, and no other handle to it is given out.
        unsafe { self.table.as_ref() }
    }
}

impl core::ops::DerefMut for NewTable {
    fn deref_mut(&mut self) -> &mut Table {
        // SAFETY: as above.
        unsafe { self.table.as_mut() }
    }
}

/// The room for fields in the slot of `object`.
///
/// # Safety
/// `object` is the slot of an object with a table.
unsafe fn fields_of(object: *const GcBox<Payload>) -> NonNull<Value> {
    NonNull::new_unchecked(object.cast_mut().cast::<u8>().add(FIELDS_AT).cast::<Value>())
}

impl Context {
    /// An object for `table` with room for `room` fields, or for few if no slot has that much.
    fn place_table(&self, table: Table, room: usize) -> Res<NewTable> {
        if self.heap.live_objects() >= i64::from(self.limits.0) { let _ = self.poll(); }
        let class = (0..ROOMS.len()).position(|class| room_of(class) >= room).unwrap_or(0);
        let slot = self.claim(PLAIN + class)?;
        // SAFETY: a new slot of that class, large enough for all of this. It is a complete object before
        // anything can see it.
        unsafe {
            let place = NonNull::new_unchecked(fields_of(slot).as_ptr().add(room_of(class)).cast::<Table>());
            place.as_ptr().write(table);
            slot.write(GcBox::new(Payload {
                view: no_view(), shape: 0, scratch: GcScratch::new(), length: 0, kind: Kind::Dynamic(Object::Table(InSlot(place))),
            }));
            Ok(NewTable { root: Gc::from_raw(slot), table: place, room: room_of(class) })
        }
    }

    /// Describe the table to compiled code by `expose` and give the object out.
    fn publish_table(&self, mut new: NewTable, expose: impl FnOnce(&mut Table) -> u64) -> Value {
        if new.kind == abi::MAP {
            let rules = self.rules();
            new.counted = counts_array(new.kind, rules);
            new.appends = new.counted && !rules.has(Rules::PROTOTYPE_FIELD);
        }
        let view = expose(&mut new);
        let shape = new.record_shape();
        {
            let mut payload = new.root.borrow_mut();
            (payload.view, payload.shape) = (view, shape);
        }
        Value::object(new.root)
    }

    pub(in crate::managed) fn new_table(&self, table: Table) -> Res<Value> {
        let room = if table.kind == abi::OBJECT && table.fixed.is_none() { FIRST_ROOM } else { 0 };
        let new = self.place_table(table, room)?;
        Ok(self.publish_table(new, Table::expose))
    }

    /// A table of `kind` without fields yet that has the shape `shape` and room for `room` fields.
    pub(in crate::managed::dynamic) fn fielded_table(&self, kind: u32, shape: &Rc<Shape>, room: usize) -> Res<NewTable> {
        let mut new = self.place_table(Table::new(kind), room)?;
        let slots = if room <= new.room {
            // SAFETY: the slot is there as long as the table, which alone uses this part.
            unsafe { Items::in_place(fields_of(Gc::as_ptr(&new.root)), new.room) }
        } else {
            let mut slots = Items::new();
            if slots.try_reserve_exact(room).is_err() { return self.exhausted(); }
            slots
        };
        new.fixed = Some(Fixed { shape: Held::of(shape), slots });
        Ok(new)
    }

    /// The object of a table that [`Context::fielded_table`] made and only got fields, a prototype and flags since.
    pub(in crate::managed::dynamic) fn new_fielded(&self, new: NewTable) -> Res<Value> { Ok(self.publish_table(new, Table::expose_new)) }
}

impl Value {
    /// The fixed part, still without fields, of a table that has none and starts growing its fields from
    /// `root`. They go in the slot of the object.
    pub(in crate::managed::dynamic) fn first_fields(&self, root: &Rc<Shape>) -> Option<Fixed> {
        let object = self.handle()?;
        let table = self.read_table(|t| t.fixed.is_none().then(|| core::ptr::from_ref(t) as usize)).flatten()?;
        let room = (table - object as usize - FIELDS_AT) / size_of::<Value>();
        // SAFETY: only the fixed part of the table uses that room, and it has none.
        let slots = unsafe { Items::in_place(fields_of(object), room) };
        Some(Fixed { shape: Held::of(root), slots })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn place(v: &Value) -> usize { v.handle().unwrap() as usize }

    /// Where the slots of `v` are, from its address, and how many fit.
    fn slots(v: &Value) -> (usize, usize) {
        v.read_table(|t| t.fixed.as_ref().map(|f| ((f.slots.as_ptr() as usize).wrapping_sub(place(v)), f.slots.capacity()))).flatten().unwrap()
    }

    #[test]
    fn slots_hold_what_is_said_to_lie_in_them() {
        for class in 0..ROOMS.len() {
            assert!(room_of(class) >= ROOMS[class]);
            assert!(FIELDS_AT + room_of(class) * size_of::<Value>() + size_of::<Table>() <= slot_bytes(class));
            assert!(slot_bytes(class).is_multiple_of(ALIGN));
            assert_eq!(TABLE_SLOTS[PLAIN + class], slot_bytes(class));
        }
        assert!(ROOMS.is_sorted() && TABLE_SLOTS.len() <= crate::heap::MAX_CLASSES);
        assert!(slab_budget(CHUNK_BYTES) >= CHUNK_BYTES * (1 + ROOMS.len()));
        assert_eq!(slab_budget(usize::MAX), usize::MAX);
    }

    #[test]
    fn fields_lie_in_the_object_until_they_outgrow_it() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "b", "c", "d", "e", "f", "g"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || child.payload().unwrap().strong();
            let before = owners();
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let table = on.read_table(|t| core::ptr::from_ref(t) as usize).unwrap();
            for n in 0..7 {
                ctx.raw_set(&on, ctx.constant(n).clone(), child.clone()).unwrap();
                let (at, fits) = slots(&on);
                assert_eq!(at == FIELDS_AT, n as usize + 1 <= room_of(1), "{n}");
                assert!(fits > n as usize);
                assert_eq!(owners(), before + n + 1);
            }
            // Whatever becomes of the fields, the table stays.
            ctx.t_define(&on, ctx.constant(0), Value::int(1), false).unwrap();
            assert!(on.read_table(|t| t.fixed.is_none()).unwrap());
            assert_eq!(on.read_table(|t| core::ptr::from_ref(t) as usize), Some(table));
            for n in 1..7 { assert!(ctx.get(&on, ctx.constant(n)).unwrap().same(&child)); }
            assert_eq!(owners(), before + 6);
            drop(on);
            assert_eq!(owners(), before);
        });
    }

    #[test]
    fn the_shape_in_the_object_is_that_of_the_view_while_the_fields_are_there() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "b", "c", "d", "e", "f", "g"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let shapes = || (on.payload().unwrap().borrow().shape, on.read_table(|t| t.direct.shape).unwrap());
            assert_eq!(shapes(), (0, 0));
            for n in 0..7 {
                ctx.raw_set(&on, ctx.constant(n).clone(), Value::int(1)).unwrap();
                let (own, view) = shapes();
                assert_ne!(view, 0);
                assert_eq!(own, if slots(&on).0 == FIELDS_AT { view } else { 0 });
            }
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let shapes = || (on.payload().unwrap().borrow().shape, on.read_table(|t| t.direct.shape).unwrap());
            for n in 0..2 { ctx.raw_set(&on, ctx.constant(n).clone(), Value::int(1)).unwrap(); }
            let both = shapes();
            assert!(both.0 != 0 && both.0 == both.1);
            // Frozen fields read the same.
            on.with_table(Table::freeze).unwrap();
            assert_eq!(shapes(), both);
            on.with_table(|t| t.flags = BOXED).unwrap();
            assert_eq!(shapes(), (0, 0));
            on.with_table(|t| t.flags = 0).unwrap();
            assert_eq!(shapes(), both);
            ctx.remove(&on, ctx.constant(1)).unwrap();
            assert!(shapes().0 == shapes().1 && shapes() != both);
            // A hidden field needs the dictionary.
            ctx.t_hide(&on, ctx.constant(0), true).unwrap();
            assert_eq!(shapes(), (0, 0));
            for kind in [abi::LIST, abi::MAP, abi::CLASS] {
                assert_eq!(ctx.new_table(Table::new(kind)).unwrap().payload().unwrap().borrow().shape, 0);
            }
        });
    }

    #[test]
    fn room_that_was_given_up_is_used_again() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for _ in 0..3 {
                ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(4)).unwrap();
                assert_eq!(slots(&on).0, FIELDS_AT);
                assert_eq!(ctx.remove(&on, ctx.constant(0)).unwrap().unwrap().as_index(), Some(4));
                assert!(on.read_table(|t| t.fixed.is_none()).unwrap());
            }
        });
    }

    #[test]
    fn a_table_of_every_class_goes_with_what_it_holds() {
        with_names(Rules::FIELDS_ARE_KEYS, &[], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || child.payload().unwrap().strong();
            let before = owners();
            let root = ctx.t_root(abi::OBJECT).unwrap().clone();
            for room in [0, 2, 3, 8, 9, 16, 17, 40] {
                let mut new = ctx.fielded_table(abi::OBJECT, &root, room).unwrap();
                let behind = Gc::as_ptr(&new.root) as usize + FIELDS_AT;
                let f = new.fixed.as_ref().unwrap();
                assert!(f.slots.capacity() >= room);
                assert_eq!(f.slots.as_ptr() as usize == behind, room <= room_of(ROOMS.len() - 1), "{room}");
                new.fill((0..room).map(|_| child.clone()));
                new.proto = child.clone();
                assert_eq!(owners() as usize, before as usize + room + 1);
                // Given out or not.
                if room % 2 == 0 { drop(new) } else { drop(ctx.new_fielded(new).unwrap()) }
                assert_eq!(owners(), before);
            }
        });
    }

    #[test]
    fn collecting_a_cycle_lets_go_of_fields_in_the_slots() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["next", "held"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let before = child.payload().unwrap().strong();
            let live = ctx.heap.live_objects();
            let (a, b) = (ctx.new_table(Table::new(abi::OBJECT)).unwrap(), ctx.new_table(Table::new(abi::OBJECT)).unwrap());
            for (on, next) in [(&a, &b), (&b, &a)] {
                ctx.raw_set(on, ctx.constant(0).clone(), next.clone()).unwrap();
                ctx.raw_set(on, ctx.constant(1).clone(), child.clone()).unwrap();
            }
            drop((a, b));
            assert_eq!(ctx.heap.live_objects(), live + 2);
            assert_eq!(ctx.poll(), crate::aot_abi::OK);
            assert_eq!(ctx.heap.live_objects(), live);
            assert_eq!(child.payload().unwrap().strong(), before);
        });
    }
}
