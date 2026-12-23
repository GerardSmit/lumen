//! The objects of constructors: what a unit knows of all that have one prototype, and those that native
//! code has not made yet.

use std::cell::{Cell, OnceCell};
use std::mem::offset_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use lumen_codegen::ir::{AliasClass, MemFlags};
use lumen_codegen::{Block, FunctionBuilder, IntCC, MemKind, Type, Value as IrValue};
use lumen_vm::bytecode::jit::{Known, RecordBy, RecordField, RecordFill, RecordKind, RecordMake, Steady, MOST_VALUES};
use lumen_vm::bytecode::Insn;

use super::super::mem::RECORD_WRITES;
use super::super::records::{given, handle_of, record_busy};
use super::super::{PTR, PTR_MEM, TAG_OBJ};
use super::{cmp_imm, guard, object_of, place, Pin, Placed, Shaped, View};
use crate::bytecode::ctor_plan::{self, CtorPlan, PlanSrc};
use crate::bytecode::shared::lang::{field_text, site_ways, JsLang};
use crate::bytecode::{IcState, IC_CREATE};
use crate::fasthash::FastMap;
use crate::interpreter::Interp;
use crate::value::{facts, Callable, Gc, Object, PackedValue, Property, Props, Specimen, Value, WeakGc, INLINE_PROPS_MAX, SHAPE_NEAR, SHAPE_PLACE};

/// The objects with one prototype.
pub(super) struct Family {
    /// The word of the prototype, which the unit keeps.
    proto: u64,
    /// The number of the place that makes them, if it has one, and how many properties they get in the
    /// end, as far as that was seen.
    room: (u8, usize),
    /// How one without properties is placed.
    empty: Option<Rc<Placed>>,
    /// What they inherit, once all functions of the unit were looked at.
    names: OnceCell<FastMap<Box<str>, Inherits>>,
}

/// What a name is of an object that has no property of that name itself.
struct Inherits {
    /// What reading it gives.
    value: Option<Steady>,
    /// A store gives the object the property.
    creates: bool,
}

#[derive(Clone, PartialEq)]
struct Key {
    name: Rc<str>,
    private: bool,
}

/// The shape of objects: its handle, zero until something found it, and its id in the upper half.
#[repr(C)]
#[derive(Default)]
struct ShapeCell {
    handle: AtomicU64,
    id: AtomicU64,
}

impl ShapeCell {
    fn of(shape: Option<(u32, usize)>) -> Rc<ShapeCell> {
        let cell = ShapeCell::default();
        if let Some(shape) = shape {
            cell.set(shape);
        }
        Rc::new(cell)
    }

    fn get(&self) -> Option<(u32, usize)> {
        let handle = self.handle.load(Ordering::Acquire);
        (handle != 0).then(|| ((self.id.load(Ordering::Relaxed) >> 32) as u32, handle as usize))
    }

    fn set(&self, (id, handle): (u32, usize)) {
        self.id.store(u64::from(id) << 32, Ordering::Relaxed);
        self.handle.store(handle as u64, Ordering::Release);
    }

    /// The shape for `count` values in native code, from here unless it is known.
    fn emit(self: &Rc<Self>, fb: &mut FunctionBuilder, pins: &mut Vec<Pin>, count: usize, miss: Block) -> Shaped {
        let near = |id: u64| (id | u64::from(SHAPE_NEAR) << 32) as i64;
        if let Some((id, handle)) = self.get() {
            let handle = fb.iconst(PTR, handle as i64);
            return Shaped { handle, id: fb.iconst(Type::I64, near(u64::from(id) << 32)), count };
        }
        pins.push(self.clone());
        let at = fb.iconst(PTR, Rc::as_ptr(self) as i64);
        let flags = MemFlags::DEFAULT.notrap();
        let handle = fb.load_with(PTR_MEM, at, offset_of!(ShapeCell, handle) as i32, flags);
        let known = cmp_imm(fb, IntCC::Ne, PTR, handle, 0);
        guard(fb, known, miss);
        let id = fb.load_with(MemKind::I64, at, offset_of!(ShapeCell, id) as i32, flags);
        let mark = fb.iconst(Type::I64, near(0));
        Shaped { handle, id: fb.binary(lumen_codegen::BinaryOp::Bor, id, mark), count }
    }
}

