//! Runtime values and the object model. Objects are `Gc` (`ObjCell`) ([`Gc`]); there is no
//! real garbage collector yet (reference counting, so cycles leak — acceptable for the test262
//! loop). Properties are stored in insertion order in a small map.

use crate::ast::Function;
use crate::interpreter::{Env, Interp};
use lumen_common::buffer::{self, ByteOrder, ElemKind};
use std::cell::{Cell, RefCell, UnsafeCell};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicI64, AtomicU64, AtomicUsize};
use std::sync::Arc;

/// A handle to a heap object. Opaque on purpose: every engine site goes through this API rather
/// than `Rc`/`RefCell` directly, so the storage underneath can move to a traced heap without
/// touching call sites (see `docs/gc.md`).
///
/// The box is lumen's own, laid out like std's `RcBox` — `{strong, weak, value}`. Semantics match
/// `Rc`: the strong owners collectively
/// hold one implicit weak count, the value drops when `strong` reaches zero and the allocation is
/// freed when `weak` does.
#[repr(transparent)]
pub struct Gc(std::ptr::NonNull<GcBox>);

/// The object box: an 8-byte header — `u32` strong count, `u16` weak count (with
/// [`FN_PAIR_FLAG`]) and `u16` borrow state — followed by the [`Object`]. It doubles as the
/// object's cell: [`ObjCell::borrow`] / [`ObjCell::borrow_mut`] work like `RefCell`'s, with the
/// borrow flag living in the header instead of a word of its own.
#[repr(C)]
pub struct ObjCell {
    pub(in crate::value) strong: Cell<u32>,
    pub(in crate::value) weak: Cell<u16>,
    borrow: Cell<u16>,
    value: UnsafeCell<Object>,
}
use ObjCell as GcBox;

/// A strong count at this value never changes again: an object with 2^32 references is
/// immortal rather than wrapping into a premature free.
pub(crate) const STRONG_STICKY: u32 = u32::MAX;
/// Weak count bits of [`ObjCell::weak`]; a count at the mask never changes again (the box is
/// never freed rather than freed under a live weak handle).
pub(crate) const WEAK_MASK: u16 = 0x7fff;
/// The borrow state of a mutably borrowed cell; shared borrows count up from 1.
pub(crate) const BORROW_MUT: u16 = 0x8000;
const BORROW_MAX: u16 = BORROW_MUT - 1;

/// Byte offset from the stored handle word to the object.
pub(crate) const GC_VALUE_OFFSET: usize = std::mem::offset_of!(GcBox, value);
/// Byte offset from the stored handle word to the strong count (a `u32`; the JIT's inline
/// retain / release: a handle whose count stays above zero needs nothing else).
pub(crate) const GC_STRONG_OFFSET: usize = std::mem::offset_of!(GcBox, strong);
/// The weak count's offset (a `u16` carrying [`FN_PAIR_FLAG`]; the JIT's inline release
/// checks it).
pub(crate) const GC_WEAK_OFFSET: usize = std::mem::offset_of!(GcBox, weak);
/// The borrow state's offset (a `u16`: 0 free, [`BORROW_MUT`] mutably borrowed, else the
/// number of shared borrows).
pub(crate) const GC_BORROW_OFFSET: usize = std::mem::offset_of!(GcBox, borrow);
const _: () = assert!(std::mem::size_of::<GcBox>() == 8 + std::mem::size_of::<Object>());

/// Returned by [`ObjCell::try_borrow`] when the object is mutably borrowed.
#[derive(Debug)]
pub struct BorrowError;
/// Returned by [`ObjCell::try_borrow_mut`] when the object is borrowed.
#[derive(Debug)]
pub struct BorrowMutError;

/// A shared borrow of an object, released on drop.
pub struct Ref<'a>(&'a ObjCell);
/// A mutable borrow of an object, released on drop.
pub struct RefMut<'a>(&'a ObjCell);

impl ObjCell {
    #[inline(always)]
    fn new(o: Object) -> ObjCell {
        ObjCell {
            strong: Cell::new(1),
            weak: Cell::new(1),
            borrow: Cell::new(0),
            value: UnsafeCell::new(o),
        }
    }
    #[inline]
    pub fn try_borrow(&self) -> Result<Ref<'_>, BorrowError> {
        let b = self.borrow.get();
        if b >= BORROW_MAX {
            return Err(BorrowError);
        }
        self.borrow.set(b + 1);
        Ok(Ref(self))
    }
    #[inline]
    #[track_caller]
    pub fn borrow(&self) -> Ref<'_> {
        match self.try_borrow() {
            Ok(r) => r,
            Err(_) => borrow_panic(),
        }
    }
    #[inline]
    pub fn try_borrow_mut(&self) -> Result<RefMut<'_>, BorrowMutError> {
        if self.borrow.get() != 0 {
            return Err(BorrowMutError);
        }
        self.borrow.set(BORROW_MUT);
        Ok(RefMut(self))
    }
    #[inline]
    #[track_caller]
    pub fn borrow_mut(&self) -> RefMut<'_> {
        match self.try_borrow_mut() {
            Ok(r) => r,
            Err(_) => borrow_mut_panic(),
        }
    }
    /// # Safety
    /// The returned reference must not outlive a mutable borrow of the object.
    #[inline]
    pub unsafe fn try_borrow_unguarded(&self) -> Result<&Object, BorrowError> {
        if self.borrow.get() >= BORROW_MUT {
            return Err(BorrowError);
        }
        Ok(&*self.value.get())
    }
    /// The object, unchecked (the caller upholds the borrow rules).
    #[inline]
    pub fn as_ptr(&self) -> *mut Object {
        self.value.get()
    }

    #[inline]
    fn gc_scratch(&self) -> &Cell<u32> {
        // SAFETY: only the scratch cell is referenced, never the rest of the object, so this
        // is valid whatever borrow state the object is in.
        unsafe { &*std::ptr::addr_of!((*self.value.get()).gc_internal) }
    }
    #[inline]
    pub(crate) fn gc_marked(&self) -> bool {
        self.gc_scratch().get() & GC_MARK != 0
    }
    #[inline]
    pub(crate) fn gc_set_mark(&self) {
        let c = self.gc_scratch();
        c.set(c.get() | GC_MARK);
    }
    #[inline]
    pub(crate) fn gc_refs(&self) -> u32 {
        self.gc_scratch().get() & !GC_MARK
    }
    #[inline]
    pub(crate) fn gc_add_ref(&self) {
        let c = self.gc_scratch();
        c.set(c.get() + 1);
    }
    #[inline]
    pub(crate) fn gc_reset(&self) {
        self.gc_scratch().set(0);
    }
}

#[cold]
#[inline(never)]
#[track_caller]
fn borrow_panic() -> ! {
    panic!("object already mutably borrowed")
}
#[cold]
#[inline(never)]
#[track_caller]
fn borrow_mut_panic() -> ! {
    panic!("object already borrowed")
}

impl std::ops::Deref for Ref<'_> {
    type Target = Object;
    #[inline(always)]
    fn deref(&self) -> &Object {
        unsafe { &*self.0.value.get() }
    }
}
impl Drop for Ref<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.borrow.set(self.0.borrow.get() - 1);
    }
}
impl std::ops::Deref for RefMut<'_> {
    type Target = Object;
    #[inline(always)]
    fn deref(&self) -> &Object {
        unsafe { &*self.0.value.get() }
    }
}
impl std::ops::DerefMut for RefMut<'_> {
    #[inline(always)]
    fn deref_mut(&mut self) -> &mut Object {
        unsafe { &mut *self.0.value.get() }
    }
}
impl Drop for RefMut<'_> {
    #[inline(always)]
    fn drop(&mut self) {
        self.0.borrow.set(0);
    }
}

/// A non-owning [`Gc`]: upgrades while the object is alive. `WeakGc::new()` holds a dangling
/// sentinel (never dereferenced), as `std::rc::Weak::new` does.
#[repr(transparent)]
pub struct WeakGc(std::ptr::NonNull<GcBox>);

const WEAK_DANGLING: usize = usize::MAX;

