//! Objects that died and wait to be others with the same shape and prototype (see [`abi::Spares`]), and lists that wait
//! to be others with as much room. Compiled code puts them there and takes them away. Here they get their room for that,
//! when the first object of a kind dies, and the heap gets back what waits, before it is asked what is alive.
use super::*;
use crate::heap::{Profile, PROFILE};
use core::ptr::NonNull;

/// How many objects wait for each shape, and for how many shapes any do.
const MOST: usize = if ROOMY { 4096 } else { 8 };
const SHAPES: usize = if ROOMY { 64 } else { 8 };
/// Every heap without a host has a small [`PROFILE`], also on machines with much memory.
const ROOMY: bool = cfg!(target_pointer_width = "64") && !matches!(PROFILE, Profile::Minimal);

const _: () = assert!(core::mem::offset_of!(Shape, spares) == abi::Spares::AT as usize);

/// For how many elements the lists that wait can have room, from none on.
const LISTS: usize = if cfg!(target_pointer_width = "64") { abi::SHORT_LIST as usize + 1 } else { 0 };

/// What the objects that wait in one place have in common.
enum Like { Shape(Rc<Shape>), Room(usize) }

/// The places where objects can wait.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Spares { kept: RefCell<Vec<(Like, Box<[u64]>)>>, lists: [abi::Spares; LISTS] }

impl Spares {
    fn of<'a>(&'a self, like: &'a Like) -> &'a abi::Spares {
        match like {
            Like::Shape(shape) => &shape.spares,
            Like::Room(room) => &self.lists[*room],
        }
    }

    /// The places with the addresses that wait there.
    fn places<'a>(&'a self, kept: &'a [(Like, Box<[u64]>)]) -> impl Iterator<Item = (&'a abi::Spares, &'a [u64])> {
        kept.iter().map(|(like, list)| (self.of(like), &**list))
    }
}

/// Have `object` wait.
///
/// # Safety
/// There is room for one more, and the object is as the others.
#[inline(always)]
unsafe fn push(spares: &abi::Spares, object: *const GcBox<Payload>) {
    let n = spares.count.get();
    spares.count.set(n + 1);
    (spares.list.get() as usize as *mut u64).add(n as usize).write(object as usize as u64);
}

impl Bare {
    /// Whether there is room for one more like this among those that wait for `shape`.
    #[inline(always)]
    fn fits(&self, shape: &Shape) -> bool {
        shape.spares.count.get() < shape.spares.most.get() && shape.spares.proto.get() == self.proto_key()
    }

    /// See [`GcPayload::wait`](crate::heap::GcPayload::wait).
    ///
    /// # Safety
    /// As for [`Object::wait`].
    #[inline(always)]
    pub(in crate::managed::dynamic) unsafe fn wait(&mut self, shape: u64, mut later: impl FnMut(Gc<Payload>)) -> bool {
        let shape = lasting(shape);
        if !self.fits(&shape) { return false; }
        push(&shape.spares, self.object());
        for field in self.fields() { core::ptr::read(field).let_go(&mut later); }
        true
    }

    /// See [`GcPayload::wait_alone`](crate::heap::GcPayload::wait_alone).
    ///
    /// # Safety
    /// As for [`Object::wait`].
    #[inline(always)]
    pub(in crate::managed) unsafe fn wait_alone(&self, shape: u64) -> bool {
        let shape = lasting(shape);
        let plain = self.fields().iter().fold(0, |all, v| all | v.tag()) < abi::REF;
        if !plain || !self.fits(&shape) { return false; }
        push(&shape.spares, self.object());
        true
    }
}

/// Where the [`abi::Spares`] of a shape name a prototype: that lists with a table wait there, see [`Table::is_as_made`].
const LISTED: u64 = 2;

impl Table {
    /// Whether this is still as [`Context::fielded_list`] made it, but for the elements and the values of the fields.
    #[inline(always)]
    fn is_as_made(&self) -> bool {
        let Some(fixed) = &self.fixed else { return false };
        let shape = &*fixed.shape;
        let has = |it: bool| u64::from(it);
        // One test of a sum, where a chain of them would be many branches.
        let other = u64::from(self.kind ^ abi::LIST) | u64::from(self.flags) | u64::from(self.proto.tag())
            | self.direct.shape ^ fixed.shape.address() | (fixed.slots.len() ^ shape.names.len()) as u64
            | has(self.map.0.is_some()) | has(self.rest.0.is_some())
            | has(!self.items.lie_in_place()) | has(self.items.borrows()) | has(!fixed.slots.lie_in_place()) | has(fixed.slots.borrows())
            | has(self.scope) | has(self.separate) | has(self.awaited) | has(self.counted) | has(self.appends) | has(!shape.lasting());
        other == 0
    }

