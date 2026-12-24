//! What compiled code takes for given of objects and of the variables that functions share: the
//! facts of [`lumen_vm::heap`] about an [`Object`].
use super::props::{expect_value, expects_writes};
use super::{Callable, Gc, Kinds, Object, PackedValue, Props, Value};
use crate::bytecode::shared::JsLang;
use lumen_vm::bytecode::jit::{Given, Known};
use lumen_vm::heap::{Fact, Flag};

/// The data property `name` at `place` has the value `word`.
const VALUE: u8 = 0;
/// The value of the writable data property `name` at `place` is kept at the address `word`.
const PLACE: u8 = 1;
/// There is no property `name`.
const LACKS: u8 = 2;
/// The prototype is at the address `word`; there is none when that is 0.
const PROTO: u8 = 3;
/// The variable that the cell is for has the value `word`.
const VARIABLE: u8 = 4;
/// There is a writable data property `name`.
const WRITABLE: u8 = 5;
/// The accessor property `name` at `place` has the getter `word`.
const GETTER: u8 = 6;

/// How often facts about one place may end before they are not relied on again: a value of any kind,
/// a function, and where a value is.
const TRIES: u8 = 1;
const TRIES_FUNCTION: u8 = 2;
const TRIES_PLACE: u8 = 4;

/// The prototypes that a property is looked for in.
const MOST_PROTOS: usize = 6;

impl Object {
    /// Whether the entries alone tell whether it has a property `name`.
    fn tells(&self, name: &str) -> bool {
        name.as_bytes().first().is_some_and(|b| !b.is_ascii_digit()) && self.is_plain(Kinds::with(name))
    }

    /// [`lumen_vm::heap::GcPayload::holds`].
    pub(super) fn holds(&self, fact: &Fact) -> bool {
        match fact.kind {
            VARIABLE => matches!(&self.call, Callable::Cell(v) if v.bits() == fact.word),
            PROTO => proto_of(self) == fact.word,
            _ => self.tells(&fact.name) && self.props.holds(fact, self.box_address()),
        }
    }

    fn box_address(&self) -> usize {
        std::ptr::from_ref(self) as usize - super::GC_VALUE_OFFSET
    }

    /// End all that is taken for given of it.
    pub(super) fn forget_facts(&self) {
        if self.props.is_relied() {
            lumen_vm::heap::end_all(self.box_address());
        }
    }
}

fn proto_of(o: &Object) -> u64 {
    o.proto.as_ref().map_or(0, |p| Gc::as_ptr(p) as u64)
}

impl Props {
    /// The getter of the accessor property at `slot`, if it has one.
    fn getter_at(&self, slot: usize) -> Option<Value> {
        self.entry_at(slot).filter(|p| p.accessor())?.getter().filter(|f| matches!(f, Value::Obj(_))).cloned()
    }

    /// [`Object::holds`] of a fact about the properties of the object at `at`.
    fn holds(&self, fact: &Fact, at: usize) -> bool {
        let slot = self.slot_of(&fact.name);
        match fact.kind {
            LACKS => return slot.is_none(),
            WRITABLE => return slot.is_some_and(|slot| self.place_of(slot).is_some()),
            _ => {}
        }
        let Some(slot) = slot.filter(|&s| s as u32 == fact.place) else { return false };
        match fact.kind {
            VALUE => self.data_word(slot) == Some(fact.word) && expect_value(self.shape(), fact.place, at),
            GETTER => self.getter_at(slot).is_some_and(|f| PackedValue::bits_of(&f) == fact.word),
            _ => self.place_of(slot).is_some_and(|p| p as u64 == fact.word),
        }
    }
}

/// Take something about `o` for given.
fn rely(o: &Gc, given: &Given<JsLang>, what: (u8, u32), name: &str, word: u64) -> bool {
    given.flag().is_some_and(|flag| rely_with(o, flag, what, name, word))
}

/// Have `flag` end when something about `o` does.
fn rely_with(o: &Gc, flag: &Flag, (kind, place): (u8, u32), name: &str, word: u64) -> bool {
    let sure = o.rely(Fact { kind, place, name: name.into(), word, open: kind == PLACE }, flag);
    if sure && !matches!(kind, PROTO | VARIABLE) {
        // SAFETY: only a flag for others is set.
        if let Ok(o) = unsafe { o.try_borrow_unguarded() } {
            o.props.mark_relied();
        }
    }
    sure
}

