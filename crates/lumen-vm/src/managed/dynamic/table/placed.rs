//! Where the table of an object lies: in the slot of the object itself, unless it had none at first (see
//! [`bare`](super::bare)).
//!
//! | from the object's address | an object with fields | everything else |
//! |---|---|---|
//! | 0 | the counts, the view and the rest of the payload | the same |
//! | [`FIELDS_AT`] | room for fields, by the class of the slot | the [`Table`] |
//! | behind them | the [`Table`], with the [`abi::Direct`] that the view points at | room for elements |
//!
//! Reading a field of an object touches the first two alone. Lists that are made with fields have these behind the room
//! for elements. What outgrows the room moves to a vector and the room stays empty. The table stays where it is until the
//! object dies. Lists and tuples that are no more than their elements have none (see [`plain`](super::plain)).
use super::*;
use crate::heap::{CHUNK_BYTES, PROFILE, Profile};
use core::mem::size_of;

/// How many fields the slots made for tables have room for, at least.
const ROOMS: [usize; 4] = [2, 4, 8, 16];
/// The slots of a class start at multiples of this, so the start of an object shares no cache line.
const ALIGN: usize = match PROFILE { Profile::Standard => 64, _ => 16 };
pub(super) const FIELDS_AT: usize = abi::RECORD_FIELDS as usize;
/// The classes of slots for payloads of other kinds come first.
pub(super) const PLAIN: usize = inline::slots::<Payload>().len();

const _: () = {
    assert!(core::mem::offset_of!(Table, direct) == 0);
    assert!(size_of::<GcBox<Payload>>() <= FIELDS_AT);
    assert!(FIELDS_AT.is_multiple_of(core::mem::align_of::<Value>()) && FIELDS_AT.is_multiple_of(core::mem::align_of::<Table>()));
    assert!(size_of::<Value>().is_multiple_of(core::mem::align_of::<Table>()));
    assert!(ROOMS[ROOMS.len() - 1] == abi::SHORT_LIST as usize);
};

const fn slot_bytes(class: usize) -> usize {
    (FIELDS_AT + ROOMS[class] * size_of::<Value>() + size_of::<Table>()).next_multiple_of(ALIGN)
}

/// All the room that rounding leaves for fields in a slot of `class`.
const fn room_of(class: usize) -> usize { (slot_bytes(class) - FIELDS_AT - size_of::<Table>()) / size_of::<Value>() }

/// The class with the least room that is enough, or the first one where none has.
fn class_with(room: usize) -> usize { (0..ROOMS.len()).position(|class| room_of(class) >= room).unwrap_or(0) }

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

/// The table of an object: in its slot, or apart when the slot has no place for one.
#[repr(C)]
pub(in crate::managed) struct TableBox {
    /// Without room, as compiled code has to see it. The count is one more than for how many fields the slot has room
    /// when the table is apart, and zero else.
    seen: Seen,
    place: NonNull<Table>,
}

impl TableBox {
    /// # Safety
    /// As for [`InSlot::new`].
    unsafe fn new(place: NonNull<Table>) -> Self {
        Self { seen: Seen::default(), place }
    }

    /// The table of an object whose slot has room for `room` fields alone.
    pub(super) fn apart(table: alloc::boxed::Box<Table>, room: u32) -> Self {
        // This owns it from here on.
        Self { seen: Seen { count: room + 1, ..Seen::default() }, place: NonNull::from(alloc::boxed::Box::leak(table)) }
    }

    fn is_apart(&self) -> bool { self.seen.count != 0 }

    /// Have the payload say what the table says after a change. Gives [`Payload::shape`].
    #[inline]
    pub(in crate::managed::dynamic) fn publish(&mut self) -> u64 {
        self.seen.proto = self.direct.proto;
        self.record_shape()
    }

    /// For how many fields the slot of `object`, which has this table, has room. None where the table comes first.
    fn room(&self, object: Handle) -> usize {
        if self.is_apart() { return self.seen.count as usize - 1; }
        (self.place.as_ptr() as usize - object as usize - FIELDS_AT) / size_of::<Value>()
    }

