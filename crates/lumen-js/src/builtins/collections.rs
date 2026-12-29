//! Collection installation and constructors; storage and method families have separate owners.

use super::collection_data::{CollectionData, CollectionKind};
use super::{ab, new_from_ctor, set_to_string_tag, step_iter_with};
use crate::interpreter::Interp;
use crate::value::Gc;
use crate::value::{Callable, NativeFn, Object, Value};

pub(super) mod brand;
pub(crate) mod insert;
mod iteration;
pub(crate) mod lookup;
mod set_methods;
mod strong;
mod weak;
pub(crate) use iteration::map_set_iter_next;
pub(crate) use iteration::map_set_iter_preview;
pub(crate) use iteration::{loop_step, map_set_iter_drain, map_set_iter_step, map_set_iter_try_step, Cursor, LoopAt};
#[cfg(feature = "jit")]
pub(crate) use iteration::{cursor_of, loop_over, word_entry, LIST, MAP, SEQUENCE, SET};
#[cfg(feature = "jit")]
pub(crate) use super::collection_data::EntriesAt;
#[cfg(feature = "jit")]
pub(crate) use strong::{map_clear, map_delete, set_clear, set_delete};
#[cfg(feature = "jit")]
pub(crate) use strong::{map_entries, map_keys, map_values, set_entries, set_values};
use set_methods::install_set_methods;
use strong::{install_map_like, install_map_methods};
use weak::install_weak;

fn incompatible(i: &Interp) -> Value {
    i.make_error("TypeError", "method called on an incompatible receiver")
}

/// Match the actual native function after the realm and proxy checks.
/// A brand mismatch takes the regular call path with a real error frame.
#[cfg(feature = "compiler")]
#[inline]
pub(crate) fn try_call(i: &mut Interp, f: NativeFn, this: &Value, args: &[Value]) -> Option<Value> {
    let addr = f as usize;
    if let Some(id) = lookup::number(f) {
        return lookup::read(i, this, args.first().unwrap_or(&Value::Undefined), id);
    }
    if addr == insert::map_set as NativeFn as usize {
        insert::map_set_owned(i, this, super::arg(args, 0), super::arg(args, 1))?;
        Some(this.clone())
    } else if addr == insert::set_add as NativeFn as usize {
        insert::set_add_owned(i, this, super::arg(args, 0))?;
        Some(this.clone())
    } else if addr == super::nf_array_push as NativeFn as usize && args.len() == 1 {
        super::push_dense(i, this, &args[0])
    } else {
        #[cfg(feature = "jit")]
        return super::quick::try_call(i, f, this, args);
        #[cfg(not(feature = "jit"))]
        None
    }
}