/// Ordinary objects of a [`Family`] that have these properties, all plain data, in this order.
struct Instances {
    family: Rc<Family>,
    keys: Vec<Key>,
    shape: Rc<ShapeCell>,
    /// Keeps the values that the constructor itself gives.
    _plan: Option<Rc<Rc<CtorPlan>>>,
}

impl Instances {
    /// The shape, on the engine's thread.
    fn shape(&self) -> Option<(u32, usize)> {
        self.shape.get().or_else(|| {
            let mut props = Props::new();
            for key in &self.keys {
                props.insert(&*key.name, Property::plain(Value::Undefined));
            }
            let id = props.shape_of_keys();
            let (handle, _) = crate::value::jit_shared_shape(id)?;
            self.shape.set((id, handle));
            Some((id, handle))
        })
    }

    fn object(&self, values: impl ExactSizeIterator<Item = Value>) -> Value {
        let proto = object_of(self.family.proto).expect("the unit keeps it");
        let (site, room) = self.family.room;
        let shape = if values.len() == 0 || values.len() > INLINE_PROPS_MAX { None } else { self.shape() };
        let o = match shape {
            Some(shape) => Object::new_shaped(proto, shape, (site, room), values),
            None => {
                let o = Object::new_with_capacity(Some(proto), room.max(values.len()));
                for (key, v) in self.keys.iter().zip(values) {
                    o.borrow_mut().props.insert(&*key.name, Property::plain(v));
                }
                o
            }
        };
        ctor_plan::hide(&o, self.keys.iter().map(|key| key.private));
        Value::Obj(o)
    }

    /// The shape that a store with these caches gave objects like these.
    fn next_shape<'a>(&self, view: &View, ways: impl Iterator<Item = &'a Cell<IcState>>) -> Option<(u32, usize)> {
        let now = if self.keys.is_empty() { 0 } else { self.shape.get()?.0 };
        let to = ways.map(Cell::get).find(|way| way.depth == IC_CREATE && way.recv_shape & !SHAPE_PLACE == now)?.holder_shape;
        let &(handle, count) = view.shapes.get(&to)?;
        (count as usize == self.keys.len() + 1).then_some((to & !SHAPE_PLACE, handle))
    }

    /// Which field the constant `k` of the prototype `q` names, and that name.
    fn named(&self, q: *const u8, k: usize) -> Option<(&str, Option<usize>)> {
        // SAFETY: the shared JIT passes a prototype of this language, which outlives the building.
        let name = field_text(unsafe { &*q.cast() }, k)?;
        Some((name, self.keys.iter().position(|key| !key.private && &*key.name == name)))
    }
}

