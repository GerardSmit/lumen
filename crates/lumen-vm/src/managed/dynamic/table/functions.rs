//! Where a function lies: in the slot of its object as a table does (see [`super::placed`]), with its captures
//! behind it. So a closure is one slot, which compiled code fills itself from an image of another closure with as
//! many captures (see [`abi::CallStack::closures`]). Only more captures than [`abi::CLOSURE_CAPTURES`] have a
//! vector of their own.
use super::births::{marks, Part};
use super::placed::{class_for, FIELDS_AT};
use super::*;
use core::mem::{align_of, offset_of, size_of, ManuallyDrop, MaybeUninit};

/// What compiled code reads of a function comes first.
#[repr(C)]
pub struct Function {
    /// `data` is the address of the captures, which keep their place for the life of the function, or 0
    /// without any.
    pub captures: abi::Direct,
    /// Index in the module image.
    pub index: u32,
    pub upvalues: Items,
    /// Own properties (a prototype object, attributes). NIL until used.
    pub fields: Value,
    pub extras: ExtrasBox,
}

/// What a function has that is not a closure as written. The others read as [`Extras::NONE`].
pub struct Extras {
    /// The bound receiver, or HOLE for an unbound function.
    pub receiver: Value,
    /// Bound leading arguments and the target, when this wraps a function.
    pub target: Value,
    pub arguments: Vec<Value>,
    /// Bound arguments that follow the call's own.
    pub trailing: Vec<Value>,
    /// Default values for the trailing parameters.
    pub defaults: Vec<Value>,
}

impl Extras {
    pub const NONE: Self = Self {
        receiver: Value::HOLE, target: Value::NIL, arguments: Vec::new(), trailing: Vec::new(), defaults: Vec::new(),
    };
}

static NOTHING: Extras = Extras::NONE;

/// The [`Extras`] of a function, in a box from the first change on.
#[derive(Default)]
pub struct ExtrasBox(Option<Box<Extras>>);

impl core::ops::Deref for Function {
    type Target = Extras;
    #[inline]
    fn deref(&self) -> &Extras { match &self.extras.0 { Some(extras) => extras, None => &NOTHING } }
}

impl core::ops::DerefMut for Function {
    fn deref_mut(&mut self) -> &mut Extras { self.extras.0.get_or_insert_with(|| Box::new(Extras::NONE)) }
}

impl Function {
    /// A closure as written: bound to no receiver, target or arguments.
    pub fn unbound(&self) -> bool {
        self.target.is_nil() && self.receiver.tag() == abi::HOLE && self.arguments.is_empty() && self.trailing.is_empty()
    }
    pub(in crate::managed::dynamic) fn direct_index(&self) -> Option<u32> {
        (self.unbound() && self.defaults.is_empty()).then_some(self.index)
    }

    /// Leave all table access counts at zero. The low bits distinguish
    /// a closure from a typed view and from pointers into list storage.
    pub(in crate::managed::dynamic) fn expose(&mut self) -> u64 {
        let length = self.direct_index().zip(u16::try_from(self.upvalues.len()).ok())
            .map_or(0, |(unit, n)| abi::closure_marker(unit, n));
        let data = if self.upvalues.is_empty() { 0 } else { self.upvalues.as_ptr() as usize as u64 };
        self.captures = abi::Direct { data, length, ..abi::Direct::default() };
        core::ptr::from_ref(&self.captures) as usize as u64
    }

    pub(in crate::managed::dynamic) fn edges(&self) -> impl Iterator<Item = &Value> {
        self.upvalues.iter().chain([&self.receiver, &self.target, &self.fields])
            .chain(&self.arguments).chain(&self.trailing).chain(&self.defaults)
    }
}

/// The most captures that lie in a slot.
const MOST: usize = abi::CLOSURE_CAPTURES as usize;
const CAPTURES_AT: usize = FIELDS_AT + size_of::<Function>();

/// The bytes of a slot that a function with `count` captures in it uses.
const fn bytes(count: usize) -> usize { CAPTURES_AT + count * size_of::<Value>() }

