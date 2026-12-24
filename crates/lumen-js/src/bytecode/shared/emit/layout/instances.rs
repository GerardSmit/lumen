//! The objects of constructors: what a unit knows of all that have one prototype, and those that native
//! code has not made yet.

use std::cell::Cell;
use std::mem::offset_of;
use std::rc::Rc;
use std::sync::atomic::{AtomicU16, AtomicU64, Ordering};
use std::sync::Arc;

use lumen_codegen::ir::{AliasClass, MemFlags};
use lumen_codegen::{Block, FunctionBuilder, IntCC, MemKind, Type, Value as IrValue};
use lumen_vm::bytecode::jit::{
    CopiedFrom, FieldName, Known, MayWrite, Pin as Shared, RecordBy, RecordField, RecordFill, RecordKind, RecordMake, Steady, MOST_VALUES,
};
use lumen_vm::bytecode::Insn;

use super::super::mem::RECORD_WRITES;
use super::super::records::{given, handle_of, name_text, record_busy, Literal};
use super::super::{PTR, PTR_MEM, TAG_OBJ};
use super::look::of_arrays;
use super::{cmp_imm, guard, in_object, object_of, place, Look, Pin, Placed, Shaped, View};
use crate::bytecode::ctor_plan::{self, CtorPlan, PlanSrc};
use crate::bytecode::shared::lang::{field_text, site_ways, JsLang};
use crate::bytecode::{IcState, IC_CREATE};
use crate::fasthash::FastMap;
use crate::interpreter::Interp;
use crate::value::{facts, Callable, Gc, Object, PackedValue, Property, Props, Seen, Specimen, Value, WeakGc, INLINE_PROPS_MAX, SHAPE_NEAR, SHAPE_ODD, SHAPE_PLACE};

/// The objects with one prototype.
pub(super) struct Family {
    /// The word of the prototype, which what found it keeps.
    proto: u64,
    /// The id of the shape of those without properties.
    bare: u32,
    /// How one without properties is placed, by the slots in its box, fewest first.
    empty: Vec<(usize, Arc<Placed>)>,
}

/// What a name is of an object that has no property of that name itself.
pub(super) struct Inherits {
    /// What reading it gives.
    value: Option<Known>,
    /// A store gives the object the property.
    creates: bool,
}

#[derive(Clone, PartialEq)]
struct Key {
    name: Arc<str>,
    private: bool,
}

/// The shape of objects: its handle, zero until something found it, and its id in the upper half.
#[repr(C)]
#[derive(Default)]
struct ShapeCell {
    handle: AtomicU64,
    id: AtomicU64,
    /// For a shape that is found while code runs, some of the tags that it was told of the values in each slot.
    seen: [AtomicU16; INLINE_PROPS_MAX],
}

impl ShapeCell {
    fn of(shape: Option<(u32, usize)>) -> Arc<ShapeCell> {
        let cell = ShapeCell::default();
        if let Some(shape) = shape {
            cell.set(shape);
        }
        Arc::new(cell)
    }

    fn get(&self) -> Option<(u32, usize)> {
        let handle = self.handle.load(Ordering::Acquire);
        (handle != 0).then(|| ((self.id.load(Ordering::Relaxed) >> 32) as u32, handle as usize))
    }

    fn set(&self, (id, handle): (u32, usize)) {
        self.id.store(u64::from(id) << 32, Ordering::Relaxed);
        self.handle.store(handle as u64, Ordering::Release);
    }

    /// Take over what the shape is told of the values by now.
    fn note(&self) {
        let Some((id, _)) = self.get() else { return };
        Seen::noted(id, |slot, tags| {
            if let Some(seen) = self.seen.get(slot) {
                seen.store(tags, Ordering::Relaxed);
            }
        });
    }

