//! What the shared JIT asks about the objects and texts that native code makes.

use std::mem::ManuallyDrop;
use std::sync::Arc;

use super::layout::{Look, View};
use super::mem::{LIST_WRITES, RECORD_WRITES, TEXT_WRITES};
use super::{TAG_OBJ, TAG_STR};
use crate::bytecode::shared::lang::{field_text, JsLang};
use crate::bytecode::shared::{Pattern, Template};
use crate::builtins::collections::{cursor_of, LoopAt, LIST};
use crate::lstr::LStr;
use crate::value::{PackedValue, Value, PACK_STR};
use lumen_codegen::ir::AliasClass;
use lumen_codegen::{Block, FunctionBuilder, Value as IrValue};
use lumen_common::float::IntegerBuffer;
use lumen_vm::bytecode::jit::{FieldName, MayWrite, RecordKind, Steady};
use lumen_vm::bytecode::Proto;

/// The objects of a literal, of a prototype that the code that makes them keeps.
pub(crate) struct Literal(pub(crate) *const Template);

impl RecordKind for Literal {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, name: FieldName) -> Option<usize> {
        // SAFETY: the shared JIT keeps the prototype of the literal.
        let (name, template) = (name_text(name)?, unsafe { &*self.0 });
        template.keys.iter().position(|key| &**key == name)
    }

    fn rests(&self) -> bool {
        true
    }

    fn inherited(&self, view: *const u8, name: FieldName) -> Option<Steady> {
        super::layout::ordinary_like(view, self)?.inherited(view, name)
    }

    fn grown(&self, view: *const u8, name: FieldName, cells: *const u8) -> Option<Arc<dyn RecordKind>> {
        super::layout::ordinary_like(view, self)?.grown(view, name, cells)
    }

    fn joined(&self, view: *const u8, other: &dyn RecordKind, without: &[usize]) -> Option<(Arc<dyn RecordKind>, Vec<Option<usize>>)> {
        super::layout::ordinary_like(view, self)?.joined(view, other, without)
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        // SAFETY: as in `field`.
        let keys = |t: &Literal| unsafe { &(*t.0).keys };
        (other as &dyn std::any::Any).downcast_ref::<Literal>().is_some_and(|o| self.0 == o.0 || keys(self) == keys(o))
    }

    fn writes(&self) -> &'static [AliasClass] {
        RECORD_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, (values, n): (*const u8, usize), to: *mut u8) {
        let (i, t) = (&mut (*(lang as *mut JsLang)).0, &*self.0);
        let values = std::slice::from_raw_parts(values.cast::<Value>(), n);
        *to.cast::<Value>() = i.make_plain_object_templated(&t.props, &t.keys, values.iter().cloned());
    }

    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64 {
        let (i, t) = (&mut (*(lang as *mut JsLang)).0, &*self.0);
        handle_of(i.make_plain_object_templated(&t.props, &t.keys, given(words, moved)))
    }

    fn place(&self, fb: &mut FunctionBuilder<'_>, view: *const u8, pins: &mut Pins, words: &[IrValue], _: Block) -> Option<IrValue> {
        View::at(view).place_record(fb, pins, self.0 as usize, words)
    }

    fn takes(&self, view: *const u8, k: usize) -> MayWrite {
        View::at(view).record_takes(self.0 as usize, k)
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// The RegExps of a literal, which the code that makes them keeps.
pub(crate) struct Matcher(pub(crate) *const Pattern);

impl Matcher {
    /// One with this `lastIndex`.
    ///
    /// # Safety
    /// `lang` is the interpreter.
    unsafe fn object(&self, lang: *mut u8, last: Value) -> Value {
        let made = (*self.0).object(&mut (*(lang as *mut JsLang)).0);
        let made = made.unwrap_or_default();
        if let (Value::Obj(o), false) = (&made, matches!(last, Value::Num(n) if n.to_bits() == 0)) {
            o.borrow_mut().props.write_data_slot(0, &last);
        }
        made
    }
}

impl RecordKind for Matcher {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, name: FieldName) -> Option<usize> {
        (name_text(name)? == "lastIndex").then_some(0)
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        (other as &dyn std::any::Any).downcast_ref::<Matcher>().is_some_and(|o| self.0 == o.0)
    }

    fn writes(&self) -> &'static [AliasClass] {
        LIST_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, (values, _): (*const u8, usize), to: *mut u8) {
        *to.cast::<Value>() = self.object(lang, (*values.cast::<Value>()).clone());
    }

    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64 {
        handle_of(self.object(lang, given(words, moved).next().unwrap_or_default()))
    }

    fn place(&self, fb: &mut FunctionBuilder<'_>, view: *const u8, pins: &mut Pins, words: &[IrValue], _: Block) -> Option<IrValue> {
        View::at(view).place_record(fb, pins, self.0 as usize, words)
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// An array of `count` values.
pub(crate) struct List {
    pub(crate) count: usize,
    /// It has room for more.
    pub(crate) grows: bool,
}

impl List {
    pub(crate) fn of(count: usize) -> List {
        List { count, grows: false }
    }
}

/// The room of an array of `count` elements that grew to that.
pub(super) fn grown_room(count: usize) -> usize {
    count.next_power_of_two().max(4)
}

impl RecordKind for List {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, _: FieldName) -> Option<usize> {
        None
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        (other as &dyn std::any::Any).downcast_ref::<List>().is_some_and(|o| self.count == o.count)
    }

    fn elements(&self) -> Option<usize> {
        Some(self.count)
    }

    fn inherited(&self, view: *const u8, name: FieldName) -> Option<Steady> {
        View::at(view).array_read(name)
    }

    fn inherits(&self, look: *const u8, name: FieldName) -> Option<lumen_vm::bytecode::jit::Known> {
        Look::at(look).array_reads(name_text(name)?)
    }

    fn counts(&self, name: FieldName) -> bool {
        name_text(name) == Some("length")
    }

    fn steps(&self) -> bool {
        true
    }

    fn writes(&self) -> &'static [AliasClass] {
        LIST_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, (values, n): (*const u8, usize), to: *mut u8) {
        let i = &mut (*(lang as *mut JsLang)).0;
        *to.cast::<Value>() = crate::ir::runtime::list_of(i, std::slice::from_raw_parts(values.cast(), n));
    }

    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64 {
        let i = &mut (*(lang as *mut JsLang)).0;
        handle_of(if self.grows {
            i.make_array_with_room(given(words, moved).collect(), grown_room(words.len()))
        } else {
            i.make_array_iter(given(words, moved))
        })
    }

    fn place(&self, fb: &mut FunctionBuilder<'_>, view: *const u8, pins: &mut Pins, words: &[IrValue], _: Block) -> Option<IrValue> {
        View::at(view).place_list(fb, pins, words, self.grows)
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// The name that an object and its prototypes are asked for.
pub(super) fn name_text<'a>(name: FieldName) -> Option<&'a str> {
    // SAFETY: the shared JIT passes a prototype of this language, which outlives the building.
    if let FieldName::Const(q, k) = name { field_text(unsafe { &*q.cast::<Proto<JsLang>>() }, k) } else { None }
}

/// The `arguments` of a call with so many. With `callee` the function comes behind them, which the object
/// has by that name.
pub(crate) struct Arguments {
    pub(crate) count: usize,
    pub(crate) callee: bool,
}

impl Arguments {
    /// The object of these values.
    fn object(&self, lang: *mut u8, values: &[Value]) -> Value {
        let (args, callee) = values.split_at(self.count);
        // SAFETY: the shared JIT passes the language.
        Value::Obj(unsafe { (*lang.cast::<JsLang>()).0.arguments_of(args, callee.first().and_then(Value::as_obj)) })
    }
}

impl RecordKind for Arguments {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, name: FieldName) -> Option<usize> {
        (self.callee && name_text(name) == Some("callee")).then_some(self.count)
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        (other as &dyn std::any::Any).downcast_ref::<Arguments>().is_some_and(|o| (self.count, self.callee) == (o.count, o.callee))
    }

    fn elements(&self) -> Option<usize> {
        Some(self.count)
    }

    fn counts(&self, name: FieldName) -> bool {
        name_text(name) == Some("length")
    }

    fn writes(&self) -> &'static [AliasClass] {
        LIST_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, (values, n): (*const u8, usize), to: *mut u8) {
        *to.cast::<Value>() = self.object(lang, std::slice::from_raw_parts(values.cast(), n));
    }

    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64 {
        handle_of(self.object(lang, &given(words, moved).collect::<Vec<_>>()))
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// The iterator that a method of a Map, a Set or an array (`OF`, see
/// [`crate::builtins::collections::cursor_of`]) makes. `KIND`: see [`crate::builtins::collections::Cursor`].
pub(crate) struct Entries<const OF: u8, const KIND: u8>;

impl<const OF: u8, const KIND: u8> Entries<OF, KIND> {
    pub(crate) fn of() -> std::sync::Arc<dyn RecordKind> {
        std::sync::Arc::new(Self)
    }
}

impl<const OF: u8, const KIND: u8> RecordKind for Entries<OF, KIND> {
    fn tag(&self) -> u8 {
        TAG_OBJ
    }

    fn field(&self, _: FieldName) -> Option<usize> {
        None
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        (other as &dyn std::any::Any).is::<Self>()
    }

    fn loops(&self) -> Option<f64> {
        Some(match OF {
            LIST => crate::builtins::array_iterator::MORE[usize::from(KIND)],
            _ => LoopAt::first(KIND).number(),
        })
    }

    fn writes(&self) -> &'static [AliasClass] {
        LIST_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, (values, _): (*const u8, usize), to: *mut u8) {
        let i = &(*(lang as *mut JsLang)).0;
        *to.cast::<Value>() = cursor_of(i, &*values.cast::<Value>(), OF, KIND).unwrap_or_default();
    }

    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64 {
        let i = &(*(lang as *mut JsLang)).0;
        given(words, moved).next().and_then(|over| cursor_of(i, &over, OF, KIND)).map_or(0, handle_of)
    }

    unsafe fn busy(&self, lang: *mut u8) -> bool {
        record_busy(lang)
    }
}

