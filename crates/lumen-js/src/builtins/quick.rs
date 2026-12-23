//! The usual case of natives, for calls that need no frame: no user code runs, nothing is thrown, and
//! a call that is not usual changes nothing. Native code calls them on words (see [`WordFn`]).

use super::array_fast::{array_at, array_concat, array_includes, array_index_of, array_join, array_shift, array_slice, finds_arrays, plain_len, shift_dense, store_len};
use super::collection_data::CollectionKind;
use super::collections::{borrowed, cursor_of, kept_word, map_clear, map_delete, map_entries, map_keys, map_set_iter_next, map_values, set_clear, set_delete, set_entries, set_values};
use super::string_words::own_word;
use super::typedarray::{self, tad_fill, ta_set, ta_subarray};
use super::primitives::{nf_number, nf_number_is_finite, nf_number_is_integer, nf_number_is_nan};
use super::{ta_buffer_get, ta_bytelength_get, ta_byteoffset_get, array_splice, nf_array_pop, nf_object_entries, nf_object_keys, nf_object_values, norm_index, pop_dense};
use crate::bytecode::shared::emit::layout::{is_collection, pop_word, ELEMENT_WRITES, ENTRY_WRITES, RECORD_WRITES, VIEW_WRITES};
use crate::bytecode::shared::emit::records::Entries;
use crate::interpreter::{Interp, MAX_STR_LEN};
use crate::value::{Callable, Exotic, Gc, NativeFn, Object, PackedValue, Value};
use lumen_codegen::ir::AliasClass;
use lumen_vm::bytecode::jit::{WordFn, WordGives, WordInlineFn, WordMakes};
use lumen_vm::heap::Ref;
use std::cell::RefCell;

type Run = fn(&mut Interp, &Value, &[Value]) -> Option<Value>;

struct Quick {
    native: NativeFn,
    run: Run,
    least: u8,
    args: u8,
    gives: WordGives,
    writes: &'static [AliasClass],
    releases: bool,
    makes: Option<WordMakes>,
    inline: Option<WordInlineFn>,
}

const fn releasing(q: Quick) -> Quick {
    Quick { releases: true, ..q }
}

const fn in_place(q: Quick, inline: WordInlineFn) -> Quick {
    Quick { inline: Some(inline), ..q }
}

const fn quick(native: NativeFn, run: Run, least: u8, args: u8, gives: WordGives, writes: &'static [AliasClass]) -> Quick {
    Quick { native, run, least, args, gives, writes, releases: false, makes: None, inline: None }
}

/// The method `native` of Maps, or with `SET` of Sets, that makes an iterator.
const fn iterates<const SET: bool, const KIND: u8>(native: NativeFn) -> Quick {
    let makes = Some(WordMakes { of: Entries::<SET, KIND>::of, guard: is_collection::<SET> });
    Quick { makes, ..quick(native, cursor::<SET, KIND>, 0, 0, WordGives::Own, RECORD_WRITES) }
}