impl RecordKind for Instances {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, q: *const u8, k: usize) -> Option<usize> {
        self.named(q, k)?.1
    }

    fn inherited(&self, _: *const u8, q: *const u8, k: usize) -> Option<Steady> {
        self.family.names.get()?.get(self.named(q, k)?.0)?.value
    }

    fn inherits(&self, view: *const u8, q: *const u8, k: usize) -> Option<u64> {
        let (name, None) = self.named(q, k)? else { return None };
        super::word_of(&facts::lookup(&object_of(self.family.proto)?, name, View::at(view).given.as_ref()?)?)
    }

    fn grown(&self, view: *const u8, q: *const u8, k: usize, cells: *const u8) -> Option<Rc<dyn RecordKind>> {
        let name = self.named(q, k)?.0;
        if self.keys.len() == INLINE_PROPS_MAX || !self.family.names.get()?.get(name)?.creates {
            return None;
        }
        let shape = ShapeCell::of(self.next_shape(View::at(view), site_ways(cells.cast())));
        let mut keys = self.keys.clone();
        keys.push(Key { name: name.into(), private: false });
        Some(Rc::new(Instances { family: self.family.clone(), keys, shape, _plan: None }))
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        let other = (other as &dyn std::any::Any).downcast_ref::<Instances>();
        other.is_some_and(|o| Rc::ptr_eq(&self.family, &o.family) && self.keys == o.keys)
    }

    fn writes(&self) -> &'static [AliasClass] {
        RECORD_WRITES
    }

    unsafe fn make(&self, _: *mut u8, (values, n): (*const u8, usize), to: *mut u8) {
        *to.cast::<Value>() = self.object(std::slice::from_raw_parts(values.cast::<Value>(), n).iter().cloned());
    }

    unsafe fn words(&self, _: *mut u8, words: &[u64], moved: u32) -> u64 {
        handle_of(self.object(given(words, moved)))
    }

    fn place(&self, fb: &mut FunctionBuilder<'_>, _: *const u8, pins: &mut Vec<Pin>, words: &[IrValue], miss: Block) -> Option<IrValue> {
        let empty = self.family.empty.as_ref()?;
        if words.len() > crate::value::cells_for(self.family.room.1) || self.keys.iter().any(|key| key.private) {
            return None;
        }
        let shaped = (!words.is_empty()).then(|| self.shape.emit(fb, pins, words.len(), miss));
        place(fb, pins, empty, shaped, words, super::super::mem::val(), miss)
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

impl View {
    /// Look at what the `new` at `pc`, `insn`, makes when it calls the value of the word `class`, or where
    /// that is not known the one function it called before, `by`. The word of what it calls is with it.
    pub(crate) fn look_new(
        &mut self, i: &mut Interp, pc: usize, insn: &Insn, class: Option<u64>, by: Option<&Pin>,
    ) -> Option<(u64, RecordMake<JsLang>)> {
        let class = match class {
            Some(word) => object_of(word)?,
            None => by?.downcast_ref::<Pin>()?.downcast_ref::<WeakGc>()?.upgrade()?,
        };
        let given = self.given.clone()?;
        let flag = given.flag()?.as_ptr().cast_const();
        let (a, argc) = (insn.a() as u8, insn.b());
        let callee = Value::Obj(class.clone());
        if i.multi_realm() {
            return None;
        }
        // One argument may be a length.
        if argc != 1 && argc <= MOST_VALUES && crate::bytecode::inline_callback::is_array_ctor(i, &class) {
            self.look_list(i, argc);
            let make = RecordMake {
                dst: a,
                clears: argc as u8,
                fields: (0..argc).map(|k| RecordField::Reg(a + 1 + k as u8)).collect(),
                of: Rc::new(super::super::records::List::of(argc)),
                by: Some(RecordBy { reg: a, word: (TAG_OBJ, Gc::as_ptr(&class) as usize as u64), flags: Vec::new() }),
                next: Some(insn.aux2 as usize),
                fill: None,
            };
            return Some((PackedValue::bits_of(&callee), make));
        }
        if !matches!(class.try_borrow().ok()?.call, Callable::User(_)) {
            return None;
        }
        let plan = ctor_plan::planned(i, &callee, &callee).map(|(plan, _)| plan);
        if plan.is_none() && !(crate::bytecode::shared::direct_closure(&class).is_some() && crate::bytecode::is_inline_ctor(i, &callee)) {
            return None;
        }
        i.materialize_fn(&class);
        let slot = class.try_borrow().ok()?.props.prototype_slot()?;
        let Known::Word(proto) = facts::property(&class, "prototype", slot as usize, false, &given)?.what else { return None };
        let of = object_of(proto)?;
        if let Some(plan) = &plan {
            for (class, _) in &plan.guards {
                facts::keeps_proto(&class.upgrade()?, &given).then_some(())?;
            }
            plan.set_keys.iter().all(|key| facts::creates(&of, key, &given)).then_some(())?;
        }
        let field = |src: &PlanSrc| match src {
            PlanSrc::Arg(k) if (*k as usize) < argc => RecordField::Reg(a + 1 + *k as u8),
            PlanSrc::Arg(_) => RecordField::Nil,
            PlanSrc::ArgOr(k, v) if (*k as usize) < argc => RecordField::Or(a + 1 + *k as u8, v),
            PlanSrc::ArgOr(_, v) | PlanSrc::Const(v) => RecordField::Const(v),
        };
        let slots = plan.as_ref().map_or(&[][..], |plan| &plan.slots);
        let shape = plan.as_ref().and_then(|plan| {
            let id = plan.template.shape_of_keys();
            Some((id, crate::value::jit_shared_shape(id)?.0))
        });
        let make = RecordMake {
            dst: a,
            clears: argc as u8,
            fields: slots.iter().map(|slot| field(&slot.src)).collect(),
            of: Rc::new(Instances {
                family: self.family(i, proto, &of, &class, plan.as_ref().map(|plan| &plan.template)),
                keys: slots.iter().map(|slot| Key { name: Rc::from(&*slot.key), private: slot.private }).collect(),
                shape: ShapeCell::of(shape),
                _plan: plan.clone().map(Rc::new),
            }),
            by: Some(RecordBy { reg: a, word: (TAG_OBJ, Gc::as_ptr(&class) as usize as u64), flags: vec![flag] }),
            next: Some(insn.aux2 as usize),
            fill: plan.is_none().then_some(RecordFill { call: pc + insn.len as usize, result: Some(TAG_OBJ) }),
        };
        Some((PackedValue::bits_of(&callee), make))
    }

    /// The objects of `class`, whose prototype `of` is the value of `proto`. `template`: they are like it at
    /// first.
    fn family(&mut self, i: &Interp, proto: u64, of: &Gc, class: &Gc, template: Option<&Props>) -> Rc<Family> {
        if let Some(family) = self.families.iter().find(|family| family.proto == proto) {
            return family.clone();
        }
        let (site, first) = template.map_or((0, 0), Props::room);
        let room = first.max(i.learned_construct_capacity(class));
        let empty = Specimen::of_empty(of, site, room).and_then(Placed::new);
        let family = Rc::new(Family { proto, room: (site, room), empty, names: OnceCell::new() });
        self.families.push(family.clone());
        family
    }

    /// What there is to know of the property `name` of the prototype of arrays, on the engine's thread.
    fn array_steady(&self, name: &str) -> Option<Steady> {
        let of = object_of(self.array_word)?;
        let slot = of.try_borrow().ok()?.props.slot_of(name).filter(|_| name != "length" && !name.as_bytes().first().is_none_or(u8::is_ascii_digit))?;
        facts::property(&of, name, slot, false, self.given.as_ref()?)
    }

    /// The word that reading `name` of an array is expected to give, on the engine's thread.
    pub(crate) fn array_reads(&self, name: &str) -> Option<u64> {
        super::word_of(&self.array_steady(name)?)
    }

    /// What reading `name` of an array gives that has no property but its elements.
    pub(crate) fn array_read(&self, name: &str) -> Option<Steady> {
        self.arrays.get(name).copied()
    }

    /// Look at what the objects of all families inherit by the names that the unit reads and stores.
    pub(crate) fn looked(&mut self) {
        let (reads, stores) = (std::mem::take(&mut self.reads), std::mem::take(&mut self.stores));
        let Some(given) = self.given.clone() else { return };
        // SAFETY: the unit that is looked at keeps its prototypes.
        let text = |p: *const super::JsProto, k: usize| field_text(unsafe { &*p }, k);
        for &(p, k, _) in &reads {
            let Some(name) = text(p, k).filter(|name| !self.arrays.contains_key(*name)) else { continue };
            if let Some(read) = self.array_steady(name) {
                self.arrays.insert(name.into(), read);
            }
        }
        for family in &self.families {
            let Some(of) = object_of(family.proto) else { continue };
            let mut names: FastMap<Box<str>, Inherits> = FastMap::default();
            let at = Gc::as_ptr(&of) as usize;
            let made = stores.iter().filter(|store| store.0 == at).map(|&(_, p, k)| (p, k, true, true));
            let read = reads.iter().map(|&(p, k, missed)| (p, k, false, missed));
            for (p, k, stored, missed) in made.chain(read) {
                let Some(name) = text(p, k).filter(|name| !names.contains_key(*name)) else { continue };
                if missed || facts::has(&of, name) {
                    let creates = stored && facts::creates(&of, name, &given);
                    names.insert(name.into(), Inherits { value: facts::lookup(&of, name, &given), creates });
                }
            }
            _ = family.names.set(names);
        }
    }
}