    /// Drop the table.
    ///
    /// # Safety
    /// As for [`InSlot::finish`].
    #[inline]
    pub(in crate::managed) unsafe fn finish(&mut self) {
        if self.is_apart() { return drop(alloc::boxed::Box::from_raw(self.place.as_ptr())); }
        self.place.as_ptr().drop_in_place();
    }
}

impl Drop for TableBox {
    fn drop(&mut self) {
        // SAFETY: dropped once, here. The slot goes later than what is in it.
        unsafe { self.finish() }
    }
}

impl core::ops::Deref for TableBox {
    type Target = Table;
    #[inline]
    fn deref(&self) -> &Table {
        // SAFETY: the object owns it.
        unsafe { self.place.as_ref() }
    }
}

impl core::ops::DerefMut for TableBox {
    #[inline]
    fn deref_mut(&mut self) -> &mut Table {
        // SAFETY: as above, borrowed uniquely.
        unsafe { self.place.as_mut() }
    }
}

/// An object whose table, in its slot, nobody but its maker sees yet.
pub(in crate::managed) struct Placed {
    table: NonNull<Table>,
    root: Gc<Payload>,
    /// How many places the slot has before the table and behind it.
    room: usize,
    behind: usize,
}

impl core::ops::Deref for Placed {
    type Target = Table;
    #[inline]
    fn deref(&self) -> &Table {
        // SAFETY: `root` keeps the table, and no other handle to it is given out.
        unsafe { self.table.as_ref() }
    }
}

impl core::ops::DerefMut for Placed {
    #[inline]
    fn deref_mut(&mut self) -> &mut Table {
        // SAFETY: as above.
        unsafe { self.table.as_mut() }
    }
}

impl Placed {
    /// Room for elements or fields, of which there are none yet, behind the table and `before` other places.
    ///
    /// # Safety
    /// There are as many as `before` and `room`, and nothing else uses these.
    unsafe fn places(&self, before: usize, room: usize) -> Items {
        debug_assert!(before + room <= self.behind);
        // The slot is there as long as the table.
        Items::in_place(NonNull::new_unchecked(self.table.as_ptr().add(1).cast::<Value>().add(before)), room)
    }
}

/// An object that only gets fields, a prototype and flags before anybody but its maker sees it.
pub(in crate::managed) enum NewTable {
    Placed(Placed),
    /// It gets a table only if it needs one. What it owns goes before its slot, in which the fields lie.
    Alone(Alone),
}

pub(in crate::managed) struct Alone { fixed: Fixed, proto: Value, flags: u8, room: u32, root: Gc<Payload> }

impl NewTable {
    /// Give the next fields these values. There is room for all of them.
    pub(in crate::managed::dynamic) fn fill(&mut self, values: impl Iterator<Item = Value>) {
        match self {
            Self::Placed(new) => new.fill(values),
            Self::Alone(new) => values.for_each(|v| new.fixed.slots.push(v)),
        }
    }

    pub(in crate::managed::dynamic) fn inherit(&mut self, from: Value) {
        *match self { Self::Placed(new) => &mut new.proto, Self::Alone(new) => &mut new.proto } = from;
    }

    pub(in crate::managed::dynamic) fn mark(&mut self, flags: u8) {
        *match self { Self::Placed(new) => &mut new.flags, Self::Alone(new) => &mut new.flags } = flags;
    }

    #[cfg(test)]
    fn fixed(&self) -> &Fixed { match self { Self::Placed(new) => new.fixed.as_ref().unwrap(), Self::Alone(new) => &new.fixed } }

    #[cfg(test)]
    fn root(&self) -> &Gc<Payload> { match self { Self::Placed(new) => &new.root, Self::Alone(new) => &new.root } }
}

/// The room for fields in the slot of `object`.
///
/// # Safety
/// `object` is the slot of an object with a table.
unsafe fn fields_of(object: *const GcBox<Payload>) -> NonNull<Value> {
    NonNull::new_unchecked(object.cast_mut().cast::<u8>().add(FIELDS_AT).cast::<Value>())
}

