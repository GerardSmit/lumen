//! Lists and tuples that are no more than their elements, as most of them are. They have no [`Table`]: the object holds
//! their [`Items`] itself, where compiled code reads and changes them (see [`abi::LIST_ITEMS`]), and behind these the
//! elements, as long as there are few.
//!
//! As with [objects without a table](super::bare), the runtime makes one to look at such a list or to change it, for as
//! long as that takes. A list that has more than elements after that gets a table for good, apart from the slot.
use super::*;
use core::mem::ManuallyDrop;

/// What [`Table::freeze`] sets.
const FROZEN: u8 = READONLY | CLOSED | SEALED;

/// What [`Table::view`] has in a table that is described to nobody, since it only lasts as long as one looks at a list.
pub(super) const UNSEEN: u8 = 64;

/// The [`abi::RECORD_SHAPE`] of a list or tuple of `kind` with these elements.
#[inline]
pub(super) fn shape(kind: u32, frozen: bool, items: &Items) -> u64 {
    abi::library_shape(kind, true, frozen) | if items.borrows() { abi::LIST_LENT } else { 0 }
}

/// For how many elements the slot of a list with this [`abi::RECORD_SHAPE`] has room, when they lie there and anything
/// may be done to it.
#[inline]
pub(super) fn room(shape: u64, items: &Items) -> Option<usize> {
    (shape == PLAIN_LIST && items.lie_in_place()).then(|| items.capacity())
}

/// A table with the elements `items` of an object with this [`abi::RECORD_SHAPE`].
///
/// # Safety
/// The object keeps owning the elements unless it gets those of the table back, and does not change while there is a
/// table.
#[inline]
pub(in crate::managed::dynamic) unsafe fn table(shape: u64, items: &Items) -> ManuallyDrop<Table> {
    let shape = shape & !abi::LIST_LENT;
    let mut table = Table { items: core::ptr::read(items), ..Table::new(abi::library_kind(shape)) };
    if abi::library_frozen(shape) { table.freeze(); }
    table.view = UNSEEN;
    (table.direct.shape, table.direct.proto) = (shape, proto_key(&Value::NIL));
    ManuallyDrop::new(table)
}

/// Have the list with this payload be what `table` is, which was made for it, after a change.
///
/// # Safety
/// The table is not used after that.
#[inline]
pub(super) unsafe fn close(payload: &mut Payload, table: &mut ManuallyDrop<Table>) {
    match (table.elements_alone(), &mut payload.kind) {
        (Some(shape), Kind::Dynamic(Object::List(items))) => {
            // The table owns nothing else.
            core::ptr::write(items, core::ptr::read(&table.items));
            payload.shape = shape;
        }
        _ => {
            table.view = 0;
            keep(payload, ManuallyDrop::take(table), 0);
        }
    }
}

/// The elements of the list with this payload were changed where they are.
#[inline]
pub(in crate::managed::dynamic) fn changed(payload: &mut Payload) {
    let Kind::Dynamic(Object::List(items)) = &payload.kind else { return };
    payload.shape = payload.shape & !abi::LIST_LENT | if items.borrows() { abi::LIST_LENT } else { 0 };
    // SAFETY: nothing else looks at the list, which gets a table when that goes.
    if items.capacity() >= u32::MAX as usize { drop(unsafe { Opened::of(payload) }); }
}

/// Have the object with this payload own `table`, apart from its slot, which has room for `room` fields. What was there
/// before is not dropped.
#[inline(never)]
pub(super) fn keep(payload: &mut Payload, table: Table, room: u32) {
    let token = table.direct.own_native;
    let mut table = TableBox::apart(Box::new(table), room);
    payload.view = table.expose();
    table.direct.own_native = token;
    payload.shape = table.publish();
    // SAFETY: what the kind before owned is in the table.
    unsafe { core::ptr::from_mut(&mut payload.kind).write(Kind::Dynamic(Object::Table(table))) }
}

/// What an object is that has these elements alone.
pub(super) fn payload(shape: u64, items: Items) -> Payload {
    Payload { view: no_view(), shape, scratch: GcScratch::new(), length: 0, kind: Kind::Dynamic(Object::List(items)) }
}