/// The text of texts, numbers and other values with a fixed text, one after another.
pub(crate) struct Joined;

impl RecordKind for Joined {
    fn tag(&self) -> u8 {
        TAG_STR
    }

    fn field(&self, _: FieldName) -> Option<usize> {
        None
    }

    fn alike(&self, other: &dyn RecordKind) -> bool {
        (other as &dyn std::any::Any).is::<Joined>()
    }

    fn always(&self) -> bool {
        true
    }

    fn extend(&self, fb: &mut FunctionBuilder<'_>, words: &[IrValue], miss: Block) -> Option<IrValue> {
        let &[text, one] = words else { return None };
        super::layout::append_character(fb, text, one, miss)
    }

    fn writes(&self) -> &'static [AliasClass] {
        TEXT_WRITES
    }

    unsafe fn make(&self, lang: *mut u8, (values, n): (*const u8, usize), to: *mut u8) {
        let values = std::slice::from_raw_parts(values.cast::<Value>(), n);
        *to.cast::<Value>() = Value::Str((*lang.cast::<JsLang>()).joined(values));
    }

    unsafe fn words(&self, lang: *mut u8, words: &[u64], moved: u32) -> u64 {
        let l = &mut *lang.cast::<JsLang>();
        if let Some(text) = extended(words, moved) {
            return handle_of(Value::Str(text));
        }
        let short = l.joined_often(std::slice::from_raw_parts(words.as_ptr().cast::<PackedValue>(), words.len()));
        let text = match short {
            Some(text) => {
                release_joined(words, moved);
                text
            }
            None => l.joined(&given(words, moved).collect::<Vec<_>>()),
        };
        handle_of(Value::Str(text))
    }

    unsafe fn busy(&self, _: *mut u8) -> bool {
        false
    }
}