impl Gc {
    /// Place a new object in `state`'s slab. An inline class's box is followed by its property
    /// slots, which the object's map adopts as its entry storage when its entries fit.
    #[inline(always)]
    fn alloc(state: &GcState, obj: Object, class: heap::SlotClass) -> Gc {
        let p = state.heap.alloc(&state.counters, class);
        unsafe {
            p.write(ObjCell::new(obj));
            if class != heap::SlotClass::Plain {
                (*(*p).value.get())
                    .props
                    .entries
                    .move_to_inline(heap::inline_props(p), class.inline_cap());
            }
            Gc(std::ptr::NonNull::new_unchecked(p))
        }
    }
    #[inline]
    fn inner(&self) -> &GcBox {
        unsafe { self.0.as_ref() }
    }
    #[inline]
    pub fn ptr_eq(a: &Gc, b: &Gc) -> bool {
        a.0 == b.0
    }
    /// The address of the object cell — stable for the object's lifetime, usable as an identity.
    #[inline]
    pub fn as_ptr(this: &Gc) -> *const ObjCell {
        this.0.as_ptr()
    }
    /// The handle word (the box address a `Value` payload holds; the JIT's layout offsets are
    /// relative to it).
    #[inline]
    pub(crate) fn word(this: &Gc) -> usize {
        this.0.as_ptr() as usize
    }
    #[inline]
    pub fn downgrade(this: &Gc) -> WeakGc {
        weak_bump(this.inner());
        WeakGc(this.0)
    }
    #[inline]
    pub fn strong_count(this: &Gc) -> usize {
        this.inner().strong.get() as usize
    }
    /// Consume the handle into a raw cell pointer (see [`Gc::from_raw`]).
    #[inline]
    pub fn into_raw(this: Gc) -> *const ObjCell {
        let p = Gc::as_ptr(&this);
        std::mem::forget(this);
        p
    }
    /// # Safety
    /// `ptr` must come from [`Gc::into_raw`] (or [`Gc::as_ptr`] with a matching strong count).
    #[inline]
    pub unsafe fn from_raw(ptr: *const ObjCell) -> Gc {
        Gc(std::ptr::NonNull::new_unchecked(ptr as *mut ObjCell))
    }
    /// # Safety
    /// `ptr` must point at a live object cell obtained from [`Gc::as_ptr`] / [`Gc::into_raw`].
    #[inline]
    pub unsafe fn increment_strong_count(ptr: *const ObjCell) {
        strong_bump(&*ptr);
    }
    /// # Safety
    /// As [`Gc::increment_strong_count`], and the count being released must be owned.
    #[inline]
    pub unsafe fn decrement_strong_count(ptr: *const ObjCell) {
        drop(Gc::from_raw(ptr));
    }
    #[inline]
    pub fn get_mut(this: &mut Gc) -> Option<&mut ObjCell> {
        let b = this.inner();
        if b.strong.get() == 1 && b.weak.get() == 1 {
            Some(unsafe { &mut *this.0.as_ptr() })
        } else {
            None
        }
    }
}

impl Clone for Gc {
    #[inline]
    fn clone(&self) -> Gc {
        strong_bump(self.inner());
        Gc(self.0)
    }
}

impl Drop for Gc {
    #[inline]
    fn drop(&mut self) {
        let b = self.inner();
        let s = b.strong.get();
        if s == STRONG_STICKY {
            return;
        }
        let s = s - 1;
        b.strong.set(s);
        if s == 0 {
            unsafe { gc_drop_slow(self.0) };
        } else if s == 1 && b.weak.get() & FN_PAIR_FLAG != 0 {
            unsafe { fn_pair_release(self.0) };
        }
    }
}

/// Nesting of [`gc_drop_slow`] beyond which a dying object's teardown is queued rather than run
/// in place, so freeing a deeply nested structure (`a = [a]` a million times) takes bounded
/// native stack.
const DROP_NEST: u32 = 64;

thread_local! {
    static DROP_DEPTH: Cell<u32> = const { Cell::new(0) };
    static DROP_PENDING: RefCell<Vec<std::ptr::NonNull<GcBox>>> = const { RefCell::new(Vec::new()) };
}

#[cold]
#[inline(never)]
unsafe fn gc_drop_slow(p: std::ptr::NonNull<GcBox>) {
    // During thread teardown the queue may be gone: fall back to dropping in place.
    let Ok(depth) = DROP_DEPTH.try_with(Cell::get) else {
        return gc_drop_box(p);
    };
    if depth >= DROP_NEST && DROP_PENDING.try_with(|q| q.borrow_mut().push(p)).is_ok() {
        return;
    }
    DROP_DEPTH.set(depth + 1);
    gc_drop_box(p);
    if depth == 0 {
        while let Some(q) = DROP_PENDING
            .try_with(|q| q.borrow_mut().pop())
            .ok()
            .flatten()
        {
            gc_drop_box(q);
        }
    }
    DROP_DEPTH.set(depth);
}

unsafe fn gc_drop_box(p: std::ptr::NonNull<GcBox>) {
    // The live count sits behind the chunk header, so a drop needs no thread-local lookup.
    heap::note_dead(p.as_ptr());
    let obj = (*p.as_ptr()).value.get();
    if !Object::drop_in_box(obj) {
        std::ptr::drop_in_place(obj);
    }
    // Release the strong owners' implicit weak reference. The pair flag lives in the weak
    // word; clearing it here lets the count reach zero (the slot's free mark).
    let b = &*p.as_ptr();
    let w = b.weak.get() & WEAK_MASK;
    if w == WEAK_MASK {
        b.weak.set(WEAK_MASK);
    } else if w == 1 {
        heap::free(p.as_ptr());
    } else {
        b.weak.set(w - 1);
    }
}

#[inline(always)]
fn strong_bump(b: &ObjCell) {
    let s = b.strong.get();
    b.strong.set(s + (s != STRONG_STICKY) as u32);
}

#[inline(always)]
fn weak_bump(b: &ObjCell) {
    let w = b.weak.get();
    if w & WEAK_MASK != WEAK_MASK {
        b.weak.set(w + 1);
    }
}

/// Top bit of [`ObjCell::weak`]: the box is one half of a function / fresh-`.prototype` pair
/// (see [`Gc::mark_fn_proto_pair`]). A live box's weak word is never zero either way (so the
/// slab's free-slot test is unaffected), and [`gc_drop_box`] clears it before the implicit
/// weak is released.
pub(crate) const FN_PAIR_FLAG: u16 = 1 << 15;

impl Gc {
    /// Flag a function object `f` and its freshly made `.prototype` `p` (whose `constructor`
    /// is `f`) as a pair the reference count can free without the cycle collector: when either
    /// drops to its last strong reference, [`fn_pair_release`] checks whether that reference is
    /// the other's back-pointer — `f.prototype` holds `p`'s only reference and
    /// `p.constructor` holds `f`'s — and if so cuts `f.prototype`, which frees both. Anything
    /// else (a reassigned `prototype` or `constructor`, a live instance, a borrowed cell)
    /// leaves the pair to the collector exactly as before.
    pub(crate) fn mark_fn_proto_pair(f: &Gc, p: &Gc) {
        for g in [f, p] {
            let b = g.inner();
            b.weak.set(b.weak.get() | FN_PAIR_FLAG);
        }
    }
}

/// The boxed object a data property's value refers to, without touching its count.
fn prop_obj_box(p: Option<PropRef<'_>>) -> Option<*mut GcBox> {
    let p = p?;
    if p.accessor() || p.packed.tag() != PACK_OBJ {
        return None;
    }
    Some((p.packed.0 & PACK_PAYLOAD) as *mut GcBox)
}

/// See [`Gc::mark_fn_proto_pair`]. `p` (flagged) just dropped to one strong reference. Only
/// raw pointers are taken while checking, so no count moves until the cut.
#[cold]
#[inline(never)]
unsafe fn fn_pair_release(p: std::ptr::NonNull<GcBox>) {
    let p = p.as_ptr();
    let unflag = |b: *mut GcBox| (*b).weak.set((*b).weak.get() & !FN_PAIR_FLAG);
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
    if q == p || (*q).weak.get() & FN_PAIR_FLAG == 0 {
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
    if (*p).strong.get() != 1 || (*q).strong.get() != 1 {
        return;
    }
    let f = if is_fn { p } else { q };
    let cut = match (*f).try_borrow_mut() {
        Ok(mut fb) => fb.props.get_mut("prototype").map(|pr| pr.take_value()),
        Err(_) => None,
    };
    // Dropping the prototype frees it, and its `constructor` then frees the function.
    drop(cut);
}

impl std::ops::Deref for Gc {
    type Target = ObjCell;
    #[inline]
    fn deref(&self) -> &ObjCell {
        self.inner()
    }
}

impl WeakGc {
    #[inline]
    pub fn new() -> WeakGc {
        WeakGc(unsafe { std::ptr::NonNull::new_unchecked(WEAK_DANGLING as *mut GcBox) })
    }
    #[inline]
    fn inner(&self) -> Option<&GcBox> {
        if self.0.as_ptr() as usize == WEAK_DANGLING {
            None
        } else {
            Some(unsafe { self.0.as_ref() })
        }
    }
    #[inline]
    pub fn upgrade(&self) -> Option<Gc> {
        let b = self.inner()?;
        if b.strong.get() == 0 {
            return None;
        }
        strong_bump(b);
        Some(Gc(self.0))
    }
    #[inline]
    pub fn as_ptr(&self) -> *const ObjCell {
        self.0.as_ptr()
    }
    #[inline]
    pub fn ptr_eq(&self, other: &WeakGc) -> bool {
        self.0 == other.0
    }
    #[inline]
    pub fn strong_count(&self) -> usize {
        self.inner().map_or(0, |b| b.strong.get() as usize)
    }
}

impl Clone for WeakGc {
    #[inline]
    fn clone(&self) -> WeakGc {
        if let Some(b) = self.inner() {
            weak_bump(b);
        }
        WeakGc(self.0)
    }
}

impl Drop for WeakGc {
    #[inline]
    fn drop(&mut self) {
        let Some(b) = self.inner() else { return };
        let w = b.weak.get();
        if w & WEAK_MASK == WEAK_MASK {
            return;
        }
        b.weak.set(w - 1);
        if w == 1 {
            unsafe { heap::free(self.0.as_ptr()) };
        }
    }
}

impl Default for WeakGc {
    fn default() -> WeakGc {
        WeakGc::new()
    }
}

/// A native (Rust-implemented) function. It can only throw (via `Err`), never break/return/continue,
/// so a plain `Result<Value, Value>` (Err = the thrown value) is the whole contract.
pub type NativeFn = fn(&mut Interp, Value, &[Value]) -> Result<Value, Value>;

/// A native function that carries captured state, unlike the bare-`fn` [`NativeFn`]. The embedder
/// uses this to wrap host callbacks that need associated data a function pointer can't hold — e.g.
/// an N-API C callback together with its `void*` and module handle.
pub type NativeClosure = dyn Fn(&mut Interp, Value, &[Value]) -> Result<Value, Value>;

/// A `Value` from its two words: the tag byte (plus a `Bool`'s value in byte 1) and the
/// payload (a handle's pointer zero-extended, or a `Num`'s bits).
///
/// # Safety
/// `tag`/`payload` must spell a valid `Value` whose payload handle (if any) the caller owns.
#[inline(always)]
pub(crate) unsafe fn value_from_words(tag: u64, payload: u64) -> Value {
    const { assert!(cfg!(target_endian = "little") && std::mem::size_of::<Value>() == 16) };
    // 32-bit hosts keep a `Bool` at byte 8 with every other payload (see `Value`).
    #[cfg(target_pointer_width = "32")]
    let (tag, payload) = if tag & 0xff == 3 { (3, (tag >> 8) & 1) } else { (tag, payload) };
    // One vector register: wherever the value is then stored (a returned `Value`, a push), it
    // is one 16-byte store. Two word stores make the next full-width load miss forwarding.
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::_mm_set_epi64x;
        std::mem::transmute::<std::arch::x86_64::__m128i, Value>(_mm_set_epi64x(
            payload as i64,
            tag as i64,
        ))
    }
    #[cfg(not(target_arch = "x86_64"))]
    std::mem::transmute::<[u64; 2], Value>([tag, payload])
}

