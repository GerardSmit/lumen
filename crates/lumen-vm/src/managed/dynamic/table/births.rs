//! What compiled code needs to begin constructions of a class itself (see [`abi::Birth`]): an image of the slot of
//! an instance without fields, and where the heap has slots like it. Kept for the classes that were constructed
//! last, a place each, while what [`Made`] keeps for them holds.
use super::*;
use crate::heap::SlotSource;
use core::mem::{size_of, ManuallyDrop, MaybeUninit};

/// An image as [`abi::Birth`] has it, in words, of which some can be padding.
pub(super) type Image = Vec<MaybeUninit<u64>>;

const _: () = assert!(size_of::<Table>().is_multiple_of(8) && abi::RECORD_FIELDS.is_multiple_of(8)
    && size_of::<Table>() / 8 >= abi::Birth::LEAST as usize && size_of::<Function>() / 8 >= abi::Birth::LEAST as usize);

/// The image of a slot whose words before the fields and the `bytes` bytes at the offset `at` are all there is in it.
/// At the offsets `moved` are addresses in the slot.
///
/// # Safety
/// These are parts of the slot, which nothing changes meanwhile.
pub(super) unsafe fn image_of(slot: *const u8, at: usize, bytes: usize, moved: &[usize]) -> Option<Image> {
    let mut image = Image::new();
    image.try_reserve_exact((abi::Birth::MOVED + abi::Birth::HEAD) as usize + bytes / 8).ok()?;
    let first = *moved.first()?;
    for &place in moved.iter().chain(core::iter::repeat(&first)).take(abi::Birth::MOVED as usize) {
        // SAFETY: an address, which is there.
        let held = unsafe { slot.add(place).cast::<u64>().read() }.wrapping_sub(slot as usize as u64);
        let mut pair = [0; 8];
        pair[..4].copy_from_slice(&(place as u32).to_ne_bytes());
        pair[4..].copy_from_slice(&u32::try_from(held).ok()?.to_ne_bytes());
        image.push(MaybeUninit::new(u64::from_ne_bytes(pair)));
    }
    for at in (0..abi::RECORD_FIELDS as usize).chain(at..at + bytes).step_by(8) {
        // SAFETY: both ranges are parts of the slot, and what is no value in them is only copied.
        image.push(unsafe { slot.add(at).cast::<MaybeUninit<u64>>().read() });
    }
    Some(image)
}

/// What a record refers to.
struct Holds {
    class: Value,
    _init: Value,
    _proto: Value,
    _image: Image,
    /// The room for fields that the instances were to have.
    room: u32,
    /// How often another class wanted the place.
    wanted: u32,
}

#[derive(Default)]
pub(in crate::managed::dynamic) struct Births {
    records: Vec<abi::Birth>,
    holds: Vec<Option<Holds>>,
    /// What gave way to records of other classes since a change was counted for that. Compiled code goes by the address
    /// of a class for as long as none is counted, so none of these may die before.
    replaced: Vec<Holds>,
}

const MOST_REPLACED: usize = 64;

impl Births {
    /// Instances that inherit from `proto` get more room from now on.
    pub(super) fn forget(&mut self, proto: &Value) {
        let Some(proto) = proto.handle() else { return };
        for record in self.records.iter_mut().filter(|r| r.proto == proto as usize as u64) { record.class = 0; }
    }
}

/// What gave way to another record, for the caller to drop when nothing is borrowed.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Gone(#[allow(dead_code)] Vec<Holds>);

/// Where the marks for new objects and the bits of their numbers are, and how far an address is shifted.
pub(super) fn marks(source: &SlotSource) -> (usize, usize, u32) {
    #[cfg(feature = "hosted")]
    return (source.marks.0, source.marks.1, source.line);
    #[cfg(not(feature = "hosted"))]
    { let _ = source; (0, 0, 0) }
}