/// The natives of [`try_call`] whose result something else keeps and that release nothing, for
/// native code: they take and give words.
#[cfg(feature = "jit")]
pub(crate) fn word_fn(f: NativeFn) -> Option<lumen_vm::bytecode::jit::WordFn> {
    use crate::bytecode::shared::emit::layout::{entry_word, inherits_no_elements, push_word, ELEMENT_WRITES, ENTRY_WRITES};
    use lumen_vm::bytecode::jit::{WordFn, WordGives::Kept, WordMany};
    if f as usize == super::nf_array_push as NativeFn as usize {
        let many = WordMany { call: words_push, adds: Some(inherits_no_elements), move_one: Some(push_word::<true>) };
        return Some(WordFn { call: word_push, inline: Some(push_word::<false>), args: 1, writes: ELEMENT_WRITES, caches: &[], least: 1, gives: Kept, releases: false, spares_numbers: false, makes: None, wide: None, many: Some(many), counts: None });
    }
    if f as usize == super::flat_append as NativeFn as usize {
        return Some(WordFn { call: word_flat_append, inline: None, args: 2, writes: ELEMENT_WRITES, caches: &[], least: 2, gives: Kept, releases: false, spares_numbers: false, makes: None, wide: None, many: None, counts: None });
    }
    if f as usize == insert::map_set as NativeFn as usize {
        return Some(WordFn { call: word_map_set, inline: None, args: 2, writes: ENTRY_WRITES, caches: &[], least: 2, gives: Kept, releases: false, spares_numbers: false, makes: None, wide: None, many: None, counts: None });
    }
    if f as usize == insert::set_add as NativeFn as usize {
        return Some(WordFn { call: word_set_add, inline: None, args: 1, writes: ENTRY_WRITES, caches: &[], least: 1, gives: Kept, releases: false, spares_numbers: false, makes: None, wide: None, many: None, counts: None });
    }
    for (getter, call) in [(strong::map_size as NativeFn, word_size::<true> as unsafe extern "C" fn(_, _, _, _) -> _), (strong::set_size, word_size::<false>)] {
        if f as usize == getter as usize {
            return Some(WordFn { call, inline: None, args: 0, writes: &[], caches: &[], least: 0, gives: lumen_vm::bytecode::jit::WordGives::Number, releases: false, spares_numbers: false, makes: None, wide: None, many: None, counts: None });
        }
    }
    let id = lookup::number(f)?;
    macro_rules! ways {
        ($id:expr) => { (word_read::<{ $id }> as unsafe extern "C" fn(_, _, _, _) -> _, entry_word::<{ $id }> as lumen_vm::bytecode::jit::WordInlineFn) };
    }
    let (call, inline) = match id {
        lookup::MAP_GET => ways!(lookup::MAP_GET),
        lookup::MAP_HAS => ways!(lookup::MAP_HAS),
        lookup::SET_HAS => ways!(lookup::SET_HAS),
        lookup::WEAK_MAP_GET => ways!(lookup::WEAK_MAP_GET),
        lookup::WEAK_MAP_HAS => ways!(lookup::WEAK_MAP_HAS),
        _ => ways!(lookup::WEAK_SET_HAS),
    };
    let gives = if lookup::reads(id).1 { Kept } else { lumen_vm::bytecode::jit::WordGives::Truth };
    Some(WordFn { call, inline: Some(inline), args: 1, writes: &[], caches: &[], least: 1, gives, releases: false, spares_numbers: false, makes: None, wide: None, many: None, counts: None })
}

/// `Lang::len_fast` of the language.
#[cfg(feature = "jit")]
pub(crate) const LENGTH: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_length,
    inline: Some(crate::bytecode::shared::emit::layout::length_word),
    args: 0,
    least: 0,
    gives: lumen_vm::bytecode::jit::WordGives::Number,
    writes: &[],
    caches: &[],
    releases: false,
    spares_numbers: false,
    makes: None,
    wide: None, many: None, counts: None,
};

#[cfg(feature = "jit")]
unsafe extern "C" fn word_length(lang: *mut u8, of: u64, _: u64, _: u64) -> u64 {
    let i = &(*(lang as *const crate::bytecode::shared::lang::JsLang)).0;
    kept_word(borrowed(of).as_obj().and_then(|o| i.plain_length(o)))
}

/// `ElemSpec::append` of arrays.
#[cfg(feature = "jit")]
pub(crate) const APPEND: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_append,
    inline: Some(crate::bytecode::shared::emit::layout::append_word),
    args: 2,
    least: 2,
    gives: lumen_vm::bytecode::jit::WordGives::Kept,
    writes: crate::bytecode::shared::emit::layout::ELEMENT_WRITES,
    caches: &[],
    releases: false,
    spares_numbers: false,
    makes: None,
    wide: None, many: None, counts: None,
};

/// `ElemSpec::get_key` of objects.
#[cfg(feature = "jit")]
pub(crate) const GET_KEY: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_get_key,
    inline: Some(crate::bytecode::shared::emit::layout::get_key_word),
    args: 1,
    least: 1,
    gives: lumen_vm::bytecode::jit::WordGives::Kept,
    writes: &[],
    caches: crate::bytecode::shared::emit::layout::KEY_MEMO,
    releases: false,
    spares_numbers: false,
    makes: None,
    wide: None, many: None, counts: None,
};