const COUNT: usize = 31;
static QUICK: [Quick; COUNT] = {
    use WordGives::{Kept, Number, Own, Truth};
    [
        quick(array_slice, slice, 0, 2, Own, RECORD_WRITES),
        quick(array_concat, concat, 1, 1, Own, RECORD_WRITES),
        quick(array_join, join, 0, 1, Own, RECORD_WRITES),
        quick(array_index_of, index_of, 1, 1, Number, &[]),
        quick(array_includes, includes, 1, 1, Truth, &[]),
        quick(nf_object_keys, keys, 1, 1, Own, RECORD_WRITES),
        quick(nf_object_values, values, 1, 1, Own, RECORD_WRITES),
        quick(nf_object_entries, entries, 1, 1, Own, RECORD_WRITES),
        quick(tad_fill, fill, 1, 3, Kept, VIEW_WRITES),
        quick(ta_set, set, 1, 2, Kept, VIEW_WRITES),
        quick(ta_subarray, subarray, 0, 2, Own, RECORD_WRITES),
        iterates::<true, 0>(set_values),
        iterates::<true, 2>(set_entries),
        iterates::<false, 0>(map_values),
        iterates::<false, 1>(map_keys),
        iterates::<false, 2>(map_entries),
        quick(nf_number, number, 1, 1, Number, &[]),
        releasing(quick(map_delete, delete::<false>, 1, 1, Truth, ENTRY_WRITES)),
        releasing(quick(set_delete, delete::<true>, 1, 1, Truth, ENTRY_WRITES)),
        releasing(quick(array_splice, splice, 1, 2, Own, ELEMENT_WRITES)),
        quick(array_at, at, 1, 1, Kept, &[]),
        quick(ta_buffer_get, view_buffer, 0, 0, Kept, &[]),
        quick(ta_byteoffset_get, view_offset, 0, 0, Number, &[]),
        quick(ta_bytelength_get, view_bytes, 0, 0, Number, &[]),
        in_place(quick(nf_array_pop, pop, 0, 0, Own, ELEMENT_WRITES), pop_word),
        quick(array_shift, shift, 0, 0, Own, ELEMENT_WRITES),
        releasing(quick(map_clear, clear::<false>, 0, 0, Kept, ENTRY_WRITES)),
        releasing(quick(set_clear, clear::<true>, 0, 0, Kept, ENTRY_WRITES)),
        quick(nf_number_is_finite, |_, _, a| tests(a, f64::is_finite), 1, 1, Truth, &[]),
        quick(nf_number_is_nan, |_, _, a| tests(a, f64::is_nan), 1, 1, Truth, &[]),
        quick(nf_number_is_integer, |_, _, a| tests(a, |n| n.is_finite() && n.fract() == 0.0), 1, 1, Truth, &[]),
    ]
};

/// A native constructor, and what makes in its usual case what `new` of it gives: from the `prototype` it has and the
/// arguments. `None`, nothing having changed, when the constructor itself has to run.
pub(super) type Maker = (NativeFn, fn(&mut Interp, Gc, &[Value]) -> Option<Value>);

static MAKERS: [&[Maker]; 3] = [&super::collections::MAKERS, &typedarray::MAKERS, &super::date::MAKERS];

/// `new callee(...args)` for a native constructor in its usual case.
pub(crate) fn construct(i: &mut Interp, callee: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(f) = callee else { return None };
    let (make, proto) = {
        let b = f.try_borrow().ok()?;
        let Callable::Native(native) = b.call else { return None };
        let (_, make) = MAKERS.iter().copied().flatten().find(|(f, _)| *f as usize == native as usize)?;
        let proto = i.maker_proto.get(&b.props, "prototype").filter(|p| !p.accessor())?.value();
        let Value::Obj(proto) = proto else { return None };
        (*make, proto)
    };
    make(i, proto, args)
}

fn find(f: NativeFn) -> Option<usize> {
    QUICK.iter().position(|q| q.native as usize == f as usize)
}

/// The usual case of a call of `f`; `None`, nothing having changed, when the ordinary call is needed.
pub(crate) fn try_call(i: &mut Interp, f: NativeFn, this: &Value, args: &[Value]) -> Option<Value> {
    let q = &QUICK[find(f)?];
    (usize::from(q.least)..=usize::from(q.args)).contains(&args.len()).then(|| (q.run)(i, this, args))?
}

pub(crate) fn word_fn(f: NativeFn) -> Option<WordFn> {
    const WORDS: [unsafe extern "C" fn(*mut u8, u64, u64, u64) -> u64; COUNT] =
        [
            word::<0>, word::<1>, word::<2>, word::<3>, word::<4>, word::<5>, word::<6>, word::<7>, word::<8>, word::<9>, word::<10>,
            word::<11>, word::<12>, word::<13>, word::<14>, word::<15>, word::<16>, word::<17>, word::<18>, word::<19>, word::<20>, word::<21>,
            word::<22>, word::<23>, word::<24>, word::<25>, word::<26>, word::<27>, word::<28>, word::<29>, word::<30>,
        ];
    let at = find(f)?;
    let q = &QUICK[at];
    let Quick { args, least, gives, writes, releases, makes, inline, .. } = *q;
    let wide: Option<unsafe extern "C" fn(*mut u8, u64, u64, u64, u64) -> u64> = if q.args > 2 { Some(wide_fill) } else { None };
    Some(WordFn { call: WORDS[at], inline, args, least, gives, writes, caches: &[], releases, makes, wide, many: None })
}