/// The value of `word`, which something keeps.
pub(crate) fn value_of(word: u64) -> Value {
    // SAFETY: no reference is taken over.
    std::mem::ManuallyDrop::new(unsafe { PackedValue::from_bits(word) }).unpack()
}

/// What there is to know of the data property `name` of `o` at `slot`: its value, or where that is, as when
/// the code `writes` there. A write that never was over a value says nothing of the ones to come: it is
/// left to what tells of it.
pub(crate) fn property(o: &Gc, name: &str, slot: usize, writes: bool, given: &Given<JsLang>) -> Option<Known> {
    let (word, place, shape) = {
        let b = o.try_borrow().ok()?;
        (b.props.data_word(slot)?, b.props.place_of(slot), b.props.shape())
    };
    if writes && !expects_writes(shape, slot as u32) {
        return None;
    }
    let v = value_of(word);
    let function = matches!(&v, Value::Obj(f) if f.try_borrow().is_ok_and(|f| !matches!(f.call, Callable::None)));
    let (at, ended) = (slot as u32, o.ended(slot as u32));
    let tries = if function { TRIES_FUNCTION } else { TRIES };
    if !writes && ended < tries && rely(o, given, (VALUE, at), name, word) {
        given.keep(v);
        return Some(Known::Word(word));
    }
    let place = place.filter(|_| ended < TRIES_PLACE)?;
    rely(o, given, (PLACE, at), name, place as u64).then_some(Known::Place(place))
}

/// Have `flag` end as soon as the property `name` that `o` has of its own is another one, by its value or its getter.
/// `false` when that happened too often.
pub(crate) fn rests(o: &Gc, name: &str, flag: &Flag) -> bool {
    let own = || {
        let b = o.try_borrow().ok().filter(|b| b.tells(name))?;
        let slot = b.props.slot_of(name)?;
        let what = match b.props.data_word(slot) {
            Some(word) => (VALUE, word),
            None => (GETTER, PackedValue::bits_of(&b.props.getter_at(slot)?)),
        };
        Some((slot as u32, what))
    };
    own().is_some_and(|(at, (kind, word))| o.ended(at) < TRIES_PLACE && rely_with(o, flag, (kind, at), name, word))
}

/// The getter that reading the accessor property `name` of `o` at `slot` calls.
fn getter(o: &Gc, name: &str, slot: usize, given: &Given<JsLang>) -> Option<Known> {
    let f = o.try_borrow().ok()?.props.getter_at(slot)?;
    let (word, at) = (PackedValue::bits_of(&f), slot as u32);
    if o.ended(at) >= TRIES_FUNCTION || !rely(o, given, (GETTER, at), name, word) {
        return None;
    }
    given.keep(f);
    Some(Known::Getter(word))
}

/// The object from `o` on up its prototypes that has a property `name`, with its slot, `lacking` having
/// taken each before it. `None` when one of them does not tell or `lacking` refuses it.
fn find(o: &Gc, name: &str, mut lacking: impl FnMut(&Gc) -> bool) -> Option<Option<(Gc, usize)>> {
    let mut at = o.clone();
    for _ in 0..=MOST_PROTOS {
        let (slot, proto) = {
            let b = at.try_borrow().ok().filter(|b| b.tells(name))?;
            (b.props.slot_of(name), b.proto.clone())
        };
        if let Some(slot) = slot {
            return Some(Some((at, slot)));
        }
        if !lacking(&at) {
            return None;
        }
        let Some(proto) = proto else { return Some(None) };
        at = proto;
    }
    None
}

/// Whether `o` has or inherits a property `name`.
pub(crate) fn has(o: &Gc, name: &str) -> bool {
    find(o, name, |_| true).flatten().is_some()
}

/// What there is to know of the property `name` that `o` has or inherits. Arrays are left out: code that
/// writes their elements asks whether anything is relied on.
pub(crate) fn lookup(o: &Gc, name: &str, given: &Given<JsLang>) -> Option<Known> {
    if o.try_borrow().ok()?.exotic.is_array() {
        return None;
    }
    match find(o, name, |o| lacks(o, name, given))? {
        Some((o, slot)) => property(&o, name, slot, false, given).or_else(|| getter(&o, name, slot, given)),
        None => Some(Known::Word(PackedValue::bits_of(&Value::Undefined))),
    }
}

