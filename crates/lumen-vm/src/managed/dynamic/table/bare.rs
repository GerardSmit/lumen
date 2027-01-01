//! Objects that are no more than fields in their slot and a prototype, as most objects of a program are. They have no
//! [`Table`]: the payload says itself what shape, prototype and how many fields there are, which is also where
//! compiled code reads and changes it (see [`abi::RECORD_PROTO`]).
//!
//! The runtime works with tables. A look at such an object makes one for as long as that takes, and so does a change.
//! What a change leaves can be more than such an object holds. That gets a table for good then, apart from the slot,
//! whose room for fields it still uses.
use super::*;
use core::mem::{offset_of, size_of, ManuallyDrop};

/// What the payload of an object with a shape says besides that. Of an object with a table only the prototype holds.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(in crate::managed) struct Seen {
    /// As [`abi::Direct::proto`] has it.
    pub(super) proto: u64,
    pub(super) count: u32,
    /// For how many fields there is room, and zero for an object with a table.
    pub(super) room: u32,
}

/// The fields and the prototype of an object that has no table. It lies where [`abi::RECORD_PROTO`] says, and the
/// fields at [`abi::RECORD_FIELDS`] of the same object, from which it is never moved while it has any.
#[repr(transparent)]
pub(in crate::managed) struct Bare(Seen);

const _: () = {
    assert!(offset_of!(Seen, proto) == 0 && offset_of!(Seen, count) as u32 == abi::RECORD_COUNT - abi::RECORD_PROTO);
    assert!(offset_of!(Seen, room) as u32 == abi::RECORD_ROOM - abi::RECORD_PROTO);
};

/// Objects without a table are for targets where compiled code changes their fields itself.
pub(super) const BARE: bool = cfg!(target_pointer_width = "64");

/// What compiled code sees of an object without a table where it only knows tables: that it holds something, and that
/// the runtime has to be asked about all of it.
static VIEW: abi::Direct = abi::Direct { shape: abi::RECORD_VIEW, ..EMPTY_VIEW };

const EMPTY_VIEW: abi::Direct = abi::Direct {
    data: 0, readable: 0, writable: 0, count: 0, room: 0, fields: 0, stores: 0,
    own_native: 0,
    shape: 0, slots: 0, writes: 0, proto: 0, length: 0, grown: 0, field_room: 0,
};

/// The shape at this address, which an object without a table has.
pub(super) fn lasting(shape: u64) -> Held { Held(shape | abi::GROWN_LASTING) }

fn view() -> u64 { core::ptr::from_ref(&VIEW) as usize as u64 }

impl Bare {
    pub(super) fn count(&self) -> usize { self.0.count as usize }
    pub(super) fn proto_key(&self) -> u64 { self.0.proto }

    /// The address of the object that this is in.
    #[inline(always)]
    pub(super) fn object(&self) -> *const GcBox<Payload> {
        core::ptr::from_ref(self).cast::<u8>().wrapping_sub(abi::RECORD_PROTO as usize).cast()
    }

    #[inline(always)]
    pub(in crate::managed::dynamic) fn fields(&self) -> &[Value] {
        let first = core::ptr::from_ref(self).cast::<u8>().wrapping_add((abi::RECORD_FIELDS - abi::RECORD_PROTO) as usize);
        // SAFETY: so many fields of the object are initialized, and compiled code changes none while the runtime looks.
        unsafe { core::slice::from_raw_parts(first.cast(), self.count()) }
    }

    /// The prototype, or null.
    #[inline(always)]
    pub(in crate::managed::dynamic) fn prototype(&self) -> Handle {
        if self.0.proto > abi::NO_METHODS { self.0.proto as usize as Handle } else { core::ptr::null() }
    }

    /// Have no fields, without a drop of any.
    pub(super) fn abandon(&mut self) { self.0.count = 0; }

    pub(in crate::managed::dynamic) fn trace<V: Visitor<Payload>>(&self, from: usize, limit: usize, visitor: &mut V) -> Option<usize> {
        let proto = ManuallyDrop::new(proto_of(self.0.proto));
        crate::managed::dynamic::trace(self.fields().iter().chain(core::iter::once(&*proto)), from, limit, visitor)
    }