    /// The shape for `count` values in native code, from here unless it is known.
    fn emit(self: &Arc<Self>, fb: &mut FunctionBuilder, pins: &mut Vec<Pin>, count: usize, miss: Block) -> Shaped {
        let near = |id: u64| (id | u64::from(SHAPE_NEAR) << 32) as i64;
        if let Some((id, handle)) = self.get() {
            let handle = fb.iconst(PTR, handle as i64);
            return Shaped { handle, id: fb.iconst(Type::I64, near(u64::from(id) << 32)), count };
        }
        pins.push(Rc::new(self.clone()));
        let at = fb.iconst(PTR, Arc::as_ptr(self) as i64);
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
    family: Arc<Family>,
    keys: Vec<Key>,
    shape: Arc<ShapeCell>,
    /// What there is to know of their values where the shape was known from the start.
    seen: Option<Vec<Seen>>,
    /// The number of the place that makes them, if it has one, and how many properties they get in the
    /// end, as far as that was seen.
    room: (u8, usize),
    /// Keeps the values that the constructor itself gives.
    _plan: Option<Rc<CtorPlan>>,
}

impl Instances {
    /// The shape, on the engine's thread.
    fn shape(&self) -> Option<(u32, usize)> {
        self.shape.get().or_else(|| {
            let mut props = Props::on(&object_of(self.family.proto)?).as_template();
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
        let (site, room) = self.room;
        let shape = if values.len() == 0 || values.len() > INLINE_PROPS_MAX { None } else { self.shape() };
        let o = match shape {
            Some(shape) => {
                let o = Object::new_shaped(proto, shape, (site, room), values);
                if self.seen.is_none() {
                    self.shape.note();
                }
                o
            }
            None => {
                let o = Object::new_at(Some(proto), site, room.max(values.len()));
                for (key, v) in self.keys.iter().zip(values) {
                    o.borrow_mut().props.insert(&*key.name, Property::plain(v));
                }
                o
            }
        };
        Value::Obj(o)
    }

    /// The shape that a store with these caches gave objects like these, and what there is to know of their
    /// values.
    fn next_shape<'a>(&self, view: &View, ways: impl Iterator<Item = &'a Cell<IcState>>) -> Option<((u32, usize), Vec<Seen>)> {
        let mut seen = if self.keys.is_empty() { Vec::new() } else { self.seen.clone()? };
        let now = if self.keys.is_empty() { self.family.bare } else { self.shape.get()?.0 };
        let to = ways.map(Cell::get).find(|way| way.depth == IC_CREATE && way.recv_shape & !SHAPE_PLACE == now)?.holder_shape;
        let &(handle, count) = view.all().shapes.get(&to)?;
        seen.push(view.seen(to, self.keys.len() as u32));
        (count as usize == self.keys.len() + 1).then_some(((to & !SHAPE_PLACE, handle), seen))
    }

    /// What `name`, that of none of their properties, is of them in the unit of `view`.
    fn inherits_in<'v>(&self, view: &'v View, name: FieldName) -> Option<&'v Inherits> {
        view.inherited.get(&self.family.proto)?.get(&view.name(name)?)
    }

    /// The name that `name` is, whether it is private, and the field that has it.
    fn named(&self, name: FieldName) -> Option<(&str, bool, Option<usize>)> {
        let private = matches!(name, FieldName::Own(_));
        let name = match name {
            FieldName::Own(key) => crate::ir::runtime::own_text(key),
            name => name_text(name)?,
        };
        Some((name, private, self.keys.iter().position(|key| key.private == private && &*key.name == name)))
    }
}

impl Instances {
    /// Ordinary objects with the properties of those that `of` makes, if none of them is hidden.
    fn ordinary(view: &View, of: &dyn RecordKind) -> Option<Instances> {
        let (all, of) = (view.all(), of as &dyn std::any::Any);
        let family = all.ordinary.clone()?;
        if let Some(Literal(template)) = of.downcast_ref::<Literal>() {
            // SAFETY: the shared JIT keeps the prototype of the literal.
            let keys = unsafe { &(**template).keys }.iter().map(|key| Key { name: Arc::from(&**key), private: false }).collect();
            let placed = all.records.get(&(*template as usize));
            let (shape, seen) = placed.and_then(|placed| placed.shape().zip(placed.seen.clone())).unzip();
            return Some(Instances { family, keys, shape: ShapeCell::of(shape), seen, room: (0, 0), _plan: None });
        }
        let of = of.downcast_ref::<Instances>()?;
        let shown = !of.keys.iter().any(|key| key.private);
        let like = || Instances {
            family: of.family.clone(), keys: of.keys.clone(), shape: of.shape.clone(), seen: of.seen.clone(), room: (0, 0), _plan: None,
        };
        shown.then(|| like().of_family(family))
    }