const _: () = {
    assert!(offset_of!(Function, captures) == 0);
    assert!(FIELDS_AT.is_multiple_of(align_of::<Function>()) && CAPTURES_AT.is_multiple_of(align_of::<Value>()));
    assert!(TABLE_SLOTS[class_for(bytes(MOST))] >= bytes(MOST));
    assert!(bytes(MOST).is_multiple_of(8));
    assert!(FIELDS_AT + offset_of!(Function, index) == abi::CLOSURE_INDEX as usize);
};

/// What compiled code has to make closures, by the number of their captures.
#[derive(Default)]
pub(in crate::managed::dynamic) struct Closures { records: Vec<abi::Birth>, images: Vec<Vec<Part>> }

impl Context {
    /// The function `index` of the program with `count` captures, which are NIL.
    pub(in crate::managed::dynamic) fn new_function(&self, index: u32, count: usize, extras: ExtrasBox) -> Res<Value> {
        if self.heap.live_objects() >= i64::from(self.limits.0) { let _ = self.poll(); }
        let mut upvalues = Items::new();
        let within = if count <= MOST { count } else { 0 };
        if within != count && upvalues.try_reserve_exact(count).is_err() { return self.exhausted(); }
        let slot = self.claim(class_for(bytes(within)))?;
        // SAFETY: a new slot of a class that is large enough for all of this. It is a complete object before
        // anything can see it, and only the function uses the room for captures.
        let root = unsafe {
            let start = slot.cast::<u8>();
            if within != 0 { upvalues = Items::in_place(NonNull::new_unchecked(start.add(CAPTURES_AT).cast::<Value>()), within); }
            for _ in 0..count { upvalues.push(Value::NIL); }
            let place = NonNull::new_unchecked(start.add(FIELDS_AT).cast::<Function>());
            place.as_ptr().write(Function { captures: abi::Direct::default(), index, upvalues, fields: Value::NIL, extras });
            let view = (*place.as_ptr()).expose();
            slot.write(GcBox::new(Payload {
                view, shape: 0, scratch: GcScratch::new(), length: 0, kind: Kind::Dynamic(Object::Function(InSlot::new(place))),
            }));
            Gc::from_raw(slot)
        };
        Ok(Value::object(root))
    }

    /// A function that calls the target of `extras`.
    pub(in crate::managed::dynamic) fn new_bound(&self, extras: Extras) -> Res<Value> {
        let extras = ExtrasBox(Some(self.boxed(extras)?));
        self.new_function(0, 0, extras)
    }

    /// Let compiled code make the next closures with `count` captures, as many as `made` has, which was made just
    /// now and which nothing else knows of.
    pub(in crate::managed::dynamic) fn t_keep_closure(&self, made: &Value, count: usize) {
        if cfg!(not(target_pointer_width = "64")) || cfg!(feature = "aot-observe") || count > MOST { return; }
        let mut closures = self.state().closures.borrow_mut();
        let Closures { records, images } = &mut *closures;
        if records.get(count).is_some_and(|r| r.image != 0) { return; }
        if records.is_empty() {
            if records.try_reserve_exact(MOST + 1).is_err() || images.try_reserve_exact(MOST + 1).is_err() { return; }
            records.resize(MOST + 1, abi::Birth::default());
            images.resize_with(MOST + 1, Vec::new);
            self.state().activations.set_closures(records);
        }
        let (Some(at), Some(parts)) = (made.handle(), t_image(made, count)) else { return };
        // SAFETY: the value counts an owner of the object, and this handle counts none.
        let source = Gc::slot_source(&ManuallyDrop::new(unsafe { Gc::from_raw(at) }));
        if source.free == 0 || source.link != abi::VIEW_OFFSET as i32 { return; }
        let (marks, mark_bits, line) = marks(&source);
        let (chunk, used_at) = source.used.unwrap_or((0, 0));
        records[count] = abi::Birth {
            image: parts.as_ptr() as usize as u64, at: FIELDS_AT as u32, rest: parts.len() as u32 - abi::Birth::HEAD, line,
            free: source.free as u64, left: source.left as u64, due: source.due as u64, most: u64::from(self.limits.0),
            marks: marks as u64, mark_bits: mark_bits as u64, chunk: chunk as u64, used_at: used_at as u64,
            ..abi::Birth::default()
        };
        images[count] = parts;
    }
}