unsafe extern "C" fn word<const K: usize>(lang: *mut u8, this: u64, a: u64, b: u64) -> u64 {
    words(lang, &QUICK[K], this, [a, b])
}

unsafe extern "C" fn wide_fill(lang: *mut u8, this: u64, a: u64, b: u64, c: u64) -> u64 {
    const FILL: usize = 8;
    const { assert!(QUICK[FILL].args == 3) };
    words(lang, &QUICK[FILL], this, [a, b, c])
}

/// The word of what `q` gives, called on the word `this` with those of `given` that are no holes.
///
/// # Safety
/// `lang` is the language, and the words are of live values.
unsafe fn words<const N: usize>(lang: *mut u8, q: &Quick, this: u64, given: [u64; N]) -> u64 {
    use lumen_vm::value::PackSpec;
    const HOLE: u64 = <crate::value::JsPack as PackSpec>::HOLE;
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    if i.terminating || lumen_common::buffer::gc_pressure() {
        return HOLE;
    }
    let n = given.iter().take_while(|w| **w != HOLE).count();
    let this = borrowed(this);
    let args = given.map(|w| if w == HOLE { std::mem::ManuallyDrop::new(Value::Undefined) } else { borrowed(w) });
    // SAFETY: `ManuallyDrop` has the layout of what it holds.
    let args = std::slice::from_raw_parts(args.as_ptr().cast::<Value>(), n);
    let v = (q.run)(i, &this, args);
    if matches!(q.gives, WordGives::Own) { own_word(v) } else { kept_word(v) }
}

/// Objects that have not changed since something about them was found out.
pub(crate) struct Unchanged {
    /// The first of them, a prototype.
    proto: usize,
    flags: Vec<lumen_vm::heap::Flag>,
}

impl Unchanged {
    fn of(objects: &[&Gc]) -> Option<Unchanged> {
        let flags = objects.iter().map(|o| o.watch()).collect::<Option<Vec<_>>>()?;
        Some(Unchanged { proto: Gc::as_ptr(objects[0]) as usize, flags })
    }

    #[inline]
    fn holds(&self, proto: &Gc) -> bool {
        self.proto == Gc::as_ptr(proto) as usize && self.flags.iter().all(|f| f.holds())
    }
}

/// What was found out about the realm's own prototypes.
#[derive(Default)]
pub(crate) struct Proofs {
    /// The prototype of arrays makes arrays in turn, and neither it nor its own says that arrays are not
    /// spread.
    arrays: RefCell<Option<Unchanged>>,
    /// The text of an array is that of its elements with commas between them.
    joined: RefCell<Option<Unchanged>>,
    /// Views of one kind make views of that kind, and their `buffer` is the usual one.
    views: RefCell<Vec<Unchanged>>,
    /// A loop over an iterator of a Map or Set runs the `next` it was made with, and nothing else.
    cursors: RefCell<Vec<Unchanged>>,
    /// Arrays inherit no property that is named as a number is written, but for elements.
    numbers: RefCell<Option<Unchanged>>,
}

/// Whether the array `o` has no property named as the number `n` that is no index, nor inherits one.
#[inline]
pub(crate) fn lacks_number(i: &Interp, o: &Gc) -> bool {
    let known = || i.lang.quick.numbers.borrow().as_ref().is_some_and(|p| p.holds(&i.array_proto));
    bare_array(i, o).is_some() && (known() || numbers_proof(i).is_some())
}