/// A join that already has its result needs only to release the references it was given.
///
/// # Safety
/// Each set bit names an owned word in `words` that has not been consumed.
#[inline]
unsafe fn release_joined(words: &[u64], mut moved: u32) {
    while moved != 0 {
        let k = moved.trailing_zeros() as usize;
        drop(PackedValue::from_bits(words[k]));
        moved &= moved - 1;
    }
}

/// A text or whole number that can follow the accumulator without fixing a seam.
#[inline]
fn suffix<'a>(first: &LStr, value: &'a Value, digits: &'a mut IntegerBuffer) -> Option<&'a str> {
    match value {
        Value::Str(s) if !LStr::ptr_eq(first, s) && s.len() <= first.len().max(64) && s.as_bytes().first() != Some(&0xF4) => Some(s),
        Value::Num(n) => digits.exact(*n),
        _ => None,
    }
}

/// Keep the borrowed texts and formatted digits until the entire suffix is known to fit.
fn extend_many(first: &mut LStr, rest: &[PackedValue]) -> Option<()> {
    use lumen_vm::bytecode::jit::MOST_VALUES;
    if rest.len() > MOST_VALUES { return None; }
    let mut held = [const { None }; MOST_VALUES];
    let mut digits: [IntegerBuffer; MOST_VALUES] = std::array::from_fn(|_| IntegerBuffer::default());
    let mut parts = [""; MOST_VALUES];
    for (k, (slot, buf)) in held.iter_mut().zip(&mut digits).take(rest.len()).enumerate() {
        let value = slot.insert(rest[k].get());
        parts[k] = suffix(first, value, buf)?;
    }
    first.push_parts(&parts[..rest.len()]);
    Some(())
}

