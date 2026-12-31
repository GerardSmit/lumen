//! Runtime values and the object model. Objects are `Gc` (`ObjCell`) ([`Gc`]); there is no
//! real garbage collector yet (reference counting, so cycles leak — acceptable for the test262
//! loop). Properties are stored in insertion order in a small map.

use crate::ast::Function;
use crate::interpreter::{Env, Interp};
use lumen_common::buffer::{self, ByteOrder, ElemKind};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

/// A handle to a heap object: [`lumen_vm::heap::Gc`] over the JS [`Object`] payload. Opaque on
/// purpose: every engine site goes through this API rather than the box directly, so the storage
/// underneath can move to a traced heap without touching call sites (see `docs/lumen-vm.md`).
pub type Gc = lumen_vm::heap::Gc<Object>;
/// A non-owning [`Gc`]: upgrades while the object is alive.
pub type WeakGc = lumen_vm::heap::WeakGc<Object>;
/// The object box: the 8-byte header (strong, weak with [`lumen_vm::heap::WEAK_FLAG`], borrow state)
/// followed by the [`Object`]. It doubles as the object's cell (`borrow` / `borrow_mut`).
pub type ObjCell = lumen_vm::heap::GcBox<Object>;
use ObjCell as GcBox;
/// A mutable borrow of an object, released on drop.
#[cfg(feature = "compiler")]
pub type RefMut<'a> = lumen_vm::heap::RefMut<'a, Object>;
pub(crate) use lumen_vm::heap::{BORROW_MUT, STRONG_STICKY, WEAK_MASK};

/// Byte offset from the stored handle word to the object.
pub(crate) const GC_VALUE_OFFSET: usize = ObjCell::VALUE_OFFSET;
/// Byte offset from the stored handle word to the strong count (a `u32`; the JIT's inline
/// retain / release: a handle whose count stays above zero needs nothing else).
pub(crate) const GC_STRONG_OFFSET: usize = ObjCell::STRONG_OFFSET;
/// The weak count's offset (a `u16` carrying [`lumen_vm::heap::WEAK_FLAG`]; the JIT's inline release
/// checks it).
pub(crate) const GC_WEAK_OFFSET: usize = ObjCell::WEAK_OFFSET;
/// The borrow state's offset (a `u16`: 0 free, [`BORROW_MUT`] mutably borrowed, else the
/// number of shared borrows).
pub(crate) const GC_BORROW_OFFSET: usize = ObjCell::BORROW_OFFSET;
/// The offset of the property slots in the box of an object that has them there.
#[cfg(feature = "jit")]
pub(crate) const GC_SLOTS_OFFSET: usize = heap::INLINE_OFF;
// The JIT's generated code bakes these in.
const _: () = assert!(GC_STRONG_OFFSET == 0 && GC_WEAK_OFFSET == 4 && GC_BORROW_OFFSET == 6);
const _: () = assert!(GC_VALUE_OFFSET == 8);
const _: () = assert!(std::mem::size_of::<GcBox>() == 8 + std::mem::size_of::<Object>());
const _: () = assert!(BORROW_MUT == 0x8000 && STRONG_STICKY == u32::MAX && WEAK_MASK == 0x7fff);
const _: () = assert!(std::mem::size_of::<Gc>() == std::mem::size_of::<usize>());

/// Place a new object in `state`'s slab. An inline class's box is followed by its property
/// slots, which the object's map adopts as its entry storage when its entries fit.
#[inline(always)]
fn gc_alloc(state: &GcState, obj: Object, class: heap::SlotClass) -> Gc {
    let p = state.heap.alloc(class as usize);
    unsafe {
        p.write(ObjCell::new(obj));
        if class != heap::SlotClass::Plain {
            (*(*p).as_ptr())
                .props
                .settle_in_box(heap::inline_cells(p), class.inline_cells());
        }
        Gc::from_raw(p)
    }
}

/// Flag a function object `f` and its freshly made `.prototype` `p` (whose `constructor` is
/// `f`) as a pair the reference count can free without the cycle collector: when either drops
/// to its last strong reference, [`fn_pair_release`] checks whether that reference is the
/// other's back-pointer — `f.prototype` holds `p`'s only reference and `p.constructor` holds
/// `f`'s — and if so cuts `f.prototype`, which frees both. Anything else (a reassigned
/// `prototype` or `constructor`, a live instance, a borrowed cell) leaves the pair to the
/// collector exactly as before.
pub(crate) fn mark_fn_proto_pair(f: &Gc, p: &Gc) {
    f.set_flag();
    p.set_flag();
}

thread_local! {
    /// Addresses of objects that died while weak references to them existed, for
    /// [`take_died`]; whether there are any.
    static DIED: std::cell::RefCell<Vec<usize>> = const { std::cell::RefCell::new(Vec::new()) };
    static ANY_DIED: Cell<bool> = const { Cell::new(false) };
}

#[cold]
fn note_died(at: usize) {
    if DIED.try_with(|d| d.borrow_mut().push(at)).is_ok() {
        ANY_DIED.set(true);
    }
}

/// Whether [`take_died`] has something.
#[inline(always)]
pub(crate) fn any_died() -> bool {
    ANY_DIED.get()
}

/// An object that died since, by the address it had: that is taken until the weak references to the
/// object are gone.
pub(crate) fn take_died() -> Option<usize> {
    let p = DIED.with_borrow_mut(Vec::pop);
    ANY_DIED.set(p.is_some());
    p
}

/// The boxed object a data property's value refers to, without touching its count.
fn prop_obj_box(p: Option<PropRef<'_>>) -> Option<*mut GcBox> {
    let p = p?;
    if p.accessor() || p.packed.tag() != PACK_OBJ {
        return None;
    }
    Some(p.packed.payload() as *mut GcBox)
}

/// See [`mark_fn_proto_pair`]. `p` (flagged) just dropped to one strong reference. Only raw
/// pointers are taken while checking, so no count moves until the cut.
#[cold]
#[inline(never)]
unsafe fn fn_pair_release(p: *mut GcBox) {
    let unflag = |b: *mut GcBox| (*b).clear_flag();
    let Ok(pb) = (*p).try_borrow_mut() else {
        return;
    };
    let is_fn = matches!(pb.call, Callable::User(_));
    let (to_other, to_back) = if is_fn {
        ("prototype", "constructor")
    } else {
        ("constructor", "prototype")
    };
    let Some(q) = prop_obj_box(pb.props.get(to_other)) else {
        drop(pb);
        unflag(p);
        return;
    };
    drop(pb);
    if q == p || !(*q).flagged() {
        unflag(p);
        return;
    }
    let Ok(qb) = (*q).try_borrow_mut() else {
        return;
    };
    if prop_obj_box(qb.props.get(to_back)) != Some(p) {
        drop(qb);
        unflag(p);
        return;
    }
    drop(qb);
    // A closed island: each one's only strong reference is the other's back-pointer.
    if (*p).strong() != 1 || (*q).strong() != 1 {
        return;
    }
    let f = if is_fn { p } else { q };
    let cut = match (*f).try_borrow_mut() {
        Ok(mut fb) => fb.props.get_mut("prototype").map(|mut pr| pr.take_value()),
        Err(_) => None,
    };
    // Dropping the prototype frees it, and its `constructor` then frees the function.
    drop(cut);
}

/// A native (Rust-implemented) function. It can only throw (via `Err`), never break/return/continue,
/// so a plain `Result<Value, Value>` (Err = the thrown value) is the whole contract.
pub type NativeFn = fn(&mut Interp, Value, &[Value]) -> Result<Value, Value>;

/// A native function that carries captured state, unlike the bare-`fn` [`NativeFn`]. The embedder
/// uses this to wrap host callbacks that need associated data a function pointer can't hold — e.g.
/// an N-API C callback together with its `void*` and module handle.
pub type NativeClosure = dyn Fn(&mut Interp, Value, &[Value]) -> Result<Value, Value>;

// The store-forwarding-friendly `Value` word helpers (see `lumen_vm::value`).
pub(crate) use lumen_vm::value::from_words as value_from_words;
pub(crate) use lumen_vm::value::push as push_value;

/// The engine value. A primitive representation with fixed discriminants gives it a *defined*
/// layout: tag byte at offset 0, payload at offset 8. Tags 0..=4 are the trivially-copyable
/// variants (no refcount).
///
/// The payload union is aligned like `f64` (8), so 4-byte handles also sit at byte 8 (and a
/// `Bool` with them) instead of at their own alignment, byte 4. JIT code then addresses every
/// payload at `VALUE_PAYLOAD` on both widths. On 32-bit hosts bytes 12..16 of a handle are
/// padding: read a handle pointer-wide. On 64-bit hosts the tag fills its word (little-endian, so
/// its byte is still the first): a value then moves as two whole words, where a tag byte with
/// fifteen bytes behind it moves in pieces that later loads cannot forward from.
#[derive(Default)]
#[cfg_attr(target_pointer_width = "64", repr(C, u64))]
#[cfg_attr(all(target_pointer_width = "32", not(target_arch = "x86")), repr(C, u8))]
#[cfg_attr(target_arch = "x86", repr(C, u64, align(8)))]
pub enum Value {
    #[default]
    Undefined = 0,
    /// The spec's EMPTY completion marker: produced only by *statement* evaluation (declarations
    /// and other value-less statements) so completion values thread per UpdateEmpty. Never a JS
    /// value — every engine boundary converts it to `Undefined` before a value escapes.
    Empty = 1,
    Null = 2,
    Bool(bool) = 3,
    Num(f64) = 4,
    /// BigInt, approximated with `i128` (exact within ±2^127; tests beyond that range fail rather
    /// than implementing arbitrary precision).
    BigInt(crate::bigint::JsBigInt) = 8,
    Sym(Rc<SymbolData>) = 9,
    Str(crate::lstr::LStr) = 10,
    Obj(Gc) = 11,
}

/// Bump the payload's refcount, then copy the whole 16-byte value in one move. The derived
/// clone writes the tag byte and the payload separately, and the next full-width load of the
/// copy (a push onto the VM stack, then a pop) stalls on store forwarding.
impl Clone for Value {
    #[inline(always)]
    fn clone(&self) -> Value {
        match self {
            Value::BigInt(b) => std::mem::forget(b.clone()),
            Value::Str(s) => std::mem::forget(s.clone()),
            Value::Sym(s) => std::mem::forget(s.clone()),
            Value::Obj(o) => std::mem::forget(o.clone()),
            Value::Undefined | Value::Empty | Value::Null | Value::Bool(_) | Value::Num(_) => {}
        }
        // SAFETY: every payload's `clone` is a refcount increment returning the same pointer
        // (`JsBigInt`/`Sym` are `Rc`, `LStr` and `Gc` bump their header), so a bitwise copy is
        // exactly the clone, and the increment above is the one it owns.
        unsafe { std::ptr::read(self) }
    }
}

// SAFETY: see `Value`: 16 bytes, tag byte at 0, payloads at 8 (a `Bool`
// too), every handle one counted pointer, `Undefined` = 0.
unsafe impl lumen_vm::value::VmValue for Value {
    const BOOL_TAG: u8 = 3;
    const BOOL_OFFSET: usize = lumen_vm::value::VALUE_PAYLOAD_OFFSET;
}
lumen_vm::assert_value_layout!(Value, num: Value::Num(-1.5), bool: Value::Bool(true));

// NaN-boxed storage used for long-lived property values. Execution still uses the ergonomic
// `Value` enum while the migration is staged; packing at the heap boundary cuts each ordinary
// property by eight bytes without coupling the experiment to every interpreter pattern match.
pub(crate) type PackedValue = lumen_vm::value::Packed<JsPack>;

pub(crate) const PACK_UNDEFINED: u64 = 0x7ff9_0000_0000_0000;
pub(crate) const PACK_EMPTY: u64 = 0x7ffa_0000_0000_0000;
pub(crate) const PACK_NULL: u64 = 0x7ffb_0000_0000_0000;
pub(crate) const PACK_BOOL: u64 = 0x7ffc_0000_0000_0000;
// The counted ones are above every other word, and objects above all.
pub(crate) const PACK_BIGINT: u64 = 0xfff9_0000_0000_0000;
pub(crate) const PACK_SYM: u64 = 0xfffa_0000_0000_0000;
pub(crate) const PACK_STR: u64 = 0xfffb_0000_0000_0000;
pub(crate) const PACK_OBJ: u64 = 0xfffc_0000_0000_0000;

lumen_vm::pack_spec! {
    /// The NaN-box tag table of [`Value`].
    #[doc(hidden)]
    pub enum JsPack for Value {
        hole: PACK_EMPTY,
        immediates: {
            Undefined = 0 => PACK_UNDEFINED,
            Empty = 1 => PACK_EMPTY,
            Null = 2 => PACK_NULL,
        },
        bool: Bool = 3 => PACK_BOOL,
        number: Num = 4,
        handles: {
            BigInt(crate::bigint::JsBigInt) = 8 => PACK_BIGINT,
            Sym(Rc<SymbolData>) = 9 => PACK_SYM,
            Str(crate::lstr::LStr) = 10 => PACK_STR,
            Obj(Gc) = 11 => PACK_OBJ,
        },
        is_handle: |bits| { bits >= PACK_BIGINT },
        run_tag: PACK_OBJ,
        keeps: kept_elements,
    }
}

/// What keeps elements that arrays borrow: an array without a prototype, which no program sees.
mod kept_elements {
    use super::{props::PackedVec, Gc, Object, PackedValue, Value, PACK_OBJ};
    use std::mem::ManuallyDrop;

    pub(super) fn keep(elements: PackedVec) -> PackedValue {
        PackedValue::pack(Value::Obj(Object::new_array_from_packed(None, elements)))
    }

    pub(super) fn kept_alone(word: &mut PackedValue) -> Option<&mut PackedVec> {
        // SAFETY: the word is a live handle, and borrowed uniquely for as long as the result is.
        let mut keeper = unsafe { word.handle::<Gc>(PACK_OBJ) }?;
        let object = Gc::get_mut(&mut keeper)? as *mut super::ObjCell;
        let object = unsafe { &mut *object }.get_mut();
        object.proto.is_none().then(|| object.props.elems.packed_mut())?
    }

    pub(super) fn keeps(word: &PackedValue) -> usize {
        // SAFETY: the word is a live handle.
        let of = |object: &ManuallyDrop<Gc>| Some(object.try_borrow().ok()?.props.packed_elements()?.len());
        unsafe { word.handle::<Gc>(PACK_OBJ) }.as_ref().and_then(of).unwrap_or(0)
    }
}

/// Object queries on a packed word.
pub(crate) trait JsPacked {
    /// The object this holds, as [`Gc::as_ptr`] gives it (no refcount traffic).
    fn obj_ptr(&self) -> Option<*const ObjCell>;
    /// Whether this holds exactly the object `g` (no refcount traffic).
    fn is_obj(&self, g: &Gc) -> bool;
}

impl JsPacked for PackedValue {
    #[inline(always)]
    fn obj_ptr(&self) -> Option<*const ObjCell> {
        // SAFETY: an object payload is a live `Gc` word; the handle is only borrowed.
        unsafe { self.handle::<Gc>(PACK_OBJ) }.map(|g| Gc::as_ptr(&g))
    }

    #[inline(always)]
    fn is_obj(&self, g: &Gc) -> bool {
        self.holds_word(PACK_OBJ, unsafe { std::mem::transmute_copy::<Gc, usize>(g) } as u64)
    }
}

/// A borrowed view of a property as [`Property`]: either an entry itself or a packed element
/// word dressed as the plain data property it stands for. Nothing is counted or released;
/// cloning through the `Deref` yields an owned `Property` as usual.
pub(crate) struct PropRef<'a>(
    std::mem::ManuallyDrop<Property>,
    std::marker::PhantomData<&'a Property>,
);