/// The image of the slot of `closure`, which has `count` captures that are NIL. None if it holds anything.
fn t_image(closure: &Value, count: usize) -> Option<Vec<Part>> {
    let slot = closure.handle()?.cast::<u8>();
    let start = slot as usize;
    let mut moved = [abi::VIEW_OFFSET as usize; 4];
    {
        let payload = closure.payload()?;
        if payload.strong() != 1 { return None; }
        let payload = payload.borrow();
        let Kind::Dynamic(Object::Function(place)) = &payload.kind else { return None };
        let f: &Function = place;
        if f.upvalues.len() != count || f.extras.0.is_some() || f.edges().any(|v| v.payload().is_some()) { return None; }
        let offset = |address: usize| address - start;
        moved[1] = offset(core::ptr::from_ref(place) as usize);
        if count != 0 {
            if !f.upvalues.lie_in_place() { return None; }
            moved[2] = offset(core::ptr::from_ref(&f.captures.data) as usize);
            // The address of the elements comes first there.
            moved[3] = offset(core::ptr::from_ref(&f.upvalues) as usize);
        }
    }
    // SAFETY: the counts of the object are a word at its start.
    if unsafe { slot.cast::<u64>().read() }.to_le() != 1 | 1 << 32 { return None; }
    let mut parts = Vec::new();
    parts.try_reserve_exact(bytes(count) / 8).ok()?;
    for at in (0..bytes(count)).step_by(8) {
        // SAFETY: a part of the slot, and what is no value in it is only copied.
        let word = unsafe { slot.add(at).cast::<MaybeUninit<u64>>().read() };
        parts.push(if moved.contains(&at) {
            // SAFETY: an address, which is there.
            Part { word: MaybeUninit::new(unsafe { word.assume_init() }.wrapping_sub(start as u64)), base: u64::MAX }
        } else {
            Part { word, base: 0 }
        });
    }
    Some(parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::managed::dynamic::image::tests::with_names;

    fn place(v: &Value) -> usize { v.handle().unwrap() as usize }

    #[test]
    fn captures_lie_in_the_closure_and_go_with_it() {
        with_names(Rules::default(), &[], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let (before, live) = (owners(), ctx.heap.live_objects());
            for count in [0, 1, MOST, MOST + 1, 40] {
                let f = ctx.new_function(3, count, ExtrasBox::default()).unwrap();
                assert!(f.with_function(|g| g.unbound() && g.upvalues.len() == count && g.upvalues.iter().all(Value::is_nil)).unwrap());
                let at = f.with_function(|g| (g.captures.data, g.captures.length)).unwrap();
                assert_eq!(at.1, abi::closure_marker(3, count as u16));
                if count == 0 { assert_eq!(at.0, 0); } else {
                    assert_eq!(at.0 as usize == place(&f) + CAPTURES_AT, count <= MOST, "{count}");
                }
                for n in 0..count { f.change_function(|g| g.upvalues[n] = item.clone()).unwrap(); }
                // They keep their place.
                assert_eq!(f.with_function(|g| (g.captures.data, g.captures.length)), Some(at));
                assert_eq!(owners() as usize, before as usize + count);
                drop(f);
                assert_eq!((owners(), ctx.heap.live_objects()), (before, live));
            }
        });
    }

    #[test]
    fn what_is_bound_and_the_properties_go_with_the_function() {
        with_names(Rules::default(), &[], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let owners = || item.payload().unwrap().strong();
            let before = owners();
            let f = ctx.new_bound(Extras { receiver: item.clone(), arguments: alloc::vec![item.clone()], ..Extras::NONE }).unwrap();
            assert_eq!(f.with_function(|g| (g.unbound(), g.captures.length)), Some((false, 0)));
            f.change_function(|g| { g.fields = item.clone(); g.trailing.push(item.clone()); }).unwrap();
            assert_eq!(f.with_function(|g| g.edges().filter(|v| v.same(&item)).count()), Some(4));
            assert_eq!(owners(), before + 4);
            drop(f);
            assert_eq!(owners(), before);
            // Another one in the same slot has none of it.
            let next = ctx.new_function(0, 0, ExtrasBox::default()).unwrap();
            assert!(next.with_function(|g| g.unbound() && g.fields.is_nil() && g.defaults.is_empty()).unwrap());
        });
    }

    #[test]
    fn collecting_a_closure_that_captures_itself_lets_go_of_the_rest() {
        with_names(Rules::default(), &[], |ctx| {
            let item = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            let before = item.payload().unwrap().strong();
            let live = ctx.heap.live_objects();
            let f = ctx.new_function(0, 2, ExtrasBox::default()).unwrap();
            let me = f.clone();
            f.change_function(|g| { g.upvalues[0] = me; g.upvalues[1] = item.clone(); }).unwrap();
            drop(f);
            assert_eq!(ctx.heap.live_objects(), live + 1);
            assert_eq!(ctx.poll(), crate::aot_abi::OK);
            assert_eq!(ctx.heap.live_objects(), live);
            assert_eq!(item.payload().unwrap().strong(), before);
        });
    }

    #[cfg(target_pointer_width = "64")]
    #[test]
    fn an_image_of_a_closure_gives_another_one_like_it() {
        with_names(Rules::default(), &[], |ctx| {
            for count in [0, 1, MOST] {
                let make = || ctx.new_function(5, count, ExtrasBox::default()).unwrap();
                let (one, other) = (make(), make());
                let parts = t_image(&one, count).unwrap();
                assert_eq!(parts.iter().filter(|p| p.base != 0).count(), if count == 0 { 2 } else { 4 });
                let start = place(&other);
                for (n, part) in parts.iter().enumerate().filter(|(_, p)| p.base != 0) {
                    // SAFETY: a word of the other closure, which is an address in both.
                    let (there, word) = unsafe { (((start + n * 8) as *const u64).read(), part.word.assume_init()) };
                    assert_eq!(word.wrapping_add(start as u64), there);
                }
                assert!(t_image(&one, count + 1).is_none());
                let _second = one.clone();
                assert!(t_image(&one, count).is_none());
            }
            let object = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
            assert!(t_image(&object, 0).is_none());
            let f = ctx.new_function(0, 1, ExtrasBox::default()).unwrap();
            f.change_function(|g| g.upvalues[0] = object.clone()).unwrap();
            assert!(t_image(&f, 1).is_none());
            let f = ctx.new_function(0, 0, ExtrasBox::default()).unwrap();
            f.change_function(|g| g.defaults.push(Value::int(1))).unwrap();
            assert!(t_image(&f, 0).is_none());
        });
    }

    #[cfg(all(target_pointer_width = "64", not(feature = "aot-observe")))]
    #[test]
    fn one_record_serves_all_closures_with_as_many_captures() {
        with_names(Rules::default(), &[], |ctx| {
            let images = || ctx.state().closures.borrow().records.iter().map(|r| r.image).collect::<Vec<_>>();
            let keep = |count| ctx.t_keep_closure(&ctx.new_function(1, count, ExtrasBox::default()).unwrap(), count);
            keep(MOST + 1);
            assert!(images().is_empty());
            keep(2);
            let first = images();
            assert_eq!((first.len(), first.iter().filter(|&&i| i != 0).count()), (MOST + 1, 1));
            assert_ne!(first[2], 0);
            keep(2);
            assert_eq!(images(), first);
            keep(0);
            assert!(images()[0] != 0 && images()[2] == first[2]);
        });
    }
}