    /// Objects of `family` with the same properties.
    fn of_family(mut self, family: Arc<Family>) -> Instances {
        // Their shape tells the prototype.
        if family.proto != self.family.proto {
            (self.shape, self.seen) = (Arc::default(), None);
        }
        self.family = family;
        self
    }
}

/// Ordinary objects like those of a literal.
pub(crate) fn ordinary_like(view: *const u8, of: &Literal) -> Option<impl RecordKind> {
    Instances::ordinary(View::at(view), of)
}

/// `CopySpec::empty`.
#[allow(clippy::arc_with_non_send_sync)]
pub(crate) fn ordinary(view: *const u8) -> Option<Arc<dyn RecordKind>> {
    let family = View::at(view).all().ordinary.clone()?;
    Some(Arc::new(Instances { family, keys: Vec::new(), shape: Arc::default(), seen: None, room: (0, 0), _plan: None }))
}

/// `CopySpec::seen`.
pub(crate) fn copied_from(view: *const u8, p: *const u8, insn: &Insn) -> Vec<CopiedFrom> {
    View::at(view).looks(p.cast()).find_map(|look| look.copied.get(&(insn.aux as usize))).cloned().unwrap_or_default()
}

/// `CopySpec::words`.
pub(crate) fn copied_words(fb: &mut FunctionBuilder<'_>, from: &CopiedFrom, on: IrValue, miss: Block) -> Option<Vec<IrValue>> {
    let count = (&*from.of as &dyn std::any::Any).downcast_ref::<Instances>()?.keys.len();
    super::all_words(fb, on, &from.shapes, count, miss)
}