impl<'a> PropRef<'a> {
    /// What lies in a map that is borrowed as long.
    #[inline(always)]
    fn of(p: std::mem::ManuallyDrop<Property>) -> PropRef<'a> {
        PropRef(p, std::marker::PhantomData)
    }

    /// The plain data element held in packed word `w`.
    #[inline(always)]
    pub(crate) fn elem(w: &'a PackedValue) -> PropRef<'a> {
        PropRef(
            std::mem::ManuallyDrop::new(Property {
                // SAFETY: a bitwise copy that is never dropped, borrowed no longer than `w`.
                packed: unsafe { PackedValue::from_bits(w.bits()) },
                meta: Attributes(PROP_PLAIN),
            }),
            std::marker::PhantomData,
        )
    }
}

impl std::ops::Deref for PropRef<'_> {
    type Target = Property;
    #[inline(always)]
    fn deref(&self) -> &Property {
        &self.0
    }
}
#[cfg(test)]
mod packed_value_tests {
    use super::*;

    #[test]
    fn packed_value_is_one_word_and_round_trips_scalars() {
        assert_eq!(std::mem::size_of::<PackedValue>(), 8);
        assert!(matches!(
            PackedValue::pack(Value::Undefined).into_value(),
            Value::Undefined
        ));
        assert!(matches!(
            PackedValue::pack(Value::Empty).into_value(),
            Value::Empty
        ));
        assert!(matches!(
            PackedValue::pack(Value::Null).into_value(),
            Value::Null
        ));
        assert!(matches!(
            PackedValue::pack(Value::Bool(false)).into_value(),
            Value::Bool(false)
        ));
        assert!(matches!(
            PackedValue::pack(Value::Bool(true)).into_value(),
            Value::Bool(true)
        ));
        for n in [0.0f64, -0.0, 42.5, f64::INFINITY, f64::NAN] {
            let Value::Num(out) = PackedValue::pack(Value::Num(n)).into_value() else {
                panic!("number changed kind")
            };
            assert!(n.is_nan() && out.is_nan() || n.to_bits() == out.to_bits());
        }
    }

    #[test]
    fn borrow_state_tracks_guards() {
        let obj = Object::new(None);
        {
            let _a = obj.borrow();
            let _b = obj.borrow();
            assert!(obj.try_borrow_mut().is_err());
            assert!(obj.try_borrow().is_ok());
        }
        {
            let _w = obj.borrow_mut();
            assert!(obj.try_borrow().is_err());
            assert!(obj.try_borrow_mut().is_err());
        }
        assert!(obj.try_borrow_mut().is_ok());
    }

    #[test]
    fn packed_runs_count_objects_and_mixed_tails_once() {
        let obj = Object::new(None);
        let before = Gc::strong_count(&obj);
        let mut run: Vec<_> = (0..64).map(|_| PackedValue::pack(Value::Obj(obj.clone()))).collect();
        run[40] = PackedValue::pack(Value::from_string("other".to_string()));
        run[41] = PackedValue::pack(Value::Num(7.0));
        let mut copy = props::PackedVec::joined(&[run[..32].into(), run[32..].into()]);
        assert_eq!(Gc::strong_count(&obj), before + 124);
        drop(run);
        assert_eq!(Gc::strong_count(&obj), before + 62);
        assert!(matches!(copy[40].unpack(), Value::Str(s) if s.as_str() == "other"));
        assert_eq!(copy[41].as_num(), Some(7.0));
        copy.truncate(8);
        assert_eq!(Gc::strong_count(&obj), before + 8);
        drop(copy);
        assert_eq!(Gc::strong_count(&obj), before);
    }

    #[test]
    #[cfg(feature = "jit")]
    fn spread_only_moves_an_unaliased_temporary_buffer() {
        let proto = Object::new(None);
        let item = Object::new(None);
        let n = heap::ARRAY_BOX_MAX + 12;
        let mut a = Object::new_array_from_iter(Some(proto.clone()), (0..n).map(|_| Value::Obj(item.clone())));
        let first = |o: &Gc| o.borrow().props.packed_elements().unwrap().as_ptr();
        let ptr = first(&a);
        let alias = a.clone();
        let copy = Object::spread_packed(&mut a, proto.clone(), true).unwrap();
        assert_ne!(first(&copy), ptr);
        assert_eq!(first(&alias), ptr);
        drop((alias, copy));
        let weak = Gc::downgrade(&a);
        let copy = Object::spread_packed(&mut a, proto.clone(), true).unwrap();
        assert_ne!(first(&copy), ptr);
        assert_eq!(first(&weak.upgrade().unwrap()), ptr);
        drop((weak, copy));
        let copy = Object::spread_packed(&mut a, proto.clone(), false).unwrap();
        assert_ne!(first(&copy), ptr);
        drop(copy);
        let moved = Object::spread_packed(&mut a, proto, true).unwrap();
        assert_eq!(first(&moved), ptr);
        assert!(!Gc::ptr_eq(&a, &moved));
        drop(a);
        assert_eq!(Gc::strong_count(&item), n + 1);
        drop(moved);
        assert_eq!(Gc::strong_count(&item), 1);
    }

    #[test]
    fn packed_copies_own_their_references_across_the_inline_limit() {
        let proto = Object::new(None);
        let item = Object::new(None);
        let limit = heap::ARRAY_BOX_MAX;
        for n in [0, 1, limit, limit + 1] {
            let source = Object::new_array_from_iter(
                Some(proto.clone()),
                (0..n + 2).map(|_| Value::Obj(item.clone())),
            );
            let copy = Object::slice_packed(&source.borrow(), 1, n + 1, proto.clone()).unwrap();
            let joined = {
                let b = source.borrow();
                let run = b.props.elems.packed_vec().unwrap();
                Object::new_array_of(proto.clone(), &[run.part(1..1 + n / 2), run.part(1 + n / 2..1 + n)])
            };
            drop(source);
            assert_eq!(Gc::strong_count(&item), 1 + 2 * n);
            for a in [copy, joined] {
                let b = a.borrow();
                assert_eq!(b.props.length_property().unwrap().num_value(), Some(n as f64));
                let packed = b.props.elems.packed_vec().unwrap();
                assert_eq!(packed.len(), n);
                assert_eq!(packed.elsewhere().is_some(), n > limit);
                assert!(packed.iter().all(|p| matches!(p.unpack(), Value::Obj(o) if Gc::ptr_eq(&o, &item))));
            }
            assert_eq!(Gc::strong_count(&item), 1);
        }
    }

    #[test]
    fn splice_allocates_while_its_source_is_borrowed_and_moves_each_owner_once() {
        let proto = Object::new(None);
        let item = Object::new(None);
        for n in 1..=heap::ARRAY_BOX_MAX + 1 {
            let source = Object::new_array_from_iter(
                Some(proto.clone()),
                (0..n).map(|_| Value::Obj(item.clone())),
            );
            let removed = {
                let mut b = source.borrow_mut();
                let run = b.props.for_splice(n as u32, 0, n).unwrap();
                let old = run.as_ptr();
                let insert = std::iter::once_with(|| PackedValue::pack(Value::Obj(source.clone())));
                let removed = Object::new_spliced_array(proto.clone(), run, 0, n, insert);
                let moved = removed.borrow().props.packed_elements().unwrap().as_ptr() == old;
                assert_eq!(moved, n > heap::ARRAY_BOX_MAX);
                set_data(&removed, "extra", Value::Num(1.0));
                assert_eq!(Gc::strong_count(&source), 2);
                assert_eq!(Gc::strong_count(&item), n + 1);
                run.truncate(0);
                assert_eq!(Gc::strong_count(&source), 1);
                removed
            };
            drop(source);
            assert_eq!(Gc::strong_count(&item), n + 1);
            drop(removed);
            assert_eq!(Gc::strong_count(&item), 1);
        }
    }

    #[test]
    fn what_is_in_its_box_lets_go_of_all_that_it_has() {
        let (proto, item, text) = (Object::new(None), Object::new(None), crate::lstr::LStr::from("a text of its own"));
        let reads = || Property::accessor_prop(Some(Value::Obj(item.clone())), None, true, true);
        for named in 0..3 {
            let elements = [Value::Obj(item.clone()), Value::Num(1.0), Value::Str(text.clone()), Value::Obj(item.clone())];
            let array = Object::new_array_from_iter(Some(proto.clone()), elements.into_iter());
            if named > 0 {
                set_data(&array, "named", Value::Obj(item.clone()));
            }
            if named > 1 {
                array.borrow_mut().props.insert("read", reads());
            }
            assert!(array.borrow().props.elems.held_in_box().is_some());
            assert_eq!(array.borrow().props.entries.held_in_box().is_some(), named == 0);
            assert_eq!(Gc::strong_count(&item), 3 + named);
            assert_eq!(text.strong_count(), 2);
            drop(array);
            assert_eq!((Gc::strong_count(&item), Gc::strong_count(&proto), text.strong_count()), (1, 1, 1));
        }
        let object = Object::new(Some(proto.clone()));
        set_data(&object, "named", Value::Obj(item.clone()));
        assert!(object.borrow().props.entries.held_in_box().is_some());
        object.borrow_mut().props.insert("read", reads());
        assert!(object.borrow().props.entries.held_in_box().is_none());
        assert_eq!(Gc::strong_count(&item), 3);
        drop(object);
        assert_eq!((Gc::strong_count(&item), Gc::strong_count(&proto)), (1, 1));
    }

    #[test]
    fn packed_value_moves_reference_ownership_without_a_bump() {
        let obj = Object::new(None);
        let before = Gc::strong_count(&obj);
        let packed = PackedValue::pack(Value::Obj(obj.clone()));
        assert_eq!(Gc::strong_count(&obj), before + 1);
        let out = packed.into_value();
        assert_eq!(Gc::strong_count(&obj), before + 1);
        drop(out);
        assert_eq!(Gc::strong_count(&obj), before);
    }
}

/// A unique Symbol. Identity is the `id` (every `Symbol()` call gets a fresh one); `description` is
/// the optional label. Well-known symbols (`Symbol.iterator`, …) are just pre-allocated instances.
pub struct SymbolData {
    pub id: u64,
    pub description: Option<crate::lstr::LStr>,
    /// Its name in property maps ([`crate::interpreter::Interp::sym_key`]).
    pub(crate) key: crate::lstr::LStr,
}

impl SymbolData {
    /// The text that shows the symbol, as `String(symbol)` gives it.
    pub(crate) fn shown(&self) -> String { format!("Symbol({})", self.description.as_deref().unwrap_or("")) }

    /// From the word of a symbol to that of its name.
    #[cfg(feature = "jit")]
    pub(crate) fn key_at() -> i32 {
        lumen_vm::bytecode::jit::rc_value::<SymbolData>() as i32 + std::mem::offset_of!(SymbolData, key) as i32
    }

    pub(crate) fn new(id: u64, description: Option<Rc<str>>) -> SymbolData {
        SymbolData { id, description: description.map(|d| crate::lstr::LStr::from(&*d)), key: format!("\u{0}{id}").into() }
    }
}

impl Value {
    pub fn str(s: impl Into<crate::lstr::LStr>) -> Value {
        Value::Str(s.into())
    }
    pub fn from_string(s: String) -> Value {
        Value::Str(s.into())
    }
    /// `bytes` as a string in one copy, when they are valid UTF-8 that needs no re-spelling
    /// (`None`: decode them the long way).
    pub fn from_valid_utf8(bytes: &[u8]) -> Option<Value> {
        crate::lstr::plain_utf8(bytes).map(Value::str)
    }
    /// A string read straight into its own storage (see [`crate::lstr::LStr::from_utf8_reader`]).
    pub fn from_utf8_reader<E>(
        size_hint: usize,
        read: impl FnMut(&mut [u8]) -> Result<usize, E>,
    ) -> Result<Value, E> {
        crate::lstr::LStr::from_utf8_reader(size_hint, read).map(Value::Str)
    }
    /// A BigInt from an `i64` (for the embedder's 64-bit integer bridge, e.g. wasm i64).
    pub fn bigint_from_i64(v: i64) -> Value {
        Value::BigInt(crate::bigint::JsBigInt::from(v))
    }
    /// A BigInt from a `u64` (for the embedder's 64-bit bridge, e.g. an unsigned FFI return).
    pub fn bigint_from_u64(v: u64) -> Value {
        Value::BigInt(crate::bigint::JsBigInt::from_u64(v))
    }
    /// A BigInt from an `i128` (an FFI `int64_t` widened to preserve its sign).
    pub fn bigint_from_i128(v: i128) -> Value {
        Value::BigInt(crate::bigint::JsBigInt::from_i128(v))
    }
    /// Read a BigInt as an `i64` (wrapping past ±2^63), for the embedder's 64-bit bridge. `None`
    /// when the value isn't a BigInt.
    pub fn bigint_as_i64(&self) -> Option<i64> {
        match self {
            Value::BigInt(b) => Some(b.to_i128_wrapping() as i64),
            _ => None,
        }
    }
    /// Exact little-endian magnitude words and sign for the native BigInt bridge.
    pub fn bigint_words(&self) -> Option<(bool, &[u64])> {
        match self {
            Value::BigInt(value) => Some(value.words()),
            _ => None,
        }
    }
    pub fn as_obj(&self) -> Option<&Gc> {
        match self {
            Value::Obj(o) => Some(o),
            _ => None,
        }
    }
    /// Stable identity for a live object in this realm. Native hosts can use
    /// this to associate opaque capabilities with object handles without
    /// reading user-visible properties.
    pub fn object_identity(&self) -> Option<usize> {
        self.as_obj().map(|object| Gc::as_ptr(object) as usize)
    }
    /// The number, if this is a `Number` (an embedder convenience for reading op arguments).
    pub fn as_num_opt(&self) -> Option<f64> {
        match self {
            Value::Num(n) => Some(*n),
            _ => None,
        }
    }
    pub fn is_callable(&self) -> bool {
        matches!(self, Value::Obj(o) if o.borrow().call.is_fn())
    }
    pub fn type_of(&self) -> &'static str {
        match self {
            Value::Undefined | Value::Empty => "undefined",
            Value::Null => "object",
            Value::Bool(_) => "boolean",
            Value::Num(_) => "number",
            Value::BigInt(_) => "bigint",
            Value::Str(_) => "string",
            Value::Sym(_) => "symbol",
            Value::Obj(o) => {
                if !o.borrow().call.is_fn() {
                    "object"
                } else {
                    "function"
                }
            }
        }
    }
}

/// The first byte of a [`Callable::User`].
pub(crate) const CALLABLE_USER: u8 = 3;

/// The variants of [`Callable`] that cannot be called, as bits.
const NOT_CALLABLE: u32 = 1 | 1 << 11 | 0x1ff << 13;

/// The kinds of objects, by the first byte of their [`Callable`].
#[cfg_attr(not(feature = "jit"), allow(dead_code))]
pub(crate) const OBJECT_KINDS: [u8; 22] = {
    let (mut kinds, mut tag) = ([lumen_vm::kind::ON_FUNCTION; 22], 0);
    while tag < kinds.len() {
        if NOT_CALLABLE >> tag & 1 != 0 {
            kinds[tag] = lumen_vm::kind::ON_OBJECT;
        }
        tag += 1;
    }
    kinds
};