    /// See [`GcPayload::wait`](crate::heap::GcPayload::wait).
    ///
    /// # Safety
    /// As for [`Object::wait`].
    #[inline]
    pub(in crate::managed::dynamic) unsafe fn wait(&mut self, object: *const GcBox<Payload>, mut later: impl FnMut(Gc<Payload>)) -> bool {
        if !self.is_as_made() { return false; }
        let Some(fixed) = &self.fixed else { return false };
        let spares = &fixed.shape.spares;
        if spares.count.get() >= spares.most.get() || spares.proto.get() != LISTED { return false; }
        push(spares, object);
        for value in self.items.iter().chain(fixed.slots.iter()) { core::ptr::read(value).let_go(&mut later); }
        true
    }

    /// Have no elements and fields, without a drop of any.
    fn abandon(&mut self) {
        self.items.abandon();
        if let Some(fixed) = &mut self.fixed { fixed.slots.abandon(); }
    }
}

/// [`plain::room`] of a list that can wait.
#[inline]
fn waiting_room(shape: u64, items: &Items) -> Option<usize> { plain::room(shape, items).filter(|&room| room < LISTS) }

impl Value {
    /// The same of this list.
    fn list_room(&self) -> Option<usize> {
        let payload = self.payload()?.borrow();
        let Kind::Dynamic(Object::List(items)) = &payload.kind else { return None };
        waiting_room(payload.shape, items)
    }
}

/// Have `node` wait if there is room, and count that down in `left`.
///
/// # Safety
/// It is as the others that wait there, and dead.
#[inline(always)]
unsafe fn put_by(spares: &abi::Spares, node: &GcBox<Payload>, left: &mut i64) -> bool {
    if spares.count.get() >= spares.most.get() { return false; }
    push(spares, core::ptr::from_ref(node));
    *left -= 1;
    true
}

/// Give one that waited its owner.
///
/// # Safety
/// It is not in the list any more.
unsafe fn revive(at: *mut GcBox<Payload>) -> Gc<Payload> {
    let word = |offset: usize| at.cast::<u8>().add(offset).cast::<u32>();
    word(abi::STRONG_OFFSET as usize).write(1);
    word(abi::SCRATCH_OFFSET as usize).write(0);
    Gc::from_raw(at)
}

impl Context {
    /// Have objects like `on`, whose last owner goes now, wait.
    pub(in crate::managed::dynamic) fn t_open_spares(&self, on: &Value) {
        let Some(payload) = on.payload().filter(|_| burial() != 0).map(|p| p.borrow()) else { return };
        match &payload.kind {
            Kind::Dynamic(Object::Bare(b)) => self.open_spares(payload.shape, b.proto_key()),
            Kind::Dynamic(Object::List(items)) => if let Some(room) = waiting_room(payload.shape, items) { self.open_lists(room); },
            _ => {}
        }
    }

    fn open_lists(&self, room: usize) {
        self.state().activations.set_lists(&self.state().spares.lists);
        self.open(Like::Room(room), proto_key(&Value::NIL));
    }

    /// What stands for the shape of lists with as much room as `on` (see [`abi::Birth::shape`]).
    pub(super) fn t_lists_like(&self, on: &Value) -> u64 {
        let Some(room) = on.list_room().filter(|_| burial() != 0) else { return 0 };
        (core::ptr::from_ref(&self.state().spares.lists[room]) as usize as u64).wrapping_sub(abi::Spares::AT as u64)
    }

    /// Have objects with the shape at the address `shape` and the prototype that `proto` names wait, if none with that
    /// shape ever did.
    fn open_spares(&self, shape: u64, proto: u64) {
        if lasting(shape).spares.most.get() == 0 { self.open(Like::Shape(lasting(shape).share()), proto); }
    }