    /// A table with the fields and the prototype, which it does not own.
    ///
    /// # Safety
    /// The object has the shape `shape` and outlives the table.
    #[inline(never)]
    pub(in crate::managed::dynamic) unsafe fn table(&self, shape: u64) -> ManuallyDrop<Table> {
        let first = NonNull::new_unchecked(self.fields().as_ptr().cast_mut());
        let mut table = Table::new(abi::OBJECT);
        table.proto = proto_of(self.0.proto);
        table.fixed = Some(Fixed { shape: lasting(shape), slots: Items::adopt(first, self.0.room as usize, self.count()) });
        table.view = VIEW_WRITES;
        let slots = first.as_ptr() as usize as u64;
        // Nobody follows the address of the fixed part. It only says that there may be more fields.
        table.direct = abi::Direct {
            shape, slots, writes: slots, proto: self.0.proto, grown: slots, field_room: u64::from(self.0.room), ..abi::Direct::default()
        };
        ManuallyDrop::new(table)
    }
}

impl Drop for Bare {
    fn drop(&mut self) {
        let (first, count, proto) = (self.fields().as_ptr().cast_mut(), self.count(), proto_of(self.0.proto));
        self.0 = Seen { proto: 1, ..self.0 };
        self.abandon();
        // SAFETY: the object had them, and has none any more.
        unsafe { core::ptr::slice_from_raw_parts_mut(first, count).drop_in_place() }
        drop(proto);
    }
}

/// The shape, the prototype and the number of fields of an object without a table.
#[inline]
pub(super) fn seen(v: &Value) -> Option<(u64, u64, usize)> {
    let payload = v.payload()?.borrow();
    let Kind::Dynamic(Object::Bare(b)) = &payload.kind else { return None };
    Some((payload.shape, b.proto_key(), b.count()))
}

/// Give the object `on` one more field and with it the shape `to`. Answers its slot, or the value when there is no room.
pub(super) fn append(on: &Value, to: &Rc<Shape>, value: Value) -> Result<usize, Value> {
    let Some(payload) = on.payload() else { return Err(value) };
    let Payload { shape, kind: Kind::Dynamic(Object::Bare(bare)), .. } = &mut *payload.borrow_mut() else { return Err(value) };
    let slot = bare.count();
    if slot + 1 != to.names.len() || slot >= bare.0.room as usize { return Err(value); }
    // SAFETY: the object has room for it, and no value in that place yet.
    unsafe { bare.fields().as_ptr().cast_mut().add(slot).write(value) };
    bare.0.count += 1;
    *shape = Held::of(to).address();
    Ok(slot)
}

/// Replace the field `key` of an object without a table where `find` answers for one of its slots that this may be it.
/// Gives what was there. None with nothing changed when it is no such object, or has the field in none of them.
pub(super) fn replace(on: &Value, key: &Value, value: &Value, find: impl FnOnce(&dyn Fn(usize) -> Option<usize>) -> Option<usize>) -> Option<Value> {
    let Payload { shape, kind: Kind::Dynamic(Object::Bare(bare)), .. } = &mut *on.payload()?.borrow_mut() else { return None };
    let (shape, fields) = (lasting(*shape), bare.fields());
    let slot = find(&|at| (shape.names.get(at)?.same(key) && fields.get(at)?.tag() != abi::HOLE).then_some(at))?;
    // SAFETY: the object has a field there.
    Some(unsafe { fields.as_ptr().cast_mut().add(slot).replace(value.clone()) })
}

/// Give the object `on` the fields of `other`, which is another one, each in its slot of `slots`, and with them the
/// shape `to`. What was in a slot before goes to `gone`. False with nothing done without room for the new ones, or when
/// a field is a hole.
pub(super) fn join(on: &Value, other: &Value, to: &Rc<Shape>, slots: &[u8], gone: &mut Vec<Value>) -> bool {
    let (Some(on), Some(other)) = (on.payload(), other.payload()) else { return false };
    let (mut on, other) = (on.borrow_mut(), other.borrow());
    let Payload { shape, kind: Kind::Dynamic(Object::Bare(bare)), .. } = &mut *on else { return false };
    let Kind::Dynamic(Object::Bare(other)) = &other.kind else { return false };
    let (fields, count) = (other.fields(), bare.count());
    if to.names.len() > bare.0.room as usize || fields.len() != slots.len() || fields.iter().any(|v| v.tag() == abi::HOLE) { return false; }
    let replaced = slots.len() + count - to.names.len();
    if replaced != 0 && gone.try_reserve_exact(replaced).is_err() { return false; }
    let first = bare.fields().as_ptr().cast_mut();
    for (value, &slot) in fields.iter().zip(slots) {
        let slot = usize::from(slot);
        // SAFETY: the object has room for all of `to`. The slots before `count` have a value, and those after get one
        // each before the count says so.
        unsafe {
            if slot < count { gone.push(first.add(slot).replace(value.clone())); } else { first.add(slot).write(value.clone()); }
        }
    }
    bare.0.count = to.names.len() as u32;
    *shape = Held::of(to).address();
    true
}