impl Context {
    /// An object for `table` with room for `room` fields and elements, or for few if no slot has that much. The first
    /// `fields` of the places are before the table.
    fn place_table(&self, table: Table, room: usize, fields: usize) -> Res<Placed> {
        let class = class_with(room);
        let slot = self.claim(PLAIN + class)?;
        // SAFETY: a new slot of that class, large enough for all of this. It is a complete object before
        // anything can see it.
        unsafe {
            let before = fields.min(room_of(class));
            let place = NonNull::new_unchecked(fields_of(slot).as_ptr().add(before).cast::<Table>());
            place.as_ptr().write(table);
            slot.write(GcBox::new(Payload {
                view: no_view(), shape: 0, scratch: GcScratch::new(), length: 0,
                kind: Kind::Dynamic(Object::Table(TableBox::new(place))),
            }));
            Ok(Placed { root: Gc::from_raw(slot), table: place, room: before, behind: room_of(class) - before })
        }
    }

    /// Describe the table to compiled code by `expose` and give the object out.
    fn publish_table(&self, mut new: Placed, expose: impl FnOnce(&mut Table) -> u64) -> Value {
        if new.kind == abi::MAP {
            let rules = self.rules();
            new.counted = counts_array(new.kind, rules);
            new.appends = new.counted && !rules.has(Rules::PROTOTYPE_FIELD);
        }
        let view = expose(&mut new);
        {
            let payload = &mut *new.root.borrow_mut();
            payload.view = view;
            if let Kind::Dynamic(Object::Table(table)) = &mut payload.kind { payload.shape = table.publish(); }
        }
        Value::object(new.root)
    }

    /// A list, tuple or value type with these elements. They lie in the slot of the object when they are few, and more
    /// can come as long as there is room.
    pub(in crate::managed::dynamic) fn new_list_of(&self, kind: u32, values: impl ExactSizeIterator<Item = Value>) -> Res<Value> {
        let count = values.len();
        self.new_list_with(kind, count, values)
    }

    /// [`Context::new_list_of`] with room for `room` elements.
    pub(in crate::managed::dynamic) fn new_list_with(&self, kind: u32, room: usize, values: impl ExactSizeIterator<Item = Value>) -> Res<Value> {
        self.new_list_by(kind, room, |items| for value in values { items.push(value); })
    }

    /// A list, tuple or value type with the elements that `fill` appends, and room for `room` of them. `fill` makes no
    /// other object and runs nothing of the program.
    pub(in crate::managed::dynamic) fn new_list_by(&self, kind: u32, room: usize, fill: impl FnOnce(&mut Items)) -> Res<Value> {
        let room = if room == 0 { FIRST_ROOM } else { room };
        let slot = bare::class_of(room).filter(|_| room <= abi::SHORT_LIST as usize);
        let Some((class, all)) = slot else {
            let mut items = Items::new();
            self.try_storage(|| items.try_reserve_exact(room).ok())?;
            fill(&mut items);
            return self.new_list_from(kind, items);
        };
        if !matches!(kind, abi::LIST | abi::TUPLE) {
            let mut new = self.place_table(Table::new(kind), room, 0)?;
            // SAFETY: that is all the room, and the only use of it.
            new.items = unsafe { new.places(0, new.behind) };
            fill(&mut new.items);
            return Ok(self.publish_table(new, Table::expose));
        }
        let list = match (kind == abi::LIST).then(|| self.t_waiting_list(all as usize)).flatten() {
            Some(list) => list,
            None => {
                let slot = self.claim(class)?;
                // SAFETY: a new slot of that class, with as much room behind the payload, which only the elements use.
                unsafe {
                    let items = Items::in_place(fields_of(slot), all as usize);
                    slot.write(GcBox::new(plain::payload(plain::shape(kind, false, &items), items)));
                    Gc::from_raw(slot)
                }
            }
        };
        if let Payload { shape, kind: Kind::Dynamic(Object::List(items)), .. } = &mut *list.borrow_mut() {
            fill(items);
            *shape = plain::shape(kind, false, items);
        }
        Ok(Value::object(list))
    }