impl Context {
    /// Let compiled code begin the next constructions of `class`, where `object` is an instance that was made just
    /// now, for which `made` holds, and that nothing else knows of.
    pub(in crate::managed::dynamic) fn t_keep_birth(&self, class: &Value, made: &Made, plan: &Plan, object: &Value) -> Gone {
        if cfg!(not(target_pointer_width = "64")) || cfg!(feature = "aot-observe") { return Gone::default(); }
        let module = &self.state().module;
        // There a class can take over calls of it without a change that is counted.
        if core::iter::once(&module.rules).chain(&module.sets).any(|rules| rules.has(Rules::FIELD_ROLES)) { return Gone::default(); }
        let (Some(at), Some(proto), true) = (class.handle(), made.proto.handle(), made.init.tag() == abi::REF) else { return Gone::default() };
        let mut births = self.state().births.borrow_mut();
        let Births { records, holds, replaced } = &mut *births;
        if records.is_empty() {
            let count = abi::Birth::COUNT as usize;
            if records.try_reserve_exact(count).is_err() || holds.try_reserve_exact(count).is_err() { return Gone::default(); }
            records.resize(count, abi::Birth::default());
            holds.resize_with(count, || None);
            self.state().activations.set_births(records);
        }
        let index = abi::Birth::index(at as usize as u64) as usize;
        if let Some(held) = holds[index].as_mut().filter(|_| records[index].class != 0 && records[index].changes == made.changes) {
            if held.class.same(class) {
                if held.room == made.room.get() { return Gone::default(); }
            } else {
                held.wanted += 1;
                if held.wanted % 16 != 0 { return Gone::default(); }
            }
        }
        let Some(image) = t_image(object, 0) else { return Gone::default() };
        // SAFETY: the value counts an owner of the object, and this handle counts none.
        let source = match object.handle() { Some(h) => Gc::slot_source(&ManuallyDrop::new(unsafe { Gc::from_raw(h) })), None => return Gone::default() };
        if source.link != abi::VIEW_OFFSET as i32 { return Gone::default(); }
        let (marks, mark_bits, line) = marks(&source);
        let (chunk, used_at) = source.used.unwrap_or((0, 0));
        records[index] = abi::Birth {
            class: at as usize as u64, init: made.init.word(), proto: proto as usize as u64, image: image.as_ptr() as usize as u64,
            changes: made.changes, unit: plan.index, asks: u32::from(plan.reads_target),
            at: 0, rest: 0, line,
            free: source.free as u64, left: source.left as u64, due: source.due as u64, most: u64::from(self.limits.0),
            marks: marks as u64, mark_bits: mark_bits as u64, chunk: chunk as u64, used_at: used_at as u64, ..abi::Birth::default()
        };
        let new = Holds { class: class.clone(), _init: made.init.clone(), _proto: made.proto.clone(), _image: image, room: made.room.get(), wanted: 0 };
        match holds[index].replace(new) {
            Some(old) if old.class.same(class) => Gone(alloc::vec![old]),
            Some(old) => {
                replaced.push(old);
                if replaced.len() < MOST_REPLACED { return Gone::default(); }
                changed();
                Gone(core::mem::take(replaced))
            }
            None => Gone::default(),
        }
    }
}

/// The image of `object`, unless it needs a table or has not `count` fields, which are no part of the image.
pub(super) fn t_image(object: &Value, count: usize) -> Option<Image> {
    let slot = only(object)?;
    // The borrow ends here, since the image has the counts of the object as well.
    if !matches!(&object.payload()?.borrow().kind, Kind::Dynamic(Object::Bare(b)) if b.count() == count) { return None; }
    let mut image = Image::new();
    image.try_reserve_exact((abi::Birth::MOVED + abi::Birth::HEAD) as usize).ok()?;
    image.resize(abi::Birth::MOVED as usize, MaybeUninit::new(0));
    for at in 0..abi::Birth::HEAD as usize {
        // SAFETY: the words before the fields are the object, and what is no value in them is only copied.
        image.push(unsafe { slot.cast::<MaybeUninit<u64>>().add(at).read() });
    }
    Some(image)
}

/// The slot of an object that nothing but `object` knows of.
fn only(object: &Value) -> Option<*const u8> {
    let slot = object.handle()?.cast::<u8>();
    // SAFETY: the counts of the object are a word at its start.
    (unsafe { slot.cast::<u64>().read() }.to_le() == 1 | 1 << 32).then_some(slot)
}