/// Move the `Value` out of `*p` (leaving `undefined`) with two word loads. JIT code stores a
/// value's tag and payload separately, and a single 16-byte reload of such a slot can't be
/// store-forwarded (see [`push_value`]); two 8-byte loads can.
///
/// # Safety
/// `p` must point to a valid, owned `Value`.
#[inline(always)]
pub(crate) unsafe fn take_value_words(p: *mut Value) -> Value {
    let w = p as *mut u64;
    let (tag, payload) = (
        std::ptr::read_volatile(w),
        std::ptr::read_volatile(w.add(1)),
    );
    std::ptr::write_volatile(w, 0);
    // Raw words, not `value_from_words`: on 32-bit hosts a `Bool` is already at byte 8.
    std::mem::transmute::<[u64; 2], Value>([tag, payload])
}

/// `out.push(v)` as one full-width store. `Vec::push` keeps the value in a stack temporary
/// across its grow check and then copies it with one 16-byte load, which can't be forwarded
/// from the separate tag and payload stores that built it: every push stalls for the stores to
/// retire (about 7 ns). Moving the bits out first lets them stay in registers.
#[inline(always)]
pub(crate) fn push_value(out: &mut Vec<Value>, v: Value) {
    const _: () = assert!(std::mem::size_of::<Value>() == 16);
    let bits: std::mem::MaybeUninit<[u64; 2]> = unsafe { std::mem::transmute(v) };
    if out.len() == out.capacity() {
        grow_values(out);
    }
    unsafe {
        let n = out.len();
        out.as_mut_ptr()
            .add(n)
            .cast::<std::mem::MaybeUninit<[u64; 2]>>()
            .write(bits);
        out.set_len(n + 1);
    }
}

#[cold]
#[inline(never)]
fn grow_values(out: &mut Vec<Value>) {
    out.reserve(1);
}

/// The engine value. A primitive representation with fixed discriminants gives it a *defined*
/// layout: tag byte at offset 0, payload at offset 8. Tags 0..=4 are the trivially-copyable
/// variants (no refcount).
///
/// 64-bit hosts use `repr(u8)`, which puts a `Bool` at byte 1. 32-bit hosts use `repr(C, u8)`,
/// whose payload union is aligned like `f64` (8), so 4-byte handles also sit at byte 8 (and a
/// `Bool` with them) instead of at their own alignment, byte 4. JIT code then addresses every
/// payload at `VALUE_PAYLOAD` on both widths. Bytes 12..16 of a handle are padding: read a
/// handle pointer-wide.
#[derive(Default)]
#[cfg_attr(target_pointer_width = "64", repr(u8))]
#[cfg_attr(not(target_pointer_width = "64"), repr(C, u8))]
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
    BigInt(crate::bigint::JsBigInt) = 5,
    Str(crate::lstr::LStr) = 6,
    Sym(Rc<SymbolData>) = 7,
    Obj(Gc) = 8,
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

// NaN-boxed storage used for long-lived property values. Execution still uses the ergonomic
// `Value` enum while the migration is staged; packing at the heap boundary cuts each ordinary
// property by eight bytes without coupling the experiment to every interpreter pattern match.
#[repr(transparent)]
pub(crate) struct PackedValue(u64);

pub(crate) const PACK_PAYLOAD: u64 = 0x0000_ffff_ffff_ffff;
pub(crate) const PACK_UNDEFINED: u64 = 0x7ff9_0000_0000_0000;
pub(crate) const PACK_EMPTY: u64 = 0x7ffa_0000_0000_0000;
pub(crate) const PACK_NULL: u64 = 0x7ffb_0000_0000_0000;
pub(crate) const PACK_BOOL: u64 = 0x7ffc_0000_0000_0000;
pub(crate) const PACK_BIGINT: u64 = 0x7ffd_0000_0000_0000;
pub(crate) const PACK_STR: u64 = 0x7ffe_0000_0000_0000;
pub(crate) const PACK_SYM: u64 = 0x7fff_0000_0000_0000;
pub(crate) const PACK_OBJ: u64 = 0xfff9_0000_0000_0000;
pub(crate) const PACK_CANON_NAN: u64 = 0x7ff8_0000_0000_0000;

impl PackedValue {
    #[inline(always)]
    fn tag(&self) -> u64 {
        self.0 & !PACK_PAYLOAD
    }

    /// The payload word of a one-pointer handle (`Gc`, `LStr`, `Rc<_>`, `JsBigInt`), taking
    /// ownership of it. Every such handle is exactly one pointer wide and its address fits the
    /// 48-bit NaN-box payload (user-space pointers on every supported target).
    #[inline(always)]
    unsafe fn into_word<T>(value: T) -> u64 {
        const { assert!(std::mem::size_of::<T>() == std::mem::size_of::<usize>()) };
        let word = std::mem::transmute_copy::<T, usize>(&std::mem::ManuallyDrop::new(value)) as u64;
        debug_assert_eq!(
            word & !PACK_PAYLOAD,
            0,
            "pointer does not fit NaN-box payload"
        );
        word
    }

    /// Reinterpret the payload as a `T` that the caller takes ownership of.
    #[inline(always)]
    unsafe fn read_word<T>(&self) -> T {
        const { assert!(std::mem::size_of::<T>() == std::mem::size_of::<usize>()) };
        let word = (self.0 & PACK_PAYLOAD) as usize;
        std::mem::transmute_copy::<usize, T>(&word)
    }

    #[inline(always)]
    unsafe fn clone_word<T: Clone>(&self) -> T {
        let value = std::mem::ManuallyDrop::new(unsafe { self.read_word::<T>() });
        T::clone(&value)
    }

    #[inline(always)]
    unsafe fn drop_word<T>(&mut self) {
        drop(unsafe { self.read_word::<T>() });
    }

    #[inline(always)]
    pub(crate) fn pack(value: Value) -> PackedValue {
        let bits = match value {
            Value::Undefined => PACK_UNDEFINED,
            Value::Empty => PACK_EMPTY,
            Value::Null => PACK_NULL,
            Value::Bool(v) => PACK_BOOL | v as u64,
            Value::Num(v) => {
                if v.is_nan() {
                    PACK_CANON_NAN
                } else {
                    v.to_bits()
                }
            }
            Value::BigInt(v) => PACK_BIGINT | unsafe { Self::into_word(v) },
            Value::Str(v) => PACK_STR | unsafe { Self::into_word(v) },
            Value::Sym(v) => PACK_SYM | unsafe { Self::into_word(v) },
            Value::Obj(v) => PACK_OBJ | unsafe { Self::into_word(v) },
        };
        PackedValue(bits)
    }

    /// The number held, if any (no handle is touched).
    #[inline(always)]
    pub(crate) fn as_num(&self) -> Option<f64> {
        match self.tag() {
            PACK_UNDEFINED | PACK_EMPTY | PACK_NULL | PACK_BOOL | PACK_BIGINT | PACK_STR
            | PACK_SYM | PACK_OBJ => None,
            _ => Some(f64::from_bits(self.0)),
        }
    }

