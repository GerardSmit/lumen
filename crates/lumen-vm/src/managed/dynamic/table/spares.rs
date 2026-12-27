//! Objects that died and wait to be others with the same shape and prototype (see [`abi::Spares`]). Compiled code puts
//! them there and takes them away. Here the shapes get their room for that, when the first object with one dies, and
//! the heap gets back what waits, before it is asked what is alive.
use super::*;
use crate::heap::{Profile, PROFILE};

/// How many objects wait for each shape, and for how many shapes any do.
const MOST: usize = match PROFILE { Profile::Standard => 128, _ => 8 };
const SHAPES: usize = match PROFILE { Profile::Standard => 64, _ => 8 };

const _: () = assert!(core::mem::offset_of!(Shape, spares) == abi::Spares::AT as usize);

/// The shapes for which objects can wait.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Spares { kept: RefCell<Vec<(Rc<Shape>, Box<[u64]>)>> }

impl Context {
    /// Have compiled code keep objects like `on`, whose last owner goes now.
    pub(in crate::managed::dynamic) fn t_open_spares(&self, on: &Value) {
        if cfg!(feature = "aot-observe") || burial() == 0 { return; }
        let shape = on.read_table(|t| {
            let f = t.fixed.as_ref().filter(|f| t.direct.grown != 0 && f.slots.lie_in_place() && f.shape.lasting() && f.shape.spares.most.get() == 0)?;
            // Compiled code makes none without fields.
            Some((f.shape.share(), if f.slots.is_empty() { 0 } else { t.direct.proto }))
        });
        let Some(Some((shape, proto))) = shape else { return };
        // Full and of no prototype, which is how it stays where none are kept.
        shape.spares.count.set(1);
        shape.spares.most.set(1);
        let mut kept = self.state().spares.kept.borrow_mut();
        let mut list = Vec::new();
        if proto == 0 || kept.len() == SHAPES || kept.try_reserve(1).is_err() || list.try_reserve_exact(MOST).is_err() { return; }
        list.resize(MOST, 0);
        let mut list = list.into_boxed_slice();
        shape.spares.list.set(list.as_mut_ptr() as usize as u64);
        shape.spares.proto.set(proto);
        shape.spares.count.set(0);
        shape.spares.most.set(MOST as u32);
        kept.push((shape, list));
    }

    /// Give what waits back to the heap.
    pub(in crate::managed) fn drop_spares(&self) {
        let Some(state) = self.dynamic.get() else { return };
        let Ok(kept) = state.spares.kept.try_borrow() else { return };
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