/// The value that has the only owner that `key` stands for.
fn proto_of(key: u64) -> Value {
    match key {
        ..=1 => Value::NIL,
        abi::NO_METHODS => Value::plain(Word { tag: abi::NULL, aux: 0, bits: 0 }),
        _ => Value(Word { tag: abi::REF, aux: 0, bits: key }),
    }
}

/// The table of an object without one while it changes. The object is what the table is again when that goes.
pub(in crate::managed::dynamic) struct Opened { pub table: ManuallyDrop<Table>, payload: *mut Payload }

impl Opened {
    /// None for an object that has a table, or is of another kind.
    ///
    /// # Safety
    /// The payload is that of an object, and nothing else looks at it as long.
    pub(in crate::managed::dynamic) unsafe fn of(payload: *mut Payload) -> Option<Self> {
        let Kind::Dynamic(object) = &(*payload).kind else { return None };
        let table = match object {
            Object::Bare(bare) => bare.table((*payload).shape),
            Object::List(items) => plain::table((*payload).shape, items),
            _ => return None,
        };
        Some(Self { table, payload })
    }
}

impl Drop for Opened {
    fn drop(&mut self) {
        // SAFETY: taken once, here, and only this uses the payload.
        unsafe {
            let payload = &mut *self.payload;
            let Kind::Dynamic(Object::Bare(bare)) = &payload.kind else { return plain::close(payload, &mut self.table) };
            let (first, room) = (bare.fields().as_ptr(), bare.0.room);
            settle(payload, ManuallyDrop::take(&mut self.table), first, room);
        }
    }
}

/// Have the object with this payload be what `table` is. It has no fields but those of the table, for as many as
/// `room` of which its slot has a place from `first` on, and what was there before is not dropped.
pub(super) fn settle(payload: &mut Payload, table: Table, first: *const Value, room: u32) {
    let Some((shape, seen)) = table.needless(first, room) else { return plain::keep(payload, table, room) };
    core::mem::forget(table);
    (payload.view, payload.shape) = (view(), shape);
    // SAFETY: what the kind before owned is in the object.
    unsafe { core::ptr::from_mut(&mut payload.kind).write(Kind::Dynamic(Object::Bare(Bare(seen)))) }
}

/// [`settle`] for an object of the kind [`abi::OBJECT`] with these fields, prototype and flags and nothing else.
pub(super) fn found(payload: &mut Payload, fixed: Fixed, proto: Value, flags: u8, first: *const Value, room: u32) {
    if flags != 0 || !own_fields(&fixed, first) || !inherits(&proto) {
        return settle(payload, Table { fixed: Some(fixed), proto, flags, ..Table::new(abi::OBJECT) }, first, room);
    }
    let seen = Seen { proto: proto_key(&proto), count: fixed.slots.len() as u32, room };
    (payload.view, payload.shape) = (view(), fixed.shape.address());
    // The object owns both from here on.
    core::mem::forget((fixed, proto));
    payload.kind = Kind::Dynamic(Object::Bare(Bare(seen)));
}

/// Whether the shape and these fields, when they lie from `first` on, say all that a table says of them.
fn own_fields(f: &Fixed, first: *const Value) -> bool {
    f.shape.0 & abi::GROWN_LASTING != 0 && f.slots.lie_in_place() && f.slots.as_ptr() == first && f.slots.len() == f.shape.names.len()
}

/// Whether an object without a table can have this prototype.
fn inherits(proto: &Value) -> bool { matches!(proto.tag(), abi::NIL | abi::NULL) || proto.tag() == abi::REF && proto.word().aux == 0 }