impl Table {
    /// The [`abi::RECORD_SHAPE`] of a list or tuple that needs no table for what this one says.
    #[inline]
    pub(super) fn elements_alone(&self) -> Option<u64> {
        let plain = matches!(self.kind, abi::LIST | abi::TUPLE) && matches!(self.flags, 0 | FROZEN)
            && self.fixed.is_none() && self.map.0.is_none() && self.rest.0.is_none() && self.proto.is_nil()
            && self.made.get() == u32::MAX && !(self.scope | self.separate | self.awaited | self.counted | self.appends)
            && self.items.capacity().max(self.items.len()) < u32::MAX as usize;
        plain.then(|| shape(self.kind, self.flags != 0, &self.items))
    }
}

#[cfg(test)]
impl Value {
    /// The elements that compiled code reads: where they are, and how many.
    pub(in crate::managed::dynamic) fn exposed_items(&self) -> Option<(u64, u32)> {
        let payload = self.payload()?.borrow();
        match &payload.kind {
            Kind::Dynamic(Object::List(items)) => Some((items.as_ptr() as usize as u64, items.len() as u32)),
            Kind::Dynamic(Object::Table(t)) => Some((t.direct.data, t.direct.readable)),
            _ => None,
        }
    }

    /// How many elements compiled code reads and writes, and whether it changes their number.
    pub(in crate::managed::dynamic) fn exposed_bounds(&self) -> Option<(u32, u32, bool)> {
        let payload = self.payload()?.borrow();
        match &payload.kind {
            Kind::Dynamic(Object::List(items)) => {
                let (n, open) = (items.len() as u32, payload.shape == PLAIN_LIST);
                Some((n, if open { n } else { 0 }, open))
            }
            Kind::Dynamic(Object::Table(t)) => Some((t.direct.readable, t.direct.writable, t.direct.length != 0)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn rules() -> Rules { Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS) }

    fn word(v: &Value, at: u32) -> u64 {
        // SAFETY: a word of a live object.
        unsafe { v.handle().unwrap().cast::<u8>().add(at as usize).cast::<u64>().read() }
    }

    fn is_plain(v: &Value) -> bool { matches!(v.payload().unwrap().borrow().kind, Kind::Dynamic(Object::List(_))) }

    /// Where the elements are, from the address of the list, and how many there are and fit.
    fn seen(v: &Value) -> (u64, u64, u64) {
        let [first, count, room] = [0, abi::LIST_LENGTH_OFFSET, abi::LIST_CAPACITY_OFFSET].map(|at| word(v, abi::LIST_ITEMS + at as u32));
        (first.wrapping_sub(v.handle().unwrap() as usize as u64), count, room)
    }

    #[test]
    fn a_list_says_itself_what_it_is() {
        with_names(rules(), &[], |ctx| {
            for (kind, frozen) in [(abi::LIST, false), (abi::LIST, true), (abi::TUPLE, false)] {
                for (count, room) in [(0, 4), (1, 2), (2, 2), (3, 4), (8, 8), (9, 16)] {
                    let list = ctx.new_list_of(kind, (0..count).map(|n| Value::int(i64::from(n) + 5))).unwrap();
                    if frozen { list.with_table(Table::freeze).unwrap(); }
                    assert_eq!(seen(&list), (u64::from(abi::RECORD_FIELDS), count as u64, room | abi::LIST_IN_SLOT));
                    assert_eq!((word(&list, abi::RECORD_SHAPE), word(&list, abi::VIEW_OFFSET)), (abi::library_shape(kind, true, frozen), no_view()));
                    assert_eq!((list.table_kind(), list.read_table(|t| (t.kind, t.frozen(), t.items.len()))), (Some(kind), Some((kind, frozen, count as usize))));
                    for n in 0..count { assert_eq!(word(&list, abi::RECORD_FIELDS + 16 * n as u32 + abi::BITS_OFFSET as u32), n as u64 + 5); }
                }
            }
            let long = ctx.new_list_of(abi::LIST, (0..40).map(|n| Value::int(i64::from(n)))).unwrap();
            let at = long.read_table(|t| t.items.as_ptr() as usize as u64).unwrap();
            assert_eq!((word(&long, abi::LIST_ITEMS), word(&long, abi::LIST_ITEMS + abi::LIST_LENGTH_OFFSET as u32)), (at, 40));
        });
    }

    #[test]
    fn only_a_list_of_elements_alone_makes_room_in_place() {
        with_names(rules(), &["a"], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            for count in [0, 2, 16, 40] {
                let list = ctx.new_list_of(abi::LIST, (0..count).map(|_| held.clone())).unwrap();
                for _ in 0..3 {
                    let (_, n, room) = seen(&list);
                    assert!(list.grow_plain());
                    let (_, after, more) = seen(&list);
                    assert_eq!((after, more & !abi::LIST_IN_SLOT > n), (n, true));
                    // There is no need for more yet.
                    if room & !abi::LIST_IN_SLOT > n { assert_eq!(room, more); }
                    ctx.t_append(&list, (n..more & !abi::LIST_IN_SLOT).map(|_| held.clone()).collect()).unwrap();
                }
                assert!(is_plain(&list) && list.read_table(|t| t.items.iter().all(|v| v.same(&held))).unwrap());
            }
            assert_eq!(held.payload().unwrap().strong(), 1);
            let frozen = ctx.new_list_of(abi::LIST, [held.clone()].into_iter()).unwrap();
            frozen.with_table(Table::freeze).unwrap();
            let named = ctx.new_list_of(abi::LIST, [held.clone()].into_iter()).unwrap();
            ctx.t_define(&named, ctx.constant(0), Value::int(1), false).unwrap();
            let tuple = ctx.new_list_of(abi::TUPLE, [held.clone()].into_iter()).unwrap();
            for other in [&frozen, &named, &tuple, &held, &Value::int(3)] { assert!(!other.grow_plain()); }
            assert!(is_plain(&frozen) && is_plain(&tuple));
        });
    }

    #[test]
    fn a_list_with_more_than_elements_gets_a_table_and_keeps_them() {
        with_names(rules(), &["a"], |ctx| {
            let held = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || held.payload().unwrap().strong();
            let more: [&dyn Fn(&Value); 5] = [
                &|on| ctx.t_define(on, ctx.constant(0), held.clone(), false).unwrap(),
                &|on| on.with_table(|t| t.proto = held.clone()).unwrap(),
                &|on| on.with_table(|t| t.flags |= CLOSED).unwrap(),
                &|on| on.with_table(|t| t.weak = WEAK_KEYS).unwrap(),
                &|on| on.with_table(|t| t.flags |= WATCHED).unwrap(),
            ];
            for count in [3, 40] {
                for (n, more) in more.iter().enumerate() {
                    let on = ctx.new_list_of(abi::LIST, (0..count).map(|_| held.clone())).unwrap();
                    assert!(is_plain(&on));
                    more(&on);
                    assert!(!is_plain(&on), "{n}");
                    assert_eq!((word(&on, abi::RECORD_SHAPE), word(&on, abi::VIEW_OFFSET) == no_view()), (0, false), "{n}");
                    assert_eq!(on.read_table(|t| t.items.iter().filter(|v| v.same(&held)).count()), Some(count));
                    for _ in 0..3 { ctx.t_append(&on, alloc::vec![held.clone()]).unwrap_or_default(); }
                    drop(on);
                    assert_eq!(owners(), 1, "{n}");
                }
            }
        });
    }

    #[test]
    fn lists_that_hold_each_other_go_together() {
        with_names(rules(), &["a"], |ctx| {
            let live = ctx.heap.live_objects();
            let first = ctx.new_list_of(abi::LIST, [Value::NIL].into_iter()).unwrap();
            let last = (0..3).fold(first.clone(), |on, _| ctx.new_list_of(abi::TUPLE, [on].into_iter()).unwrap());
            for _ in 0..30 { first.with_table(|t| t.items.push(last.clone())).unwrap(); }
            drop(last);
            assert_eq!(ctx.heap.live_objects(), live + 4);
            drop(first);
            assert!(ctx.collect_for_allocation(false));
            assert_eq!(ctx.heap.live_objects(), live);
        });
    }
}