#[cold]
fn numbers_proof(i: &Interp) -> Option<()> {
    let b = i.array_proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let top = above.try_borrow().ok()?;
    let number = |name: &str| name.starts_with(|c: char| c == '-' || c.is_ascii_digit()) || matches!(name, "NaN" | "Infinity");
    let plain = |b: &Object| b.ic_plain.get() && !b.props.iter_named().any(|(name, _)| number(name));
    if !plain(&b) || !plain(&top) || top.proto.is_some() {
        return None;
    }
    *i.lang.quick.numbers.borrow_mut() = Some(Unchanged::of(&[&i.array_proto, above])?);
    Some(())
}

fn pop(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    pop_dense(i, this)
}

fn shift(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    shift_dense(i, this)
}

fn at(_: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let (Value::Obj(o), Value::Num(n)) = (this, &args[0]) else { return None };
    let b = o.try_borrow().ok().filter(|b| matches!(b.exotic, Exotic::Array) && b.ic_plain.get())?;
    let all = b.props.packed_elements()?;
    if !matches!(b.props.length_property()?.value(), Value::Num(len) if len == all.len() as f64) {
        return None;
    }
    let n = if n.is_nan() { 0.0 } else { n.trunc() };
    let k = if n < 0.0 { all.len() as f64 + n } else { n };
    if k < 0.0 || k >= all.len() as f64 {
        return Some(Value::Undefined);
    }
    Some(&all[k as usize]).filter(|v| !v.is_hole()).map(PackedValue::unpack)
}

/// The view `this`, what it views, and how many elements it has.
fn view(i: &Interp, this: &Value) -> Option<(usize, crate::value::TaInfo, usize)> {
    let Value::Obj(o) = this else { return None };
    let at = Gc::as_ptr(o) as usize;
    let info = *i.typed_arrays.get(&at)?;
    Some((at, info, i.ta_len(&info)?))
}

/// [`typedarray::win_span`] of `this`, when it has a record.
fn span(this: &Value) -> Option<(usize, usize, usize)> {
    typedarray::win_span(this.as_obj()?)
}

fn view_buffer(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let at = match span(this) {
        Some(_) => Gc::as_ptr(this.as_obj()?) as usize,
        None => view(i, this)?.0,
    };
    i.ta_buffer.get(&at).cloned()
}

fn view_offset(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let offset = match span(this) {
        Some((offset, ..)) => offset,
        None => view(i, this)?.1.offset,
    };
    Some(Value::Num(offset as f64))
}

fn view_bytes(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let bytes = match span(this) {
        Some((_, len, size)) => len * size,
        None => {
            let (_, info, len) = view(i, this)?;
            len * info.kind.elsize()
        }
    };
    Some(Value::Num(bytes as f64))
}

fn number(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    match &args[0] {
        Value::Obj(_) | Value::Sym(_) | Value::BigInt(_) => None,
        v => i.to_number(v).ok().map(Value::Num),
    }
}

fn cursor<const SET: bool, const KIND: u8>(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    cursor_of(i, this, SET, KIND)
}

/// Whether a loop over the iterator `b` of a Map or Set finds only what the language gave it.
pub(crate) fn cursor_usual(i: &Interp, b: &Object) -> bool {
    let bare = b.ic_plain.get() && matches!(b.exotic, Exotic::None) && b.props.is_bare();
    let Some(proto) = b.proto.as_ref().filter(|_| bare) else { return false };
    i.lang.quick.cursors.borrow().iter().any(|p| p.holds(proto)) || cursors_proof(i, proto).is_some()
}

/// The prototypes that the iterators of Maps and Sets have, when loops over those find only what the
/// language gave them.
pub(crate) fn usual_cursors(i: &Interp) -> Option<Vec<Gc>> {
    let mut all = Vec::with_capacity(4);
    for key in ["%MapIteratorPrototype%", "%SetIteratorPrototype%"] {
        let proto = i.extra_protos.get(key)?;
        if !i.lang.quick.cursors.borrow().iter().any(|p| p.holds(proto)) {
            cursors_proof(i, proto)?;
        }
        all.push(proto.clone());
        all.push(proto.try_borrow().ok()?.proto.clone()?);
    }
    Some(all)
}

