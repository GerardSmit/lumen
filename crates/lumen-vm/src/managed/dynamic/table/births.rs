//! What compiled code needs to begin constructions of a class itself (see [`abi::Birth`]): an image of the slot of
//! an instance without fields, and where the heap has slots like it. Kept for the classes that were constructed
//! last, a place each, while what [`Made`] keeps for them holds.
use super::*;
use crate::heap::SlotSource;
use core::mem::{size_of, ManuallyDrop, MaybeUninit};

/// A word of an image, which can be padding, and the mask of the address of the slot that is added to it.
#[derive(Clone, Copy)]
#[repr(C)]
pub(super) struct Part { pub(super) word: MaybeUninit<u64>, pub(super) base: u64 }

const _: () = {
    assert!(size_of::<Part>() == 16);
    assert!(size_of::<Table>().is_multiple_of(8) && abi::RECORD_FIELDS.is_multiple_of(8));
};

/// What a record refers to.
struct Holds {
    class: Value,
    _init: Value,
    _proto: Value,
    _parts: Vec<Part>,
    /// The room for fields that the instances were to have.
    room: u32,
    /// How often another class wanted the place.
    wanted: u32,
}

#[derive(Default)]
pub(in crate::managed::dynamic) struct Births { records: Vec<abi::Birth>, holds: Vec<Option<Holds>> }

impl Births {
    /// Instances that inherit from `proto` get more room from now on.
    pub(super) fn forget(&mut self, proto: &Value) {
        let Some(proto) = proto.handle() else { return };
        for record in self.records.iter_mut().filter(|r| r.proto == proto as usize as u64) { record.class = 0; }
    }
}

/// What gave way to another record, for the caller to drop when nothing is borrowed.
pub(in crate::managed::dynamic) struct Gone(#[allow(dead_code)] Option<Holds>);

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
        if cfg!(not(target_pointer_width = "64")) || cfg!(feature = "aot-observe") { return Gone(None); }
        let module = &self.state().module;
        // There a class can take over calls of it without a change that is counted.
        if core::iter::once(&module.rules).chain(&module.sets).any(|rules| rules.has(Rules::FIELD_ROLES)) { return Gone(None); }
        let (Some(at), Some(proto), true) = (class.handle(), made.proto.handle(), made.init.tag() == abi::REF) else { return Gone(None) };
        let mut births = self.state().births.borrow_mut();
        let Births { records, holds } = &mut *births;
        if records.is_empty() {
            let count = abi::Birth::COUNT as usize;
            if records.try_reserve_exact(count).is_err() || holds.try_reserve_exact(count).is_err() { return Gone(None); }
            records.resize(count, abi::Birth::default());
            holds.resize_with(count, || None);
            self.state().activations.set_births(records);
        }
        let index = abi::Birth::index(at as usize as u64) as usize;
        if let Some(held) = holds[index].as_mut().filter(|_| records[index].class != 0 && records[index].changes == made.changes) {
            if held.class.same(class) {
                if held.room == made.room.get() { return Gone(None); }
            } else {
                held.wanted += 1;
                if held.wanted % 16 != 0 { return Gone(None); }
            }
        }
        let Some((parts, table)) = t_image(object, 0) else { return Gone(None) };
        // SAFETY: the value counts an owner of the object, and this handle counts none.
        let source = match object.handle() { Some(h) => Gc::slot_source(&ManuallyDrop::new(unsafe { Gc::from_raw(h) })), None => return Gone(None) };
        if source.link != abi::VIEW_OFFSET as i32 { return Gone(None); }
        let (marks, mark_bits, line) = marks(&source);
        let (chunk, used_at) = source.used.unwrap_or((0, 0));
        records[index] = abi::Birth {
            class: at as usize as u64, init: made.init.word(), proto: proto as usize as u64, image: parts.as_ptr() as usize as u64,
            changes: made.changes, unit: plan.index, asks: u32::from(plan.reads_target),
            at: table as u32, rest: parts.len() as u32 - abi::Birth::HEAD, line,
            free: source.free as u64, left: source.left as u64, due: source.due as u64, most: u64::from(self.limits.0),
            marks: marks as u64, mark_bits: mark_bits as u64, chunk: chunk as u64, used_at: used_at as u64,
        };
        let new = Holds { class: class.clone(), _init: made.init.clone(), _proto: made.proto.clone(), _parts: parts, room: made.room.get(), wanted: 0 };
        Gone(holds[index].replace(new))
    }
}