/// Join into a transferred text or consume a temporary next to an integer.
/// On a miss nothing has been changed or consumed.
///
/// # Safety
/// They are words of live values.
unsafe fn extended(words: &[u64], moved: u32) -> Option<LStr> {
    let values = std::slice::from_raw_parts(words.as_ptr().cast::<PackedValue>(), words.len());
    let text = |v: &PackedValue| v.handle::<LStr>(PACK_STR);
    let (first, rest) = values.split_first()?;
    let is_moved = |k: usize| moved >> k & 1 != 0;
    if let Some(n) = first.as_num() {
        let [last] = rest else { return None };
        if !is_moved(1) { return None; }
        let last = text(last)?;
        // A temporary with no other owner cannot be in the cache of repeated joins.
        if last.strong_count() != 1 { return None; }
        let made = last.concat_integer(n, false)?;
        drop(ManuallyDrop::into_inner(last));
        return Some(made);
    }
    let mut first = text(first)?;
    if first.is_empty() {
        let [only] = rest else { return None };
        let only = text(only)?;
        let made = if is_moved(1) { ManuallyDrop::into_inner(only) } else { LStr::clone(&only) };
        if is_moved(0) {
            drop(ManuallyDrop::into_inner(first));
        }
        return Some(made);
    }
    // A long one that is shared stays a part of the new one instead of being copied.
    if !is_moved(0) || first.is_cons() || (first.strong_count() != 1 && first.len() >= lumen_vm::string::CONS_MIN) {
        return None;
    }
    if let [only] = rest {
        let (value, mut digits) = (only.get(), IntegerBuffer::default());
        let part = suffix(&first, &value, &mut digits)?;
        first.push(part);
    } else if let [a, b] = rest {
        // Keep a short suffix off the general path with room for every operand.
        let (mut left, mut right) = (IntegerBuffer::default(), IntegerBuffer::default());
        let (a, b) = (a.get(), b.get());
        let parts = [suffix(&first, &a, &mut left)?, suffix(&first, &b, &mut right)?];
        first.push_parts(&parts);
    } else {
        extend_many(&mut first, rest)?;
    }
    release_joined(&words[1..], moved >> 1);
    Some(ManuallyDrop::into_inner(first))
}