/// `ElemSpec::set_key` of objects.
#[cfg(feature = "jit")]
pub(crate) const SET_KEY: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_set_key,
    inline: Some(crate::bytecode::shared::emit::layout::set_key_word),
    args: 2,
    least: 2,
    gives: lumen_vm::bytecode::jit::WordGives::Kept,
    writes: crate::bytecode::shared::emit::layout::PROPERTY_WRITES,
    caches: crate::bytecode::shared::emit::layout::KEY_MEMO,
    releases: false,
    spares_numbers: false,
    makes: None,
    wide: None, many: None, counts: None,
};

/// `ElemSpec::put` of objects.
#[cfg(feature = "jit")]
pub(crate) const PUT: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_put,
    inline: None,
    args: 2,
    least: 2,
    gives: lumen_vm::bytecode::jit::WordGives::Own,
    writes: crate::bytecode::shared::emit::layout::PUT_WRITES,
    caches: &[],
    releases: false,
    spares_numbers: false,
    makes: None,
    wide: None, many: None, counts: None,
};

/// The value the word `bits` names, whose count stays with the word's owner.
///
/// # Safety
/// `bits` is the word of a live value.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) unsafe fn borrowed(bits: u64) -> std::mem::ManuallyDrop<Value> {
    std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(bits).into_value())
}

