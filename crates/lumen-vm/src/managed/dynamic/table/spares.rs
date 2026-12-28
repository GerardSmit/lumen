//! Objects that died and wait to be others with the same shape and prototype (see [`abi::Spares`]). Compiled code puts
//! them there and takes them away. Here the shapes get their room for that, when the first object with one dies, and
//! the heap gets back what waits, before it is asked what is alive.
use super::*;
use crate::heap::{Profile, PROFILE, STRONG_STICKY};

/// How many objects wait for each shape, and for how many shapes any do.
const MOST: usize = if ROOMY { 4096 } else { 8 };
const SHAPES: usize = if ROOMY { 64 } else { 8 };
/// Every heap without a host has a small [`PROFILE`], also on machines with much memory.
const ROOMY: bool = cfg!(target_pointer_width = "64") && !matches!(PROFILE, Profile::Minimal);

const _: () = assert!(core::mem::offset_of!(Shape, spares) == abi::Spares::AT as usize);

/// The shapes for which objects can wait.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Spares { kept: RefCell<Vec<(Rc<Shape>, Box<[u64]>)>> }

impl Table {
    /// The shape of an object that can wait, by the [`abi::RECORD_SHAPE`] of the object.
    #[inline(always)]
    fn spared(&self, shape: u64) -> Option<&Shape> {
        self.record(shape)?;
        // SAFETY: the table has the shape, so it is alive.
        self.fixed.as_ref().filter(|f| f.shape.0 & abi::GROWN_LASTING != 0).map(|f| unsafe { &*f.shape.pointer() })
    }

    /// Whether there is room for one more like this among those that wait for `shape`.
    #[inline(always)]
    fn fits(&self, shape: &Shape) -> bool {
        shape.spares.count.get() < shape.spares.most.get() && shape.spares.proto.get() == self.direct.proto
    }

    /// See [`GcPayload::wait`](crate::heap::GcPayload::wait).
    ///
    /// # Safety
    /// As for [`Object::wait`].
    #[inline(always)]
    pub(in crate::managed::dynamic) unsafe fn wait(&mut self, shape: u64, mut later: impl FnMut(Gc<Payload>)) -> bool {
        let Some(shape) = self.spared(shape).filter(|s| self.fits(s)) else { return false };
        let (spares, n) = (&shape.spares, shape.spares.count.get());
        spares.count.set(n + 1);
        let fields: *const [Value] = &self.fixed.as_ref().unwrap_unchecked().slots[..];
        let object = fields.cast::<u8>() as usize as u64 - abi::RECORD_FIELDS as u64;
        (spares.list.get() as usize as *mut u64).add(n as usize).write(object);
        self.direct.own_native = 0;
        for i in 0..fields.len() { fields.cast::<Value>().add(i).read().let_go(&mut later); }
        true
    }
}

impl Context {
    /// Have objects like `on`, whose last owner goes now, wait.
    pub(in crate::managed::dynamic) fn t_open_spares(&self, on: &Value) {
        let Some(shape) = on.payload().map(|p| p.borrow().shape) else { return };
        on.read_table(|t| self.open_spares(t, shape));
    }

    /// Have objects like the one with the table `t` and the [`abi::RECORD_SHAPE`] `shape` wait, if there never was
    /// one before.
    fn open_spares(&self, t: &Table, shape: u64) {
        if cfg!(feature = "aot-observe") || burial() == 0 || t.spared(shape).is_none_or(|s| s.spares.most.get() != 0) { return; }
        let Some(shape) = t.fixed.as_ref().map(|f| f.shape.share()) else { return };
        // Full and of no prototype, which is how it stays where none are kept.
        shape.spares.count.set(1);
        shape.spares.most.set(1);
        let mut kept = self.state().spares.kept.borrow_mut();
        let mut list = Vec::new();
        // Compiled code makes none without fields.
        if shape.names.is_empty() || kept.len() == SHAPES || kept.try_reserve(1).is_err() || list.try_reserve_exact(MOST).is_err() { return; }
        list.resize(MOST, 0);
        let mut list = list.into_boxed_slice();
        shape.spares.list.set(list.as_mut_ptr() as usize as u64);
        shape.spares.proto.set(t.direct.proto);
        shape.spares.count.set(0);
        shape.spares.most.set(MOST as u32);
        kept.push((shape, list));
    }

    /// How many objects wait.
    pub(in crate::managed) fn spares(&self) -> i64 {
        let Some(Ok(kept)) = self.dynamic.get().map(|s| s.spares.kept.try_borrow()) else { return 0 };
        kept.iter().map(|(shape, _)| i64::from(shape.spares.count.get())).sum()
    }

    /// Which of the garbage of a collection waits, if any `may`. What is left of the objects that can be made until
    /// the next one is enough for others.
    pub(in crate::managed) fn waits(&self, may: bool) -> impl FnMut(&Stats, &GcBox<Payload>) -> bool + '_ {
        let mut count = 0;
        move |stats, node| {
            let most = (stats.garbage as i64).min(Self::growth(stats.marked as i64)) / 4 * 3;
            if !may || count >= most || self.dynamic.get().is_none() { return false; }
            // SAFETY: a collection does not begin while a box is borrowed.
            let object = unsafe { &*node.as_ptr() };
            let Kind::Dynamic(Object::Table(t)) = &object.kind else { return false };
            let (Some(shape), Some((_, proto))) = (t.spared(object.shape), t.record(object.shape)) else { return false };
            // What waits keeps its prototype, which can be garbage as well.
            // SAFETY: the slot is there, and has its count until another object gets it.
            if !proto.is_null() && unsafe { &*proto }.strong() == STRONG_STICKY { return false; }
            if shape.spares.most.get() == 0 { self.open_spares(t, object.shape); }
            let fits = t.fits(shape);
            count += i64::from(fits);
            fits
        }
    }

    /// Give what waits back to the heap.
    pub(in crate::managed) fn drop_spares(&self) {
        let Some(state) = self.dynamic.get() else { return };
        let Ok(kept) = state.spares.kept.try_borrow() else { return };
        // They would come back, and so would a prototype that goes with the last of them.
        for (shape, _) in kept.iter() { shape.spares.most.set(0); }
        for (shape, _) in kept.iter() {
            while let Some(left) = shape.spares.count.get().checked_sub(1) {
                shape.spares.count.set(left);
                // SAFETY: so many addresses are in the list. Each is of an object that only lacks an owner, which it
                // gets here, and whose fields have no owners.
                unsafe {
                    let at = (shape.spares.list.get() as usize as *const u64).add(left as usize).read() as usize as *mut GcBox<Payload>;
                    at.cast::<u8>().add(abi::STRONG_OFFSET as usize).cast::<u32>().write(1);
                    let object = Gc::from_raw(at);
                    if let Kind::Dynamic(Object::Table(t)) = &mut object.borrow_mut().kind {
                        if let Some(f) = &mut t.fixed { f.slots.abandon(); }
                    }
                    drop(object);
                }
            }
        }
        for (shape, list) in kept.iter() { shape.spares.most.set(list.len() as u32); }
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
            let make = || {
                let v = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
                ctx.t_set_prototype(&v, proto.clone()).unwrap();
                ctx.raw_set(&v, ctx.constant(0).clone(), Value::int(1)).unwrap();
                v
            };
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
        let v = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
        ctx.t_set_prototype(&v, proto.clone()).unwrap();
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