/// How an object can be called. Most objects are not callable (`None`). `repr(u8)`: the first
/// byte is the variant, which native code reads to tell a function from other objects
/// ([`NOT_CALLABLE`]).
#[derive(Clone)]
#[repr(u8)]
pub enum Callable {
    None = 0,
    Native(NativeFn),
    /// A native function carrying captured state (see [`NativeClosure`]).
    NativeData(Rc<NativeCallable>),
    /// An interpreted function: its AST plus the lexical environment it closed over.
    User(UserBox) = CALLABLE_USER,
    /// The result of `Function.prototype.bind`.
    Bound(Box<BoundCallable>),
    /// A ShadowRealm wrapped function: `target` is a callable inside the sub-realm identified by
    /// `realm` (its pointer). Calls marshal primitive args in and the primitive result out.
    WrappedShadow(Rc<WrappedShadowCallable>),
    /// The inverse: a function living *inside* a ShadowRealm whose `target` is a callable of the
    /// host realm. `realm` is this sub-realm's key in the host's map and `parent` is the host
    /// interpreter's stable address (hosts are either the engine root or boxed sub-realms, both
    /// pinned in memory while any of their sub-realm objects exist).
    WrappedCross(Box<WrappedCrossCallable>),
    /// An auto-accessor's synthesized getter: reads the private backing field (brand-checked) off
    /// the receiver.
    AccessorGet(Rc<Rc<str>>),
    /// An auto-accessor's synthesized setter: writes the private backing field (brand-checked).
    AccessorSet(Rc<Rc<str>>),
    /// A decorator `context.access.get`: returns `args[0][name]`.
    PropGet(Rc<Rc<str>>),
    /// A decorator `context.access.set`: performs `args[0][name] = args[1]`.
    PropSet(Rc<Rc<str>>),
    /// Not callable: a promise's internal slots (see `eval::promise_fast`).
    Promise(Box<crate::eval::promise_fast::PromiseSlot>) = 11,
    /// A promise resolving function (`true`: resolve, `false`: reject); the pair shares the
    /// cell, which holds the promise and the [[AlreadyResolved]] flag. The `bool` fits next to the
    /// tag, behind the pointer it would take a word of every object.
    Resolver(bool, Rc<crate::eval::promise_fast::ResolverCell>),
    /// Not callable: a lazy split result's source string and piece offsets (see
    /// [`Exotic::SplitView`]).
    SplitView(Rc<crate::split_view::SplitView>) = 13,
    /// Not callable, and no script can reach it: a variable that closures share.
    #[cfg_attr(not(feature = "compiler"), allow(dead_code))]
    Cell(PackedValue),
    /// Not callable: an iterator of running code, its `next` method and the state of an asynchronous one
    /// (see `bytecode::iter_fast` and `bytecode::for_await`), which no script can reach, or what an iterator
    /// over the matches of a RegExp holds.
    #[cfg_attr(not(feature = "compiler"), allow(dead_code))]
    Iterator(Box<[Value; 3]>),
    /// Not callable: where the elements of a TypedArray are, once one was read or written.
    View(Box<crate::builtins::typedarray::TaWin>),
    /// Not callable: the entries of a Map, Set, WeakMap or WeakSet.
    Entries(crate::builtins::collection_data::Entries),
    /// Not callable: how far a Map or Set iterator is.
    Cursor(Box<crate::builtins::collections::Cursor>),
    /// Not callable: the value of the internal slot of such an object as [`Exotic`] tells of.
    Slot(PackedValue) = 19,
    /// Not callable: the compiled pattern of a RegExp.
    Pattern(Rc<crate::regex::Regex>),
    /// Not callable: the body of a generator.
    Generator(Rc<crate::coroutine::Suspended>),
}

/// Cold payloads boxed out of [`Callable`], so every non-callable ordinary object does not pay
/// for the largest function variants inline.
#[derive(Clone)]
pub struct BoundCallable {
    pub(crate) target: Gc,
    pub(crate) this: Value,
    pub(crate) args: Box<[Value]>,
}

pub struct NativeCallable {
    pub(crate) func: Rc<NativeClosure>,
}

/// What a user function is of.
pub struct UserCallable {
    pub(crate) func: Rc<Function>,
    pub(crate) env: Env,
    /// The shared-loop closure a call enters directly, once resolved (null: not yet, or not
    /// direct). See `bytecode::shared::direct_closure`.
    #[cfg(feature = "compiler")]
    pub(crate) direct: std::cell::Cell<*const u8>,
    /// The body and the captured variables of a function that Lumen IR wrote. Calls run it instead of
    /// the code of `func`, which then only describes the function.
    #[cfg(feature = "compiler")]
    pub(crate) body: Option<lumen_vm::bytecode::Closure<crate::bytecode::JsLang>>,
}

impl UserCallable {
    #[inline(always)]
    fn new(func: Rc<Function>, env: Env) -> UserCallable {
        UserCallable {
            func,
            env,
            #[cfg(feature = "compiler")]
            direct: std::cell::Cell::new(std::ptr::null()),
            #[cfg(feature = "compiler")]
            body: None,
        }
    }
}

impl Clone for UserCallable {
    fn clone(&self) -> Self {
        UserCallable {
            // A body of its own is at another address.
            #[cfg(feature = "compiler")]
            direct: std::cell::Cell::new(if self.body.is_some() { std::ptr::null() } else { self.direct.get() }),
            #[cfg(feature = "compiler")]
            body: self.body.clone(),
            ..UserCallable::new(self.func.clone(), self.env.clone())
        }
    }
}

/// A [`UserCallable`]: in the box of the function object that this is in, which was made as one
/// ([`Object::new_function`]) and has it and what it captured behind it, or in an allocation of its own.
/// Like the slots of an object it belongs to the box then, and nothing moves it out of there.
pub struct UserBox(std::ptr::NonNull<UserCallable>);

impl UserBox {
    fn new(user: UserCallable) -> UserBox {
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Functions);
        UserBox(std::ptr::NonNull::from(Box::leak(Box::new(user))))
    }

    #[inline(always)]
    fn is_in_box(&self) -> bool {
        self.0.as_ptr() as usize == (std::ptr::from_ref(self) as usize).wrapping_add(heap::FUNCTION_AWAY)
    }
}

impl std::ops::Deref for UserBox {
    type Target = UserCallable;
    #[inline(always)]
    fn deref(&self) -> &UserCallable {
        // SAFETY: it lives as long as this.
        unsafe { self.0.as_ref() }
    }
}

impl std::ops::DerefMut for UserBox {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut UserCallable {
        // SAFETY: as for `deref`, and nothing else has it.
        unsafe { self.0.as_mut() }
    }
}

impl Clone for UserBox {
    fn clone(&self) -> Self {
        UserBox::new((**self).clone())
    }
}

impl Drop for UserBox {
    #[inline]
    fn drop(&mut self) {
        // SAFETY: it is dropped once, and an allocation of its own is that of `new`.
        unsafe {
            if self.is_in_box() {
                self.0.as_ptr().drop_in_place();
            } else {
                drop(Box::from_raw(self.0.as_ptr()));
            }
        }
    }
}

#[derive(Clone)]
pub struct WrappedShadowCallable {
    pub(crate) realm: usize,
    pub(crate) target: Box<Value>,
}

#[derive(Clone)]
pub struct WrappedCrossCallable {
    pub(crate) realm: usize,
    pub(crate) parent: usize,
    pub(crate) target: Box<Value>,
}

impl Callable {
    /// Whether this is a function behavior (neither `None` nor a non-callable slot variant).
    #[inline]
    pub(crate) fn is_fn(&self) -> bool {
        // SAFETY: `repr(u8)`: the first byte is the variant.
        NOT_CALLABLE >> unsafe { *(self as *const Callable as *const u8) } & 1 == 0
    }

    /// The behavior of a function, `None` for one that has none.
    pub(crate) fn as_fn(&self) -> Callable {
        if self.is_fn() { self.clone() } else { Callable::None }
    }

    /// Whether an object with it is no function, and all that it is of can be copied.
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    pub(crate) fn is_data(&self) -> bool {
        matches!(self, Callable::None | Callable::View(_) | Callable::Entries(_) | Callable::Slot(_) | Callable::Pattern(_))
    }

    /// Where a variant has the address or the word that it holds: behind its byte, as in a `repr(C)` struct.
    pub(crate) const HELD_AT: usize = std::mem::align_of::<UserBox>();
    /// The byte of [`Callable::Slot`].
    #[cfg(feature = "jit")]
    pub(crate) const SLOT: u8 = 19;

    /// The behavior of a function, for an object that was not made as one.
    #[cfg_attr(not(feature = "parallel"), allow(dead_code))]
    pub(crate) fn user(func: Rc<Function>, env: Env) -> Callable {
        Callable::User(UserBox::new(UserCallable::new(func, env)))
    }

    /// The function `func` in `env` that Lumen IR wrote, which runs `body`.
    #[cfg(feature = "compiler")]
    pub(crate) fn closure(func: Rc<Function>, env: Env, body: lumen_vm::bytecode::Closure<crate::bytecode::JsLang>) -> Callable {
        Callable::User(UserBox::new(UserCallable { body: Some(body), ..UserCallable::new(func, env) }))
    }

    /// What a call of a user function needs, without a copy of what it captured.
    #[inline]
    pub(crate) fn user_parts(&self) -> Option<(Rc<Function>, Env)> {
        match self {
            Callable::User(user) => Some((user.func.clone(), user.env.clone())),
            _ => None,
        }
    }

    pub(crate) fn wrapped_shadow(realm: usize, target: Value) -> Callable {
        Callable::WrappedShadow(Rc::new(WrappedShadowCallable {
            realm,
            target: Box::new(target),
        }))
    }

    pub(crate) fn bound(target: Gc, this: Value, args: Vec<Value>) -> Callable {
        Callable::Bound(Box::new(BoundCallable { target, this, args: args.into() }))
    }

    pub(crate) fn wrapped_cross(realm: usize, parent: usize, target: Value) -> Callable {
        Callable::WrappedCross(Box::new(WrappedCrossCallable {
            realm,
            parent,
            target: Box::new(target),
        }))
    }
}

/// Exotic internal-slot kind of a built-in object. A primitive wrapper's [[NumberData]] /
/// [[StringData]] / ..., a Date's [[DateValue]] and an error's captured stack are its
/// [`Callable::Slot`]. The tags are such that the sets of kinds which behave alike are [`Kinds`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Exotic {
    None = 0,
    /// An `arguments` exotic object. One with an element that is a variable of its function (see
    /// `Interp::mapped_arguments`) is not `ic_plain`.
    Arguments = 1,
    /// An error object. Its slot carries the raw call-stack trace captured at construction
    /// (`undefined` when none), which the `stack` getter formats on first read (see
    /// `interpreter::stack_trace`). name/message live as ordinary properties, and the tag lets
    /// `Error.prototype.toString` / the test262 runner recognise an error cheaply.
    Error = 2,
    Date = 3,
    BoolWrap = 4,
    NumWrap = 5,
    SymWrap = 6,
    BigIntWrap = 7,
    /// A String object. Its characters and its `length` are properties like others.
    StrWrap = 8,
    Array = 16,
    /// A lazy `String.prototype.split` result (see [`crate::split_view`]): an Array from the
    /// outside whose elements are sliced out of the source string on read. Its state lives in
    /// `call` ([`Callable::SplitView`]); its props hold only `length`. `ic_plain` is false and
    /// every `Exotic::Array` fast path misses it; any mutation or direct-props consumer first
    /// materializes it in place into an ordinary `Exotic::Array`.
    SplitView = 32,
}

/// The kinds of objects whose tags ([`Exotic`]) differ from `base` in no bit but those of `free`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Kinds {
    pub(crate) base: u8,
    pub(crate) free: u8,
}

impl Kinds {
    /// The own properties of these are entries, each on its own.
    pub(crate) const ORDINARY: Kinds = Kinds { base: 0, free: 15 };
    /// Also arrays. Of those `length` and the elements go together.
    pub(crate) const PLAIN: Kinds = Kinds { base: 0, free: 31 };
    pub(crate) const ARRAY: Kinds = Kinds { base: Exotic::Array as u8, free: 0 };

    #[inline(always)]
    pub(crate) const fn has(self, kind: Exotic) -> bool {
        kind as u8 & !self.free == self.base
    }

    /// Those in which a property `name` is an entry on its own.
    #[inline]
    pub(crate) fn with(name: &str) -> Kinds {
        match name.as_bytes().first() {
            Some(b) if !b.is_ascii_digit() && name != "length" => Kinds::PLAIN,
            _ => Kinds::ORDINARY,
        }
    }
}

const _: () = {
    use Exotic::*;
    let ordinary = [None, Arguments, Error, Date, BoolWrap, NumWrap, SymWrap, BigIntWrap, StrWrap];
    let mut k = 0;
    while k < ordinary.len() {
        assert!(Kinds::ORDINARY.has(ordinary[k]) && Kinds::PLAIN.has(ordinary[k]) && !Kinds::ARRAY.has(ordinary[k]));
        k += 1;
    }
    assert!(!Kinds::ORDINARY.has(Array) && Kinds::PLAIN.has(Array) && Kinds::ARRAY.has(Array));
    assert!(!Kinds::PLAIN.has(SplitView) && !Kinds::ARRAY.has(SplitView));
};

impl Exotic {
    /// The spec's IsArray for a non-proxy object: an Array exotic object, including a lazy split
    /// view (which is one from the outside).
    #[inline]
    pub(crate) fn is_array(self) -> bool {
        matches!(self, Exotic::Array | Exotic::SplitView)
    }
}

// `Object::drop_in_box` leaves the exotic tag (and the other plain fields) undropped.
const _: () = assert!(!std::mem::needs_drop::<Exotic>());

/// The prototype of an object. [`Object::set_proto`] changes it, for the shape of the object tells it too.
#[repr(transparent)]
pub(crate) struct Proto(Option<Gc>);

impl std::ops::Deref for Proto {
    type Target = Option<Gc>;
    #[inline(always)]
    fn deref(&self) -> &Option<Gc> {
        &self.0
    }
}

/// 72 bytes (96 allocated with the `Rc<RefCell<_>>` header).
#[repr(C)]
pub struct Object {
    pub(crate) call: Callable,
    pub(crate) proto: Proto,
    /// `false` for objects whose behavior lives in an interpreter side table — proxies, typed
    /// arrays, module namespaces — which the `exotic` tag can't reveal. Inline property/element
    /// caches check this byte on the receiver and take the checked path when clear, so ONE proxy
    /// existing somewhere doesn't disable the caches for every plain object in the program.
    pub(crate) ic_plain: Cell<bool>,
    pub(crate) exotic: Exotic,
    pub(crate) extensible: bool,
    /// The construct-time prototype handed to instances (`F.prototype`), cached for `new`.
    pub(crate) is_constructor: bool,
    /// The collector's scratch word (see [`lumen_vm::heap::GcScratch`]), kept in the padding
    /// after the flag bytes rather than in the box header.
    gc_internal: lumen_vm::heap::GcScratch,
    /// Last, with the shape and the entries at its end: what a property read needs lies next to
    /// the inline slots behind the object.
    pub(crate) props: Props,
}

/// What native code writes to make an object like the one kept here, but for its values and what else it
/// is given for it.
#[cfg(feature = "jit")]
pub(crate) struct Specimen {
    /// The words of the box up to its values.
    pub(crate) head: Vec<BoxWord>,
    /// How many of those code is given.
    pub(crate) given: usize,
    pub(crate) slots: lumen_vm::heap::SlotSource,
    /// The object keeps its shape and its prototype.
    pub(crate) made: Gc,
    /// Where the counts are of what else each such object keeps, which `made` keeps too or the code.
    pub(crate) counts: Vec<usize>,
}

#[cfg(feature = "jit")]
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum BoxWord {
    /// The same in every such object.
    Same(u64),
    /// The address of what is so many bytes into the box.
    Within(usize),
    /// The one of this number of those that code is given.
    Given(usize),
}

/// The word that an `Rc` is.
#[cfg(all(feature = "jit", feature = "compiler"))]
fn rc_word<T>(rc: &Rc<T>) -> usize {
    // SAFETY: an `Rc` of a sized value is one pointer.
    unsafe { std::mem::transmute_copy(rc) }
}

/// Drop a word that refers to something, but to no object.
#[inline(never)]
fn release_other(w: PackedValue) {
    w.release();
}

#[cfg(feature = "jit")]
impl Specimen {
    /// Where the callable of an object is in its box.
    const CALL: usize = GC_VALUE_OFFSET + std::mem::offset_of!(Object, call);