    /// Make room for objects that are `like` others, if there never was any.
    fn open(&self, like: Like, proto: u64) {
        if cfg!(feature = "aot-observe") || burial() == 0 { return; }
        let all = &self.state().spares;
        let spares = all.of(&like);
        if spares.most.get() != 0 { return; }
        // Full and of no prototype, which is how it stays where none are kept.
        spares.count.set(1);
        spares.most.set(1);
        let mut kept = all.kept.borrow_mut();
        // Compiled code makes none without fields.
        if matches!(&like, Like::Shape(shape) if shape.names.is_empty() || kept.len() >= SHAPES) || kept.try_reserve(1).is_err() { return; }
        let mut list = Vec::new();
        if list.try_reserve_exact(MOST).is_err() { return; }
        list.resize(MOST, 0);
        let mut list = list.into_boxed_slice();
        spares.list.set(list.as_mut_ptr() as usize as u64);
        spares.proto.set(proto);
        spares.count.set(0);
        spares.most.set(MOST as u32);
        kept.push((like, list));
    }

    /// A list that waited, with room for at least `room` elements, if there is one that fits as well as a new one.
    #[inline]
    pub(super) fn t_waiting_list(&self, room: usize) -> Option<Gc<Payload>> {
        let spares = self.state().spares.lists.get(room)?;
        let left = spares.count.get().checked_sub(1).filter(|_| spares.proto.get() != 0)?;
        spares.count.set(left);
        // SAFETY: as in `drop_spares`. The list only lacks an owner and its length.
        unsafe {
            let at = (spares.list.get() as usize as *const u64).add(left as usize).read() as usize as *mut GcBox<Payload>;
            let list = revive(at);
            if let Kind::Dynamic(Object::List(items)) = &mut list.borrow_mut().kind { items.abandon(); }
            Some(list)
        }
    }

    /// The table of a list with the fields of `shape` that waited, without elements and fields, if there is one with
    /// room for `count` elements. The next one waits if there is none.
    #[inline]
    pub(super) fn t_waiting_fielded(&self, shape: &Rc<Shape>, count: usize) -> Option<(Gc<Payload>, NonNull<Table>)> {
        let spares = &shape.spares;
        if spares.most.get() == 0 { self.open(Like::Shape(shape.clone()), LISTED); }
        let left = spares.count.get().checked_sub(1).filter(|_| spares.proto.get() == LISTED)?;
        // SAFETY: as in `drop_spares`. The list only lacks an owner, its elements and its fields.
        unsafe {
            let at = (spares.list.get() as usize as *const u64).add(left as usize).read() as usize as *mut GcBox<Payload>;
            let Kind::Dynamic(Object::Table(table)) = &mut (*(*at).as_ptr()).kind else { return None };
            if table.items.capacity() < count { return None; }
            table.abandon();
            table.absent.set(0);
            table.absent_at.set(0);
            table.made.set(u32::MAX);
            (table.unnamed, table.looked) = (false, 0);
            let table = NonNull::from(&mut **table);
            spares.count.set(left);
            Some((revive(at), table))
        }
    }

    /// How many objects wait.
    pub(in crate::managed) fn spares(&self) -> i64 {
        let Some(all) = self.dynamic.get().map(|s| &s.spares) else { return 0 };
        let Ok(kept) = all.kept.try_borrow() else { return 0 };
        all.places(&kept).map(|(spares, _)| i64::from(spares.count.get())).sum()
    }