    /// A list, tuple or value type with these elements.
    pub(in crate::managed::dynamic) fn new_list_from(&self, kind: u32, items: Items) -> Res<Value> {
        self.new_table(Table { items, ..Table::new(kind) })
    }

    pub(in crate::managed) fn new_table(&self, table: Table) -> Res<Value> {
        if let Some(shape) = table.elements_alone() {
            let slot = self.claim(0)?;
            // SAFETY: a new slot, which holds a payload at least.
            let list = unsafe {
                slot.write(GcBox::new(plain::payload(shape, table.items)));
                Gc::from_raw(slot)
            };
            return Ok(Value::object(list));
        }
        let (room, fields) = if table.kind != abi::OBJECT { (0, 0) } else { (if table.fixed.is_none() { FIRST_ROOM } else { 0 }, usize::MAX) };
        let new = self.place_table(table, room, fields)?;
        Ok(self.publish_table(new, Table::expose))
    }

    /// A map or set without entries.
    pub(in crate::managed::dynamic) fn new_collection(&self, kind: u32) -> Res<Value> {
        let mut table = Table::new(kind);
        table.separate = self.rules().has(Rules::COLLECTION_FIELDS);
        if !table.separate { return self.new_table(table); }
        #[cfg(target_pointer_width = "64")]
        let token = self.state().library_tokens[usize::from(kind == abi::SET)].get();
        #[cfg(not(target_pointer_width = "64"))]
        let token = 0;
        let new = self.place_table(table, 0, 0)?;
        Ok(self.publish_table(new, |table| table.expose_collection(token)))
    }

    /// A table of `kind` without fields yet that has the shape `shape` and room for `room` fields.
    pub(in crate::managed::dynamic) fn fielded_table(&self, kind: u32, shape: &Rc<Shape>, room: usize) -> Res<NewTable> {
        if let Some((class, room)) = bare::class_of(room).filter(|_| bare::BARE && kind == abi::OBJECT && shape.grows() && shape.lasting()) {
            let slot = self.claim(class)?;
            // SAFETY: a new slot of that class, with as much room behind the payload, which only the table below uses.
            let (root, slots) = unsafe {
                slot.write(GcBox::new(Payload { view: no_view(), shape: 0, scratch: GcScratch::new(), length: 0, kind: Kind::Empty }));
                (Gc::from_raw(slot), Items::in_place(fields_of(slot), room as usize))
            };
            return Ok(NewTable::Alone(Alone { fixed: Fixed { shape: Held::of(shape), slots }, proto: Value::NIL, flags: 0, room, root }));
        }
        self.placed_fields(kind, shape, room).map(NewTable::Placed)
    }

    /// [`Context::fielded_table`] for a table whatever its kind.
    #[cfg(test)]
    pub(super) fn placed_table(&self, kind: u32, shape: &Rc<Shape>, room: usize) -> Res<Placed> { self.placed_fields(kind, shape, room) }

    /// A list without fields and elements yet that has the shape `shape`, all of whose fields it gets, and room for
    /// `count` elements.
    #[cfg(feature = "aot-regex")]
    pub(in crate::managed::dynamic) fn fielded_list(&self, shape: &Rc<Shape>, count: usize) -> Res<Placed> {
        if let Some((root, table)) = self.t_waiting_fielded(shape, count) { return Ok(Placed { table, root, room: 0, behind: 0 }); }
        let fields = shape.names.len();
        let all = fields + count;
        let mut new = self.place_table(Table::new(abi::LIST), if all > abi::SHORT_LIST as usize { fields } else { all }, 0)?;
        let room = new.behind.saturating_sub(fields);
        if new.behind < fields { return self.exhausted(); }
        // SAFETY: both together are all the room, and these are the only uses of it.
        unsafe {
            new.fixed = Some(Fixed { shape: Held::of(shape), slots: new.places(room, fields) });
            if count <= room { new.items = new.places(0, room); }
        }
        if count > room { self.try_storage(|| new.items.try_reserve_exact(count).ok())?; }
        Ok(new)
    }