impl Table {
    /// The shape of the fields and the rest of what an object says that needs no table for this one, when its fields
    /// lie from `first` on.
    fn needless(&self, first: *const Value, room: u32) -> Option<(u64, Seen)> {
        let f = self.fixed.as_ref()?;
        let plain = BARE && self.kind == abi::OBJECT && self.only_fields() && self.direct.own_native == 0 && self.made.get() == u32::MAX
            && !(self.scope | self.separate | self.awaited | self.counted | self.appends);
        if !plain || !own_fields(f, first) || !inherits(&self.proto) { return None; }
        Some((f.shape.address(), Seen { proto: proto_key(&self.proto), count: f.slots.len() as u32, room }))
    }
}

/// How many fields the slots of a kind have room for that are not made for tables.
const fn room_of(bytes: usize) -> usize { bytes.saturating_sub(abi::RECORD_FIELDS as usize) / size_of::<Value>() }

/// The fewest fields that an object without a table has room for.
const LEAST: usize = 2;

/// The class of the smallest slot for an object without a table and with room for `room` fields or elements, and all its
/// room.
pub(super) fn class_of(room: usize) -> Option<(usize, u32)> {
    let slots = &super::placed::TABLE_SLOTS[..super::placed::PLAIN];
    let class = slots.iter().position(|&bytes| room_of(bytes) >= room.max(LEAST))?;
    Some((class, room_of(slots[class]) as u32))
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn object(ctx: &Context, room: usize, proto: &Value) -> Value {
        let mut new = ctx.fielded_table(abi::OBJECT, ctx.t_root(abi::OBJECT).unwrap(), room).unwrap();
        new.inherit(proto.clone());
        ctx.new_fielded(new)
    }

    fn word(v: &Value, at: u32) -> u64 {
        // SAFETY: a word of a live object.
        unsafe { v.handle().unwrap().cast::<u8>().add(at as usize).cast::<u64>().read() }
    }

    /// The prototype, how many fields there are and the room for them.
    fn seen(v: &Value) -> (u64, u32, u32) {
        let counts = word(v, abi::RECORD_COUNT);
        (word(v, abi::RECORD_PROTO), counts as u32, (counts >> 32) as u32)
    }

    fn is_bare(v: &Value) -> bool { matches!(v.payload().unwrap().borrow().kind, Kind::Dynamic(Object::Bare(_))) }

    #[test]
    fn an_object_says_itself_what_it_is() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "b"], |ctx| {
            let proto = object(ctx, 0, &Value::NIL);
            assert_eq!(seen(&proto), (1, 0, 2));
            let on = object(ctx, 3, &proto);
            for (n, value) in [Value::num(4.0), proto.clone()].into_iter().enumerate() {
                assert_eq!(seen(&on), (proto_key(&proto), n as u32, 4));
                ctx.raw_set(&on, ctx.constant(n as u32).clone(), value).unwrap();
            }
            assert!(is_bare(&on) && word(&on, abi::VIEW_OFFSET) == view());
            assert_eq!(on.read_table(|t| t.fixed.as_ref().unwrap().shape.address()), Some(word(&on, abi::RECORD_SHAPE)));
            assert_eq!(word(&on, abi::RECORD_FIELDS + abi::BITS_OFFSET), 4f64.to_bits());
            assert_eq!(word(&on, abi::RECORD_FIELDS + abi::WORD_BYTES + abi::BITS_OFFSET), proto_key(&proto));
            assert_eq!(proto.payload().unwrap().strong(), 3);
            ctx.t_set_prototype(&on, Value::NIL).unwrap();
            assert_eq!((seen(&on), proto.payload().unwrap().strong()), ((1, 2, 4), 2));
            drop(on);
            assert_eq!(proto.payload().unwrap().strong(), 1);
        });
    }

    #[test]
    fn direct_property_reads_recheck_the_shape_and_respect_the_prototype() {
        let rules = Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS).with(Rules::PROTOTYPE_FIELD);
        with_names(rules, &["first", "second", "parent"], |ctx| {
            let null = Value::plain(Word { tag: abi::NULL, aux: 0, bits: 0 });
            let parent = object(ctx, 2, &null);
            let (a, b, inherited) = (ctx.constant(0), ctx.constant(1), ctx.constant(2));
            ctx.raw_set(&parent, inherited.clone(), Value::int(7)).unwrap();
            let x = object(ctx, 2, &parent);
            let y = object(ctx, 2, &null);
            for (record, first, second) in [(&x, a, b), (&y, b, a)] {
                ctx.raw_set(record, first.clone(), Value::int(10)).unwrap();
                ctx.raw_set(record, second.clone(), Value::int(20)).unwrap();
                assert!(is_bare(record));
            }
            let made = ctx.new_text("first").unwrap();
            for (record, at, expected) in [(&x, 0, 10), (&y, 1, 20), (&x, 0, 10)] {
                let (value, layout) = ctx.t_read_named(record, a, 1, |v| v.and_then(Value::as_index)).unwrap();
                assert_eq!(value, Some(expected));
                assert_eq!(layout, Some((word(record, abi::RECORD_SHAPE), at)));
                let site = Some((word(record, abi::RECORD_SHAPE), at as u32));
                let (value, slot) = ctx.t_read_site(record, a).unwrap();
                assert_eq!((value.as_index(), slot), (Some(expected), site));
                let (value, slot) = ctx.t_own_slot(record, a).unwrap();
                assert_eq!((value.as_index(), slot), (Some(expected), site));
                assert_eq!(ctx.t_text_field(record, &made).unwrap().as_index(), Some(expected));
            }
            assert!(ctx.t_read_site(&x, inherited).is_none());
            assert!(ctx.t_own_slot(&x, inherited).is_none());
            assert!(ctx.t_own_slot(&y, inherited).is_none());
            assert!(ctx.t_text_field(&x, inherited).is_none());
            assert!(ctx.t_named_entry(&x, inherited, 0).is_none());
            assert!(ctx.t_text_field(&y, inherited).unwrap().is_nil());
            assert_eq!(ctx.get(&x, inherited).unwrap().as_index(), Some(7));
            assert!(is_bare(&x) && is_bare(&y));
        });
    }

    #[test]
    fn a_colliding_field_is_shared_on_the_first_layout_and_reads_the_current_receiver() {
        let names = [
            "first", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "m", "n", "o",
            "p", "q", "r", "s", "t", "u", "v", "w", "x", "y", "z", "aa", "ab", "ac", "ad", "ae", "last",
        ];
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &names, |ctx| {
            let make = |n| {
                let on = object(ctx, 2, &Value::NIL);
                ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(10)).unwrap();
                ctx.raw_set(&on, ctx.constant(32).clone(), Value::int(n)).unwrap();
                assert!(is_bare(&on));
                on
            };
            let (x, y) = (make(20), make(30));
            for name in [0, 32] {
                let (_, layout) = ctx.t_read_site(&x, ctx.constant(name)).unwrap();
                let (shape, slot) = layout.unwrap();
                ctx.t_keep_slot(&x, 0, name, (shape, slot));
                let (at, key) = abi::ShapeSlots::key(name, ctx.state().activations.rule_set()).unwrap();
                assert_eq!(y.read_table(|t| t.fixed.as_ref().unwrap().shape.slots.0[at].get()), Some(key | slot));
            }
            assert!(ctx.t_looked_up(&x, 0).is_none());
            let found = |on| match ctx.t_looked_up(on, 32) {
                Some(known::Found::Plain(v)) => v.as_index(),
                _ => None,
            };
            assert_eq!((found(&x), found(&y)), (Some(20), Some(30)));
            ctx.raw_set(&x, ctx.constant(32).clone(), Value::int(40)).unwrap();
            assert_eq!(found(&x), Some(40));
            ctx.remove(&x, ctx.constant(32)).unwrap();
            assert_eq!((found(&x), found(&y)), (None, Some(30)));
        });
    }

    #[test]
    fn an_object_without_even_the_methods_of_its_kind_needs_no_table() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let null = Value::plain(Word { tag: abi::NULL, aux: 0, bits: 0 });
            let on = object(ctx, 2, &null);
            ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(1)).unwrap();
            assert_eq!((is_bare(&on), seen(&on)), (true, (abi::NO_METHODS, 1, 2)));
            assert!(on.read_table(|t| t.proto.same(&null)).unwrap());
            ctx.t_set_prototype(&on, Value::NIL).unwrap();
            assert_eq!(seen(&on), (1, 1, 2));
            drop(on);
            assert!(ctx.collect_for_allocation(false));
        });
    }

    #[test]
    fn what_needs_more_gets_a_table_and_keeps_its_fields() {
        let names = ["a", "b", "c", "d", "e"];
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &names, |ctx| {
            let held = object(ctx, 0, &Value::NIL);
            let owners = || held.payload().unwrap().strong();
            let more: [&dyn Fn(&Value); 4] = [
                &|on| (2..5).for_each(|n| ctx.raw_set(on, ctx.constant(n).clone(), held.clone()).unwrap()),
                &|on| on.with_table(|t| t.flags |= CLOSED).unwrap(),
                &|on| on.with_table(|t| t.weak = WEAK_KEYS).unwrap(),
                &|on| ctx.t_hide(on, ctx.constant(1), true).unwrap(),
            ];
            for (n, more) in more.iter().enumerate() {
                let on = object(ctx, 2, &held);
                for n in 0..2 { ctx.raw_set(&on, ctx.constant(n).clone(), held.clone()).unwrap(); }
                assert_eq!((is_bare(&on), owners()), (true, 4), "{n}");
                more(&on);
                // As with every table, compiled code learns no prototype where a field is more than a value.
                let proto = if n >= 3 { 0 } else { proto_key(&held) };
                let (inherits, _, room) = seen(&on);
                assert_eq!((is_bare(&on), inherits, room), (false, proto, 0), "{n}");
                assert_eq!(word(&on, abi::VIEW_OFFSET), on.payload().unwrap().borrow().view);
                assert_ne!(word(&on, abi::VIEW_OFFSET), view());
                assert!(ctx.raw_get(&on, ctx.constant(1)).unwrap().unwrap().same(&held));
                drop(on);
                assert_eq!(owners(), 1, "{n}");
            }
            let on = object(ctx, 2, &held);
            for n in 0..2 { ctx.raw_set(&on, ctx.constant(n).clone(), Value::int(i64::from(n))).unwrap(); }
            assert_eq!(ctx.remove(&on, ctx.constant(0)).unwrap().unwrap().as_index(), Some(0));
            assert_eq!((is_bare(&on), seen(&on)), (true, (proto_key(&held), 1, 2)));
            assert_eq!(word(&on, abi::RECORD_FIELDS + abi::BITS_OFFSET), 1);
            assert_eq!(ctx.raw_get(&on, ctx.constant(1)).unwrap().unwrap().as_index(), Some(1));
        });
    }

    #[test]
    fn a_shape_keeps_which_hooks_are_none_of_its_names() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "b"], |ctx| {
            let lacks = |on: &Value| on.read_table(Table::lacks).unwrap();
            let [first, second, longer] = [0; 3].map(|_| object(ctx, 2, &Value::NIL));
            for on in [&first, &second, &longer] { ctx.raw_set(on, ctx.constant(0).clone(), Value::int(1)).unwrap(); }
            ctx.raw_set(&longer, ctx.constant(1).clone(), Value::int(2)).unwrap();
            first.read_table(|t| t.note_lack(4)).unwrap();
            assert!(is_bare(&first) && is_bare(&longer));
            assert_eq!([&first, &second, &longer].map(lacks), [4, 4, 0]);
            // A table that lost a field, or has more than its shape names, tells nothing of the others.
            drop(ctx.remove(&longer, ctx.constant(0)).unwrap());
            longer.read_table(|t| t.note_lack(8)).unwrap();
            let whole = object(ctx, 2, &Value::NIL);
            for n in 0..2 { ctx.raw_set(&whole, ctx.constant(n).clone(), Value::int(1)).unwrap(); }
            assert_eq!(lacks(&whole), 0);
        });
    }

    #[test]
    fn objects_that_refer_to_each_other_go_together() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let live = ctx.heap.live_objects();
            let first = object(ctx, 1, &Value::NIL);
            let last = (0..3).fold(first.clone(), |on, _| {
                let next = object(ctx, 1, &on);
                ctx.raw_set(&next, ctx.constant(0).clone(), on).unwrap();
                next
            });
            ctx.raw_set(&first, ctx.constant(0).clone(), last).unwrap();
            assert_eq!(ctx.heap.live_objects(), live + 4);
            drop(first);
            assert!(ctx.collect_for_allocation(false));
            assert_eq!(ctx.heap.live_objects(), live);
        });
    }
}
