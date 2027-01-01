//! Where a function lies: in the slot of its object as a table does (see [`super::placed`]), with its captures
//! behind it. So a closure is one slot, which compiled code fills itself from an image of another closure with as
//! many captures (see [`abi::CallStack::closures`]). Only more captures than [`abi::CLOSURE_CAPTURES`] have a
//! vector of their own.
use super::births::{image_of, Image};
use super::placed::{class_for, FIELDS_AT};
use super::*;
use core::mem::{align_of, offset_of, size_of, MaybeUninit};

/// What compiled code reads of a function comes first.
#[repr(C)]
pub struct Function {
    /// `data` is the address of the captures, which keep their place for the life of the function, or 0
    /// without any.
    pub captures: abi::Direct,
    /// Index in the module image.
    pub index: u32,
    /// Own properties (a prototype object, attributes). NIL until used.
    pub fields: Value,
    pub upvalues: Items,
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
    /// The typed views that constructing it makes.
    pub views: Option<Views>,
    /// Its name starts with `bound`.
    pub told: bool,
}

/// See [`abi::Intrinsic::TypedConstructs`].
#[derive(Clone)]
pub struct Views {
    /// An `ELEM_*` code.
    pub kind: i64,
    pub flags: u32,
    pub proto: Value,
}

impl Extras {
    pub const NONE: Self = Self {
        receiver: Value::HOLE, target: Value::NIL, arguments: Vec::new(), trailing: Vec::new(), defaults: Vec::new(), views: None, told: false,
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
            .chain(&self.arguments).chain(&self.trailing).chain(&self.defaults).chain(self.views.iter().map(|v| &v.proto))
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
    assert!(FIELDS_AT + offset_of!(Function, fields) == abi::CLOSURE_FIELDS as usize);
};

impl Context {
    /// The function `index` of the program with `count` captures, which are NIL.
    pub(in crate::managed::dynamic) fn new_function(&self, index: u32, count: usize, extras: ExtrasBox) -> Res<Value> {
        let mut upvalues = Items::new();
        let within = if count <= MOST { count } else { 0 };
        if within != count { self.try_storage(|| upvalues.try_reserve_exact(count).ok())?; }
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

    /// The library method `name` of the function `on`, when it has no property of that name. What tells functions with
    /// other properties apart is kept for call site `site`.
    pub(in crate::managed::dynamic) fn t_function_site(&self, site: usize, on: &Value, name: &Value) -> Option<Value> {
        if self.rules().has(Rules::FIELD_ROLES) || on.tag() != abi::NATIVE && on.with_function(|_| ()).is_none() { return None; }
        let fields = on.with_function(|f| f.fields.clone()).filter(|fields| !fields.is_nil());
        let shape = match &fields {
            Some(fields) => Some(fields.read_table(|t| {
                let lacks = t.fixed.as_ref().is_some_and(|f| !f.shape.names.iter().any(|n| n.same(name)));
                (lacks && t.shaped_alone() && t.proto.is_nil()).then_some(t.direct.shape)
            }).flatten()?),
            None => None,
        };
        let id = self.t_method_word(on, name).ok()?.filter(|word| word & abi::PROPERTY == 0)?;
        let method = Value::native_method(id);
        if let Some(shape) = shape {
            self.install_method(site, MethodSite { shape, key: abi::FUNCTION_PROTO, function: method.clone(), passes: 1, ..MethodSite::default() });
        }
        Some(method)
    }

    /// Let compiled code make the next closures with `count` captures, as many as `made` has, which was made just
    /// now and which nothing else knows of.
    pub(in crate::managed::dynamic) fn t_keep_closure(&self, made: &Value, count: usize) {
        if !cfg!(all(feature = "aot-lib-quick", target_pointer_width = "64")) || cfg!(feature = "aot-observe") || count > MOST { return; }
        let mut closures = self.state().closures.borrow_mut();
        if closures.has(count) { return; }
        let Some(image) = t_image(made, count) else { return };
        if closures.keep(count, MOST + 1, self.limits.0, made, image, FIELDS_AT) { self.state().activations.set_closures(closures.records()); }
    }
}

/// The image of the slot of `closure`, which has `count` captures that are NIL. None if it holds anything.
fn t_image(closure: &Value, count: usize) -> Option<Image> {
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
    if unsafe { slot.cast::<u64>().read() } != 1 | 1 << 32 { return None; }
    // SAFETY: what the function uses of the slot, and nothing else knows of the closure.
    unsafe { image_of(slot, FIELDS_AT, bytes(count) - FIELDS_AT, &moved) }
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
                assert_eq!(super::super::births::tests::moved(&t_image(&one, count).unwrap(), &other), if count == 0 { 2 } else { 4 });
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
            let images = || ctx.state().closures.borrow().records().iter().map(|r| r.image).collect::<Vec<_>>();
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
