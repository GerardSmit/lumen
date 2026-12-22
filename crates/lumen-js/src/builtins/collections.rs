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
pub(crate) use iteration::{map_set_iter_drain, map_set_iter_step, map_set_iter_try_step};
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
        None
    }
}

/// The natives of [`try_call`] whose result something else keeps and that release nothing, for
/// native code: they take and give words.
#[cfg(feature = "jit")]
pub(crate) fn word_fn(f: NativeFn) -> Option<lumen_vm::bytecode::jit::WordFn> {
    use crate::bytecode::shared::emit::layout::{push_word, ELEMENT_WRITES};
    use lumen_vm::bytecode::jit::WordFn;
    if f as usize == super::nf_array_push as NativeFn as usize {
        return Some(WordFn { call: word_push, inline: Some(push_word), args: 1, writes: ELEMENT_WRITES, caches: &[] });
    }
    let call = match lookup::number(f)? {
        lookup::MAP_GET => word_read::<{ lookup::MAP_GET }>,
        lookup::MAP_HAS => word_read::<{ lookup::MAP_HAS }>,
        lookup::SET_HAS => word_read::<{ lookup::SET_HAS }>,
        lookup::WEAK_MAP_GET => word_read::<{ lookup::WEAK_MAP_GET }>,
        lookup::WEAK_MAP_HAS => word_read::<{ lookup::WEAK_MAP_HAS }>,
        _ => word_read::<{ lookup::WEAK_SET_HAS }>,
    };
    Some(WordFn { call, inline: None, args: 1, writes: &[], caches: &[] })
}

/// `ElemSpec::append` of arrays.
#[cfg(feature = "jit")]
pub(crate) const APPEND: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_append,
    inline: Some(crate::bytecode::shared::emit::layout::append_word),
    args: 2,
    writes: crate::bytecode::shared::emit::layout::ELEMENT_WRITES,
    caches: &[],
};

/// `ElemSpec::get_key` of objects.
#[cfg(feature = "jit")]
pub(crate) const GET_KEY: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_get_key,
    inline: Some(crate::bytecode::shared::emit::layout::get_key_word),
    args: 1,
    writes: &[],
    caches: crate::bytecode::shared::emit::layout::KEY_MEMO,
};

/// `ElemSpec::set_key` of objects.
#[cfg(feature = "jit")]
pub(crate) const SET_KEY: lumen_vm::bytecode::jit::WordFn = lumen_vm::bytecode::jit::WordFn {
    call: word_set_key,
    inline: Some(crate::bytecode::shared::emit::layout::set_key_word),
    args: 2,
    writes: crate::bytecode::shared::emit::layout::PROPERTY_WRITES,
    caches: crate::bytecode::shared::emit::layout::KEY_MEMO,
};

/// The value the word `bits` names, whose count stays with the word's owner.
///
/// # Safety
/// `bits` is the word of a live value.
#[cfg(feature = "jit")]
unsafe fn borrowed(bits: u64) -> std::mem::ManuallyDrop<Value> {
    std::mem::ManuallyDrop::new(crate::value::PackedValue::from_bits(bits).into_value())
}

/// The word of `v`, which something else keeps, or the hole.
#[cfg(feature = "jit")]
fn kept_word(v: Option<Value>) -> u64 {
    use lumen_vm::value::PackSpec;
    v.map_or(<crate::value::JsPack as PackSpec>::HOLE, |v| crate::value::PackedValue::pack(v).bits())
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_push(lang: *mut u8, this: u64, v: u64, _: u64) -> u64 {
    let i = &mut (*(lang as *mut crate::bytecode::shared::JsLang)).0;
    kept_word(super::push_dense(i, &borrowed(this), &borrowed(v)))
}

/// [`word_push`] of `v` where the index `at` is that of the new element.
#[cfg(feature = "jit")]
unsafe extern "C" fn word_append(lang: *mut u8, this: u64, v: u64, at: u64) -> u64 {
    let next = match (&*borrowed(this), &*borrowed(at)) {
        (Value::Obj(o), Value::Num(n)) => o.try_borrow().is_ok_and(|b| matches!(b.props.length_property().map(|p| p.value()), Some(Value::Num(len)) if len == *n)),
        _ => false,
    };
    if next { word_push(lang, this, v, 0) } else { kept_word(None) }
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_get_key(lang: *mut u8, this: u64, key: u64, _: u64) -> u64 {
    use crate::value::PackedValue;
    let (this, key) = (borrowed(this), borrowed(key));
    match (&*this, &*key) {
        (Value::Obj(o), Value::Str(k)) => {
            let i = &(*(lang as *mut crate::bytecode::shared::JsLang)).0;
            match i.find_str(o, k, |p| PackedValue::pack(p.value()).bits()) {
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
        Value::Num(n) if o.try_borrow().is_ok_and(|b| b.ic_plain.get()) => i.fast_get_elem(o, *n).map(|v| Some(handle(&v))),
        _ => None,
    };
    if held.is_none_or(|held| held == Some(true)) {
        return kept_word(None);
    }
    let stored = match &*key {
        Value::Str(k) => i.fast_set_str(o, k, (*v).clone()).is_ok(),
        Value::Num(n) => i.fast_set_elem(o, *n, (*v).clone()).is_ok(),
        _ => false,
    };
    kept_word(stored.then_some(Value::Undefined))
}

#[cfg(feature = "jit")]
unsafe extern "C" fn word_read<const ID: u8>(lang: *mut u8, this: u64, key: u64, _: u64) -> u64 {
    let i = &(*(lang as *mut crate::bytecode::shared::JsLang)).0;
    kept_word(lookup::read(i, &borrowed(this), &borrowed(key), ID))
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

fn collection_ctor(i: &mut Interp, args: &[Value], kind: CollectionKind) -> Result<Value, Value> {
    if !i.constructing {
        return Err(i.make_error("TypeError", "Constructor requires 'new'"));
    }
    let name = kind.name();
    let is_set = matches!(kind, CollectionKind::Set | CollectionKind::WeakSet);
    let obj = new_from_ctor(i, name)?;
    let ptr = Gc::as_ptr(&obj) as usize;
    i.gc_track(&obj);
    i.map_data.insert(ptr, CollectionData::new(kind));
    let mv = Value::Obj(obj);
    if let Some(src) = args.first() {
        if !matches!(src, Value::Undefined | Value::Null) {
            let add_fn = ab(i.get_member(&mv, if is_set { "add" } else { "set" }))?;
            if !add_fn.is_callable() {
                return Err(i.make_error("TypeError", "adder is not callable"));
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
    i.map_data.get(&ptr).map(CollectionData::len).unwrap_or(0)
}

/// CoerceKey for Map/Set: `-0` is canonicalized to `+0` so a stored key (and any key handed to a
/// callback or iterated) is `+0`, per spec.
fn canonicalize_map_key(k: Value) -> Value {
    match k {
        Value::Num(n) if n == 0.0 && n.is_sign_negative() => Value::Num(0.0),
        other => other,
    }
}