#[test]
fn joins_consume_only_transferred_references_even_for_aliases() {
    let mut engine = crate::Engine::new();
    let root = LStr::from("abcdefgh".repeat(48).as_str());
    let part = root.sub(&root.as_str()[8..48]);
    let other = root.sub(&root.as_str()[16..56]);
    assert!(part.is_view() && other.is_view());
    let counts = || [root.strong_count(), part.strong_count(), other.strong_count()];
    let before = counts();
    for inputs in [&[&part, &part][..], &[&root, &part], &[&part, &root], &[&part, &other, &other]] {
        let expected = inputs.iter().map(|s| s.as_str()).collect::<String>();
        for moved in 0..1u32 << inputs.len() {
            let words: Vec<_> = inputs.iter().enumerate().map(|(k, &s)| {
                let word = PackedValue::pack(Value::Str(s.clone()));
                let bits = word.bits();
                if moved & (1 << k) != 0 {
                    std::mem::forget(word);
                }
                bits
            }).collect();
            // SAFETY: JsLang is transparent over the engine's interpreter. Each moved word owns
            // a clone and the other words borrow the live inputs. The result owns one handle.
            let result = unsafe {
                let lang = std::ptr::from_mut(&mut *engine.interp).cast();
                PackedValue::from_bits(PACK_STR | Joined.words(lang, &words, moved)).into_value()
            };
            let Value::Str(text) = result else { panic!("expected a string") };
            assert_eq!(text.as_str(), expected);
            drop(text);
            // These joins exceed the short-text cache limit.
            assert_eq!(counts(), before, "moved mask {moved:b}");
        }
    }
}

/// What the leaf of an instruction may write when it only makes a record or a list, starts a loop or
/// takes a list apart, and counts what that holds or what was there: it collects nothing and runs no
/// code.
pub(crate) fn leaf_writes(insn: &lumen_vm::bytecode::Insn) -> Option<&'static [AliasClass]> {
    use super::layout::LOOP_WRITES;
    use crate::ir::runtime::code;
    match insn.opcode() {
        code::NEW_RECORD | code::NEW_LIST | code::NEW_COPY => Some(RECORD_WRITES),
        code::NEW_OBJECT if insn.c() == 0 => Some(RECORD_WRITES),
        code::NEW_LITERAL if insn.b() == 1 => Some(RECORD_WRITES),
        code::ITERATE | code::UNPACK => Some(LOOP_WRITES),
        code::NEW_TARGET => Some(&[]),
        _ => None,
    }
}

type Pins = Vec<std::rc::Rc<dyn std::any::Any>>;

/// The values of `words`: those with their bit in `moved` take over its reference.
///
/// # Safety
/// They are words of live values.
pub(crate) unsafe fn given(words: &[u64], moved: u32) -> impl ExactSizeIterator<Item = Value> + '_ {
    words.iter().enumerate().map(move |(k, &w)| {
        let w = std::mem::ManuallyDrop::new(PackedValue::from_bits(w));
        if moved >> k & 1 == 0 { w.unpack() } else { std::mem::ManuallyDrop::into_inner(w).into_value() }
    })
}

/// The handle of the value `v`, with its reference.
pub(crate) fn handle_of(v: Value) -> u64 {
    std::mem::ManuallyDrop::new(PackedValue::pack(v)).payload()
}

/// Whether work waits that only the ordinary instruction that makes an object gets to.
///
/// # Safety
/// `lang` is the interpreter.
pub(crate) unsafe fn record_busy(lang: *mut u8) -> bool {
    let i = &(*(lang as *mut JsLang)).0;
    i.terminating || lumen_common::buffer::gc_pressure() || (crate::cpuprof::pending() && i.cpu_prof.is_some())
}