    /// The objects of `make`, whose values start `head` bytes into their boxes; `None` when two of them
    /// differ in anything else.
    fn of(make: impl Fn() -> Gc, head: usize) -> Option<Specimen> {
        // Every address is a word of its own.
        if size_of::<usize>() != 8 {
            return None;
        }
        let (a, b) = (make(), make());
        const _: () = assert!(Specimen::CALL % 8 == 0 && std::mem::size_of::<Callable>() == 16);
        let words = |o: &Gc| {
            let at = Gc::as_ptr(o).cast::<u64>();
            // SAFETY: the box is that long.
            let mut words = (0..head / 8).map(|k| unsafe { at.add(k).read_volatile() }).collect::<Vec<_>>();
            // Behind the byte of a `Callable`, and what `Callable::None` has for a word, is what the slot held
            // before.
            let mut kind = words[Self::CALL / 8].to_ne_bytes();
            kind[1..].fill(0);
            words[Self::CALL / 8] = u64::from_ne_bytes(kind);
            if matches!(o.borrow().call, Callable::None) {
                words[Self::CALL / 8 + 1] = 0;
            }
            words
        };
        let from = |o: &Gc, w: u64| (w as usize).wrapping_sub(Gc::as_ptr(o) as usize);
        let head = words(&a).into_iter().zip(words(&b)).map(|(x, y)| match (from(&a, x), from(&b, y)) {
            _ if x == y => Some(BoxWord::Same(x)),
            (at, other) if at == other && at <= heap::BOX_MAX => Some(BoxWord::Within(at)),
            _ => None,
        });
        let head = head.collect::<Option<Vec<_>>>()?;
        Some(Specimen { head, given: 0, slots: Gc::slot_source(&a), made: a, counts: Vec::new() })
    }

    /// Cells ([`Object::new_cell`]). Given is the word of the value.
    #[cfg(feature = "compiler")]
    pub(crate) fn of_cell() -> Option<Specimen> {
        let mut like = Self::of(|| Object::new_cell(Value::Undefined), heap::INLINE_OFF)?;
        like.head[(Self::CALL + Callable::HELD_AT) / 8] = BoxWord::Given(0);
        like.given = 1;
        Some(like)
    }

    /// The functions that [`Object::new_closure`] makes of all this, that captured `n` values. Given are the
    /// word of the environment and the two of each value. `func` and `code` are kept by the code that makes
    /// them.
    #[cfg(feature = "compiler")]
    pub(crate) fn of_function(
        proto: &Gc,
        props: &Props,
        kind: (bool, bool),
        (func, env): (&Rc<Function>, &Env),
        code: &Rc<lumen_vm::bytecode::Proto<crate::bytecode::JsLang>>,
        n: usize,
        direct: bool,
    ) -> Option<Specimen> {
        use lumen_vm::bytecode::{Captures, Closure};
        use std::mem::{offset_of, size_of};
        type Body = Closure<crate::bytecode::JsLang>;
        type Captured = Captures<Value>;
        const BODY: usize = heap::FUNCTION_OFF + offset_of!(UserCallable, body);
        const CAPTURED: usize = BODY + offset_of!(Body, upvals);
        const _: () = assert!(size_of::<Option<Body>>() == size_of::<Body>() && size_of::<Value>() == 16);
        const WORDS: bool = size_of::<usize>() == 8;
        const _: () = assert!(!WORDS || CAPTURED % 8 == 0 && Captured::AT % 8 == 0 && Captured::LEN % 8 == 0);
        if !WORDS || n > heap::CAPTURED_MAX {
            return None;
        }
        let class = heap::SlotClass::function_for(n);
        // They have no body: that would count as a closure of `code`.
        let make = || {
            // SAFETY: the box has room for it.
            let user = |at: *mut UserCallable| unsafe { at.write(UserCallable::new(func.clone(), env.clone())) };
            Object::function_box(proto.clone(), props.clone(), kind, class, user)
        };
        let mut like = Self::of(make, heap::FUNCTION_OFF)?;
        like.head.resize((heap::CAPTURED_OFF + n * size_of::<Value>()) / 8, BoxWord::Same(0));
        let mut put = |at: usize, word| like.head[at / 8] = word;
        put(heap::FUNCTION_OFF + offset_of!(UserCallable, func), BoxWord::Same(rc_word(func) as u64));
        put(heap::FUNCTION_OFF + offset_of!(UserCallable, env), BoxWord::Given(0));
        if direct {
            put(heap::FUNCTION_OFF + offset_of!(UserCallable, direct), BoxWord::Within(BODY));
        }
        put(BODY + offset_of!(Body, proto), BoxWord::Same(rc_word(code) as u64));
        put(CAPTURED + Captured::AT, BoxWord::Within(heap::CAPTURED_OFF));
        put(CAPTURED + Captured::LEN, BoxWord::Same(n as u64));
        (0..2 * n).for_each(|k| put(heap::CAPTURED_OFF + 8 * k, BoxWord::Given(1 + k)));
        like.given = 1 + 2 * n;
        let strong = lumen_vm::bytecode::jit::rc_strong()?;
        like.counts = vec![rc_word(func) + strong, rc_word(code) + strong, std::ptr::from_ref(props.entries.shared_count()?) as usize];
        Some(like)
    }

    /// Where what a function is of ends in its box and its closure starts.
    #[cfg(feature = "compiler")]
    pub(crate) const CLOSURE_AT: usize = heap::FUNCTION_OFF + std::mem::offset_of!(UserCallable, body);
    /// Where a list has its first element in its box, if it has it there.
    pub(crate) const ELEMENTS_AT: usize = heap::ARRAY_ELEMENTS;
    /// Where the word is with how many elements an array in it has, and has room for.
    pub(crate) const COUNTS_AT: usize = heap::ARRAY_COUNTS;

    /// Objects of `template`. The values are in its slots.
    pub(crate) fn of_record(proto: &Gc, template: &Props) -> Option<Specimen> {
        let n = template.named_len();
        if !template.fast_template(heap::INLINE_PROPS_MAX) {
            return None;
        }
        // They only show what a box is like: their values are none that objects have.
        let make = || Object::alloc_filled::<false>(template, Some(proto.clone()), n, (0..n).map(|_| Value::Undefined));
        Self::of(make, heap::INLINE_OFF)
    }

    /// The RegExps of `pattern` that `make` makes. Given is the word of their `lastIndex`.
    #[cfg(feature = "compiler")]
    pub(crate) fn of_pattern(pattern: &Rc<crate::regex::Regex>, make: impl Fn() -> Gc) -> Option<Specimen> {
        const LAST: usize = heap::INLINE_OFF;
        let mut like = Self::of(make, LAST + 2 * std::mem::size_of::<PackedValue>())?;
        like.head[LAST / 8] = BoxWord::Given(0);
        like.given = 1;
        like.counts = vec![rc_word(pattern) + lumen_vm::bytecode::jit::rc_strong()?];
        Some(like)
    }

    /// Objects made at `site` ([`heap::Rooms`]) that have no property yet and slots for `room` of them.
    pub(crate) fn of_empty(proto: &Gc, site: u8, room: usize) -> Option<Specimen> {
        let make = || {
            let o = Object::new_with_capacity(Some(proto.clone()), room);
            o.borrow().props.set_site(site);
            o
        };
        if room > heap::INLINE_PROPS_MAX { None } else { Self::of(make, heap::INLINE_OFF) }
    }

    /// Arrays of `n` elements that are in the box, with room for `room`. Nothing is known of what these are,
    /// as of a hole.
    pub(crate) fn of_list(proto: &Gc, n: usize, room: usize) -> Option<Specimen> {
        let make = || Object::alloc_array_iter(Some(proto.clone()), (0..n).map(|_| Value::Empty), room);
        if n > heap::ARRAY_BOX_MAX { None } else { Self::of(make, heap::ARRAY_ELEMENTS) }
    }
}