    /// Have garbage of a collection wait, if any `may`, and say which. What is left of the objects that can be made
    /// until the next one is enough for others.
    pub(in crate::managed) fn waits(&self, may: bool) -> impl FnMut(&Stats, &GcBox<Payload>) -> bool + '_ {
        let state = self.dynamic.get().filter(|_| may && burial() != 0);
        let (mut left, mut last) = (None::<i64>, None::<(u64, u64, *const abi::Spares)>);
        #[inline(always)]
        move |stats, node| {
            // Garbage comes in runs of the same shape.
            if let (Some(left), Some((shape, proto, spares))) = (&mut left, last) {
                // SAFETY: a collection does not begin while a box is borrowed.
                let object = unsafe { &*node.as_ptr() };
                let same = |b: &Bare| object.shape == shape && b.proto_key() == proto;
                if *left > 0 && matches!(&object.kind, Kind::Dynamic(Object::Bare(b)) if same(b)) {
                    // SAFETY: those that wait keep their shape, and this one is as the last.
                    return unsafe { put_by(&*spares, node, left) };
                }
            }
            let Some(state) = state else { return false };
            let left = left.get_or_insert_with(|| (stats.garbage as i64).min(Self::growth(stats.marked as i64)) / 4 * 3);
            *left > 0 && self.waits_first(state, node, left, &mut last)
        }
    }

    /// Have the garbage `node` wait, and tell in `last` where others like it do: the shape, prototype and list.
    #[inline(never)]
    fn waits_first(&self, state: &State, node: &GcBox<Payload>, left: &mut i64, last: &mut Option<(u64, u64, *const abi::Spares)>) -> bool {
        // SAFETY: a collection does not begin while a box is borrowed.
        let object = unsafe { &*node.as_ptr() };
        match &object.kind {
            Kind::Dynamic(Object::Bare(b)) => {
                let (proto, key) = (b.prototype(), b.proto_key());
                // What waits keeps its prototype, which can be garbage as well.
                // SAFETY: the slot is there, and has its count until another object gets it.
                if !proto.is_null() && unsafe { &*proto }.gc_unmarked() { return false; }
                let shape = lasting(object.shape);
                let spares = &shape.spares;
                if spares.most.get() == 0 { self.open_spares(object.shape, key); }
                // SAFETY: the object is as the others there.
                let waits = spares.proto.get() == key && unsafe { put_by(spares, node, left) };
                if waits { *last = Some((object.shape, key, core::ptr::from_ref(spares))); }
                waits
            }
            Kind::Dynamic(Object::List(items)) => {
                let Some(room) = waiting_room(object.shape, items) else { return false };
                let spares = &state.spares.lists[room];
                if spares.most.get() == 0 { self.open_lists(room); }
                // SAFETY: as above.
                spares.proto.get() == proto_key(&Value::NIL) && unsafe { put_by(spares, node, left) }
            }
            _ => false,
        }
    }

    /// Give what waits back to the heap.
    pub(in crate::managed) fn drop_spares(&self) {
        let Some(state) = self.dynamic.get() else { return };
        let Ok(kept) = state.spares.kept.try_borrow() else { return };
        // They would come back, and so would a prototype that goes with the last of them.
        for (spares, _) in state.spares.places(&kept) { spares.most.set(0); }
        for (spares, _) in state.spares.places(&kept) {
            while let Some(left) = spares.count.get().checked_sub(1) {
                spares.count.set(left);
                // SAFETY: so many addresses are in the list. Each is of an object that only lacks an owner, which it
                // gets here, and whose fields have no owners.
                unsafe {
                    let at = (spares.list.get() as usize as *const u64).add(left as usize).read() as usize as *mut GcBox<Payload>;
                    let object = revive(at);
                    match &mut object.borrow_mut().kind {
                        Kind::Dynamic(Object::Bare(b)) => b.abandon(),
                        Kind::Dynamic(Object::List(items)) => items.abandon(),
                        Kind::Dynamic(Object::Table(table)) => table.abandon(),
                        _ => {}
                    }
                    drop(object);
                }
            }
        }
        for (spares, list) in state.spares.places(&kept) { spares.most.set(list.len() as u32); }
    }
}