#[cold]
fn cursors_proof(i: &Interp, proto: &Gc) -> Option<()> {
    let key = super::well_known_key(i, "iterator")?;
    let b = proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let top = above.try_borrow().ok()?;
    let plain = |b: &Object| b.ic_plain.get() && matches!(b.exotic, Exotic::None);
    let native = |b: &Object, name: &str, f: NativeFn| {
        let held = b.props.get(name).filter(|p| !p.accessor()).map(|p| p.value());
        let held = held.as_ref().and_then(|v| v.as_obj()?.try_borrow().ok());
        held.is_some_and(|b| matches!(b.call, Callable::Native(g) if g as usize == f as usize))
    };
    if !plain(&b) || !plain(&top) || b.props.get(&key).is_some() || !native(&b, "next", map_set_iter_next) || !native(&top, &key, super::return_this) {
        return None;
    }
    let proof = Unchanged::of(&[proto, above])?;
    let mut all = i.lang.quick.cursors.borrow_mut();
    all.retain(|p| p.flags.iter().all(|f| f.holds()));
    all.push(proof);
    Some(())
}

/// The array `v` with no other property than its elements and `length`, that all methods see as the
/// language made it.
#[inline]
fn usual_array<'a>(i: &Interp, v: &'a Value) -> Option<Ref<'a, Object>> {
    let Value::Obj(o) = v else { return None };
    let b = bare_array(i, o)?;
    arrays_usual(i, o).then_some(b)
}

#[inline]
fn bare_array<'a>(i: &Interp, o: &'a Gc) -> Option<Ref<'a, Object>> {
    let b = o.try_borrow().ok()?;
    let bare = matches!(b.exotic, Exotic::Array)
        && b.ic_plain.get()
        && b.props.only_length()
        && b.proto.as_ref().is_some_and(|p| Gc::ptr_eq(p, &i.array_proto));
    bare.then_some(b)
}

/// Whether `o` is an array as [`usual_array`] tells.
#[inline]
pub(super) fn is_usual_array(i: &Interp, o: &Gc) -> bool {
    bare_array(i, o).is_some() && arrays_usual(i, o)
}

fn arrays_usual(i: &Interp, o: &Gc) -> bool {
    if i.lang.quick.arrays.borrow().as_ref().is_some_and(|p| p.holds(&i.array_proto)) {
        return true;
    }
    arrays_proof(i, o).is_some()
}

#[cold]
fn arrays_proof(i: &Interp, o: &Gc) -> Option<()> {
    if !finds_arrays(i, o) {
        return None;
    }
    let spread = super::well_known_key(i, "isConcatSpreadable")?;
    let b = i.array_proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let ctor = b.props.get("constructor")?.value();
    let plain = |b: &Object| b.ic_plain.get() && b.props.get(&spread).is_none();
    let top = above.try_borrow().ok()?;
    if !plain(&b) || !plain(&top) || top.proto.is_some() {
        return None;
    }
    let proof = Unchanged::of(&[&i.array_proto, above, ctor.as_obj()?])?;
    *i.lang.quick.arrays.borrow_mut() = Some(proof);
    Some(())
}

fn joined_usual(i: &Interp) -> bool {
    if i.lang.quick.joined.borrow().as_ref().is_some_and(|p| p.holds(&i.array_proto)) {
        return true;
    }
    joined_proof(i).is_some()
}