impl Object {
    /// Fast teardown of a dying object whose property entries live in its box's inline slots
    /// and that has no call behavior — every literal, `new` instance, iterator result and small
    /// array — and of a function or variable that has all it is of in its box: drops exactly the
    /// fields that own something without the generic drop glue's per-field calls and `Callable`
    /// dispatch. The objects it refers to there go to `later`.
    /// Returns `false`, touching nothing, for any other object (the caller then runs the
    /// ordinary drop). Every other `Object` / `Props` field is plain data.
    ///
    /// # Safety
    /// `this` is a dying object's cell contents (strong count zero), dropped exactly once.
    #[inline(always)]
    pub(crate) unsafe fn drop_in_box(this: *mut Object, mut later: impl FnMut(Gc)) -> bool {
        let o = &mut *this;
        let mut drop_word = |w: PackedValue| match w.handle::<Gc>(PACK_OBJ) {
            Some(held) => {
                std::mem::forget(w);
                later(std::mem::ManuallyDrop::into_inner(held));
            }
            None => drop(w),
        };
        match &mut o.call {
            Callable::None => {
                if !o.props.entries.take_inline_entries(drop_word) {
                    return false;
                }
            }
            Callable::Slot(word) => {
                if !o.props.entries.take_inline_entries(&mut drop_word) {
                    return false;
                }
                drop_word(std::ptr::read(word));
            }
            Callable::Pattern(re) => {
                if !o.props.entries.take_inline_entries(drop_word) {
                    return false;
                }
                std::ptr::drop_in_place(re);
            }
            Callable::Entries(entries) => {
                if !o.props.entries.take_inline_entries(drop_word) {
                    return false;
                }
                std::ptr::drop_in_place(entries);
            }
            Callable::User(user) if user.is_in_box() => {
                #[cfg(feature = "compiler")]
                if let Some(body) = &mut user.body {
                    // Most of what a function captured outlives it and was used lately: no use in waiting for it.
                    body.upvals.take(|v| match v {
                        Value::Obj(held) if Gc::strong_count(&held) == 1 => later(held),
                        v @ (Value::Num(_) | Value::Bool(_) | Value::Undefined | Value::Null) => std::mem::forget(v),
                        v => drop(v),
                    });
                }
                user.0.as_ptr().drop_in_place();
                std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.entries));
            }
            Callable::Cell(word) => {
                drop_word(std::ptr::read(word));
                std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.entries));
            }
            _ => return false,
        }
        if o.props.elems.is_present() {
            std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.elems));
        }
        std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.shape_rc));
        std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.proto));
        true
    }

    /// [`Object::drop_in_box`] for a literal or an instance that has all its properties in its box. Its prototype
    /// goes to `shared`.
    ///
    /// # Safety
    /// As there.
    #[inline(always)]
    pub(crate) unsafe fn drop_words(this: *mut Object, later: impl FnMut(Gc), shared: impl FnMut(Gc)) -> bool {
        let o = &*this;
        if !matches!(o.call, Callable::None) || o.props.elems.is_present() {
            return false;
        }
        let Some(words) = o.props.entries.words_in_box() else { return false };
        Object::drop_held(this, [words], later, shared);
        true
    }

    /// [`Object::drop_words`] for an array that has its properties and its elements in its box.
    ///
    /// # Safety
    /// As there.
    #[inline(always)]
    pub(crate) unsafe fn drop_elements(this: *mut Object, later: impl FnMut(Gc), shared: impl FnMut(Gc)) -> bool {
        let o = &*this;
        if !matches!(o.call, Callable::None) || !o.props.elems.is_present() {
            return false;
        }
        let (Some(words), Some(elements)) = (o.props.entries.held_in_box(), o.props.elems.held_in_box()) else { return false };
        Object::drop_held(this, [words, elements], later, shared);
        true
    }

    /// Drop the words of `runs`, and what else a plain object has.
    #[inline(always)]
    unsafe fn drop_held<const RUNS: usize>(
        this: *mut Object, runs: [&[PackedValue]; RUNS], mut later: impl FnMut(Gc), mut shared: impl FnMut(Gc),
    ) {
        for run in runs {
            for w in run {
                let Some(held) = w.handle::<Gc>(PACK_OBJ) else {
                    if w.needs_drop() {
                        match w.handle::<crate::lstr::LStr>(PACK_STR) {
                            Some(text) if text.is_loose() => text.give_back(),
                            _ => release_other(std::ptr::read(w)),
                        }
                    }
                    continue;
                };
                later(std::mem::ManuallyDrop::into_inner(held));
            }
        }
        let o = &mut *this;
        std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.shape_rc));
        if let Proto(Some(proto)) = std::ptr::read(&o.proto) {
            shared(proto);
        }
    }

    /// Give this object the prototype `proto`.
    pub(crate) fn set_proto(&mut self, proto: Option<Gc>) {
        with_gc_state(|state| {
            self.props.settle(state, &proto);
            if !state.arrays_have(&proto) {
                self.props.end_plain_array();
            }
        });
        self.proto = Proto(proto);
    }

    /// Give this object the properties `props`, which were made for another one or none yet.
    pub(crate) fn set_props(&mut self, props: Props) {
        self.props = props;
        with_gc_state(|state| self.props.settle(state, &self.proto));
    }

    /// Inline caches take the checked path for this object from now on (see `ic_plain`).
    pub(crate) fn unplain(&self) {
        self.ic_plain.set(false);
        self.props.mark_odd();
        #[cfg(feature = "jit")]
        self.forget_facts();
    }

    /// The object gets no more properties.
    pub(crate) fn prevent_extensions(&mut self) {
        self.extensible = false;
        self.props.end_plain_array();
    }

    /// Whether nothing but its kind tells how the object behaves, and that is one of `kinds`.
    #[inline(always)]
    pub(crate) fn is_plain(&self, kinds: Kinds) -> bool {
        self.ic_plain.get() && kinds.has(self.exotic)
    }

    /// Give this object an exotic kind together with its internal-slot value.
    pub(crate) fn set_exotic(&mut self, exotic: Exotic, payload: Option<Value>) {
        self.exotic = exotic;
        if !Kinds::ORDINARY.has(exotic) {
            self.props.mark_odd();
        }
        if let Some(v) = payload {
            debug_assert!(!self.call.is_fn());
            if let (Value::Str(s), Exotic::StrWrap, false) = (&v, exotic, self.props.contains("length")) {
                let length = Value::Num(crate::jstr::units(s).len() as f64);
                self.props.insert("length", Property::data(length, false, false, false));
            }
            self.call = Callable::Slot(PackedValue::pack(v));
        }
    }

    /// The internal-slot value of a wrapper / error object (see [`Exotic`]).
    #[inline(always)]
    pub(crate) fn exotic_payload(&self) -> Option<Value> {
        match &self.call {
            Callable::Slot(v) => Some(v.unpack()),
            _ => None,
        }
    }

    /// The compiled pattern of a RegExp.
    #[inline(always)]
    pub(crate) fn pattern(&self) -> Option<&Rc<crate::regex::Regex>> {
        match &self.call {
            Callable::Pattern(re) => Some(re),
            _ => None,
        }
    }

    /// [[DateValue]] of a genuine Date object. A same-named public property is never a brand.
    pub(crate) fn date_value(&self) -> Option<f64> {
        if self.exotic != Exotic::Date {
            return None;
        }
        match self.exotic_payload() {
            Some(Value::Num(milliseconds)) => Some(milliseconds),
            _ => None,
        }
    }

    /// Update [[DateValue]] without changing the object's brand or prototype.
    pub(crate) fn set_date_value(&mut self, milliseconds: f64) {
        debug_assert_eq!(self.exotic, Exotic::Date);
        self.call = Callable::Slot(PackedValue::pack(Value::Num(milliseconds)));
    }

    /// [[StringData]] of a String wrapper.
    pub(crate) fn str_wrap(&self) -> Option<crate::lstr::LStr> {
        if self.exotic != Exotic::StrWrap {
            return None;
        }
        match self.exotic_payload() {
            Some(Value::Str(s)) => Some(s),
            _ => None,
        }
    }

    /// [[NumberData]] of a Number wrapper.
    pub(crate) fn num_wrap(&self) -> Option<f64> {
        if self.exotic != Exotic::NumWrap {
            return None;
        }
        match self.exotic_payload() {
            Some(Value::Num(n)) => Some(n),
            _ => None,
        }
    }

    /// [[BooleanData]] of a Boolean wrapper.
    pub(crate) fn bool_wrap(&self) -> Option<bool> {
        if self.exotic != Exotic::BoolWrap {
            return None;
        }
        match self.exotic_payload() {
            Some(Value::Bool(b)) => Some(b),
            _ => None,
        }
    }

    /// [[SymbolData]] of a Symbol wrapper.
    pub(crate) fn sym_wrap(&self) -> Option<Rc<SymbolData>> {
        if self.exotic != Exotic::SymWrap {
            return None;
        }
        match self.exotic_payload() {
            Some(Value::Sym(s)) => Some(s),
            _ => None,
        }
    }

    /// [[BigIntData]] of a BigInt wrapper.
    pub(crate) fn bigint_wrap(&self) -> Option<crate::bigint::JsBigInt> {
        if self.exotic != Exotic::BigIntWrap {
            return None;
        }
        match self.exotic_payload() {
            Some(Value::BigInt(n)) => Some(n),
            _ => None,
        }
    }

    pub(crate) fn new(proto: Option<Gc>) -> Gc {
        Self::new_with_capacity(proto, 0)
    }

    /// Allocate an ordinary object's named-property vector at its known final size. Constructor
    /// chunks derive a conservative straight-line field count, replacing the usual 1 → 2 → 4
    /// growth sequence with one exact allocation. The hint lives on shared code, not instances.
    ///
    /// Up to [`heap::INLINE_PROPS_MAX`] properties live in slots trailing the object's own box
    /// (one allocation per small object, and its fields on the object's cache lines).
    #[inline]
    pub(crate) fn new_with_capacity(proto: Option<Gc>, property_capacity: usize) -> Gc {
        if property_capacity <= heap::INLINE_PROPS_MAX {
            let class = heap::SlotClass::inline_for(property_capacity);
            Self::alloc_in(proto, Props::new(), Exotic::None, class)
        } else {
            Self::new_with_parts(proto, Props::with_capacity(property_capacity), Exotic::None)
        }
    }

    /// The number of a place that makes objects (see [`heap::Rooms`]).
    pub(crate) fn new_site() -> u8 {
        with_gc_state(|state| state.rooms.site())
    }

    /// [`heap::Rooms::built`].
    #[inline]
    pub(crate) fn built_at(site: u8) -> usize {
        with_gc_state(|state| state.rooms.built(site))
    }

    /// [`heap::Rooms::note_built`].
    #[inline]
    pub(crate) fn note_built(site: u8, n: usize) {
        with_gc_state(|state| state.rooms.note_built(site, n));
    }

    /// An empty object made at the place that the number `site` stands for, zero for none: with room for
    /// `size` properties or as many as its objects got to need (see [`heap::Rooms`]).
    #[inline]
    pub(crate) fn new_at(proto: Option<Gc>, site: u8, size: usize) -> Gc {
        let room = with_gc_state(|state| state.rooms.take(site, size));
        if room > heap::INLINE_PROPS_MAX {
            return Self::new_with_capacity(proto, room);
        }
        let o = Self::alloc_in(proto, Props::new(), Exotic::None, heap::SlotClass::inline_for(room));
        o.borrow().props.set_site(site);
        o
    }

    /// A plain-data object instantiated from a compiler-proved literal template (see
    /// [`Props::instantiate_plain`]), its values written straight into the object's inline
    /// slots when they fit.
    #[inline]
    pub(crate) fn new_from_template<I>(proto: Option<Gc>, template: &Props, values: I) -> Gc
    where
        I: ExactSizeIterator<Item = Value>,
    {
        if template.fast_template(heap::INLINE_PROPS_MAX) && values.len() == template.entries.len()
        {
            return Self::alloc_from_template_iter(template, proto, values);
        }
        if values.len() <= heap::INLINE_PROPS_MAX && template.can_instantiate_inline() {
            let obj = Self::alloc_in(
                proto,
                template.instantiate_shell(),
                Exotic::None,
                heap::SlotClass::inline_for(values.len()),
            );
            obj.borrow_mut().props.fill_plain(values);
            obj
        } else {
            Self::new_with_parts(proto, template.instantiate_plain(values), Exotic::None)
        }
    }

    /// An object with the properties of `from`, and room for `more` after them. `None` unless they are
    /// all plain data properties under names.
    pub(crate) fn new_copy(proto: Gc, from: &Props, more: usize) -> Option<Gc> {
        if !from.all_plain() {
            return None;
        }
        let room = from.named_len() + more;
        if from.named_len() == 0 {
            return Some(Self::new_with_capacity(Some(proto), more));
        }
        if room > heap::INLINE_PROPS_MAX {
            let mut props = Props::with_capacity(room);
            props.fill_from::<&str>(from, &[]);
            return Some(Self::new_with_parts(Some(proto), props, Exotic::None));
        }
        let class = heap::SlotClass::inline_for(room);
        let proto = Some(proto);
        // SAFETY: the class has the cells that are written, and the entries over them stay in this box.
        with_gc_state(|state| unsafe {
            let p = state.heap.alloc(class as usize);
            let mut props = from.copy_inline_raw(heap::inline_cells(p), class.inline_cells());
            props.settle(state, &proto);
            props.tell_all();
            p.write(ObjCell::new(Object {
                proto: Proto(proto),
                props,
                call: Callable::None,
                exotic: Exotic::None,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: lumen_vm::heap::GcScratch::new(),
            }));
            Some(Gc::from_raw(p))
        })
    }
    /// **Fast allocation entry (JIT-callable).** A plain-data object instantiated from a
    /// literal / constructor template: `template`'s shape, `proto`, and the `n` values at `vals`
    /// as its writable/enumerable/configurable data properties, in shape order — one slab pop
    /// and direct stores into the box, with no `RefCell` borrow, no iterator and no re-checks.
    ///
    /// Ownership: `proto` is consumed (pass a clone); the `n` values are *moved* out of `vals`
    /// (the slots are left logically uninitialized — the caller must not drop them again, e.g.
    /// overwrite them without dropping, or forget them).
    ///
    /// # Safety
    /// `template.fast_template(heap::INLINE_PROPS_MAX)` must hold (check it once, when the
    /// template is created or the site is compiled — a template never changes after that), `n`
    /// must equal the template's entry count, and `vals` must point at `n` initialized values.
    /// Must run on the thread that owns the current heap state, like every allocation.
    #[inline]
    #[allow(dead_code)] // JIT-facing entry; the JIT may not call it yet
    pub(crate) unsafe fn alloc_from_template(
        template: &Props,
        proto: Option<Gc>,
        vals: *mut Value,
        n: usize,
    ) -> Gc {
        debug_assert!(template.fast_template(heap::INLINE_PROPS_MAX));
        debug_assert_eq!(n, template.entries.len());
        Self::alloc_from_template_iter(template, proto, (0..n).map(|k| std::ptr::read(vals.add(k))))
    }

    /// [`Object::alloc_from_template`] over an exact-size iterator (the interpreter's form).
    /// Safe: the preconditions are checked (cheaply) here.
    #[inline]
    pub(crate) fn alloc_from_template_iter<I>(template: &Props, proto: Option<Gc>, values: I) -> Gc
    where
        I: ExactSizeIterator<Item = Value>,
    {
        let n = template.entries.len();
        assert!(template.fast_template(heap::INLINE_PROPS_MAX) && values.len() == n);
        Self::alloc_filled::<true>(template, proto, n, values)
    }

    /// How many properties the objects made at `site` get in the end as far as that was seen, `n` of them at
    /// least.
    #[cfg(feature = "jit")]
    pub(crate) fn room_at(site: u8, n: usize) -> usize {
        with_gc_state(|state| state.rooms.seen(site, n))
    }

    /// An object of the shape that [`jit_shared_shape`] gave with its handle, whose properties hold
    /// `values`, made at `site` ([`heap::Rooms`]) with slots for `room` of them at least.
    #[cfg(feature = "jit")]
    pub(crate) fn new_shaped(proto: Gc, shape: (u32, usize), (site, room): (u8, usize), values: impl ExactSizeIterator<Item = Value>) -> Gc {
        // SAFETY: the shapes that code has the handles of stay.
        let template = unsafe { Props::shaped(shape) };
        template.set_site(site);
        assert!(values.len() == template.named_len() && values.len() <= heap::INLINE_PROPS_MAX);
        Self::alloc_filled::<true>(&template, Some(proto), room.max(values.len()).min(heap::INLINE_PROPS_MAX), values)
    }

    /// An object like `template` but for its values, which fit in the box, as `room` properties do. Its shape is
    /// told of them if it `TELLS`.
    #[inline(always)]
    fn alloc_filled<const TELLS: bool>(template: &Props, proto: Option<Gc>, room: usize, values: impl ExactSizeIterator<Item = Value>) -> Gc {
        let n = values.len();
        with_gc_state(|state| unsafe {
            let class = heap::SlotClass::inline_for(state.rooms.take(template.site(), room));
            let p = state.heap.alloc(class as usize);
            let slots = heap::inline_cells(p);
            // Values first (moved in, no refcount traffic), then the header over them. A
            // panicking iterator could only leak the slot, never expose a half-built box: the
            // slot is not marked in use (weak word) until the header write.
            let mut k = 0;
            for v in values.take(n) {
                slots.add(k).write(PackedValue::pack(v));
                k += 1;
            }
            debug_assert_eq!(k, n);
            let mut props = template.instantiate_inline_raw(slots, k, class.inline_cells());
            props.settle(state, &proto);
            if TELLS {
                props.tell_all();
            }
            p.write(ObjCell::new(Object {
                proto: Proto(proto),
                props,
                call: Callable::None,
                exotic: Exotic::None,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: lumen_vm::heap::GcScratch::new(),
            }));
            Gc::from_raw(p)
        })
    }

    /// **Fast allocation entry (JIT-callable).** A fresh packed Array of the `n` values at
    /// `vals`, on `proto` (consumed; pass a clone of the realm's `Array.prototype`). With
    /// `n <= heap::ARRAY_BOX_MAX` the array is one slab box: `length` in its inline
    /// slot and the elements in its in-box element slots, all direct stores. Longer arrays
    /// take the general path. The values are *moved* out of `vals`, as in
    /// [`Object::alloc_from_template`].
    ///
    /// # Safety
    /// `vals` must point at `n` initialized values, which the caller must not drop again.
    #[inline]
    #[allow(dead_code)] // JIT-facing entry; the JIT may not call it yet
    pub(crate) unsafe fn alloc_array(proto: Option<Gc>, vals: *mut Value, n: usize) -> Gc {
        Self::new_array_from_iter(proto, (0..n).map(|k| std::ptr::read(vals.add(k))))
    }

    /// The one-box array of [`Object::alloc_array`] over an exact-size iterator of at most
    /// [`heap::ARRAY_BOX_MAX`] values, with room for `room` in all if so many fit.
    #[inline]
    fn alloc_array_iter(proto: Option<Gc>, values: impl ExactSizeIterator<Item = Value>, room: usize) -> Gc {
        let len = values.len();
        assert!(len <= heap::ARRAY_BOX_MAX);
        Self::alloc_array_storage(proto, len, Some(room), |slot, slots| unsafe {
            props::DenseStorage::write_in_box(slot, slots, values)
        })
    }

    /// Write the length and sidecar straight into the final box. With no inline room
    /// requested, the caller already has an external buffer to install.
    #[inline(always)]
    fn alloc_array_storage(
        proto: Option<Gc>,
        len: usize,
        room: Option<usize>,
        fill: impl FnOnce(*mut props::DenseBuffers, usize) -> props::DenseStorage,
    ) -> Gc {
        with_gc_state(|state| unsafe {
            let shape = props::array_length_shape(state);
            let (class, slots) = match room {
                Some(n) => heap::SlotClass::array_for(n.min(heap::ARRAY_BOX_MAX).max(len)),
                None => (heap::SlotClass::Array0, 0),
            };
            let p = state.heap.alloc(class as usize);
            let named = heap::inline_cells(p);
            named.write(PackedValue::pack(Value::Num(len as f64)));
            named.add(heap::ARRAY_CELLS - 1).cast::<Attributes>().write(Attributes(PROP_WRITABLE));
            let elems = fill(heap::inline_dense(p), slots);
            let props = Props::array_inline_raw(shape, named, (1, heap::ARRAY_CELLS), elems);
            if state.arrays_have(&proto) {
                props.mark_plain_array();
            }
            p.write(ObjCell::new(Object {
                proto: Proto(proto),
                props,
                call: Callable::None,
                exotic: Exotic::Array,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: lumen_vm::heap::GcScratch::new(),
            }));
            Gc::from_raw(p)
        })
    }

    /// A fresh Array holding `values` as packed elements.
    #[inline]
    pub(crate) fn new_array_from_iter(
        proto: Option<Gc>,
        values: impl ExactSizeIterator<Item = Value>,
    ) -> Gc {
        let len = values.len();
        if len <= heap::ARRAY_BOX_MAX {
            return Self::alloc_array_iter(proto, values, 0);
        }
        let packed: Vec<_> = values.map(PackedValue::pack).collect();
        Self::new_array_from_packed(proto, props::PackedVec::from(packed))
    }

    /// [`Object::new_array_from_iter`] over an owned vector.
    #[inline]
    pub(crate) fn new_array_from_vec(proto: Option<Gc>, values: Vec<Value>) -> Gc {
        Self::new_array_from_iter(proto, values.into_iter())
    }

    /// An array without elements that is `len` long, with room for the first of them.
    #[cfg(feature = "jit")]
    pub(crate) fn new_array_of_length(proto: Option<Gc>, len: u32) -> Gc {
        const MOST_ROOM: usize = 1024;
        let o = Self::new_array_with_room(proto, Vec::new(), (len as usize).min(MOST_ROOM));
        o.borrow_mut().props.first_length(len);
        o
    }

    /// [`Object::new_array_from_vec`] with room for `room` elements in all.
    pub(crate) fn new_array_with_room(proto: Option<Gc>, values: Vec<Value>, room: usize) -> Gc {
        if values.len() <= heap::ARRAY_BOX_MAX && room <= heap::ARRAY_BOX_MAX {
            return Self::alloc_array_iter(proto, values.into_iter(), room);
        }
        if room <= values.len() {
            return Self::new_array_from_vec(proto, values);
        }
        let mut packed = Vec::with_capacity(room);
        packed.extend(values.into_iter().map(PackedValue::pack));
        Self::new_array_from_packed(proto, props::PackedVec::from(packed))
    }

    /// A new plain Array holding a copy of `src`'s packed plain elements `start..end`, or `None`
    /// when that run isn't all plain data elements in packed storage.
    pub(crate) fn slice_packed(src: &Object, start: usize, end: usize, proto: Gc) -> Option<Gc> {
        if end.saturating_sub(start) <= heap::ARRAY_BOX_MAX {
            let all = src.props.elems.packed_vec()?;
            let run = all.get(start..end)?;
            let whole = all.known_plain() || !run.iter().any(PackedValue::is_hole);
            return whole.then(|| Self::new_array_of(proto, &[run.into()]));
        }
        let run = src.props.clone_packed_run(start, end)?;
        Some(Self::new_array_from_packed(Some(proto), run))
    }

    /// Spread an array after the iteration proof. Only the backing store can move:
    /// the result gets its own header, prototype and property descriptors.
    #[cfg(feature = "jit")]
    pub(crate) fn spread_packed(from: &mut Gc, proto: Gc, last: bool) -> Option<Gc> {
        if last {
            // The caller has the last use of its reference. Exclude outstanding
            // borrows and other strong or weak handles before taking the buffer.
            drop(from.try_borrow_mut().ok()?);
            if let Some(cell) = Gc::get_mut(from) {
                let src = cell.get_mut();
                let n = src.props.full_packed()?.len();
                if n > heap::ARRAY_BOX_MAX {
                    let packed = src.props.elems.packed_mut()?;
                    if packed.elsewhere().is_some() {
                        let run = std::mem::take(packed);
                        return Some(Self::new_array_from_packed(Some(proto), run));
                    }
                }
            }
        }
        let b = Self::lending(from, usize::MAX)?;
        let n = b.props.packed_elements()?.len();
        if b.props.length_property()?.num_value()? != n as f64 {
            return None;
        }
        Self::slice_packed(&b, 0, n, proto)
    }

    /// The array `list`, which a copy of so many elements is about to be made of. Its elements are borrowed from now on
    /// where that is worth it.
    pub(crate) fn lending(list: &Gc, count: usize) -> Option<lumen_vm::heap::Ref<'_, Object>> {
        use lumen_vm::table::lent;
        let b = list.try_borrow().ok()?;
        let gains = b.props.elems.packed_vec().is_some_and(|all| lent::worth(count.min(all.len()), all.len()) && !all.is_lent() && !all.known_flat());
        if !gains {
            return Some(b);
        }
        drop(b);
        if let Ok(mut b) = list.try_borrow_mut() {
            b.props.elems.packed_mut()?.lend();
        }
        list.try_borrow().ok()
    }

    /// A new plain Array of copies of the elements of `parts`, one behind the other. None is a hole.
    pub(crate) fn new_array_of(proto: Gc, parts: &[lumen_vm::table::packed_vec::Part<'_, PackedValue>]) -> Gc {
        let len = parts.iter().map(|part| part.len()).sum::<usize>();
        if len <= heap::ARRAY_BOX_MAX {
            return Self::alloc_array_storage(Some(proto), len, Some(len), |slot, slots| unsafe {
                let mut elems = props::DenseStorage::write_packed_in_box(slot, slots, std::iter::empty());
                let dest = elems.packed_mut().unwrap();
                for part in parts {
                    dest.extend_plain(part.run());
                }
                elems
            });
        }
        Self::new_array_from_packed(Some(proto), props::PackedVec::joined(parts))
    }

    /// A plain Array taking ownership of an external buffer, including any spare room.
    fn new_array_from_packed(proto: Option<Gc>, packed: props::PackedVec) -> Gc {
        debug_assert!(packed.elsewhere().is_some());
        Self::alloc_array_storage(proto, packed.len(), None, |slot, _| unsafe {
            let mut elems = props::DenseStorage::default();
            elems.install_in_box(slot, packed);
            elems
        })
    }

    /// Move the removed elements straight into their new array. A large result can take
    /// over the whole buffer, while a short run goes into the new box's own slots.
    pub(crate) fn new_spliced_array(
        proto: Gc,
        source: &mut props::PackedVec,
        start: usize,
        del: usize,
        items: impl ExactSizeIterator<Item = PackedValue>,
    ) -> Gc {
        if del > heap::ARRAY_BOX_MAX {
            let mut packed = props::PackedVec::default();
            source.splice_into(start, del, items, &mut packed);
            return Self::new_array_from_packed(Some(proto), packed);
        }
        // Only ARRAY_CELLS belong to names, even in a larger inline class.
        let mut result = Self::alloc_array_storage(Some(proto), del, Some(del), |slot, room| unsafe {
            props::DenseStorage::write_in_box(slot, room, std::iter::empty())
        });
        let obj = Gc::get_mut(&mut result).unwrap().get_mut();
        source.splice_into(start, del, items, obj.props.elems.packed_mut().unwrap());
        result
    }

    /// What `exec` of a RegExp gives: an array of the match and its groups, with `index`, `input` and `groups`.
    #[inline]
    pub(crate) fn new_exec_result(proto: Gc, values: impl ExactSizeIterator<Item = PackedValue>, more: [PackedValue; 3]) -> Gc {
        Self::new_listed::<3, 8>(proto, props::exec_result_shape, more, values)
    }

    /// An array of `values` whose shape is `shape`: with the `more` properties behind its `length`, plain ones.
    /// All of it is in one box unless there are too many values.
    #[inline]
    fn new_listed<const MORE: usize, const CELLS: usize>(
        proto: Gc,
        shape: impl FnOnce(&GcState) -> Rc<props::Shape>,
        more: [PackedValue; MORE],
        values: impl ExactSizeIterator<Item = PackedValue>,
    ) -> Gc {
        const { assert!(CELLS == 2 * (MORE + 1)) };
        let (class, room) = heap::SlotClass::listed::<CELLS>(values.len());
        // SAFETY: the class has so many cells, the sidecar behind them and room for so many elements.
        with_gc_state(|state| unsafe {
            let shape = shape(state);
            let p = state.heap.alloc(class as usize);
            let named = heap::inline_cells(p);
            let entry = |k: usize, v: PackedValue, attributes: usize| {
                named.add(k).write(v);
                named.add(CELLS - 1 - k).cast::<Attributes>().write(Attributes(attributes));
            };
            entry(0, PackedValue::pack(Value::Num(values.len() as f64)), PROP_WRITABLE);
            for (k, v) in more.into_iter().enumerate() {
                entry(k + 1, v, PROP_PLAIN);
            }
            let elems = props::DenseStorage::write_packed_in_box(heap::dense_behind(p, CELLS), room, values);
            p.write(ObjCell::new(Object {
                proto: Proto(Some(proto)),
                props: Props::array_inline_raw(shape, named, (1 + MORE, CELLS), elems),
                call: Callable::None,
                exotic: Exotic::Array,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: lumen_vm::heap::GcScratch::new(),
            }));
            Gc::from_raw(p)
        })
    }

    /// An object whose small named map copies `template` (descriptors included) into the box's
    /// inline slots — e.g. a RegExp's `lastIndex` — instead of cloning an entry buffer. The first
    /// properties get `values`.
    #[inline]
    pub(crate) fn new_inline_copy<const N: usize>(proto: Option<Gc>, template: &Props, values: [Value; N]) -> Gc {
        let cells = template.entries.len() << template.entries.is_noted() as u32;
        if cells > heap::INLINE_PROPS_MAX || !template.can_instantiate_inline() {
            let mut props = template.clone();
            for (slot, value) in values.into_iter().enumerate() {
                props.entry_at_mut(slot).expect("a property for each value").set_value(value);
            }
            return Self::new_with_parts(proto, props, Exotic::None);
        }
        let obj = Self::alloc_in(
            proto,
            template.instantiate_shell(),
            Exotic::None,
            heap::SlotClass::inline_for(cells),
        );
        obj.borrow_mut().props.fill_like(template, values);
        obj
    }

    /// An object with no own properties that is about to receive a whole map by assignment
    /// (a function object taking its template map): no inline slots, which it would never use.
    #[inline]
    pub(crate) fn new_bare(proto: Option<Gc>) -> Gc {
        Self::new_with_parts(proto, Props::new(), Exotic::None)
    }

    /// Allocate an object around an already-finalized property map. Literal fast paths can build
    /// the map from moved stack values before allocation, avoiding an empty map plus RefCell
    /// replacement on every object.
    #[inline]
    pub(crate) fn new_with_parts(proto: Option<Gc>, props: Props, exotic: Exotic) -> Gc {
        Self::alloc_in(proto, props, exotic, heap::SlotClass::Plain)
    }

    /// The function object of `func` in `env`. One of the first `kind` is an object that caches and fast
    /// paths take, one of the second a constructor.
    #[inline]
    pub(crate) fn new_function(proto: Gc, props: Props, kind: (bool, bool), func: Rc<Function>, env: Env) -> Gc {
        Self::function_box(proto, props, kind, heap::SlotClass::function_for(0), |at| unsafe {
            at.write(UserCallable::new(func, env));
        })
    }

    /// [`Object::new_function`] for one that Lumen IR wrote: it runs `code` with the values of `captured`.
    /// `direct`: calls enter that as it is.
    #[cfg(feature = "compiler")]
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new_closure(
        proto: Gc,
        props: Props,
        kind: (bool, bool),
        func: Rc<Function>,
        env: Env,
        code: &Rc<lumen_vm::bytecode::Proto<crate::bytecode::JsLang>>,
        captured: impl ExactSizeIterator<Item = Value>,
        direct: bool,
    ) -> Gc {
        use lumen_vm::bytecode::{Captures, Closure};
        let n = captured.len();
        let fits = n <= heap::CAPTURED_MAX;
        let class = heap::SlotClass::function_for(if fits { n } else { 0 });
        Self::function_box(proto, props, kind, class, |at| unsafe {
            let captured = if fits {
                let (to, mut len) = (heap::captured(at), 0);
                for v in captured.take(n) {
                    to.add(len).write(v);
                    len += 1;
                }
                Captures::beside(std::ptr::NonNull::new_unchecked(to), len)
            } else {
                captured.collect()
            };
            let body = Some(Closure::over(code.clone(), captured));
            at.write(UserCallable { body, ..UserCallable::new(func, env) });
            if let Some(body) = (*at).body.as_ref().filter(|_| direct) {
                (*at).direct.set(std::ptr::from_ref(body).cast());
            }
        })
    }

    /// The object of a function that `user` writes into its box, which only fills it.
    #[inline(always)]
    fn function_box(
        proto: Gc,
        mut props: Props,
        (plain, builds): (bool, bool),
        class: heap::SlotClass,
        user: impl FnOnce(*mut UserCallable),
    ) -> Gc {
        if !plain {
            props.mark_odd();
        }
        let proto = Some(proto);
        with_gc_state(|state| {
            props.settle(state, &proto);
            let p = state.heap.alloc(class as usize);
            // SAFETY: the box is new, and has room for what the function is of.
            unsafe {
                let of = heap::function(p);
                user(of);
                p.write(ObjCell::new(Object {
                    proto: Proto(proto),
                    props,
                    call: Callable::User(UserBox(std::ptr::NonNull::new_unchecked(of))),
                    exotic: Exotic::None,
                    extensible: true,
                    ic_plain: Cell::new(plain),
                    is_constructor: builds,
                    gc_internal: lumen_vm::heap::GcScratch::new(),
                }));
                Gc::from_raw(p)
            }
        })
    }

    /// A variable that closures share, which holds `v`.
    #[cfg(feature = "compiler")]
    #[inline]
    pub(crate) fn new_cell(v: Value) -> Gc {
        let mut props = Props::new();
        with_gc_state(|state| {
            props.settle(state, &None);
            let cell = Object {
                proto: Proto(None),
                props,
                call: Callable::Cell(PackedValue::pack(v)),
                exotic: Exotic::None,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: lumen_vm::heap::GcScratch::new(),
            };
            gc_alloc(state, cell, heap::SlotClass::Plain)
        })
    }

    #[inline(always)]
    fn alloc_in(proto: Option<Gc>, mut props: Props, exotic: Exotic, class: heap::SlotClass) -> Gc {
        if !Kinds::ORDINARY.has(exotic) {
            props.mark_odd();
        }
        with_gc_state(|state| {
            props.settle(state, &proto);
            gc_alloc(
                state,
                Object {
                    proto: Proto(proto),
                    props,
                    call: Callable::None,
                    exotic,
                    extensible: true,
                    ic_plain: Cell::new(true),
                    is_constructor: false,
                    gc_internal: lumen_vm::heap::GcScratch::new(),
                },
                class,
            )
        })
    }
}