#[cfg(all(test, target_pointer_width = "64", not(feature = "hosted"), not(feature = "aot-observe")))]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    /// What compiled code does with an object whose last owner goes and whose fields own nothing.
    fn wait(on: Value, shape: &Shape) {
        let at = on.handle().unwrap();
        core::mem::forget(on);
        let n = shape.spares.count.get();
        assert!(n < shape.spares.most.get());
        // SAFETY: the object is alive and has one owner, whose value was forgotten, and the list has room.
        unsafe {
            at.cast_mut().cast::<u8>().add(abi::STRONG_OFFSET as usize).cast::<u32>().write(0);
            (shape.spares.list.get() as usize as *mut u64).add(n as usize).write(at as usize as u64);
        }
        shape.spares.count.set(n + 1);
    }

    #[test]
    fn what_waits_goes_back_to_the_heap() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let make = || like(ctx, &proto, Value::int(1));
            let on = make();
            let shape = on.read_table(|t| t.fixed.as_ref().unwrap().shape.share()).unwrap();
            assert_eq!(shape.spares.most.get(), 0);
            ctx.t_open_spares(&on);
            assert_eq!((shape.spares.count.get(), shape.spares.most.get(), shape.spares.proto.get()), (0, MOST as u32, proto_key(&proto)));
            let owners = || proto.payload().unwrap().strong();
            let (live, other) = (ctx.heap.live_objects(), make());
            assert_eq!(owners(), 3);
            wait(on, &shape);
            wait(other, &shape);
            assert_eq!((ctx.heap.live_objects(), owners(), shape.spares.count.get()), (live + 1, 3, 2));
            ctx.drop_spares();
            assert_eq!((ctx.heap.live_objects(), owners(), shape.spares.count.get()), (live - 1, 1, 0));
        });
    }

    /// An object with the prototype `proto` and, as its field, `field`.
    fn like(ctx: &Context, proto: &Value, field: Value) -> Value {
        let mut new = ctx.fielded_table(abi::OBJECT, ctx.t_root(abi::OBJECT).unwrap(), 1).unwrap();
        new.inherit(proto.clone());
        let v = ctx.new_fielded(new);
        ctx.raw_set(&v, ctx.constant(0).clone(), field).unwrap();
        v
    }

    fn waiting(on: &Shape) -> u32 { if on.spares.most.get() > 1 { on.spares.count.get() } else { 0 } }

    #[test]
    fn what_dies_in_the_runtime_waits() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let live = ctx.heap.live_objects();
            ctx.heap.have_wait(false);
            let mut chain = like(ctx, &proto, Value::NIL);
            let shape = chain.read_table(|t| t.fixed.as_ref().unwrap().shape.share()).unwrap();
            ctx.t_open_spares(&chain);
            for _ in 0..4 { chain = like(ctx, &proto, chain); }
            drop(chain);
            assert_eq!((waiting(&shape), ctx.heap.live_objects()), (0, live));
            chain = Value::NIL;
            for _ in 0..5 { chain = like(ctx, &proto, chain); }
            ctx.heap.have_wait(true);
            drop(chain);
            assert_eq!((waiting(&shape), ctx.heap.live_objects(), proto.payload().unwrap().strong()), (5, live + 5, 6));
            // One that somebody else knows of does not.
            let known = like(ctx, &proto, Value::NIL);
            // SAFETY: borrowed from `known`.
            let weak = Gc::downgrade(&core::mem::ManuallyDrop::new(unsafe { Gc::from_raw(known.handle().unwrap()) }));
            drop(known);
            assert_eq!(waiting(&shape), 5);
            assert!(weak.upgrade().is_none());
            drop(weak);
            ctx.heap.have_wait(false);
            ctx.drop_spares();
            assert_eq!((waiting(&shape), ctx.heap.live_objects(), proto.payload().unwrap().strong()), (0, live, 1));
        });
    }

    #[test]
    fn most_of_the_garbage_waits_where_its_prototype_stays() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let live = ctx.heap.live_objects();
            let circles = |proto: &Value| {
                let mut shape = None;
                for _ in 0..8 {
                    let on = like(ctx, proto, Value::NIL);
                    ctx.raw_set(&on, ctx.constant(0).clone(), on.clone()).unwrap();
                    shape = Some(on.read_table(|t| t.fixed.as_ref().unwrap().shape.share()).unwrap());
                }
                shape.unwrap()
            };
            let shape = circles(&proto);
            assert!(ctx.collect_for_allocation(true));
            assert_eq!((waiting(&shape), ctx.heap.live_objects(), proto.payload().unwrap().strong()), (6, live + 6, 7));
            // Memory is short.
            assert!(ctx.collect_for_allocation(false));
            assert_eq!((waiting(&shape), ctx.heap.live_objects(), proto.payload().unwrap().strong()), (0, live, 1));
            let gone = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let shape = circles(&gone);
            ctx.raw_set(&gone, ctx.constant(0).clone(), like(ctx, &gone, Value::NIL)).unwrap();
            drop(gone);
            assert!(ctx.collect_for_allocation(true));
            assert_eq!((waiting(&shape), ctx.heap.live_objects()), (0, live));
        });
    }

    #[test]
    fn what_waits_is_there_once_whatever_else_dies_with_it() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let live = ctx.heap.live_objects();
            // An object and, after it, one of another kind that refers to it.
            let others: [&dyn Fn(&Value) -> Value; 3] = [
                &|on| {
                    let map = ctx.new_table(Table::new(abi::MAP)).unwrap();
                    ctx.raw_set(&map, Value::int(1), on.clone()).unwrap();
                    map
                },
                &|on| ctx.object(Object::Cell(on.clone())).unwrap(),
                &|on| {
                    let f = ctx.new_function(0, 1, ExtrasBox::default()).unwrap();
                    f.change_function(|f| f.upvalues[0] = on.clone()).unwrap();
                    f
                },
            ];
            for (i, other) in others.iter().enumerate() {
                let mut shape = None;
                for _ in 0..4 {
                    let on = like(ctx, &proto, Value::NIL);
                    let other = other(&on);
                    ctx.raw_set(&on, ctx.constant(0).clone(), other).unwrap();
                    shape = Some(on.read_table(|t| t.fixed.as_ref().unwrap().shape.share()).unwrap());
                }
                assert!(ctx.collect_for_allocation(true));
                assert_eq!((waiting(&shape.unwrap()), ctx.heap.live_objects(), proto.payload().unwrap().strong()), (4, live + 4, 5), "{i}");
                ctx.drop_spares();
                assert_eq!((ctx.heap.live_objects(), proto.payload().unwrap().strong()), (live, 1), "{i}");
            }
        });
    }

    #[test]
    fn a_short_list_waits_for_others_of_its_room() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let make = |n: i32| ctx.new_list_of(abi::LIST, (0..n).map(|i| Value::int(i64::from(i) + 7))).unwrap();
            let lists = &ctx.state().spares.lists;
            let on = make(2);
            let room = on.list_room().unwrap();
            assert_eq!((lists[room].most.get(), ctx.state().activations.stack_lists()), (0, 0));
            ctx.t_open_spares(&on);
            assert_eq!((lists[room].count.get(), lists[room].most.get(), lists[room].proto.get()), (0, MOST as u32, 1));
            assert_eq!(ctx.t_lists_like(&on) + abi::Spares::AT as u64, core::ptr::from_ref(&lists[room]) as usize as u64);
            assert_eq!(ctx.state().activations.stack_lists(), lists.as_ptr() as usize as u64);

            let (live, at) = (ctx.heap.live_objects(), on.handle().unwrap());
            // SAFETY: the list is alive, with one owner, whose value was forgotten, and plain elements.
            unsafe {
                core::mem::forget(on);
                at.cast_mut().cast::<u8>().add(abi::STRONG_OFFSET as usize).cast::<u32>().write(0);
                push(&lists[room], at);
            }
            assert_eq!((ctx.spares(), ctx.heap.live_objects()), (1, live));
            // A shorter one can have as much room.
            let next = make(1);
            assert_eq!((next.handle().unwrap(), ctx.spares(), ctx.heap.live_objects()), (at, 0, live));
            assert_eq!((next.exposed_bounds(), next.payload().unwrap().strong()), (Some((1, 1, true)), 1));
            assert_eq!(ctx.raw_get(&next, &Value::int(0)).unwrap().unwrap().as_index(), Some(7));
            drop(next);
            assert_eq!(ctx.heap.live_objects(), live - 1);
        });
    }

    #[test]
    fn lists_that_are_garbage_wait_as_well() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let live = ctx.heap.live_objects();
            let circle = || {
                let on = ctx.new_list_of(abi::LIST, [Value::NIL, Value::int(3)].into_iter()).unwrap();
                ctx.raw_set(&on, Value::int(0), on.clone()).unwrap();
                on.list_room().unwrap()
            };
            let room = [(); 8].map(|()| circle())[0];
            // One with more than elements does not.
            let named = ctx.new_list_of(abi::LIST, [Value::NIL].into_iter()).unwrap();
            ctx.raw_set(&named, Value::int(0), named.clone()).unwrap();
            ctx.t_define(&named, ctx.constant(0), Value::int(1), false).unwrap();
            drop(named);
            assert!(ctx.collect_for_allocation(true));
            let count = || ctx.state().spares.lists[room].count.get();
            assert_eq!((count(), ctx.heap.live_objects()), (6, live + 6));
            ctx.drop_spares();
            assert_eq!((count(), ctx.heap.live_objects()), (0, live));
        });
    }

    #[cfg(feature = "aot-regex")]
    #[test]
    fn a_list_with_fields_waits_as_long_as_it_is_as_it_was_made() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a", "other"], |ctx| {
            let shape = Shape::shared_fields(ctx, abi::LIST, &["a"]).unwrap();
            let make = |elements: i64| {
                let mut new = ctx.fielded_list(&shape, elements as usize).unwrap();
                for i in 0..elements { new.items.push(Value::int(i + 7)); }
                new.fill_all([Value::int(elements)]);
                ctx.new_placed(new)
            };
            let place = |v: &Value| v.handle().unwrap();
            let count = || shape.spares.count.get();
            let on = make(2);
            let live = ctx.heap.live_objects();
            assert_eq!((shape.spares.most.get(), shape.spares.proto.get(), count()), (MOST as u32, LISTED, 0));
            ctx.heap.have_wait(true);
            let at = place(&on);
            drop(on);
            assert_eq!((count(), ctx.heap.live_objects()), (1, live));
            // It has no room for so many.
            let long = make(9);
            assert_eq!((count(), place(&long) != at), (1, true));
            let on = make(1);
            assert_eq!((count(), place(&on), on.payload().unwrap().strong()), (0, at, 1));
            assert_eq!((ctx.length(&on).unwrap(), on.exposed_bounds()), (1, Some((1, 1, false))));
            let field = |of: &Value, i: u32| ctx.raw_get(of, ctx.constant(i)).unwrap().and_then(|v| v.as_index());
            assert_eq!((field(&on, 0), field(&on, 1)), (Some(1), None));
            assert_eq!(ctx.raw_get(&on, &Value::int(0)).unwrap().and_then(|v| v.as_index()), Some(7));

            // What it held loses its owner.
            let held = make(1);
            ctx.raw_set(&on, Value::int(0), held.clone()).unwrap();
            ctx.raw_set(&on, ctx.constant(0).clone(), held.clone()).unwrap();
            drop(on);
            assert_eq!((count(), held.payload().unwrap().strong()), (1, 1));

            let changes: [&dyn Fn(&Value); 5] = [
                &|v| ctx.raw_set(v, ctx.constant(1).clone(), Value::int(1)).unwrap(),
                &|v| v.with_table(|t| { for i in 0..40 { t.items.push(Value::int(i)); } t.expose(); }).unwrap(),
                &|v| drop(ctx.t_delete(v, ctx.constant(0)).unwrap()),
                &|v| v.with_table(|t| { t.flags |= CLOSED; t.expose(); }).unwrap(),
                &|v| v.with_table(|t| { t.proto = held.clone(); t.expose(); }).unwrap(),
            ];
            for (i, change) in changes.iter().enumerate() {
                let on = make(1);
                assert_eq!(count(), 0, "{i}");
                change(&on);
                drop(on);
                assert_eq!(count(), 0, "{i}");
                drop(make(1));
                assert_eq!(count(), 1, "{i}");
            }
            drop((held, long));
            ctx.heap.have_wait(false);
            ctx.drop_spares();
            assert_eq!((count(), ctx.heap.live_objects()), (0, live - 1));
        });
    }

    #[test]
    fn objects_without_fields_do_not_wait() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &[], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.t_open_spares(&on);
            if let Some(shape) = on.read_table(|t| t.fixed.as_ref().map(|f| f.shape.share())).unwrap() {
                assert_eq!((shape.spares.count.get(), shape.spares.most.get(), shape.spares.proto.get()), (1, 1, 0));
            }
        });
    }

    #[test]
    fn an_object_that_takes_no_more_fields_opens_nothing() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let on = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            ctx.raw_set(&on, ctx.constant(0).clone(), Value::int(1)).unwrap();
            on.with_table(|t| { t.flags |= CLOSED; t.expose(); }).unwrap();
            ctx.t_open_spares(&on);
            let shape = on.read_table(|t| t.fixed.as_ref().unwrap().shape.share()).unwrap();
            assert_eq!((shape.spares.most.get(), shape.spares.proto.get()), (0, 0));
            ctx.t_open_spares(&ctx.new_list(abi::LIST, vec![]).unwrap());
            ctx.t_open_spares(&Value::int(1));
        });
    }
}