    /// See [`Context::fielded_table`].
    fn placed_fields(&self, kind: u32, shape: &Rc<Shape>, room: usize) -> Res<Placed> {
        let mut new = self.place_table(Table::new(kind), room, usize::MAX)?;
        let slots = if room <= new.room {
            // SAFETY: the slot is there as long as the table, which alone uses this part.
            unsafe { Items::in_place(fields_of(Gc::as_ptr(&new.root)), new.room) }
        } else {
            let mut slots = Items::new();
            self.try_storage(|| slots.try_reserve_exact(room).ok())?;
            slots
        };
        new.fixed = Some(Fixed { shape: Held::of(shape), slots });
        Ok(new)
    }

    /// The object that [`Context::fielded_table`] made.
    pub(in crate::managed::dynamic) fn new_fielded(&self, new: NewTable) -> Value {
        let Alone { fixed, proto, flags, room, root } = match new {
            NewTable::Placed(new) => return self.new_placed(new),
            NewTable::Alone(new) => new,
        };
        // SAFETY: the slot of the object.
        let first = unsafe { fields_of(Gc::as_ptr(&root)) }.as_ptr();
        bare::found(&mut root.borrow_mut(), fixed, proto, flags, first, room);
        Value::object(root)
    }

    /// The object of a table that only got elements, fields, a prototype and flags since it was made.
    pub(in crate::managed::dynamic) fn new_placed(&self, new: Placed) -> Value { self.publish_table(new, Table::expose_new) }
}