// The GC is a refcount-based cycle collector (lumen has no tracing GC). Every heap object lives
// in its interpreter's slab (`lumen_vm::heap::Heap`), which the collector walks to enumerate
// objects; the live count is maintained via Object::new / Drop. `Interp::gc_collect` reclaims
// objects referenced only by other (also-unreachable) objects — see `lumen_vm::collect`.

/// One interpreter's heap bookkeeping: the object registry, the live count, and the scope
/// registry (every `Scope` weakly, so the collector can see env-involving cycles).
///
/// A state belongs to the thread that created it, but it is *not* thread-local in the strict
/// sense: a coroutine body runs on a pooled worker thread (see `coroutine.rs`) and must allocate
/// into, and tombstone out of, the registry of the interpreter that spawned it — otherwise an
/// object born on the worker is invisible to the driver's collector, and an object dropped on the
/// worker tombstones a slot in the wrong registry, leaving the driver's slot dangling. The
/// coroutine's strict ping-pong handoff is what makes sharing the (non-`Sync`) cells sound: at any
/// instant exactly one of the threads that can reach this state is running.
pub(crate) struct GcState {
    /// The object-shape transition trees for this heap (see [`props::ShapeTable`]): objects flow
    /// between the driver and its coroutine workers, so their shapes must resolve on either. They hold
    /// prototypes, weakly, so they go before the heap.
    pub(in crate::value) shapes: RefCell<props::ShapeTable>,
    /// See [`GcState::arrays_have`].
    array_proto: RefCell<Option<WeakGc>>,
    /// The object slab and its counters (live objects, slab size, coroutine time), the latter
    /// shared with [`HeapStats`] handles.
    pub(crate) heap: lumen_vm::heap::Heap<Object>,
    scopes: RefCell<Vec<std::rc::Weak<RefCell<crate::interpreter::Scope>>>>,
    /// Every function the parser gave a lazy body, weakly: the collector's flush pass releases
    /// the bodies that went cold (see `Function::release_cold_body`). Dead entries are pruned by
    /// that pass; a `Weak` pins only the node's allocation, never a body.
    lazy_fns: RefCell<Vec<std::rc::Weak<crate::ast::Function>>>,
    /// `lazy_fns` length past which a registration prunes dead entries first.
    lazy_fns_next: Cell<usize>,
    /// Source bytes of the lazy bodies materialised since the last flush pass.
    body_bytes_since_flush: Cell<usize>,
    pub(in crate::value) rooms: heap::Rooms,
    /// See [`scope_epoch`]. Lives here, not in its own thread-local, because coroutine workers
    /// run on their driver's heap state.
    scope_epoch: Cell<u64>,
    /// The last serial handed to a new scope (see [`register_scope`]).
    scope_serial: Cell<u64>,
}

#[cfg(test)]
#[path = "value/heap_transfer_tests.rs"]
mod heap_transfer_tests;

// See the type-level comment: exclusivity comes from the coroutine handoff, not from these cells.
unsafe impl Send for GcState {}
unsafe impl Sync for GcState {}

impl GcState {
    pub(crate) fn new() -> Arc<GcState> {
        // SAFETY: the heap is placed in its `Arc` before it allocates.
        let heap = unsafe { lumen_vm::heap::Heap::new() };
        heap.poll_at(crate::interpreter::GC_TRIGGER / 10);
        Arc::new(GcState {
            heap,
            scopes: RefCell::new(Vec::new()),
            lazy_fns: RefCell::new(Vec::new()),
            lazy_fns_next: Cell::new(LAZY_FNS_PRUNE_MIN),
            body_bytes_since_flush: Cell::new(0),
            shapes: RefCell::new(props::ShapeTable::new()),
            array_proto: RefCell::new(None),
            rooms: heap::Rooms::new(),
            scope_epoch: Cell::new(0),
            scope_serial: Cell::new(0),
        })
    }

    /// Whether `proto` is the prototype that the arrays of [`PLAIN_ARRAY_SHAPE`](props::PLAIN_ARRAY_SHAPE)
    /// have: that of the first realm on this heap.
    #[inline(always)]
    pub(crate) fn arrays_have(&self, proto: &Option<Gc>) -> bool {
        let known = self.array_proto.borrow();
        matches!((&*known, proto), (Some(known), Some(proto)) if known.as_ptr() == Gc::as_ptr(proto))
    }

    /// Requires exclusive ownership of `other`; no realm may run on either
    /// heap until all side tables and prototypes have also been installed.
    #[cfg(feature = "parallel")]
    pub(crate) fn absorb(&self, other: &GcState) {
        let mut shapes = std::collections::HashMap::new();
        other.heap.for_each_live(|pointer| unsafe {
            let object = &mut *(*pointer).as_ptr();
            object.props.remap_shape(&mut shapes, &object.proto);
        });
        other.shapes.borrow_mut().end_bases();
        self.heap.absorb(&other.heap);
        self.scopes
            .borrow_mut()
            .append(&mut other.scopes.borrow_mut());
        self.lazy_fns
            .borrow_mut()
            .append(&mut other.lazy_fns.borrow_mut());
    }
}