#[cold]
fn joined_proof(i: &Interp) -> Option<()> {
    let own = super::well_known_key(i, "toPrimitive")?;
    let b = i.array_proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let top = above.try_borrow().ok()?;
    let native = |name: &str, f: NativeFn| {
        let held = b.props.get(name).filter(|p| !p.accessor()).map(|p| p.value());
        let held = held.as_ref().and_then(|v| v.as_obj()?.try_borrow().ok());
        held.is_some_and(|b| matches!(b.call, Callable::Native(g) if g as usize == f as usize))
    };
    let plain = |b: &Object| b.ic_plain.get() && b.props.get(&own).is_none();
    if !plain(&b) || !plain(&top) || top.proto.is_some() || !native("toString", super::array_to_string) || !native("join", array_join) {
        return None;
    }
    let proof = Unchanged::of(&[&i.array_proto, above])?;
    *i.lang.quick.joined.borrow_mut() = Some(proof);
    Some(())
}

/// The elements of a [`usual_array`] without holes.
#[inline]
fn elements(b: &Object) -> Option<&[PackedValue]> {
    let Value::Num(len) = b.props.length_property()?.value() else { return None };
    let all = b.props.packed_elements()?;
    (all.len() as f64 == len && !all.iter().any(PackedValue::is_hole)).then_some(all)
}

/// The position the argument `v` names in `len` elements, `none` when it is not given.
#[inline]
fn position(v: Option<&Value>, len: usize, none: usize) -> Option<usize> {
    match v {
        None | Some(Value::Undefined) => Some(none),
        Some(Value::Num(n)) => Some(norm_index(*n, len as i64) as usize),
        _ => None,
    }
}

fn slice(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let b = usual_array(i, this)?;
    let len = b.props.packed_elements()?.len();
    if !matches!(b.props.length_property()?.value(), Value::Num(n) if n == len as f64) {
        return None;
    }
    let from = position(args.first(), len, 0)?;
    let to = position(args.get(1), len, len)?.max(from);
    Object::slice_packed(&b, from, to, i.array_proto.clone()).map(Value::Obj)
}

fn concat(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let [other] = args else { return None };
    let (a, b) = (usual_array(i, this)?, usual_array(i, other)?);
    let (a, b) = (elements(&a)?, elements(&b)?);
    let mut all = Vec::with_capacity(a.len() + b.len());
    all.extend(a.iter().map(PackedValue::unpack));
    all.extend(b.iter().map(PackedValue::unpack));
    Some(i.make_array(all))
}

fn join(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let b = usual_array(i, this)?;
    let between = match args.first() {
        None | Some(Value::Undefined) => ",",
        Some(Value::Str(s)) => s.as_str(),
        _ => return None,
    };
    let all = elements(&b)?;
    let mut out = String::with_capacity(all.len() * (between.len() + 8));
    join_to(i, &mut out, all, between, 0)?;
    out.is_ascii().then(|| Value::from_string(out))
}

/// Arrays in arrays joined at most.
const NESTED: usize = 8;

fn join_to(i: &mut Interp, out: &mut String, all: &[PackedValue], between: &str, depth: usize) -> Option<()> {
    for (k, v) in all.iter().enumerate() {
        if k != 0 {
            out.push_str(between);
        }
        match &*v.get() {
            Value::Str(s) => out.push_str(s.as_str()),
            Value::Num(n) => i.push_number(out, *n),
            Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
            Value::Undefined | Value::Null => {}
            inner @ Value::Obj(_) if depth < NESTED && joined_usual(i) => {
                let b = usual_array(i, inner)?;
                join_to(i, out, elements(&b)?, ",", depth + 1)?;
            }
            _ => return None,
        }
        if out.len() > MAX_STR_LEN {
            return None;
        }
    }
    Some(())
}

/// The first element that is `v`, by `same` where the words of equal values differ.
fn search(i: &Interp, this: &Value, v: &Value, same: impl Fn(&Value, &Value) -> bool) -> Option<Option<usize>> {
    let b = usual_array(i, this)?;
    let Value::Num(len) = b.props.length_property()?.value() else { return None };
    let all = b.props.packed_elements().filter(|all| all.len() as f64 == len)?;
    let by_word = match v {
        Value::Num(n) => *n != 0.0 && !n.is_nan(),
        Value::Str(_) | Value::BigInt(_) => false,
        _ => true,
    };
    let want = PackedValue::bits_of(v);
    let at = if by_word {
        all.iter().position(|e| e.bits() == want || e.is_hole())
    } else {
        all.iter().position(|e| e.bits() == want && !matches!(v, Value::Num(_)) || e.is_hole() || same(&e.get(), v))
    };
    // What a hole reads as is for the ordinary call to find out.
    at.is_none_or(|at| !all[at].is_hole()).then_some(at)
}