impl Value {
    /// The fixed part, still without fields, of a table that has none and starts growing its fields from
    /// `root`. They go in the slot of the object.
    pub(in crate::managed::dynamic) fn first_fields(&self, root: &Rc<Shape>) -> Option<Fixed> {
        let object = self.handle()?;
        let payload = self.payload()?.borrow();
        let Kind::Dynamic(Object::Table(table)) = &payload.kind else { return None };
        if table.fixed.is_some() { return None; }
        let slots = match table.room(object) {
            0 => Items::new(),
            // SAFETY: only the fixed part of the table uses that room, and it has none.
            room => unsafe { Items::in_place(fields_of(object), room) },
        };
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
    fn a_record_has_the_shape_of_an_object_that_got_the_same_fields() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS);
        for removes in [false, true] {
            with_names(if removes { rules.with(Rules::NIL_REMOVES) } else { rules }, &["a", "b"], |ctx| {
                let names = [ctx.constant(0).clone(), ctx.constant(1).clone()];
                let shape = |v: &Value| v.payload().unwrap().borrow().shape;
                let built = ctx.new_list(abi::OBJECT, Vec::new()).unwrap();
                for (n, name) in names.iter().enumerate() { ctx.set_field(&built, name, Value::int(n as i64)).unwrap(); }
                let record = ctx.new_record(&names, [Value::int(0), Value::int(1)]).unwrap();
                assert_ne!(shape(&record), 0);
                assert_eq!(shape(&record), shape(&built));
                let count = |v: &Value| ctx.t_field_keys(v, false).unwrap().len();
                let short = ctx.new_record(&names, [Value::int(0), Value::NIL]).unwrap();
                assert_eq!(count(&short), if removes { 1 } else { 2 });
                assert_eq!(ctx.field(&short, &names[0]).unwrap().as_index(), Some(0));
                // Names that the program does not have are fields as well.
                let others = [ctx.new_text("not in the program").unwrap(), names[0].clone()];
                let other = ctx.new_record(&others, [Value::int(5), Value::int(6)]).unwrap();
                assert_eq!((count(&other), ctx.field(&other, &others[0]).unwrap().as_index(), ctx.field(&other, &names[0]).unwrap().as_index()),
                    (2, Some(5), Some(6)));
            });
        }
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
            for kind in [abi::MAP, abi::CLASS] {
                assert_eq!(ctx.new_table(Table::new(kind)).unwrap().payload().unwrap().borrow().shape, 0);
            }
        });
    }

    #[test]
    fn short_lists_have_their_elements_in_the_slot_until_they_grow() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let child = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || child.payload().unwrap().strong();
            let before = owners();
            for count in [0, 1, 3, 16, 17] {
                let list = ctx.new_list_of(abi::LIST, (0..count).map(|_| child.clone())).unwrap();
                let inside = || list.read_table(|t| (t.items.lie_in_place(), t.items.as_ptr() as usize == place(&list) + FIELDS_AT)).unwrap();
                assert_eq!(inside(), (count <= 16, count <= 16), "{count}");
                assert_eq!(owners() as usize, before as usize + count);
                let room = list.read_table(|t| t.items.capacity()).unwrap();
                assert!(room >= count.max(1));
                // The elements stay the same ones when they move, and what compiled code sees is always where they are.
                for n in count..room + 2 {
                    list.with_table(|t| t.items.push(child.clone())).unwrap();
                    assert_eq!(inside().0, count <= 16 && n < room);
                    let real = list.read_table(|t| t.items.as_ptr() as usize as u64).unwrap();
                    assert_eq!(list.exposed_items(), Some((real, n as u32 + 1)));
                }
                assert_eq!(owners() as usize, before as usize + room + 2);
                drop(list);
                assert_eq!(owners(), before);
            }
            // Fields lie elsewhere then.
            let list = ctx.new_list_of(abi::LIST, [child.clone()].into_iter()).unwrap();
            ctx.t_define(&list, ctx.constant(0), child.clone(), false).unwrap();
            assert!(ctx.get(&list, &Value::int(0)).unwrap().same(&child));
            assert_eq!(owners(), before + 2);
            drop(list);
            assert_eq!(owners(), before);
        });
    }

    #[test]
    fn elements_in_the_slot_change_like_others() {
        with_names(Rules::default(), &[], |ctx| {
            let numbers = |from: core::ops::Range<i64>| from.map(Value::int).collect::<Vec<_>>();
            let make = || ctx.new_list_of(abi::LIST, numbers(0..5).into_iter()).unwrap();
            let all = |v: &Value| v.read_table(|t| t.items.iter().map(|x| x.as_index().unwrap()).collect::<Vec<_>>()).unwrap();
            let after = |change: fn(&mut Items)| { let list = make(); list.with_table(|t| change(&mut t.items)).unwrap(); all(&list) };
            assert_eq!(after(|i| { assert_eq!(i.remove(1).as_index(), Some(1)); }), [0, 2, 3, 4]);
            assert_eq!(after(|i| { assert_eq!(i.remove(4).as_index(), Some(4)); }), [0, 1, 2, 3]);
            assert_eq!(after(|i| i.truncate(2)), [0, 1]);
            assert_eq!(after(|i| i.truncate(9)), [0, 1, 2, 3, 4]);
            assert_eq!(after(Items::clear), [0; 0]);
            assert_eq!(after(|i| i.insert(2, Value::int(9))), [0, 1, 9, 2, 3, 4]);
            assert_eq!(after(|i| i.vec(|v| v.reverse())), [4, 3, 2, 1, 0]);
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
                let behind = Gc::as_ptr(new.root()) as usize + FIELDS_AT;
                let f = new.fixed();
                assert!(f.slots.capacity() >= room);
                assert_eq!(f.slots.as_ptr() as usize == behind, bare::class_of(room).is_some(), "{room}");
                assert!(bare::class_of(room).is_some() == (room <= 32));
                new.fill((0..room).map(|_| child.clone()));
                new.inherit(child.clone());
                assert_eq!(owners() as usize, before as usize + room + 1);
                // Given out or not.
                if room % 2 == 0 { drop(new) } else { drop(ctx.new_fielded(new)) }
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