impl RecordKind for Instances {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, name: FieldName) -> Option<usize> {
        self.named(name)?.2
    }

    fn rests(&self) -> bool {
        true
    }

    fn inherited(&self, view: *const u8, name: FieldName) -> Option<Steady> {
        let view = View::at(view);
        view.steady(self.inherits_in(view, name)?.value?)
    }

    fn inherits(&self, look: *const u8, name: FieldName) -> Option<Known> {
        let (name, false, None) = self.named(name)? else { return None };
        facts::lookup(&object_of(self.family.proto)?, name, Look::at(look).given.as_ref()?)
    }

    // What it has of the engine is only used and dropped on the thread of that.
    #[allow(clippy::arc_with_non_send_sync)]
    fn grown(&self, view: *const u8, name: FieldName, cells: *const u8) -> Option<Arc<dyn RecordKind>> {
        let ((text, private, _), view) = (self.named(name)?, View::at(view));
        if self.keys.len() == INLINE_PROPS_MAX || !private && !self.inherits_in(view, name)?.creates {
            return None;
        }
        let (shape, seen) = self.next_shape(view, site_ways(cells.cast())).unzip();
        let mut keys = self.keys.clone();
        keys.push(Key { name: text.into(), private });
        Some(Arc::new(Instances { family: self.family.clone(), keys, shape: ShapeCell::of(shape), seen, room: self.room, _plan: None }))
    }

    #[allow(clippy::arc_with_non_send_sync)]
    fn joined(&self, view: *const u8, other: &dyn RecordKind, without: &[usize]) -> Option<(Arc<dyn RecordKind>, Vec<Option<usize>>)> {
        let from = Instances::ordinary(View::at(view), other)?;
        if self.keys.is_empty() && without.is_empty() {
            let places = (0..from.keys.len()).map(Some).collect();
            return Some((Arc::new(Instances { room: self.room, ..from.of_family(self.family.clone()) }), places));
        }
        let mut keys = self.keys.clone();
        let mut place = |key: &Key| {
            if without.iter().any(|&name| crate::ir::runtime::own_text(name) == &*key.name) {
                return None;
            }
            Some(keys.iter().position(|k| k == key).unwrap_or_else(|| {
                keys.push(key.clone());
                keys.len() - 1
            }))
        };
        let places = from.keys.iter().map(&mut place).collect();
        let all = Instances { family: self.family.clone(), keys, shape: ShapeCell::of(None), seen: None, room: self.room, _plan: None };
        (all.keys.len() <= INLINE_PROPS_MAX).then(|| (Arc::new(all) as Arc<dyn RecordKind>, places))
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        let other = (other as &dyn std::any::Any).downcast_ref::<Instances>();
        other.is_some_and(|o| self.family.proto == o.family.proto && self.keys == o.keys)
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
        let least = crate::value::cells_for(self.room.1.max(words.len()));
        let empty = &self.family.empty.iter().find(|empty| least != 0 && empty.0 >= least)?.1;
        let shaped = (!words.is_empty()).then(|| self.shape.emit(fb, pins, words.len(), miss));
        place(fb, pins, empty, shaped, words)
    }

    fn takes(&self, _: *const u8, k: usize) -> MayWrite {
        match (&self.seen, self.shape.seen.get(k)) {
            (Some(seen), _) => seen.get(k).copied().unwrap_or(Seen::NONE).may_write(),
            (None, Some(seen)) => MayWrite { tags: 0, whole: true, now: vec![seen.as_ptr() as usize] },
            _ => MayWrite::NONE,
        }
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// The numbers of properties that boxes are made for which compiled code fills itself.
const ROOMS: [usize; 7] = [2, 4, 6, 8, 12, 16, 24];

/// [`Family::empty`] of the objects of the prototype `of` that are made at `site`, for each of the `rooms`.
fn empties(of: &Gc, site: u8, rooms: impl Iterator<Item = usize>) -> Vec<(usize, Arc<Placed>)> {
    rooms.filter_map(|room| Some((crate::value::cells_for(room), Placed::new(Specimen::of_empty(of, site, room)?, in_object)?))).collect()
}

impl Look {
    /// Look at what the `new` at `pc`, `insn`, makes when it calls the value of the word `class`, or where
    /// that is not known the one function it called before, `by`. The word of what it calls is with it.
    // What is made keeps values of the engine, which are only used and dropped on its thread.
    #[allow(clippy::arc_with_non_send_sync)]
    pub(crate) fn look_new(
        &mut self, i: &mut Interp, pc: usize, insn: &Insn, class: Option<u64>, by: Option<&Shared>,
    ) -> Option<(u64, RecordMake<JsLang>)> {
        let class = match class {
            Some(word) => object_of(word)?,
            None => by?.downcast_ref::<WeakGc>()?.upgrade()?,
        };
        let given = self.given.clone().filter(|given| given.flag().is_some())?;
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
                of: Arc::new(super::super::records::List::of(argc)),
                by: Some(RecordBy { reg: a, word: (TAG_OBJ, Gc::as_ptr(&class) as usize as u64), given: false }),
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
        let Known::Word(proto) = facts::property(&class, "prototype", slot as usize, false, &given)? else { return None };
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
            let (id, (handle, _)) = crate::value::jit_shape_on(plan.template.shape_of_keys(), &of)?;
            Some((id, handle))
        });
        let seen = shape.and_then(|(id, _)| Seen::all(id, given.flag()));
        let make = RecordMake {
            dst: a,
            clears: argc as u8,
            fields: slots.iter().map(|slot| field(&slot.src)).collect(),
            of: Arc::new(Instances {
                family: self.family(proto, &of, &class, plan.as_ref().map(|plan| &plan.template)),
                keys: slots.iter().map(|slot| Key { name: Arc::from(&*slot.key), private: slot.private }).collect(),
                shape: ShapeCell::of(shape.filter(|_| seen.is_some())),
                seen,
                room: Self::room(&class, plan.as_ref().map(|plan| &plan.template)),
                _plan: plan.clone(),
            }),
            by: Some(RecordBy { reg: a, word: (TAG_OBJ, Gc::as_ptr(&class) as usize as u64), given: true }),
            next: Some(insn.aux2 as usize),
            fill: plan.is_none().then_some(RecordFill { call: pc + insn.len as usize }),
        };
        Some((PackedValue::bits_of(&callee), make))
    }

    /// Look at what `insn` finds in the objects whose words `held` gives by register
    /// ([`Lang::jit_look_gives`](lumen_vm::bytecode::Lang::jit_look_gives)).
    pub(crate) fn look_gives(&mut self, i: &Interp, p: &super::JsProto, insn: &Insn, held: &dyn Fn(usize) -> Option<u64>) -> Option<Known> {
        use crate::ir::runtime::{asks_own, code};
        if insn.opcode() == code::GET_PARENT {
            let (given, home) = (self.given.clone()?, object_of(held(insn.c())?)?);
            let parent = home.try_borrow().ok()?.proto.clone()?;
            let found = facts::lookup(&parent, crate::bytecode::shared::lang::field_text(p, insn.aux as usize)?, &given)?;
            return facts::keeps_proto(&home, &given).then_some(found).filter(|found| !matches!(found, Known::Getter(_)));
        }
        let (own, asks) = (insn.opcode() == code::GET_OWN, asks_own(insn));
        if !own && !asks && insn.opcode() != code::GET_PROTOTYPE {
            return None;
        }
        let (given, of) = (self.given.clone()?, object_of(held(insn.b())?)?);
        i.materialize_fn(&of);
        let known = |v: Value| {
            let word = PackedValue::bits_of(&v);
            given.keep(v);
            Known::Word(word)
        };
        if !own && !asks {
            let proto = of.try_borrow().ok()?.proto.clone();
            return facts::keeps_proto(&of, &given).then(|| known(proto.map_or(Value::Undefined, Value::Obj)));
        }
        let Value::Str(name) = facts::value_of(held(insn.b() + 1)?) else { return None };
        let slot = of.try_borrow().ok()?.props.slot_of(name.as_str());
        match slot {
            Some(slot) => {
                let value = facts::property(&of, name.as_str(), slot, false, &given)?;
                Some(if own { value } else { known(Value::Bool(true)) })
            }
            None => (asks && facts::lacks(&of, name.as_str(), &given)).then(|| known(Value::Bool(false))),
        }
    }

    /// The objects of `class`, whose prototype `of` is the value of `proto`. `template`: they are like it at
    /// first.
    fn family(&mut self, proto: u64, of: &Gc, class: &Gc, template: Option<&Props>) -> Arc<Family> {
        if let Some(family) = self.families.iter().find(|family| family.proto == proto) {
            return family.clone();
        }
        let (site, room) = Self::room(class, template);
        let empty = empties(of, site, std::iter::once(room).chain(ROOMS.into_iter().filter(|&n| n > crate::value::cells_for(room))));
        let family = Arc::new(Family { proto, bare: crate::value::jit_bare_shape(of), empty });
        self.families.push(family.clone());
        family
    }

    /// `Instances::room` of the objects of `class`.
    fn room(class: &Gc, template: Option<&Props>) -> (u8, usize) {
        let (site, learned) = Interp::learned_construct_capacity(class);
        match template.map(Props::room) {
            Some((site, first)) => (site, first.max(learned)),
            None => (site, Object::room_at(site, learned)),
        }
    }

    /// Look at the objects that have the prototype of literals.
    pub(super) fn look_ordinary(&mut self, i: &Interp) -> Arc<Family> {
        if let Some(family) = &self.ordinary {
            return family.clone();
        }
        let family = Arc::new(Family {
            proto: PackedValue::bits_of(&Value::Obj(i.object_proto.clone())),
            bare: crate::value::jit_bare_shape(&i.object_proto),
            empty: empties(&i.object_proto, 0, ROOMS.into_iter()),
        });
        self.families.push(family.clone());
        self.ordinary = Some(family.clone());
        family
    }
}