fn delete<const SET: bool>(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let kind = if SET { CollectionKind::Set } else { CollectionKind::Map };
    let data = i.entries_of_mut(this.as_obj()?).filter(|data| data.kind() == kind)?;
    let key = if matches!(args[0], Value::Num(0.0)) { &Value::Num(0.0) } else { &args[0] };
    Some(Value::Bool(data.remove(key)))
}

fn clear<const SET: bool>(i: &mut Interp, this: &Value, _: &[Value]) -> Option<Value> {
    let kind = if SET { CollectionKind::Set } else { CollectionKind::Map };
    i.entries_of_mut(this.as_obj()?).filter(|data| data.kind() == kind)?.clear();
    Some(Value::Undefined)
}

fn tests(args: &[Value], what: impl Fn(f64) -> bool) -> Option<Value> {
    Some(Value::Bool(matches!(args[0], Value::Num(n) if what(n))))
}

fn splice(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let (len, from, count) = {
        let b = usual_array(i, this)?;
        let len = b.props.packed_elements()?.len();
        if plain_len(&b)? as usize != len {
            return None;
        }
        let from = position(args.first(), len, 0)?;
        let count = match args.get(1) {
            None => len - from,
            Some(Value::Num(n)) => (n.max(0.0) as usize).min(len - from),
            _ => return None,
        };
        (len, from, count)
    };
    let mut b = this.as_obj()?.try_borrow_mut().ok()?;
    let removed = b.props.splice_packed(len as u32, from, count, &[])?;
    store_len(&mut b, (len - count) as u32);
    drop(b);
    Some(i.make_array(removed))
}

fn index_of(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let at = search(i, this, &args[0], crate::bytecode::shared::lang::strict_equals)?;
    Some(Value::Num(at.map_or(-1.0, |at| at as f64)))
}

fn includes(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    search(i, this, &args[0], super::same_value_zero).map(|at| Value::Bool(at.is_some()))
}

fn keys(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    let names = i.shown_names(&b)?;
    Some(i.make_array_iter(names.list.iter().map(|(_, name)| name.clone())))
}

/// The value of the data property in `slot`.
fn value_in(b: &Object, slot: u32) -> Option<Value> {
    b.props.entry_at(slot as usize).filter(|p| !p.accessor()).map(|p| p.value())
}

fn values(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    let all = i.shown_names(&b)?.list.iter().map(|(slot, _)| value_in(&b, *slot)).collect::<Option<Vec<_>>>()?;
    Some(i.make_array(all))
}

fn entries(i: &mut Interp, _: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = &args[0] else { return None };
    let b = i.ordinary(o)?;
    let names = i.shown_names(&b)?;
    let pair = |(slot, name): &(u32, Value)| Some(i.make_array_iter([name.clone(), value_in(&b, *slot)?].into_iter()));
    let all = names.list.iter().map(pair).collect::<Option<Vec<_>>>()?;
    Some(i.make_array(all))
}

fn fill(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = this else { return None };
    let Value::Num(n) = args[0] else { return None };
    if let Some(len) = typedarray::win_len(o) {
        let from = position(args.get(1), len, 0)?;
        let to = position(args.get(2), len, len)?;
        if from >= to || typedarray::win_fill_elements(o, n, from, to) {
            return Some(this.clone());
        }
    }
    let info = *i.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
    let len = i.ta_len(&info)?;
    if info.kind.is_bigint() || i.buffer_immutable(info.buffer) {
        return None;
    }
    let from = position(args.get(1), len, 0)?;
    let to = position(args.get(2), len, len)?;
    if from < to {
        typedarray::fill_elements(i, &info, n, from, to);
    }
    Some(this.clone())
}