lumen_vm::thread_state! {
    /// The state this thread allocates into. A driver thread owns its own; a coroutine worker
    /// points at its driver's for the duration of the job (`enter_gc_state`).
    struct GcTls: GcState = GcState::new();
}

#[inline(always)]
pub(in crate::value) fn with_gc_state<R>(f: impl FnOnce(&GcState) -> R) -> R {
    GcTls::with(f)
}

/// [`with_gc_state`] where there may be none any more.
pub(in crate::value) fn try_with_gc_state<R>(f: impl FnOnce(&GcState) -> R) -> Option<R> {
    GcTls::try_with(f)
}

/// Run `f` on this thread's object heap (the collector's entry).
pub(crate) fn with_gc_heap<R>(f: impl FnOnce(&lumen_vm::heap::Heap<Object>) -> R) -> R {
    GcTls::with(|state| f(&state.heap))
}

/// A realm whose arrays have the prototype `proto` starts (see [`GcState::arrays_have`]).
pub(crate) fn start_arrays(proto: &Gc) {
    with_gc_state(|state| {
        let mut known = state.array_proto.borrow_mut();
        // The arrays with the last one are gone with it.
        if known.as_ref().is_none_or(|known| known.strong_count() == 0) {
            *known = Some(Gc::downgrade(proto));
        }
    });
}

/// Whether arrays with the prototype `proto` are [`PLAIN_ARRAY_SHAPE`]s.
#[cfg(feature = "jit")]
pub(crate) fn arrays_start_from(proto: &Gc) -> bool {
    with_gc_state(|state| state.arrays_have(&Some(proto.clone())))
}

/// Whether this thread's heap state is still reachable (false during thread-local teardown).
pub(crate) fn gc_state_alive() -> bool {
    GcTls::alive()
}

/// A handle to the state the current thread allocates into, for handing to a coroutine worker.
pub(crate) fn gc_state_handle() -> Arc<GcState> {
    GcTls::handle()
}

/// Make `state` the current thread's heap state, returning the previous one so the caller can
/// restore it. Only called at quiescent points (between coroutine jobs), when no object on this
/// thread is being allocated or dropped.
pub(crate) fn enter_gc_state(state: Arc<GcState>) -> Arc<GcState> {
    GcTls::swap(state)
}

/// Counts `elapsed` as coroutine time of the heap the calling thread runs on.
pub(crate) fn note_coroutine_time(elapsed: std::time::Duration) {
    let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    with_gc_state(|state| state.heap.counters().add_coroutine_nanos(nanos));
}

/// A cheap, thread-safe view of one realm's heap: take it on the realm's own thread with
/// [`HeapStats::current`], then read it from anywhere (it derefs to
/// [`lumen_vm::heap::HeapStats`]: live objects, slab bytes, coroutine time). Every read is a few
/// relaxed atomic loads.
///
/// What it counts: objects in the realm's slab (including those allocated by its coroutine
/// bodies, which run on the realm's heap) and the slab chunks holding them. Not counted: strings,
/// element and property buffers past a box's inline slots, bytecode and native buffers, which
/// come from the process allocator, and the heaps of worker threads and child realms.
#[derive(Clone)]
pub struct HeapStats(lumen_vm::heap::HeapStats);

impl HeapStats {
    /// The heap the calling thread allocates into.
    pub fn current() -> HeapStats {
        HeapStats(with_gc_state(|state| state.heap.stats()))
    }
}

impl std::ops::Deref for HeapStats {
    type Target = lumen_vm::heap::HeapStats;
    fn deref(&self) -> &lumen_vm::heap::HeapStats {
        &self.0
    }
}

/// Number of live heap objects right now.
pub fn live_objects() -> i64 {
    with_gc_state(|state| state.heap.live_objects())
}

/// Visit every currently-live heap object in place. `f` must not allocate, free or drop a
/// handle to heap objects (cloning and dropping a clone it made is fine only while another
/// owner exists).
pub(crate) fn gc_for_each_live(f: impl FnMut(&Gc)) {
    with_gc_state(|state| state.heap.for_each_live_gc(f))
}

/// Strong handles to every currently-live heap object. Taking a handle only increments counts,
/// so no object can disappear mid-walk.
pub fn gc_snapshot() -> Vec<Gc> {
    with_gc_state(|state| {
        state.heap.settle();
        state.heap.snapshot()
    })
}

/// Whether a collection that freed a lot may drain the allocator's thread cache now: at most
/// once a second, so a program producing cyclic garbage continuously keeps its warm cache.
pub(crate) fn gc_allocator_trim_due() -> bool {
    thread_local! {
        static LAST: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    }
    once_a_second(&LAST)
}

fn once_a_second(last: &'static std::thread::LocalKey<Cell<Option<std::time::Instant>>>) -> bool {
    let now = std::time::Instant::now();
    last.with(|l| match l.get() {
        Some(t) if now.duration_since(t) < std::time::Duration::from_secs(1) => false,
        _ => {
            l.set(Some(now));
            true
        }
    })
}

/// A disposed-realm boundary will not immediately refill its empty parcel chunks.
pub(crate) fn gc_trim_quiescent_heap() {
    with_gc_state(|state| state.heap.trim(1));
}

/// Bytes returned by [`gc_release_unused_heap`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HeapRelease {
    /// Property and element buffer capacity given back by compacting live objects.
    pub slack_bytes: usize,
    /// Slab memory handed back to the system: empty chunks and whole free pages.
    pub slab_bytes: usize,
}

/// Shrink the heap-owned property and element buffers of every live object to their lengths.
/// Objects that are currently borrowed are skipped. Call only at a quiescent point. Returns the
/// bytes given back.
pub(crate) fn gc_compact_storage() -> usize {
    let mut bytes = 0;
    gc_for_each_live(|o| {
        if let Ok(mut obj) = o.try_borrow_mut() {
            bytes += obj.props.release_slack();
        }
    });
    bytes
}

/// For a host at a quiescent point after a collection: compact live objects' buffers, then hand
/// empty slab chunks and the free pages inside sparse ones back to the system.
pub(crate) fn gc_release_unused_heap() -> HeapRelease {
    let slack_bytes = gc_compact_storage();
    let slab_bytes = with_gc_state(|state| state.heap.release_unused());
    HeapRelease { slack_bytes, slab_bytes }
}

/// Slab memory currently handed back page by page (see `Heap::released_bytes`).
#[cfg(test)]
pub(crate) fn gc_released_slab_bytes() -> usize {
    with_gc_state(|state| state.heap.released_bytes())
}

/// Return spare chunks emptied by refcounts at interpreter safe points.
/// Only the standard profile delays purging (see `Heap::trim_if_emptied`).
#[inline]
pub(crate) fn gc_trim_emptied() {
    if with_gc_state(|state| state.heap.trim_if_emptied(SPARE_CHUNKS)) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::fastalloc::release_free_pages();
    }
}

use lumen_vm::heap::SPARE_CHUNKS;

/// Make a pending purge of empty slab chunks due now.
#[cfg(all(test, feature = "compiler"))]
pub(crate) fn gc_expire_purge_delay() {
    with_gc_state(|state| state.heap.expire_purge_delay());
}

/// Slab chunks currently mapped for this thread's heap.
#[cfg(test)]
pub(crate) fn gc_heap_chunks() -> usize {
    with_gc_state(|state| state.heap.chunk_count())
}

pub(crate) fn register_scope(e: &crate::interpreter::Env) {
    let serial = with_gc_state(|state| {
        state.scopes.borrow_mut().push(Rc::downgrade(e));
        let serial = state.scope_serial.get() + 1;
        state.scope_serial.set(serial);
        serial
    });
    e.borrow_mut().serial = serial;
}

/// The name-cache epoch: bumped by every structural mutation (insert/remove/clear) of a binding
/// map some cached name resolution walked through (see `VarMap::observe`). While it holds, a
/// cached environment's chain resolves every cached name to the same binding at the same
/// address. Creating a scope never bumps it: no cached chain can contain a scope that did not
/// exist when the entry was filled, and the scope serial rules out address reuse.
#[inline]
pub(crate) fn scope_epoch() -> u64 {
    with_gc_state(|state| state.scope_epoch.get())
}

#[inline]
pub(crate) fn bump_scope_epoch() {
    with_gc_state(|state| state.scope_epoch.set(state.scope_epoch.get() + 1));
}

/// Registered scope entries (live + not-yet-purged dead weaks).
pub(crate) fn scope_registry_len() -> usize {
    with_gc_state(|state| state.scopes.borrow().len())
}

/// Purge dead weak entries, returning the live count. A dead `Weak` still pins its `RcBox`
/// allocation, so an interpreter that churns through scopes without allocating many objects
/// (which is what arms the main GC) must prune on scope volume too — see `Interp::gc_check`.
pub(crate) fn scope_registry_prune() -> usize {
    with_gc_state(|state| {
        let mut reg = state.scopes.borrow_mut();
        reg.retain(|w| w.strong_count() > 0);
        reg.len()
    })
}

/// Purge dead entries, then run `f` on the registry (in registration, i.e. serial, order): every
/// entry's scope is alive for as long as nothing releases a handle.
pub(crate) fn scope_registry_with<R>(
    f: impl FnOnce(&[std::rc::Weak<RefCell<crate::interpreter::Scope>>]) -> R,
) -> R {
    with_gc_state(|state| {
        let mut reg = state.scopes.borrow_mut();
        reg.retain(|w| w.strong_count() > 0);
        f(&reg)
    })
}

/// Run `f` on the registry as left by the last [`scope_registry_with`], with no purge: valid
/// only while no scope has been released since.
pub(crate) fn scope_registry_view<R>(
    f: impl FnOnce(&[std::rc::Weak<RefCell<crate::interpreter::Scope>>]) -> R,
) -> R {
    with_gc_state(|state| f(&state.scopes.borrow()))
}

/// The live scopes (purging dead weak entries as it goes).
pub(crate) fn scope_snapshot() -> Vec<crate::interpreter::Env> {
    with_gc_state(|state| {
        let mut reg = state.scopes.borrow_mut();
        let mut live = Vec::with_capacity(reg.len());
        reg.retain(|w| match w.upgrade() {
            Some(e) => {
                live.push(e);
                true
            }
            None => false,
        });
        live
    })
}

/// Floor for the registry size that triggers a prune on registration.
const LAZY_FNS_PRUNE_MIN: usize = 4096;

/// A dead `Weak` pins its node's allocation, and code that mints functions without allocating
/// many objects (`new Function` / `eval` in a loop) may never trigger the collection whose flush
/// pass prunes them: registration prunes too, once the registry doubled since the last prune.
pub(crate) fn register_lazy_function(f: &Rc<crate::ast::Function>) {
    with_gc_state(|state| {
        let mut reg = state.lazy_fns.borrow_mut();
        if reg.len() >= state.lazy_fns_next.get() {
            reg.retain(|w| w.strong_count() > 0);
            state
                .lazy_fns_next
                .set(reg.len().saturating_mul(2).max(LAZY_FNS_PRUNE_MIN));
        }
        reg.push(Rc::downgrade(f));
    });
}

/// Source bytes of materialised lazy bodies that make the next safe point flush cold bodies
/// without waiting for a collection: a startup burst of first calls (each module initialiser
/// parses its body) otherwise holds tens of megabytes of AST until the object count triggers one.
const BODY_FLUSH_BYTES: usize = 2 << 20;

pub(crate) fn note_body_materialised(source_bytes: usize) {
    with_gc_state(|state| {
        let n = state.body_bytes_since_flush.get().saturating_add(source_bytes);
        state.body_bytes_since_flush.set(n);
    });
}

#[cfg(all(test, feature = "compiler"))]
pub(crate) fn body_bytes_since_flush() -> usize {
    with_gc_state(|state| state.body_bytes_since_flush.get())
}

pub(crate) fn cold_body_flush_due() -> bool {
    with_gc_state(|state| state.body_bytes_since_flush.get() >= BODY_FLUSH_BYTES)
}

/// Release every registered function's body that no read touched since the previous pass, and
/// drop the entries of functions that died. A flat pass over the registry with no allocation:
/// the registry is one `Weak` per lazily-parsed function in the program (~100k for a large
/// bundle), and each entry costs a strong-count check plus one flag test. Returns the number of
/// bodies released.
pub(crate) fn flush_cold_lazy_bodies() -> usize {
    flush_lazy_bodies(false)
}

/// Release every registered function's body now, whether or not it was read since the last pass.
pub(crate) fn release_all_lazy_bodies() -> usize {
    flush_lazy_bodies(true)
}

fn flush_lazy_bodies(all: bool) -> usize {
    with_gc_state(|state| {
        state.body_bytes_since_flush.set(0);
        let mut reg = state.lazy_fns.borrow_mut();
        let mut released = 0;
        // Functions register before the one enclosing them, so walking backwards releases a
        // parent first and its dead children are then pruned in the same pass.
        for w in reg.iter().rev() {
            if let Some(f) = w.upgrade() {
                let freed = if all { f.release_body() } else { f.release_cold_body() };
                if freed {
                    released += 1;
                }
            }
        }
        reg.retain(|w| w.strong_count() > 0);
        state
            .lazy_fns_next
            .set(reg.len().saturating_mul(2).max(LAZY_FNS_PRUNE_MIN));
        released
    })
}

pub(crate) fn lazy_function_registry_len() -> usize {
    with_gc_state(|state| state.lazy_fns.borrow().len())
}

/// The element type of a TypedArray.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TaKind {
    I8,
    U8,
    U8Clamped,
    I16,
    U16,
    I32,
    U32,
    F16,
    F32,
    F64,
    I64,
    U64,
}

impl TaKind {
    /// The shared element format (`lumen_common::buffer`) this array kind stores.
    #[inline(always)]
    pub(crate) fn elem(self) -> ElemKind {
        match self {
            TaKind::I8 => ElemKind::I8,
            TaKind::U8 => ElemKind::U8,
            TaKind::U8Clamped => ElemKind::U8Clamped,
            TaKind::I16 => ElemKind::I16,
            TaKind::U16 => ElemKind::U16,
            TaKind::I32 => ElemKind::I32,
            TaKind::U32 => ElemKind::U32,
            TaKind::F16 => ElemKind::F16,
            TaKind::F32 => ElemKind::F32,
            TaKind::F64 => ElemKind::F64,
            TaKind::I64 => ElemKind::I64,
            TaKind::U64 => ElemKind::U64,
        }
    }
    #[inline(always)]
    pub(crate) fn elsize(self) -> usize {
        self.elem().size()
    }
    /// Whether elements are BigInt (BigInt64Array / BigUint64Array) rather than Number.
    #[inline(always)]
    pub(crate) fn is_bigint(self) -> bool {
        self.elem().is_64bit_int()
    }
    /// Constructor / prototype name, e.g. "Int8Array".
    pub(crate) fn name(self) -> &'static str {
        match self {
            TaKind::I8 => "Int8Array",
            TaKind::U8 => "Uint8Array",
            TaKind::U8Clamped => "Uint8ClampedArray",
            TaKind::I16 => "Int16Array",
            TaKind::U16 => "Uint16Array",
            TaKind::I32 => "Int32Array",
            TaKind::U32 => "Uint32Array",
            TaKind::F16 => "Float16Array",
            TaKind::F32 => "Float32Array",
            TaKind::F64 => "Float64Array",
            TaKind::I64 => "BigInt64Array",
            TaKind::U64 => "BigUint64Array",
        }
    }
    /// Read one little-endian element from `b` as a Number.
    #[inline(always)]
    pub(crate) fn read(self, b: &[u8]) -> f64 {
        buffer::load_f64(self.elem(), b, ByteOrder::Little)
    }
    /// Read one little-endian element from `b` as an exact integer.
    #[inline]
    pub(crate) fn read_int(self, b: &[u8]) -> i128 {
        buffer::load_int(self.elem(), b, ByteOrder::Little)
    }
    /// Store a Number into `out` (JS integer-conversion rules), little-endian.
    #[inline(always)]
    pub(crate) fn write(self, n: f64, out: &mut [u8]) {
        buffer::store_f64(self.elem(), n, out, ByteOrder::Little)
    }
    /// Store an integer (wrapping modulo 2^bits) into `out`, little-endian.
    #[inline]
    pub(crate) fn write_int(self, n: i128, out: &mut [u8]) {
        buffer::store_int_wrapping(self.elem(), n, out, ByteOrder::Little)
    }
}