/// The image of the slot of a list or tuple, and where in the slot its table is. None unless it has `count` elements,
/// which are no part of the image and lie in the slot, and otherwise only refers to itself.
pub(super) fn t_list_image(object: &Value, count: usize) -> Option<(Image, usize)> {
    image_with(object, |t| {
        let plain = matches!(t.kind, abi::LIST | abi::TUPLE) && t.flags == 0 && t.map.0.is_none() && t.rest.0.is_none() && t.fixed.is_none();
        if !plain || !t.proto.is_nil() || !t.items.lie_in_place() || t.items.len() != count { return None; }
        let length = (t.direct.length != 0).then(|| address(&t.direct.length));
        Some([address(&t.direct.data), address(&t.items)].into_iter().chain(length).collect())
    })
}

fn address<T>(place: &T) -> usize { core::ptr::from_ref(place) as usize }

/// The image of the slot of `object`, where `places` accepts its table and says at which addresses of it are others of
/// the slot, and where in the slot the table is.
fn image_with(object: &Value, places: impl FnOnce(&Table) -> Option<Vec<usize>>) -> Option<(Image, usize)> {
    let slot = only(object)?;
    let start = slot as usize;
    let mut moved = alloc::vec![abi::VIEW_OFFSET as usize];
    let table = {
        let payload = object.payload()?.borrow();
        let Kind::Dynamic(Object::Table(_, place)) = &payload.kind else { return None };
        let t: &Table = place;
        moved.extend(core::iter::once(place.held_at()).chain(places(t)?).map(|at| at - start));
        debug_assert!(moved.len() <= abi::Birth::MOVED as usize);
        address(t) - start
    };
    // SAFETY: the table is a part of the slot, and nothing else knows of the object.
    Some((unsafe { image_of(slot, table, size_of::<Table>(), &moved) }?, table))
}

#[cfg(all(test, target_pointer_width = "64"))]
pub(super) mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    /// How many addresses the image has, which are those that `other` has at the same places.
    pub(in crate::managed::dynamic::table) fn moved(image: &Image, other: &Value) -> usize {
        let start = other.handle().unwrap() as usize;
        let mut places = Vec::new();
        for pair in &image[..abi::Birth::MOVED as usize] {
            // SAFETY: a pair, and a word of the other object, which is an address in both.
            let (pair, there) = unsafe {
                let pair = pair.assume_init();
                (pair, ((start + (pair as u32) as usize) as *const u64).read())
            };
            assert_eq!(there, start as u64 + (pair >> 32));
            places.push(pair as u32);
        }
        places.sort_unstable();
        places.dedup();
        places.len()
    }

    #[test]
    fn an_image_of_an_object_gives_another_one_like_it() {
        with_names(Rules::FIELDS_ARE_KEYS.with(Rules::TEXT_KEYS), &["a"], |ctx| {
            let root = ctx.t_root(abi::OBJECT).unwrap().clone();
            let proto = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let make = |room| {
                let mut new = ctx.fielded_table(abi::OBJECT, &root, room).unwrap();
                new.proto = proto.clone();
                ctx.new_fielded(new).unwrap()
            };
            for room in [2, 8] {
                let (one, other) = (make(room), make(room));
                let image = t_image(&one, 0).unwrap();
                assert_eq!(image.len() as u32, abi::Birth::MOVED + abi::Birth::HEAD);
                for (at, word) in image[abi::Birth::MOVED as usize..].iter().enumerate() {
                    // The tag of the payload and the one of the object in it have padding behind them, and nothing uses
                    // what is left of the payload behind what such an object says.
                    if matches!(at, 4 | 5 | 8 | 9) { continue; }
                    // SAFETY: a word at the start of the object, of which the others are numbers.
                    let there = unsafe { other.handle().unwrap().cast::<u64>().add(at).read() };
                    assert_eq!(unsafe { word.assume_init() }, there);
                }
            }
            let shared = make(2);
            let _second = shared.clone();
            assert!(t_image(&shared, 0).is_none());
            let filled = make(2);
            ctx.raw_set(&filled, ctx.constant(0).clone(), Value::int(1)).unwrap();
            assert!(t_image(&filled, 0).is_none());
            let closed = make(2);
            closed.with_table(|t| t.flags |= CLOSED).unwrap();
            assert!(t_image(&closed, 0).is_none());
            assert!(t_image(&ctx.new_list(abi::LIST, vec![]).unwrap(), 0).is_none());
        });
    }
}