fn set(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let (Value::Obj(to), Value::Obj(from)) = (this, &args[0]) else { return None };
    let at = match args.get(1) {
        None | Some(Value::Undefined) => 0,
        Some(Value::Num(n)) if *n >= 0.0 && *n <= f64::from(u32::MAX) => *n as usize,
        _ => return None,
    };
    let to = *i.typed_arrays.get(&(Gc::as_ptr(to) as usize))?;
    let from = *i.typed_arrays.get(&(Gc::as_ptr(from) as usize))?;
    let (room, count) = (i.ta_len(&to)?, i.ta_len(&from)?);
    if to.kind != from.kind || at + count > room || i.buffer_immutable(to.buffer) {
        return None;
    }
    i.ta_copy_bytes(&from, 0, &to, at, count);
    Some(Value::Undefined)
}

fn subarray(i: &mut Interp, this: &Value, args: &[Value]) -> Option<Value> {
    let Value::Obj(o) = this else { return None };
    let mut info = *i.typed_arrays.get(&(Gc::as_ptr(o) as usize))?;
    let proto = {
        let b = o.try_borrow().ok()?;
        if !b.props.is_blank() {
            return None;
        }
        b.proto.clone()?
    };
    let len = i.ta_len(&info)?;
    if info.track || !views_usual(i, &proto, info.kind) {
        return None;
    }
    let from = position(args.first(), len, 0)?;
    let to = position(args.get(1), len, len)?.max(from);
    let buffer = i.ta_buffer.get(&(Gc::as_ptr(o) as usize))?.clone();
    info.offset += from * info.kind.elsize();
    info.len = to - from;
    Some(Value::Obj(typedarray::make_view(i, Some(proto), info, buffer)))
}

fn views_usual(i: &Interp, proto: &Gc, kind: crate::value::TaKind) -> bool {
    if i.lang.quick.views.borrow().iter().any(|p| p.holds(proto)) {
        return true;
    }
    views_proof(i, proto, kind).is_some()
}

#[cold]
fn views_proof(i: &Interp, proto: &Gc, kind: crate::value::TaKind) -> Option<()> {
    if !i.extra_protos.get(kind.name()).is_some_and(|p| Gc::ptr_eq(p, proto)) {
        return None;
    }
    let native = |f: &Value, is: usize| {
        f.as_obj().and_then(|f| f.try_borrow().ok()).is_some_and(|b| matches!(b.call, Callable::Native(f) if f as usize == is))
    };
    let b = proto.try_borrow().ok()?;
    let above = b.proto.as_ref()?;
    let ctor = b.props.get("constructor").filter(|p| !p.accessor())?.value();
    let ctor = ctor.as_obj()?;
    let c = ctor.try_borrow().ok()?;
    let maker = c.proto.as_ref()?;
    let species = super::well_known_key(i, "species")?;
    let made_here = matches!(c.call, Callable::Native(f) if typedarray::constructor_kind(f) == Some(kind))
        && c.ic_plain.get()
        && c.props.get(&species).is_none()
        && c.props.get("prototype").is_some_and(|p| matches!(p.value(), Value::Obj(p) if Gc::ptr_eq(&p, proto)));
    let given = maker.try_borrow().ok()?.props.get(&species).and_then(|p| p.getter().cloned())?;
    if !made_here || !native(&given, super::nf_species_getter as NativeFn as usize) {
        return None;
    }
    let buffer = above.try_borrow().ok()?.props.get("buffer").and_then(|p| p.getter().cloned())?;
    if b.props.get("buffer").is_some() || !native(&buffer, super::ta_buffer_get as NativeFn as usize) {
        return None;
    }
    let proof = Unchanged::of(&[proto, above, ctor, maker])?;
    let mut all = i.lang.quick.views.borrow_mut();
    all.retain(|p| p.flags.iter().all(|f| f.holds()));
    all.push(proof);
    Some(())
}