    /// The object this holds, as [`Gc::as_ptr`] gives it (no refcount traffic).
    #[inline(always)]
    pub(crate) fn obj_ptr(&self) -> Option<*const ObjCell> {
        (self.tag() == PACK_OBJ).then(|| {
            // SAFETY: an object payload is a live `Gc` word; the handle is only borrowed.
            let g = std::mem::ManuallyDrop::new(unsafe { self.read_word::<Gc>() });
            Gc::as_ptr(&g)
        })
    }

    /// Whether this holds exactly the object `g` (no refcount traffic).
    #[inline(always)]
    pub(crate) fn is_obj(&self, g: &Gc) -> bool {
        self.tag() == PACK_OBJ
            && self.0 & PACK_PAYLOAD == unsafe { std::mem::transmute_copy::<Gc, usize>(g) } as u64
    }

    #[inline(always)]
    pub(crate) fn unpack(&self) -> Value {
        // Built as two words and converted at once: a per-variant enum construction stores
        // the tag byte and the payload separately into a temporary, and the 16-byte copy out
        // of it then stalls on store forwarding (see `push_value`).
        let (tag, payload) = match self.tag() {
            PACK_UNDEFINED => (0, 0),
            PACK_EMPTY => (1, 0),
            PACK_NULL => (2, 0),
            PACK_BOOL => (3 | (self.0 & 1) << 8, 0),
            PACK_BIGINT => (5, unsafe { self.clone_bits::<crate::bigint::JsBigInt>() }),
            PACK_STR => (6, unsafe { self.clone_bits::<crate::lstr::LStr>() }),
            PACK_SYM => (7, unsafe { self.clone_bits::<Rc<SymbolData>>() }),
            PACK_OBJ => (8, unsafe { self.clone_bits::<Gc>() }),
            _ => (4, self.0),
        };
        // SAFETY: `Value` is `repr(u8)` with the tag byte at 0 (discriminants fixed above) and
        // every payload at 8 (a `bool` at byte 1); the payload word is an owned handle.
        unsafe { value_from_words(tag, payload) }
    }

    /// The payload handle after a refcount increment, as its bit pattern (owned by the caller).
    #[inline(always)]
    unsafe fn clone_bits<T: Clone>(&self) -> u64 {
        let value = std::mem::ManuallyDrop::new(unsafe { self.clone_word::<T>() });
        std::mem::transmute_copy::<T, usize>(&value) as u64
    }

    /// Consume the packed owner without a refcount round trip. Pointer payload bits become the
    /// returned `Value`'s ownership; `ManuallyDrop` prevents this container from releasing them.
    #[inline(always)]
    pub(crate) fn into_value(self) -> Value {
        let this = std::mem::ManuallyDrop::new(self);
        let (tag, payload) = match this.tag() {
            PACK_UNDEFINED => (0, 0),
            PACK_EMPTY => (1, 0),
            PACK_NULL => (2, 0),
            PACK_BOOL => (3 | (this.0 & 1) << 8, 0),
            PACK_BIGINT => (5, this.0 & PACK_PAYLOAD),
            PACK_STR => (6, this.0 & PACK_PAYLOAD),
            PACK_SYM => (7, this.0 & PACK_PAYLOAD),
            PACK_OBJ => (8, this.0 & PACK_PAYLOAD),
            _ => (4, this.0),
        };
        // SAFETY: as `unpack`; the payload's ownership moves out of `this`.
        unsafe { value_from_words(tag, payload) }
    }

    /// Whether this word holds a counted reference (anything that needs a drop).
    #[inline(always)]
    fn is_ref(&self) -> bool {
        // PACK_BIGINT/STR/SYM are 0x7ffd..=0x7fff in the top 16 bits; PACK_OBJ is 0xfff9.
        let top = self.0 >> 48;
        top >= (PACK_BIGINT >> 48) && top <= (PACK_SYM >> 48) || top == PACK_OBJ >> 48
    }

    #[inline(always)]
    pub(crate) fn bits(&self) -> u64 {
        self.0
    }

    /// Whether this is the `Empty` marker (a packed element hole).
    #[inline(always)]
    pub(crate) fn is_hole(&self) -> bool {
        self.0 == PACK_EMPTY
    }

    /// Whether dropping this word releases a handle.
    #[inline(always)]
    pub(crate) fn needs_drop(&self) -> bool {
        self.is_ref()
    }

    /// The word `pack` would produce for `value`, leaving `value` the owner of its handle.
    #[inline(always)]
    pub(crate) fn bits_of(value: &Value) -> u64 {
        // SAFETY: `pack` moves the bitwise copy's handle into the word without a refcount
        // change, and `ManuallyDrop` keeps that duplicate from being released.
        std::mem::ManuallyDrop::new(Self::pack(unsafe { std::ptr::read(value) })).0
    }