/// A TypedArray view's internal state (the engine's `[[ViewedArrayBuffer]]`/`[[ByteOffset]]`/
/// `[[ArrayLength]]`/`[[TypedArrayName]]`). Stored in an `Interp` side table keyed by object ptr.
#[derive(Clone, Copy)]
pub struct TaInfo {
    /// Pointer of the backing ArrayBuffer object (key into `Interp::array_buffers`).
    pub buffer: usize,
    pub offset: usize,
    pub len: usize,
    pub kind: TaKind,
    /// Length-tracking view (created on a resizable buffer with no explicit length): its length is
    /// recomputed from the buffer's current size rather than fixed at `len`.
    pub track: bool,
}

impl Default for TaInfo {
    fn default() -> TaInfo {
        TaInfo { buffer: 0, offset: 0, len: 0, kind: TaKind::U8, track: false }
    }
}

/// How a property key relates to a TypedArray's integer-indexed exotic behavior.
pub enum TaIndex {
    /// A valid in-range element index.
    Element(usize),
    /// A canonical numeric key that isn't a valid index (inert: get→undefined, set/define→no-op,
    /// has→false, delete→true; never stored, never reaches the prototype).
    Exotic,
    /// An ordinary string/symbol key (handled by the normal property machinery).
    Ordinary,
}

/// A property descriptor: the value of a data property, and the attributes. A map keeps the two apart
/// (see [`lumen_vm::table::EntryVec`]).
#[derive(Clone)]
pub struct Property {
    packed: PackedValue,
    meta: Attributes,
}

/// What a property is besides its value. The low bits hold the four descriptor flags; the aligned
/// upper bits point to an accessor pair only for accessor properties.
pub struct Attributes(usize);

impl lumen_vm::table::entry_vec::Entry for Property {
    type Word = PackedValue;
    type Note = Attributes;
    #[inline(always)]
    fn usual() -> Attributes {
        Attributes(PROP_PLAIN)
    }
    #[inline(always)]
    fn is_usual(note: &Attributes) -> bool {
        note.0 == PROP_PLAIN
    }
    #[inline(always)]
    fn holds(note: &Attributes) -> bool {
        note.0 & !PROP_FLAG_MASK != 0
    }
    #[inline(always)]
    fn parts(self) -> (PackedValue, Attributes) {
        (self.packed, self.meta)
    }
    #[inline(always)]
    fn of(packed: PackedValue, meta: Attributes) -> Property {
        Property { packed, meta }
    }
}

/// The boxed getter/setter pair of an accessor property, shared copy-on-write by the clones of
/// one property: a closure that copies its realm's legacy descriptor bumps `owners` instead of
/// allocating a new accessor box. Each owner holds its own strong reference to `get` / `set` (the box's values
/// stand for `owners` references), so the cycle collector, which counts one edge per property
/// (`gc_edges`), sees exactly the references that exist.
#[repr(align(16))]
pub(crate) struct Accessors {
    pub get: Option<Value>,
    pub set: Option<Value>,
    owners: std::cell::Cell<usize>,
}

impl Accessors {
    /// A fresh single-owner box (its address, flag bits clear).
    fn boxed(get: Option<Value>, set: Option<Value>) -> usize {
        let ptr = Box::into_raw(Box::new(Accessors {
            get,
            set,
            owners: std::cell::Cell::new(1),
        })) as usize;
        debug_assert_eq!(ptr & PROP_FLAG_MASK, 0);
        ptr
    }
}

pub(crate) const PROP_ACCESSOR: usize = 1;
pub(crate) const PROP_WRITABLE: usize = 2;
pub(crate) const PROP_ENUMERABLE: usize = 4;
pub(crate) const PROP_CONFIGURABLE: usize = 8;
pub(crate) const PROP_FLAG_MASK: usize = 15;
/// A writable, enumerable, configurable data property (what every packed element is).
pub(crate) const PROP_PLAIN: usize = PROP_WRITABLE | PROP_ENUMERABLE | PROP_CONFIGURABLE;

impl Attributes {
    #[inline]
    fn accessors(&self) -> Option<&Accessors> {
        let ptr = self.0 & !PROP_FLAG_MASK;
        (ptr != 0).then(|| unsafe { &*(ptr as *const Accessors) })
    }
}

impl Clone for Attributes {
    #[inline]
    fn clone(&self) -> Self {
        let ptr = self.0 & !PROP_FLAG_MASK;
        if ptr != 0 {
            // Share the box: one more owner, and this owner's references (see `Accessors`).
            let acc = unsafe { &*(ptr as *const Accessors) };
            acc.owners.set(acc.owners.get() + 1);
            std::mem::forget(acc.get.clone());
            std::mem::forget(acc.set.clone());
        }
        Attributes(self.0)
    }
}

impl Drop for Attributes {
    #[inline(always)]
    fn drop(&mut self) {
        let ptr = self.0 & !PROP_FLAG_MASK;
        if ptr != 0 {
            // A closure's shared template accessors: leave the box inline (see `Accessors`).
            let acc = unsafe { &*(ptr as *const Accessors) };
            let n = acc.owners.get();
            if n > 1 {
                acc.owners.set(n - 1);
                unsafe {
                    drop(std::ptr::read(&acc.get));
                    drop(std::ptr::read(&acc.set));
                }
            } else {
                unsafe { drop_accessors(ptr) };
            }
        }
    }
}

#[cold]
#[inline(never)]
unsafe fn drop_accessors(ptr: usize) {
    let acc = ptr as *mut Accessors;
    let n = (*acc).owners.get();
    if n > 1 {
        // Leave the shared box: drop this owner's references (the others keep theirs).
        (*acc).owners.set(n - 1);
        drop(std::ptr::read(&(*acc).get));
        drop(std::ptr::read(&(*acc).set));
    } else {
        drop(Box::from_raw(acc));
    }
}

impl Property {
    #[inline]
    pub(crate) fn data(
        value: Value,
        writable: bool,
        enumerable: bool,
        configurable: bool,
    ) -> Property {
        let meta = ((writable as usize) * PROP_WRITABLE) | ((enumerable as usize) * PROP_ENUMERABLE) | ((configurable as usize) * PROP_CONFIGURABLE);
        Property {
            packed: PackedValue::pack(value),
            meta: Attributes(meta),
        }
    }
    /// An accessor property (`accessor: true`, value `Undefined`, not writable).
    pub(crate) fn accessor_prop(
        get: Option<Value>,
        set: Option<Value>,
        enumerable: bool,
        configurable: bool,
    ) -> Property {
        let flags = PROP_ACCESSOR | ((enumerable as usize) * PROP_ENUMERABLE) | ((configurable as usize) * PROP_CONFIGURABLE);
        let ptr = Accessors::boxed(get, set);
        Property {
            packed: PackedValue::pack(Value::Undefined),
            meta: Attributes(ptr | flags),
        }
    }
    #[inline]
    fn accessors(&self) -> Option<&Accessors> {
        self.meta.accessors()
    }
    #[inline]
    fn accessors_mut(&mut self) -> Option<&mut Accessors> {
        let ptr = self.meta.0 & !PROP_FLAG_MASK;
        if ptr == 0 {
            return None;
        }
        let acc = unsafe { &*(ptr as *const Accessors) };
        if acc.owners.get() > 1 {
            // Copy on write: detach this property from the shared box.
            let own = Accessors::boxed(acc.get.clone(), acc.set.clone());
            unsafe { drop_accessors(ptr) };
            self.meta.0 = own | (self.meta.0 & PROP_FLAG_MASK);
        }
        let ptr = self.meta.0 & !PROP_FLAG_MASK;
        Some(unsafe { &mut *(ptr as *mut Accessors) })
    }
    #[inline]
    pub(crate) fn accessor(&self) -> bool {
        self.meta.0 & PROP_ACCESSOR != 0
    }
    #[inline]
    pub(crate) fn writable(&self) -> bool {
        self.meta.0 & PROP_WRITABLE != 0
    }
    #[inline]
    pub(crate) fn enumerable(&self) -> bool {
        self.meta.0 & PROP_ENUMERABLE != 0
    }
    #[inline]
    pub(crate) fn configurable(&self) -> bool {
        self.meta.0 & PROP_CONFIGURABLE != 0
    }
    fn set_flag(&mut self, flag: usize, value: bool) {
        if value {
            self.meta.0 |= flag;
        } else {
            self.meta.0 &= !flag;
        }
    }
    pub(crate) fn set_accessor(&mut self, value: bool) {
        if !value {
            self.clear_accessors();
        }
        self.set_flag(PROP_ACCESSOR, value);
    }
    pub(crate) fn set_writable(&mut self, value: bool) {
        self.set_flag(PROP_WRITABLE, value);
    }
    pub(crate) fn set_enumerable(&mut self, value: bool) {
        self.set_flag(PROP_ENUMERABLE, value);
    }
    pub(crate) fn set_configurable(&mut self, value: bool) {
        self.set_flag(PROP_CONFIGURABLE, value);
    }
    pub(crate) fn into_value(self) -> Value {
        self.packed.into_value()
    }
    #[inline]
    pub(crate) fn value(&self) -> Value {
        self.packed.unpack()
    }
    /// The number held by a data property, if any (no clone).
    #[inline]
    pub(crate) fn num_value(&self) -> Option<f64> {
        if self.accessor() {
            None
        } else {
            self.packed.as_num()
        }
    }
    /// Whether this data property holds exactly the object `g` (no clone).
    #[inline]
    pub(crate) fn holds_obj(&self, g: &Gc) -> bool {
        !self.accessor() && self.packed.is_obj(g)
    }
    /// Whether this data property holds the object at `p` (no clone).
    #[inline]
    pub(crate) fn holds_obj_ptr(&self, p: *const ObjCell) -> bool {
        !self.accessor() && self.packed.obj_ptr() == Some(p)
    }
    /// The packed element word of a plain data property (holes included), or the property
    /// back when it needs its descriptor bits.
    #[inline]
    pub(crate) fn into_elem(self) -> Result<PackedValue, Property> {
        if self.meta.0 != PROP_PLAIN {
            return Err(self);
        }
        Ok(self.packed)
    }

    /// The plain data property for packed element word `w`.
    #[inline]
    pub(crate) fn from_elem(w: PackedValue) -> Property {
        Property {
            packed: w,
            meta: Attributes(PROP_PLAIN),
        }
    }
    #[inline]
    pub(crate) fn set_value(&mut self, value: Value) {
        self.packed = PackedValue::pack(value);
    }
    #[inline]
    pub(crate) fn replace_value(&mut self, value: Value) -> Value {
        let old = std::mem::replace(&mut self.packed, PackedValue::pack(value));
        old.into_value()
    }
    #[inline]
    pub(crate) fn take_value(&mut self) -> Value {
        self.replace_value(Value::Undefined)
    }
    #[inline]
    pub(crate) fn getter(&self) -> Option<&Value> {
        self.accessors().and_then(|a| a.get.as_ref())
    }
    #[inline]
    pub(crate) fn setter(&self) -> Option<&Value> {
        self.accessors().and_then(|a| a.set.as_ref())
    }
    pub(crate) fn set_getter(&mut self, g: Option<Value>) {
        if let Some(a) = self.accessors_mut() {
            a.get = g;
        } else if let Some(g) = g {
            let flags = self.meta.0 & PROP_FLAG_MASK;
            self.meta.0 = Accessors::boxed(Some(g), None) | flags;
        }
    }
    pub(crate) fn set_setter(&mut self, s: Option<Value>) {
        if let Some(a) = self.accessors_mut() {
            a.set = s;
        } else if let Some(s) = s {
            let flags = self.meta.0 & PROP_FLAG_MASK;
            self.meta.0 = Accessors::boxed(None, Some(s)) | flags;
        }
    }
    /// Drop the accessor pair (used when a define converts an accessor back to a data property).
    pub(crate) fn clear_accessors(&mut self) {
        let ptr = self.meta.0 & !PROP_FLAG_MASK;
        if ptr != 0 {
            unsafe { drop_accessors(ptr) };
            self.meta.0 &= PROP_FLAG_MASK;
        }
    }
    /// A default plain data property: writable, enumerable, configurable.
    #[inline]
    pub(crate) fn plain(value: Value) -> Property {
        Property::data(value, true, true, true)
    }
    /// A non-enumerable method/builtin property: writable + configurable, not enumerable.
    pub(crate) fn builtin(value: Value) -> Property {
        Property::data(value, true, false, true)
    }
}

/// Give the variable that `cell` is for the value `v`; `false` when it is no such cell.
#[inline]
pub(crate) fn set_cell(cell: &Gc, v: Value) -> bool {
    let mut b = cell.borrow_mut();
    let Callable::Cell(slot) = &mut b.call else { return false };
    let old = std::mem::replace(slot, PackedValue::pack(v));
    if !matches!(old.bits(), PACK_UNDEFINED | PACK_NULL | PACK_EMPTY) {
        // It had a value: see `facts::variable`.
        b.ic_plain.set(false);
    }
    b.wrote(0);
    drop(old);
    true
}

#[cfg(feature = "jit")]
pub(crate) mod facts;
pub(crate) mod gc_edges;
mod heap;
pub(crate) mod memwalk;
pub(crate) use heap::CLASS_NAMES as SLOT_CLASS_NAMES;
mod props;
pub(crate) use props::{FnMaps, Names};
pub use props::Props;
pub(crate) use props::{bump_proto_epoch, fn_key, proto_epoch, shape_table_census};

/// Shared shapes alive in the shape table (for the memory report).
pub(crate) fn shape_count() -> usize {
    shape_table_census().shapes
}
#[cfg(feature = "jit")]
pub(crate) use props::{MIRROR_HOLE, is_early, jit_bare_shape, jit_props_layout, jit_shape_on, jit_shared_shape, proto_epoch_addr, shape_names, told_proto};
#[cfg(feature = "jit")]
pub(crate) use heap::{cells_for, INLINE_PROPS_MAX};
#[cfg(feature = "jit")]
pub(crate) use props::{Seen, SHAPE_NEAR, SHAPE_ODD, PLAIN_ARRAY_SHAPE, SHAPE_PLACE, expect_writes, slot_in_box};
pub(crate) use props::{index_text, intern_key, key_value, view_answers, VIEW_SHAPE};

/// A canonical array-index property key (`"0"`, `"42"` — decimal, no leading zeros, fits u32).
#[inline(always)]
pub(crate) fn canonical_index(k: &str) -> Option<u32> {
    let bytes = k.as_bytes();
    let &first = bytes.first()?;
    // Named properties dominate. Reject them after one byte instead of setting up the full
    // iterator/parser path; this function sits in every generic property lookup.
    if !first.is_ascii_digit() {
        return None;
    }
    if first == b'0' {
        return (bytes.len() == 1).then_some(0);
    }
    if bytes.len() > 10 {
        return None;
    }
    let mut n = 0u64;
    for b in bytes {
        let digit = b.wrapping_sub(b'0');
        if digit > 9 {
            return None;
        }
        n = n * 10 + u64::from(digit);
    }
    (n < u64::from(u32::MAX)).then_some(n as u32)
}

/// Convenience: define a plain own data property by key/value.
pub fn set_data(obj: &Gc, key: &str, value: Value) {
    obj.borrow_mut().props.insert(key, Property::plain(value));
}

/// Convenience: define a non-enumerable builtin property by key/value.
pub fn set_builtin(obj: &Gc, key: &str, value: Value) {
    obj.borrow_mut().props.insert(key, Property::builtin(value));
}