/// The word of `v`, which something else keeps, or the hole.
#[cfg(feature = "jit")]
#[inline(always)]
pub(crate) fn kept_word(v: Option<Value>) -> u64 {
    use lumen_vm::value::PackSpec;
    v.map_or(<crate::value::JsPack as PackSpec>::HOLE, |v| crate::value::PackedValue::pack(v).bits())
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_push(lang: *mut u8, this: u64, v: u64, _: u64) -> u64 {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    kept_word(super::push_dense(i, &borrowed(this), &borrowed(v)))
}

#[cfg(feature = "jit")]
unsafe extern "C" fn words_push(lang: *mut u8, this: u64, args: *const u64, n: usize) -> u64 {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    let args = std::slice::from_raw_parts(args, n).iter().map(|&v| Value::clone(&borrowed(v)));
    kept_word(borrowed(this).as_obj().and_then(|o| super::push_all_dense(i, o, args)))
}

/// `SequenceSpec::given` of arrays.
#[cfg(feature = "jit")]
pub(crate) unsafe extern "C" fn given_elements(lang: *mut u8, call: lumen_vm::bytecode::jit::ManyFn, this: u64, list: u64) -> u64 {
    let Value::Obj(o) = &*borrowed(list) else { return kept_word(None) };
    let Ok(b) = o.try_borrow() else { return kept_word(None) };
    let len = b.props.length_property().map(|p| p.value());
    match (b.props.packed_elements(), len) {
        (Some(all), Some(Value::Num(len)))
            if this != list
                && matches!(b.exotic, crate::value::Exotic::Array)
                && all.len() as f64 == len
                && !all.iter().any(crate::value::PackedValue::is_hole) =>
        {
            call(lang, this, all.as_ptr().cast(), all.len())
        }
        _ => kept_word(None),
    }
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_flat_append(lang: *mut u8, _: u64, to: u64, element: u64) -> u64 {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    kept_word(super::array_fast::append_plain(i, &borrowed(to), &borrowed(element)).then_some(Value::Undefined))
}

/// [`word_push`] of `v` where the index `at` is that of the new element. The array may be longer already.
#[cfg(feature = "jit")]
unsafe extern "C" fn word_append(lang: *mut u8, this: u64, v: u64, at: u64) -> u64 {
    let (to, at) = (borrowed(this), borrowed(at));
    let (Value::Obj(o), Value::Num(n)) = (&*to, &*at) else { return kept_word(None) };
    let Ok(b) = o.try_borrow() else { return kept_word(None) };
    let free = b.props.packed_elements().is_some_and(|all| {
        crate::eval::array_index(*n).is_some_and(|at| all.get(at as usize).map_or(all.len() == at as usize, |e| e.is_hole()))
    });
    let long = match b.props.length_property().map(|p| p.value()) {
        Some(Value::Num(len)) => len,
        _ => return kept_word(None),
    };
    drop(b);
    if long == *n {
        return word_push(lang, this, v, 0);
    }
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    let stored = free && long > *n && i.fast_set_elem(o, *n, Value::clone(&borrowed(v))).is_ok();
    kept_word(stored.then_some(Value::Undefined))
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_get_key(lang: *mut u8, this: u64, key: u64, _: u64) -> u64 {
    use crate::value::PackedValue;
    let (this, key) = (borrowed(this), borrowed(key));
    match (&*this, &*key) {
        (Value::Obj(o), Value::Str(_) | Value::Sym(_)) => {
            let i = &(*(lang as *mut crate::bytecode::shared::JsLang)).0;
            let read = |p: crate::value::PropRef<'_>| PackedValue::pack(p.value()).bits();
            let found = match &*key {
                Value::Str(k) => i.find_str(o, k, read),
                Value::Sym(k) => i.find_symbol(o, k, read),
                _ => None,
            };
            match found {
                Some(found) => found.unwrap_or_else(|| PackedValue::pack(Value::Undefined).bits()),
                None => kept_word(None),
            }
        }
        (Value::Obj(_), Value::Num(n)) => crate::bytecode::shared::lang::leaf_elem(
            lang,
            std::ptr::from_ref(&*this).cast(),
            *n,
            lumen_vm::bytecode::jit::ElemLeaf::ANY,
        ),
        (Value::Str(s), Value::Str(k)) if k.as_str() == "length" => {
            let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
            kept_word(Some(Value::Num(i.str_len(s) as f64)))
        }
        _ => kept_word(None),
    }
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_set_key(lang: *mut u8, this: u64, v: u64, key: u64) -> u64 {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    let (this, v, key) = (borrowed(this), borrowed(v), borrowed(key));
    let handle = |v: &Value| !matches!(v, Value::Undefined | Value::Null | Value::Bool(_) | Value::Num(_));
    let Value::Obj(o) = &*this else { return kept_word(None) };
    let held = match &*key {
        Value::Str(k) => i.find_str(o, k, |p| handle(&p.value())),
        Value::Sym(k) => i.find_symbol(o, k, |p| handle(&p.value())),
        Value::Num(n) if o.try_borrow().is_ok_and(|b| b.ic_plain.get()) => i.fast_get_elem(o, *n).map(|v| Some(handle(&v))),
        _ => None,
    };
    if held.is_none_or(|held| held == Some(true)) {
        return kept_word(None);
    }
    let stored = match &*key {
        Value::Str(k) => i.fast_set_str(o, k, (*v).clone()).is_ok(),
        Value::Sym(k) => i.replace_symbol(o, k, (*v).clone()).is_ok(),
        Value::Num(n) => i.fast_set_elem(o, *n, (*v).clone()).is_ok(),
        _ => false,
    };
    kept_word(stored.then_some(Value::Undefined))
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_put(lang: *mut u8, this: u64, v: u64, key: u64) -> u64 {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    let (this, v, key) = (borrowed(this), borrowed(v), borrowed(key));
    let Value::Obj(o) = &*this else { return kept_word(None) };
    super::string_words::own_word(match &*key {
        Value::Str(k) => i.replace_str(o, k, (*v).clone()).ok().map(Option::unwrap_or_default),
        Value::Num(n) => i.replace_elem(o, *n, (*v).clone()),
        _ => None,
    })
}

/// The object in the word `this`.
#[cfg(feature = "jit")]
#[inline(always)]
unsafe fn object_in<'a>(this: u64) -> Option<&'a crate::value::Object> {
    use crate::value::{ObjCell, PACK_OBJ};
    const TAG: u64 = 0xffff << 48;
    if this & TAG != PACK_OBJ {
        return None;
    }
    (*((this & !TAG) as usize as *const ObjCell)).try_borrow_unguarded().ok()
}

/// The entries of the collection of kind `kind` in the word `this`.
#[cfg(feature = "jit")]
#[inline(always)]
unsafe fn entries_in(this: u64, kind: CollectionKind) -> Option<std::ptr::NonNull<CollectionData>> {
    match &object_in(this)?.call {
        Callable::Entries(at) if at.as_ref().kind() == kind => Some(*at),
        _ => None,
    }
}

/// Delete from a branded collection without forming an argument list.
///
/// # Safety
/// The caller keeps both words alive and protects other borrows across a
/// release. Deleting a number from a Set releases no handles.
#[cfg(feature = "jit")]
#[inline(always)]
pub(super) unsafe fn delete_word(this: u64, key: u64, kind: CollectionKind) -> u64 {
    let Some(mut data) = entries_in(this, kind) else { return kept_word(None) };
    let key = std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(key));
    kept_word(Some(Value::Bool(data.as_mut().remove_word(&key))))
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_read<const ID: u8>(_: *mut u8, this: u64, key: u64, _: u64) -> u64 {
    let (kind, _) = lookup::reads(ID);
    let Some(entries) = entries_in(this, kind) else { return kept_word(None) };
    // SAFETY: the JIT keeps the argument alive until this call returns.
    let key = std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(key));
    read_word::<ID>(entries.as_ref().word_at(&key))
}

/// What the method gives that found the value of the word `found`.
#[cfg(feature = "jit")]
#[inline(always)]
fn read_word<const ID: u8>(found: Option<u64>) -> u64 {
    match (lookup::reads(ID).1, found) {
        (true, Some(word)) => word,
        (true, None) => crate::value::PACK_UNDEFINED,
        (false, found) => kept_word(Some(Value::Bool(found.is_some()))),
    }
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_size<const MAP: bool>(_: *mut u8, this: u64, _: u64, _: u64) -> u64 {
    let kind = if MAP { CollectionKind::Map } else { CollectionKind::Set };
    kept_word(entries_in(this, kind).map(|entries| Value::Num(entries.as_ref().len() as f64)))
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_map_set(_: *mut u8, this: u64, key: u64, value: u64) -> u64 {
    put_words(this, CollectionKind::Map, key, value)
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_set_add(_: *mut u8, this: u64, key: u64, _: u64) -> u64 {
    put_words(this, CollectionKind::Set, key, crate::value::PACK_UNDEFINED)
}

#[cfg(feature = "jit")]
#[inline(always)]
unsafe fn put_words(this: u64, kind: CollectionKind, key: u64, value: u64) -> u64 {
    let Some(mut data) = entries_in(this, kind) else { return kept_word(None) };
    // SAFETY: the arguments are live words held by the caller, even during table growth.
    let held = |w| std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(w));
    if data.as_mut().put_words(&held(key), &held(value)) { this } else { kept_word(None) }
}

pub(super) fn install_collections(it: &mut Interp) {
    // %MapIteratorPrototype% / %SetIteratorPrototype%: distinct iterator prototypes (proto is
    // %IteratorPrototype%) with the right @@toStringTag and a live `next`.
    for (key, tag) in [
        ("%MapIteratorPrototype%", "Map Iterator"),
        ("%SetIteratorPrototype%", "Set Iterator"),
    ] {
        let proto = Object::new(it.extra_protos.get("%IteratorPrototype%").cloned());
        set_to_string_tag(it, &proto, tag);
        it.def_method(&proto, "next", 0, map_set_iter_next);
        crate::bytecode::iter_fast::remember_collection_next(
            it,
            key == "%SetIteratorPrototype%",
            &proto,
        );
        it.extra_protos.insert(key, proto);
    }
    install_map_like(it, "Map", false, map_ctor);
    install_map_like(it, "Set", true, set_ctor);
    install_weak(it, "WeakMap", false, weakmap_ctor);
    install_weak(it, "WeakSet", true, weakset_ctor);
    install_set_methods(it);
    install_map_methods(it);
}

// Non-capturing constructor entry points (native fns must be bare `fn` pointers).
fn map_ctor(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    collection_ctor(i, a, CollectionKind::Map)
}
fn set_ctor(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    collection_ctor(i, a, CollectionKind::Set)
}
fn weakmap_ctor(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    collection_ctor(i, a, CollectionKind::WeakMap)
}
fn weakset_ctor(i: &mut Interp, _t: Value, a: &[Value]) -> Result<Value, Value> {
    collection_ctor(i, a, CollectionKind::WeakSet)
}

/// The entries of a Map or Set made from `from` with the method `adder`, when no code runs for it.
fn usual_entries(i: &Interp, from: &Value, adder: &Value, kind: CollectionKind) -> Option<CollectionData> {
    let native = match kind {
        CollectionKind::Map => insert::map_set as NativeFn,
        CollectionKind::Set => insert::set_add as NativeFn,
        _ => return None,
    };
    let Value::Obj(o) = from else { return None };
    if !matches!(adder.as_obj()?.try_borrow().ok()?.call, Callable::Native(f) if f as usize == native as usize) {
        return None;
    }
    let mut data = CollectionData::new(kind);
    if let Some(of) = crate::bytecode::iter_fast::coll_ok(i, o) {
        let old = i.entries_of(o).filter(|_| of.name() == kind.name())?;
        data.reserve(old.len());
        for (k, v) in old.iter() {
            data.insert(k.unpack(), v.unpack());
        }
        return Some(data);
    }
    data.reserve(o.try_borrow().ok()?.props.packed_elements().map_or(0, <[_]>::len));
    let mut usual = true;
    let all = crate::bytecode::iter_fast::array_elems(i, from, |v| {
        if !data.has_values() {
            let v = canonicalize_map_key(v);
            data.insert(v.clone(), v);
        } else if let Some((k, v)) = pair_of(&v).filter(|_| usual) {
            data.insert(k, v);
        } else {
            usual = false;
        }
    });
    (all && usual).then_some(data)
}

/// The first two elements of an array that has them as plain values.
fn pair_of(v: &Value) -> Option<(Value, Value)> {
    let b = v.as_obj()?.try_borrow().ok()?;
    if !matches!(b.exotic, crate::value::Exotic::Array) || !b.ic_plain.get() {
        return None;
    }
    let at = |k| b.props.get_index(k).filter(|p| !p.accessor()).map(|p| p.value());
    Some((at(0)?, at(1)?))
}

/// The constructors of collections (see [`super::quick::construct`]).
#[cfg(feature = "jit")]
pub(super) const MAKERS: [super::quick::Maker; 4] = [
    (map_ctor, |i, proto, args| usual_collection(i, proto, args, CollectionKind::Map)),
    (set_ctor, |i, proto, args| usual_collection(i, proto, args, CollectionKind::Set)),
    (weakmap_ctor, |i, proto, args| usual_collection(i, proto, args, CollectionKind::WeakMap)),
    (weakset_ctor, |i, proto, args| usual_collection(i, proto, args, CollectionKind::WeakSet)),
];

#[cfg(feature = "jit")]
fn usual_collection(i: &mut Interp, proto: Gc, args: &[Value], kind: CollectionKind) -> Option<Value> {
    let data = match args.first() {
        None | Some(Value::Undefined | Value::Null) => CollectionData::new(kind),
        Some(from) => {
            let adder = if matches!(kind, CollectionKind::Set) { "add" } else { "set" };
            let adder = proto.try_borrow().ok()?.props.get(adder).filter(|p| !p.accessor())?.value();
            usual_entries(i, from, &adder, kind)?
        }
    };
    let o = Object::new(Some(proto));
    i.give_entries(&o, data.into());
    Some(Value::Obj(o))
}

fn collection_ctor(i: &mut Interp, args: &[Value], kind: CollectionKind) -> Result<Value, Value> {
    if !i.constructing {
        return Err(i.make_error("TypeError", "Constructor requires 'new'"));
    }
    let name = kind.name();
    let is_set = matches!(kind, CollectionKind::Set | CollectionKind::WeakSet);
    let obj = new_from_ctor(i, name)?;
    i.give_entries(&obj, CollectionData::new(kind).into());
    let mv = Value::Obj(obj);
    if let Some(src) = args.first() {
        if !matches!(src, Value::Undefined | Value::Null) {
            let add_fn = ab(i.get_member(&mv, if is_set { "add" } else { "set" }))?;
            if !add_fn.is_callable() {
                return Err(i.make_error("TypeError", "adder is not callable"));
            }
            if let Some(data) = usual_entries(i, src, &add_fn, kind) {
                if let Some(entries) = mv.as_obj().and_then(|o| i.entries_of_mut(o)) {
                    *entries = data;
                    return Ok(mv);
                }
            }
            // Step the source lazily: an error while processing an entry closes the iterator.
            let (iter, next) = ab(i.get_iterator(src))?;
            // Intrinsic Array Iterator `next` / intrinsic adder: step and add in place, without
            // iterator result objects or call frames (same operations, same order).
            let arr_next = match &next {
                Value::Obj(f) => match f.borrow().call {
                    Callable::Native(f) if super::array_iterator::is_next(f) => Some(f),
                    _ => None,
                },
                _ => None,
            };
            let adder: Option<NativeFn> = match &add_fn {
                Value::Obj(f) => match f.borrow().call {
                    Callable::Native(f)
                        if f as usize == insert::set_add as NativeFn as usize
                            || f as usize == insert::map_set as NativeFn as usize =>
                    {
                        Some(f)
                    }
                    _ => None,
                },
                _ => None,
            };
            loop {
                let item = match arr_next {
                    Some(f) => match super::array_iterator::step_with(i, f, &iter)? {
                        Some(v) => v,
                        None => break,
                    },
                    None => match step_iter_with(i, &iter, &next)? {
                        Some(v) => v,
                        None => break,
                    },
                };
                let step = if is_set {
                    match adder {
                        Some(f) => f(i, mv.clone(), std::slice::from_ref(&item))
                            .map_err(crate::interpreter::Abrupt::Throw),
                        None => i.call(add_fn.clone(), mv.clone(), &[item]),
                    }
                } else if !matches!(item, Value::Obj(_)) {
                    Err(crate::interpreter::Abrupt::Throw(i.make_error(
                        "TypeError",
                        "iterator value is not an entry object",
                    )))
                } else {
                    let entry = match &item {
                        Value::Obj(o) => super::array_fast::get_elem(i, o, &item, 0)
                            .and_then(|k| {
                                super::array_fast::get_elem(i, o, &item, 1).map(|v| (k, v))
                            })
                            .map_err(crate::interpreter::Abrupt::Throw),
                        _ => unreachable!("entry objects are checked above"),
                    };
                    entry.and_then(|(k, v)| match adder {
                        Some(f) => {
                            f(i, mv.clone(), &[k, v]).map_err(crate::interpreter::Abrupt::Throw)
                        }
                        None => i.call(add_fn.clone(), mv.clone(), &[k, v]),
                    })
                };
                if let Err(e) = step {
                    i.iterator_close(&iter);
                    return Err(crate::interpreter::abrupt_value(e));
                }
            }
        }
    }
    Ok(mv)
}

/// Count the live (non-tombstone) entries of a collection.
fn coll_live_len(i: &Interp, ptr: usize) -> usize {
    i.map_data.get(&ptr).map_or(0, |data| data.len())
}

/// CoerceKey for Map/Set: `-0` is canonicalized to `+0` so a stored key (and any key handed to a
/// callback or iterated) is `+0`, per spec.
fn canonicalize_map_key(k: Value) -> Value {
    match k {
        Value::Num(n) if n == 0.0 && n.is_sign_negative() => Value::Num(0.0),
        other => other,
    }
}