    /// A `Value` view of this slot that borrows its handle rather than counting a reference.
    #[inline(always)]
    pub(crate) fn get(&self) -> PackedRef<'_> {
        PackedRef(
            std::mem::ManuallyDrop::new(PackedValue(self.0).into_value()),
            std::marker::PhantomData,
        )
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
    #[inline(always)]
    pub(crate) fn of(p: &'a Property) -> PropRef<'a> {
        // SAFETY: a bitwise copy that is never dropped, borrowed no longer than `p`.
        PropRef(
            std::mem::ManuallyDrop::new(unsafe { std::ptr::read(p) }),
            std::marker::PhantomData,
        )
    }

    /// The plain data element held in packed word `w`.
    #[inline(always)]
    pub(crate) fn elem(w: &'a PackedValue) -> PropRef<'a> {
        PropRef(
            std::mem::ManuallyDrop::new(Property {
                packed: PackedValue(w.0),
                meta: PROP_PLAIN,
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

/// See [`PackedValue::get`]. Cloning through the `Deref` counts a reference as usual.
pub(crate) struct PackedRef<'a>(
    std::mem::ManuallyDrop<Value>,
    std::marker::PhantomData<&'a PackedValue>,
);

impl std::ops::Deref for PackedRef<'_> {
    type Target = Value;
    #[inline(always)]
    fn deref(&self) -> &Value {
        &self.0
    }
}

impl Clone for PackedValue {
    /// The same bits, after the payload handle's refcount increment (if it has one).
    #[inline(always)]
    fn clone(&self) -> Self {
        unsafe {
            match self.tag() {
                PACK_BIGINT => std::mem::forget(self.clone_word::<crate::bigint::JsBigInt>()),
                PACK_STR => std::mem::forget(self.clone_word::<crate::lstr::LStr>()),
                PACK_SYM => std::mem::forget(self.clone_word::<Rc<SymbolData>>()),
                PACK_OBJ => std::mem::forget(self.clone_word::<Gc>()),
                _ => {}
            }
        }
        PackedValue(self.0)
    }
}

impl Drop for PackedValue {
    #[inline(always)]
    fn drop(&mut self) {
        if !self.is_ref() {
            return;
        }
        self.drop_ref();
    }
}

impl PackedValue {
    #[inline]
    fn drop_ref(&mut self) {
        match self.tag() {
            PACK_BIGINT => unsafe { self.drop_word::<crate::bigint::JsBigInt>() },
            PACK_STR => unsafe { self.drop_word::<crate::lstr::LStr>() },
            PACK_SYM => unsafe { self.drop_word::<Rc<SymbolData>>() },
            PACK_OBJ => unsafe { self.drop_word::<Gc>() },
            _ => {}
        }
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
    fn saturated_counts_stick() {
        let obj = Object::new(None);
        obj.strong.set(STRONG_STICKY - 1);
        let a = obj.clone();
        assert_eq!(obj.strong.get(), STRONG_STICKY);
        let b = obj.clone();
        drop(a);
        drop(b);
        assert_eq!(obj.strong.get(), STRONG_STICKY);
        obj.weak.set(WEAK_MASK - 1);
        let w1 = Gc::downgrade(&obj);
        let w2 = w1.clone();
        drop(w1);
        drop(w2);
        assert_eq!(obj.weak.get() & WEAK_MASK, WEAK_MASK);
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
        assert_eq!(obj.borrow.get(), 0);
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
    pub description: Option<Rc<str>>,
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

/// How an object can be called. Most objects are not callable (`None`).
#[derive(Clone)]
pub enum Callable {
    None,
    Native(NativeFn),
    /// A native function carrying captured state (see [`NativeClosure`]).
    NativeData(Rc<NativeCallable>),
    /// An interpreted function: its AST plus the lexical environment it closed over.
    User(Box<UserCallable>),
    #[cfg(feature = "aot-native")]
    Aot(Box<AotCallable>),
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
    Promise(Box<crate::eval::promise_fast::PromiseSlot>),
    /// A promise resolving function (`true`: resolve, `false`: reject); the pair shares the
    /// cell, which holds the promise and the [[AlreadyResolved]] flag.
    Resolver(Rc<crate::eval::promise_fast::ResolverCell>, bool),
    /// Not callable: a lazy split result's source string and piece offsets (see
    /// [`Exotic::SplitView`]).
    SplitView(Rc<crate::split_view::SplitView>),
}

/// Cold payloads boxed out of [`Callable`], so every non-callable ordinary object does not pay
/// for the largest function variants inline.
#[derive(Clone)]
pub struct BoundCallable {
    pub(crate) target: Gc,
    pub(crate) this: Value,
    pub(crate) args: Vec<Value>,
}

pub struct NativeCallable {
    pub(crate) func: Rc<NativeClosure>,
}

#[derive(Clone)]
pub struct UserCallable {
    pub(crate) func: Rc<Function>,
    pub(crate) env: Env,
}

#[cfg(feature = "aot-native")]
#[derive(Clone)]
pub struct AotCallable {
    pub(crate) program: Rc<crate::native_aot::NativeProgram>,
    pub(crate) function_index: u32,
    pub(crate) env: Env,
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
        !matches!(
            self,
            Callable::None | Callable::Promise(_) | Callable::SplitView(_)
        )
    }

    pub(crate) fn user(func: Rc<Function>, env: Env) -> Callable {
        let _mem = crate::memstats::enter_refining(crate::memstats::Cat::Functions);
        Callable::User(Box::new(UserCallable { func, env }))
    }

    pub(crate) fn wrapped_shadow(realm: usize, target: Value) -> Callable {
        Callable::WrappedShadow(Rc::new(WrappedShadowCallable {
            realm,
            target: Box::new(target),
        }))
    }

    pub(crate) fn bound(target: Gc, this: Value, args: Vec<Value>) -> Callable {
        Callable::Bound(Box::new(BoundCallable { target, this, args }))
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
/// [[StringData]] / ... and an error's captured stack live in one hidden own entry
/// ([`EXOTIC_SLOT`]; private-keyed, so no reflection sees it), which keeps the tag one byte.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum Exotic {
    None,
    Array,
    BoolWrap,
    NumWrap,
    StrWrap,
    SymWrap,
    BigIntWrap,
    /// An error object. Its slot carries the raw call-stack trace captured at construction
    /// (`undefined` when none), which the `stack` getter formats on first read (see
    /// `interpreter::stack_trace`). name/message live as ordinary properties, and the tag lets
    /// `Error.prototype.toString` / the test262 runner recognise an error cheaply.
    Error,
    /// An `arguments` exotic object (mapped index/parameter aliasing lives in
    /// `Interp::mapped_arguments`).
    Arguments,
    /// A lazy `String.prototype.split` result (see [`crate::split_view`]): an Array from the
    /// outside whose elements are sliced out of the source string on read. Its state lives in
    /// `call` ([`Callable::SplitView`]); its props hold only `length`. `ic_plain` is false and
    /// every `Exotic::Array` fast path misses it; any mutation or direct-props consumer first
    /// materializes it in place into an ordinary `Exotic::Array`.
    SplitView,
    /// A Date object. Its [[DateValue]] is stored in the common hidden exotic payload slot.
    Date,
}

impl Exotic {
    /// The spec's IsArray for a non-proxy object: an Array exotic object, including a lazy split
    /// view (which is one from the outside).
    #[inline]
    pub(crate) fn is_array(self) -> bool {
        matches!(self, Exotic::Array | Exotic::SplitView)
    }
}

/// The hidden own entry holding an exotic object's internal-slot value (see [`Exotic`]).
pub(crate) const EXOTIC_SLOT: &str = "#\u{0}exotic";

// `Object::drop_in_box` leaves the exotic tag (and the other plain fields) undropped.
const _: () = assert!(!std::mem::needs_drop::<Exotic>());

/// 72 bytes (96 allocated with the `Rc<RefCell<_>>` header).
pub struct Object {
    pub(crate) proto: Option<Gc>,
    pub(crate) props: Props,
    pub(crate) call: Callable,
    pub(crate) exotic: Exotic,
    pub(crate) extensible: bool,
    /// `false` for objects whose behavior lives in an interpreter side table — proxies, typed
    /// arrays, module namespaces — which the `exotic` tag can't reveal. Inline property/element
    /// caches check this byte on the receiver and take the checked path when clear, so ONE proxy
    /// existing somewhere doesn't disable the caches for every plain object in the program.
    pub(crate) ic_plain: Cell<bool>,
    /// The construct-time prototype handed to instances (`F.prototype`), cached for `new`.
    pub(crate) is_constructor: bool,
    /// GC scratch: the internal-reference count (low bits) and mark bit ([`GC_MARK`]) while
    /// collection runs; stale between collections (each one starts by resetting it).
    gc_internal: Cell<u32>,
}

const GC_MARK: u32 = 1 << 31;

impl Object {
    /// Fast teardown of a dying object whose property entries live in its box's inline slots
    /// and that has no call behavior — every literal, `new` instance, iterator result and small
    /// array: drops exactly the fields that own something (entries, element sidecar, shape,
    /// prototype) without the generic drop glue's per-field calls and `Callable` dispatch.
    /// Returns `false`, touching nothing, for any other object (the caller then runs the
    /// ordinary drop). Every other `Object` / `Props` field is plain data.
    ///
    /// # Safety
    /// `this` is a dying object's cell contents (strong count zero), dropped exactly once.
    #[inline(always)]
    unsafe fn drop_in_box(this: *mut Object) -> bool {
        let o = &mut *this;
        if !matches!(o.call, Callable::None) || !o.props.entries.drop_inline_entries() {
            return false;
        }
        if o.props.elems.is_present() {
            std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.elems));
        }
        std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.props.shape_rc));
        std::ptr::drop_in_place(std::ptr::addr_of_mut!(o.proto));
        true
    }

    /// Give this object an exotic kind together with its internal-slot value.
    pub(crate) fn set_exotic(&mut self, exotic: Exotic, payload: Option<Value>) {
        self.exotic = exotic;
        if let Some(v) = payload {
            self.props
                .insert(EXOTIC_SLOT, Property::data(v, false, false, false));
        }
    }

    /// The internal-slot value of a wrapper / error object (see [`Exotic`]).
    pub(crate) fn exotic_payload(&self) -> Option<Value> {
        match self.exotic {
            Exotic::None | Exotic::Array | Exotic::Arguments | Exotic::SplitView => None,
            _ => self.props.get(EXOTIC_SLOT).map(|p| p.value()),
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
        self.props.insert(
            EXOTIC_SLOT,
            Property::data(Value::Num(milliseconds), false, false, false),
        );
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
    /// Up to [`heap::INLINE_PROPS`] properties live in slots trailing the object's own box
    /// (one allocation per small object, and its fields on the object's cache lines).
    #[inline]
    pub(crate) fn new_with_capacity(proto: Option<Gc>, property_capacity: usize) -> Gc {
        if property_capacity <= heap::INLINE_PROPS_WIDE {
            let class = heap::SlotClass::inline_for(property_capacity);
            Self::alloc_in(proto, Props::new(), Exotic::None, class)
        } else {
            Self::new_with_parts(proto, Props::with_capacity(property_capacity), Exotic::None)
        }
    }

    /// A plain-data object instantiated from a compiler-proved literal template (see
    /// [`Props::instantiate_plain`]), its values written straight into the object's inline
    /// slots when they fit.
    #[inline]
    pub(crate) fn new_from_template<I>(proto: Option<Gc>, template: &Props, values: I) -> Gc
    where
        I: ExactSizeIterator<Item = Value>,
    {
        if template.fast_template(heap::INLINE_PROPS_WIDE) && values.len() == template.entries.len()
        {
            return Self::alloc_from_template_iter(template, proto, values);
        }
        if values.len() <= heap::INLINE_PROPS && template.can_instantiate_inline() {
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
    /// `template.fast_template(heap::INLINE_PROPS_WIDE)` must hold (check it once, when the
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
        debug_assert!(template.fast_template(heap::INLINE_PROPS_WIDE));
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
        assert!(template.fast_template(heap::INLINE_PROPS_WIDE) && values.len() == n);
        let class = heap::SlotClass::inline_for(n);
        with_gc_state(|state| unsafe {
            let p = state.heap.alloc(&state.counters, class);
            let slots = heap::inline_props(p);
            // Values first (moved in, no refcount traffic), then the header over them. A
            // panicking iterator could only leak the slot, never expose a half-built box: the
            // slot is not marked in use (weak word) until the header write.
            let mut k = 0;
            for v in values.take(n) {
                slots.add(k).write(Property {
                    packed: PackedValue::pack(v),
                    meta: PROP_WRITABLE | PROP_ENUMERABLE | PROP_CONFIGURABLE,
                });
                k += 1;
            }
            debug_assert_eq!(k, n);
            p.write(ObjCell::new(Object {
                proto,
                props: template.instantiate_inline_raw(slots, k, class.inline_cap()),
                call: Callable::None,
                exotic: Exotic::None,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: Cell::new(0),
            }));
            Gc(std::ptr::NonNull::new_unchecked(p))
        })
    }

    /// **Fast allocation entry (JIT-callable).** A fresh packed Array of the `n` values at
    /// `vals`, on `proto` (consumed; pass a clone of the realm's `Array.prototype`). With
    /// `n <= heap::ARRAY_SLOTS_MAX` (4) the array is one slab box: `length` in its inline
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
    /// [`heap::ARRAY_SLOTS_MAX`] values.
    #[inline]
    fn alloc_array_iter(proto: Option<Gc>, values: impl ExactSizeIterator<Item = Value>) -> Gc {
        let len = values.len();
        assert!(len <= heap::ARRAY_SLOTS_MAX);
        let shape = props::array_length_shape();
        with_gc_state(|state| unsafe {
            let class = heap::SlotClass::array_for(len);
            let p = state.heap.alloc(&state.counters, class);
            let named = heap::inline_props(p);
            named.write(array_length(len));
            let elems = props::DenseStorage::write_in_box(
                heap::inline_dense(p),
                class.array_slots(),
                values,
            );
            p.write(ObjCell::new(Object {
                proto,
                props: Props::array_inline_raw(shape, named, heap::ARRAY_NAMED, elems),
                call: Callable::None,
                exotic: Exotic::Array,
                extensible: true,
                ic_plain: Cell::new(true),
                is_constructor: false,
                gc_internal: Cell::new(0),
            }));
            Gc(std::ptr::NonNull::new_unchecked(p))
        })
    }

    /// A fresh Array holding `values` as packed elements.
    #[inline]
    pub(crate) fn new_array_from_iter(
        proto: Option<Gc>,
        values: impl ExactSizeIterator<Item = Value>,
    ) -> Gc {
        let len = values.len();
        if len <= heap::ARRAY_SLOTS_MAX {
            return Self::alloc_array_iter(proto, values);
        }
        Self::new_array_parts(
            proto,
            Props::array_shell(),
            len,
            [array_length(len)],
            |d, slot, k| unsafe { d.adopt_in_box(slot, k, values) },
        )
    }

    /// [`Object::new_array_from_iter`] over an owned vector.
    #[inline]
    pub(crate) fn new_array_from_vec(proto: Option<Gc>, values: Vec<Value>) -> Gc {
        if values.len() <= heap::ARRAY_SLOTS_MAX {
            return Self::new_array_from_iter(proto, values.into_iter());
        }
        let len = values.len();
        let packed: Vec<PackedValue> = values.into_iter().map(PackedValue::pack).collect();
        Self::new_array_parts(
            proto,
            Props::array_shell(),
            len,
            [array_length(len)],
            |d, slot, _| unsafe { d.install_in_box(slot, props::PackedVec::from(packed)) },
        )
    }

    /// A new plain Array holding a copy of `src`'s packed plain elements `start..end`, or `None`
    /// when that run isn't all plain data elements in packed storage.
    pub(crate) fn slice_packed(src: &Object, start: usize, end: usize, proto: Gc) -> Option<Gc> {
        let run = src.props.clone_packed_run(start, end)?;
        Some(Self::new_array_from_packed(Some(proto), run))
    }

    /// A plain Array owning `packed` (plain data elements) as its storage, with no per-element
    /// conversion: the copy form of [`Object::new_array_from_vec`] for runs cloned straight out
    /// of another array's packed storage.
    fn new_array_from_packed(proto: Option<Gc>, packed: props::PackedVec) -> Gc {
        let len = packed.len();
        if len <= heap::ARRAY_SLOTS_MAX {
            return Self::new_array_from_iter(
                proto,
                packed
                    .iter()
                    .map(PackedValue::unpack)
                    .collect::<Vec<_>>()
                    .into_iter(),
            );
        }
        Self::new_array_parts(
            proto,
            Props::array_shell(),
            len,
            [array_length(len)],
            |d, slot, _| unsafe { d.install_in_box(slot, packed) },
        )
    }

    /// The `RegExp.prototype.exec` match array: packed captures plus the `index`, `input` and
    /// `groups` data properties, built directly in its final shape.
    pub(crate) fn new_exec_result(
        proto: Option<Gc>,
        values: impl ExactSizeIterator<Item = Value>,
        index: Value,
        input: Value,
        groups: Value,
    ) -> Gc {
        let len = values.len();
        let named = [
            array_length(len),
            Property::plain(index),
            Property::plain(input),
            Property::plain(groups),
        ];
        Self::new_array_parts(
            proto,
            Props::exec_result_shell(),
            len,
            named,
            |d, slot, k| unsafe { d.adopt_in_box(slot, k, values) },
        )
    }

    /// An Array around a shell map (see [`Props::array_shell`]): its named entries (in shape
    /// order) go into the box's inline slot (more spill to the heap) and `fill` installs its
    /// `len` elements in the box's sidecar area (followed by the given number of element
    /// slots), so a small array is one heap block.
    #[inline(always)]
    fn new_array_parts<const N: usize>(
        proto: Option<Gc>,
        shell: Props,
        len: usize,
        named: [Property; N],
        fill: impl FnOnce(&mut props::DenseStorage, *mut props::DenseBuffers, usize),
    ) -> Gc {
        let class = heap::SlotClass::array_for(len);
        let obj = Self::alloc_in(proto, shell, Exotic::Array, class);
        let bx = obj.0.as_ptr();
        {
            let mut b = obj.borrow_mut();
            b.props.entries.extend_exact(named.into_iter());
            // An array-class box: its sidecar area is unused until now.
            fill(
                &mut b.props.elems,
                heap::inline_dense(bx),
                class.array_slots(),
            );
        }
        obj
    }

    /// An object whose small named map copies `template` (descriptors included) into the box's
    /// inline slots — e.g. a RegExp's `lastIndex` — instead of cloning an entry buffer.
    #[inline]
    pub(crate) fn new_inline_copy(proto: Option<Gc>, template: &Props) -> Gc {
        let n = template.entries.len();
        if n > heap::INLINE_PROPS || !template.can_instantiate_inline() {
            return Self::new_with_parts(proto, template.clone(), Exotic::None);
        }
        let obj = Self::alloc_in(
            proto,
            template.instantiate_shell(),
            Exotic::None,
            heap::SlotClass::inline_for(n),
        );
        obj.borrow_mut()
            .props
            .entries
            .extend_exact(template.entries.iter().cloned());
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

    #[inline(always)]
    fn alloc_in(proto: Option<Gc>, props: Props, exotic: Exotic, class: heap::SlotClass) -> Gc {
        with_gc_state(|state| {
            Gc::alloc(
                state,
                Object {
                    proto,
                    props,
                    call: Callable::None,
                    exotic,
                    extensible: true,
                    ic_plain: Cell::new(true),
                        is_constructor: false,
                    gc_internal: Cell::new(0),
                },
                class,
            )
        })
    }
}

// The GC is a refcount-based cycle collector (lumen has no tracing GC). Every heap object lives
// in its interpreter's slab (`heap::ObjHeap`), which the collector walks to enumerate objects;
// the live count is maintained via Object::new / Drop. `Interp::gc_collect` reclaims objects
// referenced only by other (also-unreachable) objects — see interpreter.rs.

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
    heap: heap::ObjHeap,
    /// The live count, slab size and coroutine time, shared with [`HeapStats`] handles.
    counters: Arc<RealmCounters>,
    scopes: RefCell<Vec<std::rc::Weak<RefCell<crate::interpreter::Scope>>>>,
    /// Every function the parser gave a lazy body, weakly: the collector's flush pass releases
    /// the bodies that went cold (see `Function::release_cold_body`). Dead entries are pruned by
    /// that pass; a `Weak` pins only the node's allocation, never a body.
    lazy_fns: RefCell<Vec<std::rc::Weak<crate::ast::Function>>>,
    /// `lazy_fns` length past which a registration prunes dead entries first.
    lazy_fns_next: Cell<usize>,
    /// Source bytes of the lazy bodies materialised since the last flush pass.
    body_bytes_since_flush: Cell<usize>,
    /// The object-shape transition tree for this heap (see [`props::ShapeTable`]): objects flow
    /// between the driver and its coroutine workers, so their shapes must resolve on either.
    pub(in crate::value) shapes: RefCell<props::ShapeTable>,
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
        Arc::new(GcState {
            heap: heap::ObjHeap::new(),
            counters: Arc::new(RealmCounters::default()),
            scopes: RefCell::new(Vec::new()),
            lazy_fns: RefCell::new(Vec::new()),
            lazy_fns_next: Cell::new(LAZY_FNS_PRUNE_MIN),
            body_bytes_since_flush: Cell::new(0),
            shapes: RefCell::new(props::ShapeTable::new()),
            scope_epoch: Cell::new(0),
            scope_serial: Cell::new(0),
        })
    }

    /// Requires exclusive ownership of `other`; no realm may run on either
    /// heap until all side tables and prototypes have also been installed.
    #[cfg(feature = "parallel")]
    pub(crate) fn absorb(&self, other: &GcState) {
        let mut shapes = std::collections::HashMap::new();
        other.heap.for_each_live(|pointer| unsafe {
            (*(*pointer).value.get()).props.remap_shape(&mut shapes);
        });
        let live = self.counters.live();
        self.heap.absorb(&other.heap, live);
        live.set(live.get() + other.counters.live().replace(0));
        self.counters.note_chunks(self.heap.chunk_count());
        other.counters.note_chunks(0);
        self.scopes
            .borrow_mut()
            .append(&mut other.scopes.borrow_mut());
        self.lazy_fns
            .borrow_mut()
            .append(&mut other.lazy_fns.borrow_mut());
    }
}

/// Owner of the state a thread allocates into; clears the [`GC_CUR`] fast pointer when the
/// thread's locals are torn down, so a late drop sees "no state" instead of a freed one.
struct GcStateOwner(RefCell<Arc<GcState>>);

impl Drop for GcStateOwner {
    fn drop(&mut self) {
        let _ = GC_CUR.try_with(|c| c.set(std::ptr::null()));
    }
}

thread_local! {
    /// The state this thread allocates into. A driver thread owns its own; a coroutine worker
    /// points at its driver's for the duration of the job (`enter_gc_state`).
    static GC_STATE: GcStateOwner = GcStateOwner(RefCell::new(GcState::new()));
    /// `Arc::as_ptr` of `GC_STATE`'s current state, or null before first use / after teardown.
    /// A const-initialized, destructor-free local: reading it is a plain TLS load, which is what
    /// every allocation and shape transition pays (the owning `GC_STATE` needs a lazy-init and
    /// destructor-state check per access).
    static GC_CUR: Cell<*const GcState> = const { Cell::new(std::ptr::null()) };
}

#[cold]
#[inline(never)]
fn gc_state_init() -> *const GcState {
    GC_STATE.with(|s| {
        let p = Arc::as_ptr(&s.0.borrow());
        GC_CUR.with(|c| c.set(p));
        p
    })
}

#[inline(always)]
pub(in crate::value) fn with_gc_state<R>(f: impl FnOnce(&GcState) -> R) -> R {
    let mut p = GC_CUR.with(|c| c.get());
    if p.is_null() {
        p = gc_state_init();
    }
    // SAFETY: `GC_CUR` always mirrors the `Arc` held by this thread's `GC_STATE` (updated by
    // `enter_gc_state`, cleared by the owner's destructor), which keeps the state alive.
    f(unsafe { &*p })
}

/// Whether this thread's heap state is still reachable (false during thread-local teardown).
pub(crate) fn gc_state_alive() -> bool {
    GC_CUR.try_with(|_| ()).is_ok() && GC_STATE.try_with(|_| ()).is_ok()
}

/// A handle to the state the current thread allocates into, for handing to a coroutine worker.
pub(crate) fn gc_state_handle() -> Arc<GcState> {
    GC_STATE.with(|s| s.0.borrow().clone())
}

/// Make `state` the current thread's heap state, returning the previous one so the caller can
/// restore it. Only called at quiescent points (between coroutine jobs), when no object on this
/// thread is being allocated or dropped.
pub(crate) fn enter_gc_state(state: Arc<GcState>) -> Arc<GcState> {
    GC_STATE.with(|s| {
        let p = Arc::as_ptr(&state);
        let prev = std::mem::replace(&mut *s.0.borrow_mut(), state);
        GC_CUR.with(|c| c.set(p));
        prev
    })
}

/// The live-object count of one heap. Only the thread currently running on the heap (see
/// [`GcState`]) writes it, so a relaxed load and store (no read-modify-write) keep the
/// allocation path as cheap as a plain cell while another thread may read it.
pub(crate) struct LiveCount(AtomicI64);

impl LiveCount {
    pub(crate) const fn new(value: i64) -> Self {
        Self(AtomicI64::new(value))
    }
    #[inline(always)]
    pub(crate) fn get(&self) -> i64 {
        self.0.load(Relaxed)
    }
    #[inline(always)]
    pub(crate) fn set(&self, value: i64) {
        self.0.store(value, Relaxed)
    }
    #[cfg(any(test, feature = "parallel"))]
    pub(crate) fn replace(&self, value: i64) -> i64 {
        self.0.swap(value, Relaxed)
    }
}

/// O(1) counters of one heap state, written by the thread running on it and readable from any
/// thread through [`HeapStats`]. Kept apart from [`GcState`] so a handle outliving the realm
/// pins these few words, not the heap.
#[derive(Default)]
pub(crate) struct RealmCounters {
    live: LiveCount,
    /// Slab chunks mapped for this heap (each [`heap::CHUNK_BYTES`] of address space).
    chunks: AtomicUsize,
    /// Wall time coroutine bodies ran on pooled workers while the heap's own thread waited for
    /// them (see `coroutine::ThreadCoro::resume`).
    coroutine_nanos: AtomicU64,
}

impl Default for LiveCount {
    fn default() -> Self {
        Self::new(0)
    }
}

impl RealmCounters {
    pub(crate) fn live(&self) -> &LiveCount {
        &self.live
    }
    #[inline]
    pub(crate) fn chunk_added(&self) {
        self.chunks.fetch_add(1, Relaxed);
    }
    fn note_chunks(&self, chunks: usize) {
        self.chunks.store(chunks, Relaxed);
    }
}

/// Counts `elapsed` as coroutine time of the heap the calling thread runs on.
pub(crate) fn note_coroutine_time(elapsed: std::time::Duration) {
    let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    with_gc_state(|state| state.counters.coroutine_nanos.fetch_add(nanos, Relaxed));
}

/// A cheap, thread-safe view of one realm's heap: take it on the realm's own thread with
/// [`HeapStats::current`], then read it from anywhere. Every read is a few relaxed atomic loads.
///
/// What it counts: objects in the realm's slab (including those allocated by its coroutine
/// bodies, which run on the realm's heap) and the slab chunks holding them. Not counted: strings,
/// element and property buffers past a box's inline slots, bytecode and native buffers, which
/// come from the process allocator, and the heaps of worker threads and child realms.
#[derive(Clone)]
pub struct HeapStats(Arc<RealmCounters>);

impl HeapStats {
    /// The heap the calling thread allocates into.
    pub fn current() -> HeapStats {
        HeapStats(with_gc_state(|state| state.counters.clone()))
    }
    /// Live objects right now (may lag one allocation behind on another thread).
    pub fn live_objects(&self) -> i64 {
        self.0.live.get()
    }
    /// Bytes of address space the object slab holds (whole chunks, used or spare).
    pub fn slab_bytes(&self) -> u64 {
        (self.0.chunks.load(Relaxed) as u64).saturating_mul(heap::CHUNK_BYTES as u64)
    }
    /// Total time coroutine bodies (generators, async functions) ran on pooled worker threads
    /// for this heap, measured as wall time between handoffs: CPU time unless a body blocked.
    pub fn coroutine_time(&self) -> std::time::Duration {
        std::time::Duration::from_nanos(self.0.coroutine_nanos.load(Relaxed))
    }
}

/// Number of live heap objects right now.
pub fn live_objects() -> i64 {
    with_gc_state(|state| state.counters.live.get())
}

/// Visit every currently-live heap object in place. `f` must not allocate, free or drop a
/// handle to heap objects (cloning and dropping a clone it made is fine only while another
/// owner exists).
pub(crate) fn gc_for_each_live(mut f: impl FnMut(&Gc)) {
    with_gc_state(|state| {
        state.heap.for_each_live(|b| {
            // SAFETY: a borrowed view of a live box; never dropped.
            f(&std::mem::ManuallyDrop::new(unsafe {
                Gc(std::ptr::NonNull::new_unchecked(b))
            }))
        });
    })
}

/// Strong handles to every currently-live heap object. The slab borrow is held for the walk,
/// and taking a handle only increments counts, so no object can disappear mid-walk.
pub fn gc_snapshot() -> Vec<Gc> {
    with_gc_state(|state| {
        let mut live = Vec::with_capacity(state.counters.live.get().max(0) as usize);
        state.heap.for_each_live(|b| unsafe {
            strong_bump(&*b);
            live.push(Gc(std::ptr::NonNull::new_unchecked(b)));
        });
        live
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

/// Return empty slab chunks to the system (after a sweep). A collection interval's worth of
/// empty chunks (up to [`SPARE_CHUNKS`]) is kept for the next interval, since mapping and
/// first-touch faulting fresh chunks every collection costs more than the sweep of a churning
/// program; everything but one spare goes back at most once a second.
pub(crate) fn gc_trim_heap() {
    thread_local! {
        static LAST: Cell<Option<std::time::Instant>> = const { Cell::new(None) };
    }
    let keep = if once_a_second(&LAST) { 1 } else { SPARE_CHUNKS };
    with_gc_state(|state| {
        state.heap.trim(keep);
        state.counters.note_chunks(state.heap.chunk_count());
    });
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
    let slab_bytes = with_gc_state(|state| {
        let bytes = state.heap.release_unused();
        state.counters.note_chunks(state.heap.chunk_count());
        bytes
    });
    HeapRelease { slack_bytes, slab_bytes }
}

/// Slab memory currently handed back page by page (see `ObjHeap::released_bytes`).
#[cfg(test)]
pub(crate) fn gc_released_slab_bytes() -> usize {
    with_gc_state(|state| state.heap.released_bytes())
}

/// Return empty slab chunks to the system once objects dying by reference count (no sweep,
/// e.g. a big array dropped) have left more than [`SPARE_CHUNKS`] of them empty for a while
/// (see `ObjHeap::trim_if_emptied`). Polled from the interpreter's safe points.
#[inline]
pub(crate) fn gc_trim_emptied() {
    if with_gc_state(|state| {
        let trimmed = state.heap.trim_if_emptied(SPARE_CHUNKS);
        if trimmed {
            state.counters.note_chunks(state.heap.chunk_count());
        }
        trimmed
    }) {
        #[cfg(not(target_arch = "wasm32"))]
        crate::fastalloc::release_free_pages();
    }
}

/// Empty 256 KiB slab chunks a heap keeps between full trims (16 MiB).
const SPARE_CHUNKS: usize = 64;

/// Make a pending purge of empty slab chunks due now.
#[cfg(test)]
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

#[cfg(test)]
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

/// A property descriptor. A data property uses `value`/`writable`; an accessor uses the boxed
/// getter/setter pair. The low bits of `meta` hold the four descriptor flags; its aligned upper
/// bits point to an accessor pair only for accessor properties. Thus ordinary properties are 32
/// bytes and allocate no metadata.
pub struct Property {
    packed: PackedValue,
    meta: usize,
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
const PROP_FLAG_MASK: usize = 15;
/// A writable, enumerable, configurable data property (what every packed element is).
pub(crate) const PROP_PLAIN: usize = PROP_WRITABLE | PROP_ENUMERABLE | PROP_CONFIGURABLE;

impl Clone for Property {
    #[inline]
    fn clone(&self) -> Self {
        let flags = self.meta & PROP_FLAG_MASK;
        let ptr = self.meta & !PROP_FLAG_MASK;
        let meta = if ptr == 0 {
            flags
        } else {
            // Share the box: one more owner, and this owner's references (see `Accessors`).
            let acc = unsafe { &*(ptr as *const Accessors) };
            acc.owners.set(acc.owners.get() + 1);
            std::mem::forget(acc.get.clone());
            std::mem::forget(acc.set.clone());
            self.meta
        };
        Property {
            packed: self.packed.clone(),
            meta,
        }
    }
}

impl Drop for Property {
    #[inline(always)]
    fn drop(&mut self) {
        let ptr = self.meta & !PROP_FLAG_MASK;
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
        let meta = (writable as usize) * PROP_WRITABLE
            | (enumerable as usize) * PROP_ENUMERABLE
            | (configurable as usize) * PROP_CONFIGURABLE;
        Property {
            packed: PackedValue::pack(value),
            meta,
        }
    }
    /// An accessor property (`accessor: true`, value `Undefined`, not writable).
    pub(crate) fn accessor_prop(
        get: Option<Value>,
        set: Option<Value>,
        enumerable: bool,
        configurable: bool,
    ) -> Property {
        let flags = PROP_ACCESSOR
            | (enumerable as usize) * PROP_ENUMERABLE
            | (configurable as usize) * PROP_CONFIGURABLE;
        let ptr = Accessors::boxed(get, set);
        Property {
            packed: PackedValue::pack(Value::Undefined),
            meta: ptr | flags,
        }
    }
    #[inline]
    fn accessors(&self) -> Option<&Accessors> {
        let ptr = self.meta & !PROP_FLAG_MASK;
        (ptr != 0).then(|| unsafe { &*(ptr as *const Accessors) })
    }
    #[inline]
    fn accessors_mut(&mut self) -> Option<&mut Accessors> {
        let ptr = self.meta & !PROP_FLAG_MASK;
        if ptr == 0 {
            return None;
        }
        let acc = unsafe { &*(ptr as *const Accessors) };
        if acc.owners.get() > 1 {
            // Copy on write: detach this property from the shared box.
            let own = Accessors::boxed(acc.get.clone(), acc.set.clone());
            unsafe { drop_accessors(ptr) };
            self.meta = own | (self.meta & PROP_FLAG_MASK);
        }
        let ptr = self.meta & !PROP_FLAG_MASK;
        Some(unsafe { &mut *(ptr as *mut Accessors) })
    }
    #[inline]
    pub(crate) fn accessor(&self) -> bool {
        self.meta & PROP_ACCESSOR != 0
    }
    #[inline]
    pub(crate) fn writable(&self) -> bool {
        self.meta & PROP_WRITABLE != 0
    }
    #[inline]
    pub(crate) fn enumerable(&self) -> bool {
        self.meta & PROP_ENUMERABLE != 0
    }
    #[inline]
    pub(crate) fn configurable(&self) -> bool {
        self.meta & PROP_CONFIGURABLE != 0
    }
    fn set_flag(&mut self, flag: usize, value: bool) {
        if value {
            self.meta |= flag;
        } else {
            self.meta &= !flag;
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
    pub(crate) fn into_value(mut self) -> Value {
        self.take_value()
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
    /// The object this data property holds, as [`Gc::as_ptr`] gives it (no clone).
    #[inline]
    pub(crate) fn obj_ptr(&self) -> Option<*const ObjCell> {
        if self.accessor() {
            return None;
        }
        self.packed.obj_ptr()
    }

    /// Whether this data property holds exactly the object `g` (no clone).
    #[inline]
    pub(crate) fn holds_obj(&self, g: &Gc) -> bool {
        !self.accessor() && self.packed.is_obj(g)
    }
    /// The packed element word of a plain data property (holes included), or the property
    /// back when it needs its descriptor bits.
    #[inline]
    pub(crate) fn into_elem(self) -> Result<PackedValue, Property> {
        if self.meta != PROP_PLAIN {
            return Err(self);
        }
        let me = std::mem::ManuallyDrop::new(self);
        Ok(PackedValue(me.packed.0))
    }

    /// The plain data property for packed element word `w`.
    #[inline]
    pub(crate) fn from_elem(w: PackedValue) -> Property {
        Property {
            packed: w,
            meta: PROP_PLAIN,
        }
    }
    /// Overwrite a data property that holds a number with the number `n` (no drop needed).
    #[inline]
    pub(crate) fn set_num_over_num(&mut self, n: f64) {
        debug_assert!(self.packed.as_num().is_some() && !n.is_nan());
        self.packed = PackedValue(n.to_bits());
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
            let flags = self.meta & PROP_FLAG_MASK;
            self.meta = Accessors::boxed(Some(g), None) | flags;
        }
    }
    pub(crate) fn set_setter(&mut self, s: Option<Value>) {
        if let Some(a) = self.accessors_mut() {
            a.set = s;
        } else if let Some(s) = s {
            let flags = self.meta & PROP_FLAG_MASK;
            self.meta = Accessors::boxed(None, Some(s)) | flags;
        }
    }
    /// Drop the accessor pair (used when a define converts an accessor back to a data property).
    pub(crate) fn clear_accessors(&mut self) {
        let ptr = self.meta & !PROP_FLAG_MASK;
        if ptr != 0 {
            unsafe { drop_accessors(ptr) };
            self.meta &= PROP_FLAG_MASK;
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

pub(crate) mod gc_edges;
mod heap;
pub(crate) mod memwalk;
/// The widest inline slot class (see [`Props::fast_template`]).
pub(crate) use heap::{CLASS_NAMES as SLOT_CLASS_NAMES, INLINE_PROPS_WIDE};
mod props;
pub(crate) use props::FnMaps;
pub use props::Props;
pub(crate) use props::{bump_proto_epoch, fn_key, proto_epoch, shape_table_census};

/// Shared shapes alive in the shape table (for the memory report).
pub(crate) fn shape_count() -> usize {
    shape_table_census().shapes
}
pub(crate) use props::{MIRROR_ALL_I32, MIRROR_HOLE, MIRROR_OK, jit_props_layout};
pub(crate) use props::{intern_key, jit_shared_shape, key_value, proto_epoch_addr};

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
    if !bytes[1..].iter().all(u8::is_ascii_digit) {
        return None;
    }
    k.parse::<u32>().ok().filter(|&n| n != u32::MAX)
}

/// Convenience: define a plain own data property by key/value.
pub fn set_data(obj: &Gc, key: &str, value: Value) {
    obj.borrow_mut().props.insert(key, Property::plain(value));
}

/// Convenience: define a non-enumerable builtin property by key/value.
pub fn set_builtin(obj: &Gc, key: &str, value: Value) {
    obj.borrow_mut().props.insert(key, Property::builtin(value));
}

// ----- layout facts for the optimizing tier's inline reads (`bytecode::jit::layout`) ---------

/// Byte offset of a [`Property`]'s NaN-boxed value word.
pub(crate) const PROPERTY_PACKED_OFFSET: usize = std::mem::offset_of!(Property, packed);
/// Byte offset of a [`Property`]'s flag / accessor-pointer word.
pub(crate) const PROPERTY_META_OFFSET: usize = std::mem::offset_of!(Property, meta);

/// An Array's own `length` data property (writable, non-enumerable, non-configurable).
#[inline]
fn array_length(len: usize) -> Property {
    Property::data(Value::Num(len as f64), true, false, false)
}