/// Take for given that storing the property `name` of an ordinary object with the prototype `proto` that has
/// none gives it a plain one.
pub(crate) fn creates(proto: &Gc, name: &str, given: &Given<JsLang>) -> bool {
    match find(proto, name, |o| lacks(o, name, given)) {
        Some(Some((o, slot))) => {
            let place = Fact::NO_PLACE;
            o.try_borrow().is_ok_and(|b| b.props.place_of(slot).is_some())
                && o.ended(place) < TRIES_PLACE
                && rely(&o, given, (WRITABLE, place), name, 0)
        }
        found => found.is_some(),
    }
}

/// Take for given that `o` keeps its prototype.
pub(crate) fn keeps_proto(o: &Gc, given: &Given<JsLang>) -> bool {
    let Some(proto) = o.try_borrow().ok().map(|o| proto_of(&o)) else { return false };
    o.ended(Fact::NO_PLACE) < TRIES_PLACE && rely(o, given, (PROTO, Fact::NO_PLACE), "", proto)
}

/// Take for given that `o` has no property `name` of its own and keeps its prototype.
pub(crate) fn lacks(o: &Gc, name: &str, given: &Given<JsLang>) -> bool {
    o.try_borrow().is_ok_and(|o| o.tells(name)) && o.ended(Fact::NO_PLACE) < TRIES_PLACE && rely(o, given, (LACKS, Fact::NO_PLACE), name, 0) && keeps_proto(o, given)
}

/// The value of `prototype` of the function `class` when that alone tells its instances: it inherits from
/// `functions`, whose method of the name `asks` cannot change, and nothing before that has one.
pub(crate) fn class(class: &Gc, functions: &Gc, asks: &str, given: &Given<JsLang>) -> Option<Known> {
    let slot = {
        let b = class.try_borrow().ok().filter(|b| matches!(b.call, Callable::User(_) | Callable::Native(_)))?;
        b.props.slot_of("prototype")?
    };
    let mut at = class.clone();
    for _ in 0..MOST_PROTOS {
        if Gc::ptr_eq(&at, functions) {
            break;
        }
        let above = at.try_borrow().ok()?.proto.clone()?;
        if at.try_borrow().ok()?.props.slot_of(asks).is_some() || !lacks(&at, asks, given) {
            return None;
        }
        at = above;
    }
    if !Gc::ptr_eq(&at, functions) {
        return None;
    }
    let proto = property(class, "prototype", slot, false, given)?;
    let object = matches!(proto, Known::Word(w) if matches!(value_of(w), Value::Obj(_)));
    object.then_some(proto)
}

/// The value of the variable that `cell` is for, when nothing wrote over a value it had.
pub(crate) fn variable(cell: &Gc, given: &Given<JsLang>) -> Option<Known> {
    let word = {
        let b = cell.try_borrow().ok()?;
        let Callable::Cell(v) = &b.call else { return None };
        if !b.ic_plain.get() || v.is_hole() {
            return None;
        }
        v.bits()
    };
    if cell.ended(0) >= TRIES || !rely(cell, given, (VARIABLE, 0), "", word) {
        return None;
    }
    given.keep(value_of(word));
    Some(Known::Word(word))
}

/// The shape of `o` and the slot of its data property `name`, if that has a value other than undefined.
pub(crate) fn set_already(o: &Gc, name: &str) -> Option<(u32, u32)> {
    let b = o.try_borrow().ok()?;
    let slot = b.props.slot_of(name)?;
    let set = b.props.data_word(slot)? != PackedValue::bits_of(&Value::Undefined);
    set.then(|| (b.props.shape(), slot as u32))
}

/// The variable of `cell` is one that code writes without telling.
pub(crate) fn varies(cell: &Gc) {
    // SAFETY: only a flag for others is set.
    if let Ok(b) = unsafe { cell.try_borrow_unguarded() } {
        b.ic_plain.set(false);
    }
    lumen_vm::heap::end_at(Gc::as_ptr(cell) as usize, 0);
}