impl Look {
    /// Look at the object without properties that the instruction `insn` makes. Its prototype is with it.
    #[allow(clippy::arc_with_non_send_sync)]
    pub(crate) fn look_empty(&mut self, i: &Interp, insn: &Insn) -> Option<(u64, RecordMake<JsLang>)> {
        let family = self.look_ordinary(i);
        let (word, site) = (family.proto, insn.aux as u8);
        let room = (site, Object::room_at(site, (insn.aux >> 8) as usize));
        let make = RecordMake {
            dst: insn.a() as u8,
            clears: 0,
            fields: Vec::new(),
            of: Arc::new(Instances { family, keys: Vec::new(), shape: Arc::default(), seen: None, room, _plan: None }),
            by: None,
            next: None,
            fill: None,
        };
        Some((word, make))
    }

    /// Look at the objects whose properties were copied by the instruction of `p` with the inline cache
    /// `site`.
    #[allow(clippy::arc_with_non_send_sync)]
    pub(super) fn look_copied(&mut self, i: &Interp, p: &super::JsProto, site: usize) {
        let family = self.look_ordinary(i);
        let mut all: Vec<(u32, CopiedFrom)> = Vec::new();
        for way in site_ways(p.ic(site)).map(Cell::get).filter(|way| way.depth == 0) {
            let id = way.recv_shape & !(SHAPE_PLACE | SHAPE_ODD);
            if let Some((_, from)) = all.iter_mut().find(|from| from.0 == id) {
                from.shapes.push(way.recv_shape);
                continue;
            }
            let Some(((like, (handle, _)), names)) = crate::value::jit_shape_on(id, &i.object_proto).zip(crate::value::shape_names(id)) else { continue };
            let keys = names.into_iter().map(|name| Key { name: Arc::from(&*name), private: false }).collect();
            let seen = Seen::all(like, self.given.as_ref().and_then(|given| given.flag()));
            let shape = seen.is_some().then_some((like, handle));
            let of = Instances { family: family.clone(), keys, shape: ShapeCell::of(shape), seen, room: (0, 0), _plan: None };
            all.push((id, CopiedFrom { of: Arc::new(of), shapes: vec![way.recv_shape] }));
        }
        self.copied.insert(site, all.into_iter().map(|from| from.1).collect());
    }
}