/// The image of the slot of `object`, and where in the slot its table is. None unless it is an object with `count`
/// fields, which are no part of the image, that otherwise only refers to its prototype and to itself.
pub(super) fn t_image(object: &Value, count: usize) -> Option<(Vec<Part>, usize)> {
    let slot = object.handle()?.cast::<u8>();
    let start = slot as usize;
    let mut moved = [abi::VIEW_OFFSET as usize; 6];
    let table = {
        let payload = object.payload()?;
        if payload.strong() != 1 { return None; }
        let payload = payload.borrow();
        let Kind::Dynamic(Object::Table(place)) = &payload.kind else { return None };
        let t: &Table = place;
        let f = t.fixed.as_ref()?;
        let plain = t.kind == abi::OBJECT && t.flags == 0 && t.map.0.is_none() && t.rest.0.is_none() && t.items.capacity() == 0;
        let own = f.shape.grows() && f.slots.lie_in_place() && f.slots.len() == count && f.shape.names.len() == count;
        if !plain || !own || t.direct.grown == 0 { return None; }
        let offset = |address: usize| address - start;
        moved[1] = offset(core::ptr::from_ref(place) as usize);
        moved[2] = offset(core::ptr::from_ref(&t.direct.slots) as usize);
        moved[3] = offset(core::ptr::from_ref(&t.direct.writes) as usize);
        moved[4] = offset(core::ptr::from_ref(&t.direct.grown) as usize);
        moved[5] = offset(core::ptr::from_ref(&f.slots) as usize);
        offset(core::ptr::from_ref(t) as usize)
    };
    // SAFETY: the counts of the object are a word at its start.
    if unsafe { slot.cast::<u64>().read() }.to_le() != 1 | 1 << 32 { return None; }
    let head = abi::RECORD_FIELDS as usize;
    let mut parts = Vec::new();
    parts.try_reserve_exact((head + size_of::<Table>()) / 8).ok()?;
    for at in (0..head).chain(table..table + size_of::<Table>()).step_by(8) {
        // SAFETY: both ranges are parts of the slot, and what is no value in them is only copied.
        let word = unsafe { slot.add(at).cast::<MaybeUninit<u64>>().read() };
        parts.push(if moved.contains(&at) {
            // SAFETY: an address, which is there.
            Part { word: MaybeUninit::new(unsafe { word.assume_init() }.wrapping_sub(start as u64)), base: u64::MAX }
        } else {
            Part { word, base: 0 }
        });
    }
    Some((parts, table))
}

#[cfg(all(test, target_pointer_width = "64"))]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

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
                let (parts, table) = t_image(&one, 0).unwrap();
                assert_eq!(parts.iter().filter(|p| p.base != 0).count(), 6);
                assert_eq!(table, other.read_table(|t| core::ptr::from_ref(t) as usize).unwrap() - other.handle().unwrap() as usize);
                let start = other.handle().unwrap() as usize;
                for (n, part) in parts.iter().enumerate().filter(|(_, p)| p.base != 0) {
                    let head = abi::Birth::HEAD as usize;
                    let at = if n < head { n * 8 } else { table + (n - head) * 8 };
                    // SAFETY: a word of the other object, which is an address in both.
                    let (there, word) = unsafe { (((start + at) as *const u64).read(), part.word.assume_init()) };
                    assert_eq!(word.wrapping_add(start as u64), there);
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