impl View {
    /// What reading `name` gives of an array that has no property but its elements.
    pub(crate) fn array_read(&self, name: FieldName) -> Option<Steady> {
        self.steady(*self.arrays.get(&self.name(name)?)?)
    }

    /// Look at what arrays and the objects of all families inherit by the names that the unit reads and
    /// stores.
    pub(crate) fn looked(&mut self) {
        let Some(given) = self.given.clone() else { return };
        // SAFETY: the unit that is looked at keeps its prototypes.
        let text = |p: usize, k: usize| field_text(unsafe { &*(p as *const super::JsProto) }, k);
        let all = || self.looks.iter().map(|(p, walk)| -> (usize, &Look) { (*p, walk.look()) });
        // A function with each name, and whether an object had none such.
        let mut reads: FastMap<u64, (usize, usize, bool)> = FastMap::default();
        for (p, look) in all() {
            for &(name, k, missed) in &look.reads {
                reads.entry(name).or_insert((p, k, false)).2 |= missed;
            }
        }
        let mut arrays: FastMap<u64, Known> = FastMap::default();
        for (&name, &(p, k, _)) in &reads {
            arrays.extend(text(p, k).and_then(|text| of_arrays(self.array_word, text, &given)).map(|read| (name, read)));
        }
        let mut inherited: FastMap<u64, FastMap<u64, Inherits>> = FastMap::default();
        for proto in all().flat_map(|(_, look)| look.families.iter().map(|family| family.proto)) {
            let Some(of) = object_of(proto).filter(|_| !inherited.contains_key(&proto)) else { continue };
            let mut names: FastMap<u64, Inherits> = FastMap::default();
            let at = Gc::as_ptr(&of) as usize;
            let made = all().flat_map(|(p, look)| look.stores.iter().filter(|store| store.0 == at).map(move |&(_, name, k)| (name, p, k, true, true)));
            let read = reads.iter().map(|(&name, &(p, k, missed))| (name, p, k, false, missed));
            for (word, p, k, stored, missed) in made.chain(read) {
                let Some(name) = text(p, k).filter(|_| !names.contains_key(&word)) else { continue };
                if missed || facts::has(&of, name) {
                    let creates = stored && facts::creates(&of, name, &given);
                    names.insert(word, Inherits { value: facts::lookup(&of, name, &given), creates });
                }
            }
            inherited.insert(proto, names);
        }
        (self.arrays, self.inherited) = (arrays, inherited);
    }
}
