//! Heap objects: one payload type ([`Obj`]) for every CIL object kind, allocated in the shared
//! `lumen_vm` heap of the current thread and collected by the shared cycle collector.
//!
//! # Managed objects
//!
//! A managed object is laid out as CoreCLR's managed code sees it. The payload is
//!
//! ```text
//! +0   u32 collector scratch        (the sync block word's place)
//! +4   u32 sync word                (hash code, EXTERNAL bit)
//! +8   MethodTable*                 <- the reference (what `Value::Obj` stands for)
//! +16  fields | [u32 len][u32 pad][elements] | [i32 len][chars]    (the body)
//! ```
//!
//! so a reference is the address of the `MethodTable*` word, instance fields start at
//! `reference + 8` (CoreLib's `RawData.Data`) and arrays and strings have the layouts
//! `RawArrayData` and `string` declare. The body is inline in the slot (the slab's slot classes
//! are the inline tails); a body that does not fit the largest class is allocated outside and
//! the slot holds its pointer where the body would start (`EXTERNAL`): [`Obj::body`] hides
//! the difference.
//!
//! References stored in a body are the managed addresses (`box address + 16`) of counted
//! objects: a store counts the new target and releases the old one, a load counts the loaded
//! handle. The collector finds them through the type's [`RefMap`](crate::types::method_table::RefMap).
//!
//! # Other kinds
//!
//! Method values, native values and captured-variable cells have a null method table and keep
//! their [`ObjData`] behind a pointer at the start of the body.

use std::alloc::Layout;
use std::cell::{Cell, OnceCell};
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use lumen_vm::bytecode::Closure;
use lumen_vm::collect::{collect, CollectHost, Stats};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Visitor};

use crate::runtime::Runtime;
use crate::types::method_table::Shape;
use crate::types::{MethodId, MethodTable, Store, TypeId};
use crate::value::Value;

/// A native: the arguments (`this` first for instance methods). Void natives return `Null`.
pub type NativeEntry = fn(&mut Runtime, &[Value]) -> Result<Value, Value>;

/// A managed method as a callable value. The closure is built the first time the method is
/// called (translation is lazy); until then the value is `Callee::Other` and `call_other`
/// translates it and retries.
pub struct MethodFn {
    pub method: MethodId,
    closure: OnceCell<Closure<Runtime>>,
    /// The version calls run once the method is hot (`Lang::set_better`).
    better: OnceCell<Closure<Runtime>>,
    /// The closure calls run: one of the two above, or null before the method is translated.
    run: Cell<*const Closure<Runtime>>,
    /// An async method's own body (as its async callers run it) rather than its Task-returning
    /// entry (`async_rt`).
    pub body: bool,
}

impl MethodFn {
    pub fn new(method: MethodId, body: bool) -> Self {
        MethodFn { method, closure: OnceCell::new(), better: OnceCell::new(), run: Cell::new(std::ptr::null()), body }
    }

    /// The closure calls run, once the method is translated.
    #[inline(always)]
    pub fn closure(&self) -> Option<&Closure<Runtime>> {
        // SAFETY: null, or a set cell of this object: those never change until `clear`, which
        // needs the object exclusively. The object does not move.
        unsafe { self.run.get().as_ref() }
    }

    pub fn set_closure(&self, c: Closure<Runtime>) {
        if self.closure.set(c).is_ok() {
            self.run.set(self.closure.get().map_or(std::ptr::null(), |c| c));
        }
    }

    /// Calls run `c` from now on; frames already running keep their closure.
    pub fn set_better(&self, c: Closure<Runtime>) {
        if self.better.set(c).is_ok() {
            self.run.set(self.better.get().map_or(std::ptr::null(), |c| c));
        }
    }

    fn closures(&self) -> impl Iterator<Item = &Closure<Runtime>> {
        self.closure.get().into_iter().chain(self.better.get())
    }

    fn clear(&mut self) {
        self.run.set(std::ptr::null());
        self.closure.take();
        self.better.take();
    }
}

pub struct NativeFn {
    pub f: NativeEntry,
    pub name: Rc<str>,
}

/// A closure the runtime made itself (an async continuation, a thread start): callable like a
/// function, with the call's arguments.
pub type OpFn = dyn Fn(&mut Runtime, &[Value]) -> Result<Value, Value>;

pub enum ObjData {
    Method(MethodFn),
    Native(NativeFn),
    Cell(Value),
    /// A static field whose address has escaped to managed code.
    Static(StaticSlot),
    /// Distinct owners of interior pointers in a shared pin register.
    Pins(Box<PinSet>),
    /// The stack trace an exception carries in its `_stackTrace` field (`exceptions.rs`).
    Trace(Vec<crate::exceptions::TraceFrame>),
    Op(Rc<OpFn>),
}

/// Addressable statics use field storage, not a byte inside a tagged Value.
/// A narrow store must change only the declared width. A reference word
/// owns a strong count even when the last write was through a managed ref.
pub struct StaticSlot {
    word: Cell<u64>,
    store: Store,
}

impl StaticSlot {
    pub(crate) fn new(store: Store, value: &Value) -> Self {
        debug_assert_ne!(store, Store::Struct);
        let slot = Self { word: Cell::new(0), store };
        slot.set(value);
        slot
    }

    pub(crate) fn address(&self) -> usize {
        self.word.as_ptr() as usize
    }

    pub(crate) fn get(&self) -> Value {
        // SAFETY: the initialized word holds exactly one field of this kind.
        unsafe { crate::corelib::mem::load(self.address(), self.store) }
    }

    pub(crate) fn set(&self, value: &Value) {
        // SAFETY: the field is writable and at most eight bytes wide.
        unsafe { crate::corelib::mem::store(self.address(), self.store, value) };
    }

    fn clear(&self) {
        if self.store == Store::Ref {
            let w = self.word.replace(0) as usize;
            if w != 0 {
                // SAFETY: take the count previously owned by the word.
                unsafe { release_word(w) };
            }
        }
    }
}

impl Drop for StaticSlot {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Keep one count per distinct object. The index never outlives the strong
/// handles and the vector allows incremental tracing from a saved index.
#[derive(Default)]
pub struct PinSet {
    owners: Vec<Gc<Obj>>,
    addresses: HashSet<usize>,
}

impl PinSet {
    fn insert(&mut self, owner: &Gc<Obj>) {
        if self.addresses.insert(Gc::as_ptr(owner) as usize) {
            self.owners.push(owner.clone());
        }
    }

    fn extend(&mut self, owner: &Gc<Obj>) {
        let obj = owner.borrow();
        if !obj.is_managed() {
            if let ObjData::Pins(set) = obj.data() {
                for g in &set.owners {
                    self.insert(g);
                }
                return;
            }
        }
        self.insert(owner);
    }
}

/// Repeated visits to a site can leave multiple live interior pointers.
/// Keep the common case of one object allocation-free, then accumulate
/// owners in a counted, traceable VM object rather than replacing a root.
pub(crate) fn pin_union(old: &Value, incoming: &Value) -> Value {
    let Value::Obj(next) = incoming else { return old.clone() };
    let Value::Obj(prior) = old else { return incoming.clone() };
    if Gc::ptr_eq(prior, next) {
        return old.clone();
    }
    if !prior.borrow().is_managed() {
        if let ObjData::Pins(set) = prior.borrow_mut().data_mut() {
            set.extend(next);
            return old.clone();
        }
    }
    let mut set = Box::<PinSet>::default();
    set.extend(prior);
    set.extend(next);
    Value::Obj(alloc(NO_TYPE, ObjData::Pins(set)))
}

/// The type handle of objects that are not instances of a managed type (functions, cells).
pub const NO_TYPE: TypeId = TypeId(u32::MAX);

/// `sync` bit: the body lives outside the slot, behind the pointer at the start of the body.
pub(crate) const SYNC_OFFSET: usize = GcBox::<Obj>::VALUE_OFFSET + std::mem::offset_of!(Obj, sync);
pub(crate) const EXTERNAL: u32 = 1 << 31;
/// `sync` bits holding the identity hash code (0: not assigned yet).
const HASH_MASK: u32 = 0x03ff_ffff;

/// Bytes between a box address and the managed reference to its object.
pub const REF_BIAS: usize = GcBox::<Obj>::VALUE_OFFSET + 8;

#[repr(C)]
pub struct Obj {
    scratch: GcScratch,
    sync: Cell<u32>,
    /// The method table word; the managed reference is this field's address.
    pub mt: *const MethodTable,
    // CoreLib reads an eight-byte MethodTable word even on wasm32.
    mt_high: [u8; 8 - size_of::<usize>()],
}

const BOX_BYTES: usize = std::mem::size_of::<GcBox<Obj>>();
const _: () = assert!(BOX_BYTES == REF_BIAS + 8);

/// Slot sizes (box included): the inline body of an object is the slot minus [`BOX_BYTES`].
pub const SLOT_CLASSES: [usize; 8] = [BOX_BYTES, 32, 48, 64, 96, 160, 288, 544];

// Report the managed layout, including the sync word and eight-byte
// alignment. Slab padding, the VM's reference counter and native bookkeeping
// are not part of a managed object. A large external body is counted once.
thread_local! {
    static THREAD_ALLOCATED: Cell<u64> = const { Cell::new(0) };
}
static TOTAL_ALLOCATED: AtomicU64 = AtomicU64::new(0);
static LIVE_BYTES: AtomicU64 = AtomicU64::new(0);

#[inline]
fn managed_size(data_off: usize, body_bytes: usize) -> u64 {
    (8 + data_off as u64 + body_bytes as u64).next_multiple_of(8)
}

#[inline]
fn account_allocation(data_off: usize, body_bytes: usize) {
    let bytes = managed_size(data_off, body_bytes);
    THREAD_ALLOCATED.with(|c| c.set(c.get().wrapping_add(bytes)));
    TOTAL_ALLOCATED.fetch_add(bytes, Relaxed);
    LIVE_BYTES.fetch_add(bytes, Relaxed);
}

pub(crate) fn thread_allocated_bytes() -> i64 {
    THREAD_ALLOCATED.with(Cell::get) as i64
}

/// Managed Thread.Start bodies may run on the waiting caller's host
/// thread. Give each body its own counter, preserving nested callers.
pub(crate) fn enter_managed_thread(bytes: &mut u64) -> impl Drop + '_ {
    struct Restore<'a>(&'a mut u64, u64, std::marker::PhantomData<Rc<()>>);
    impl Drop for Restore<'_> {
        fn drop(&mut self) {
            *self.0 = THREAD_ALLOCATED.with(|c| c.replace(self.1));
        }
    }
    let previous = THREAD_ALLOCATED.with(|c| c.replace(*bytes));
    Restore(bytes, previous, std::marker::PhantomData)
}

pub(crate) fn total_allocated_bytes() -> i64 {
    TOTAL_ALLOCATED.load(Relaxed) as i64
}

pub(crate) fn live_bytes() -> i64 {
    LIVE_BYTES.load(Relaxed) as i64
}

/// The CIL payload reserves the VM's per-box flag for literal storage.
/// A frozen string has no outgoing references and its intern table keeps
/// it alive. It does not participate in this heap's cycle counts or marks.
#[inline]
pub(crate) fn frozen(object: &GcBox<Obj>) -> bool {
    cfg!(feature = "frozen-literals") && object.flagged()
}

#[inline]
fn edge<V: Visitor<Obj>>(object: &GcBox<Obj>, v: &mut V) {
    if !frozen(object) {
        v.strong(object);
    }
}

#[inline]
fn val<V: Visitor<Obj>>(x: &Value, v: &mut V) {
    match x {
        Value::Obj(g) | Value::Func(g) | Value::Cell(g) => edge(g, v),
        _ => {}
    }
}

#[inline(always)]
fn box_of(word: usize) -> *const GcBox<Obj> {
    (word - REF_BIAS) as *const GcBox<Obj>
}

/// The managed reference word of a value (0 for null).
#[inline(always)]
pub fn ref_word(v: &Value) -> usize {
    match v {
        Value::Obj(g) => Gc::as_ptr(g) as usize + REF_BIAS,
        _ => 0,
    }
}

/// Count one more owner of the object a non-zero reference word names.
///
/// # Safety
/// `w` is the reference word of a live object.
#[inline(always)]
pub unsafe fn retain_word(w: usize) {
    Gc::increment_strong_count(box_of(w));
}

/// Drop one owner of the object a non-zero reference word names.
///
/// # Safety
/// `w` is the reference word of an object the caller owns a count of.
#[inline(always)]
pub unsafe fn release_word(w: usize) {
    Gc::decrement_strong_count(box_of(w));
}

/// A counted handle for a reference word read from a body (null for 0).
///
/// # Safety
/// `w` is 0 or the reference word of a live object.
#[inline(always)]
pub unsafe fn value_of_word(w: usize) -> Value {
    if w == 0 {
        Value::Null
    } else {
        debug_assert!(w.is_multiple_of(8) && w > 4096, "bad reference word {w:#x}");
        Gc::increment_strong_count(box_of(w));
        Value::Obj(Gc::from_raw(box_of(w)))
    }
}

/// The object a reference word names, without counting it.
///
/// # Safety
/// `w` is the reference word of a live object that outlives `'a`.
#[inline(always)]
pub unsafe fn obj_of_word<'a>(w: usize) -> &'a Obj {
    &*(*box_of(w)).as_ptr()
}

impl Obj {
    #[inline(always)]
    pub fn ref_addr(&self) -> usize {
        &self.mt as *const *const MethodTable as usize
    }

    #[inline(always)]
    pub fn is_managed(&self) -> bool {
        !self.mt.is_null()
    }

    #[inline(always)]
    pub fn method_table(&self) -> &MethodTable {
        // SAFETY: managed objects point at the leaked record of their type.
        unsafe { &*self.mt }
    }

    /// The type of a managed object ([`NO_TYPE`] for the other kinds).
    #[inline]
    pub fn type_id(&self) -> TypeId {
        if self.mt.is_null() {
            NO_TYPE
        } else {
            TypeId(self.method_table().type_id)
        }
    }

    #[inline(always)]
    fn external(&self) -> bool {
        self.sync.get() & EXTERNAL != 0
    }

    #[inline(always)]
    fn tail(&self) -> *mut u8 {
        (self.ref_addr() + 8) as *mut u8
    }

    /// The address of the first byte of the body: fields of an object, value of a box,
    /// elements of an array, chars of a string.
    #[inline(always)]
    pub fn body(&self) -> *mut u8 {
        let d = self.method_table().data_off as usize;
        if self.external() {
            // SAFETY: an external body's pointer sits at the 8-aligned end of the header words.
            unsafe { *((self.ref_addr() + ((d + 7) & !7)) as *const *mut u8) }
        } else {
            (self.ref_addr() + d) as *mut u8
        }
    }

    /// The `length` word of an array or string.
    #[inline(always)]
    pub fn len(&self) -> usize {
        // SAFETY: arrays and strings have their length at `reference + 8`.
        unsafe { *((self.ref_addr() + 8) as *const u32) as usize }
    }

    #[inline(always)]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The address of byte `off` of the object as CoreLib addresses it (`off` counts from the
    /// reference, so the first field is at 8).
    #[inline(always)]
    pub fn at(&self, off: usize) -> *mut u8 {
        if self.external() {
            let d = self.method_table().data_off as usize;
            // Array lengths, bounds and string lengths stay in the inline header.
            if off < d {
                return (self.ref_addr() + off) as *mut u8;
            }
            // SAFETY: the remaining offset is relative to the external body.
            unsafe { self.body().add(off - d) }
        } else {
            (self.ref_addr() + off) as *mut u8
        }
    }

    /// The identity hash code (`RuntimeHelpers.GetHashCode`), assigned on first use.
    pub fn hash_code(&self) -> i32 {
        let s = self.sync.get();
        if s & HASH_MASK != 0 {
            return (s & HASH_MASK) as i32;
        }
        let mut h = (self.ref_addr() >> 4) as u32;
        h = (h ^ (h >> 15)).wrapping_mul(0x2c1b_3c6d);
        h = (h ^ (h >> 12)).wrapping_mul(0x297a_2d39);
        h = (h ^ (h >> 15)) & HASH_MASK;
        let h = h.max(1);
        self.sync.set(s | h);
        h as i32
    }

    pub fn data(&self) -> &ObjData {
        debug_assert!(!self.is_managed());
        // SAFETY: special objects hold a leaked `Box<ObjData>` at the start of the tail.
        unsafe { &**(self.tail() as *const *const ObjData) }
    }

    pub fn data_mut(&mut self) -> &mut ObjData {
        debug_assert!(!self.is_managed());
        // SAFETY: as for `data`; the `&mut self` borrow is exclusive.
        unsafe { &mut **(self.tail() as *const *mut ObjData) }
    }

    /// Bytes of the body, from the method table and the length word.
    fn body_len(&self) -> usize {
        let mt = self.method_table();
        match mt.shape {
            Shape::SzArray | Shape::MdArray => self.len() * mt.component_size(),
            Shape::String => (self.len() + 1) * 2,
            _ => (mt.base_size as usize).saturating_sub(16),
        }
    }

    /// Calls `f` with the address of each reference word in the body from element `from`
    /// (arrays) on, for at most `limit` elements; returns the element to resume at.
    fn for_each_ref(&self, from: usize, limit: usize, mut f: impl FnMut(*mut usize)) -> Option<usize> {
        let mt = self.method_table();
        let offs = mt.ref_offsets();
        if offs.is_empty() {
            return None;
        }
        let body = self.body();
        match mt.shape {
            Shape::Object | Shape::Boxed => {
                lumen_vm::collect::trace_slice(offs.iter(), from, limit, |&o| {
                    f(unsafe { body.add(o as usize) } as *mut usize);
                })
            }
            Shape::SzArray | Shape::MdArray => {
                let n = self.len();
                let stride = mt.component_size();
                let end = from.saturating_add(limit).min(n);
                for i in from..end {
                    for &o in offs {
                        f(unsafe { body.add(i * stride + o as usize) } as *mut usize);
                    }
                }
                (end < n).then_some(end)
            }
            _ => None,
        }
    }

    /// Count one more owner of every object the body refers to (after the body was copied
    /// from another object).
    pub fn retain_refs(&self) {
        self.for_each_ref(0, usize::MAX, |p| unsafe {
            let w = *p;
            if w != 0 {
                Gc::increment_strong_count(box_of(w));
            }
        });
    }

    /// Size in bytes of the body.
    pub fn body_size(&self) -> usize {
        self.body_len()
    }

    /// Release every reference the body holds, zeroing the words.
    fn release_refs(&self) {
        self.for_each_ref(0, usize::MAX, |p| unsafe {
            let w = *p;
            if w != 0 {
                *p = 0;
                Gc::decrement_strong_count(box_of(w));
            }
        });
    }
}

impl Drop for Obj {
    fn drop(&mut self) {
        if self.mt.is_null() {
            // SAFETY: the pointer came from `Box::into_raw` in `alloc` and is dropped once.
            unsafe {
                let p = *(self.tail() as *const *mut ObjData);
                if !p.is_null() {
                    drop(Box::from_raw(p));
                }
            }
            return;
        }
        let n = self.body_len();
        LIVE_BYTES.fetch_sub(managed_size(self.method_table().data_off as usize, n), Relaxed);
        self.release_refs();
        if self.external() {
            // SAFETY: the external body was allocated with this layout in `alloc_body`.
            unsafe { std::alloc::dealloc(self.body(), Layout::from_size_align_unchecked(n.max(8), 8)) };
        }
    }
}

// SAFETY: `scratch` is a `GcScratch` field; the slot classes are multiples of the box alignment
// and at least the size of the box.
unsafe impl GcPayload for Obj {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Obj, scratch);
    const SLOT_SIZES: &'static [usize] = &SLOT_CLASSES;

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if self.mt.is_null() {
            match self.data() {
                ObjData::Method(m) => {
                    // A shared prototype owns one count per constant across
                    // all its closures. Keep that count external while shared.
                    let values = m.closures().flat_map(|c| {
                        let constants = if Rc::strong_count(&c.proto) == 1 {
                            &c.proto.consts[..]
                        } else {
                            &[]
                        };
                        c.upvals.iter().chain(constants)
                    });
                    return lumen_vm::collect::trace_slice(values, from, limit, |x| val(x, v));
                }
                ObjData::Native(_) | ObjData::Op(_) | ObjData::Trace(_) => {}
                ObjData::Cell(x) => val(x, v),
                ObjData::Static(slot) => {
                    if slot.store == Store::Ref && slot.word.get() != 0 {
                        // SAFETY: this reference word holds one strong count.
                        edge(unsafe { &*box_of(slot.word.get() as usize) }, v);
                    }
                }
                ObjData::Pins(set) => {
                    return lumen_vm::collect::trace_slice(set.owners.iter(), from, limit, |g| edge(g, v));
                }
            }
            return None;
        }
        self.for_each_ref(from, limit, |p| {
            let w = unsafe { *p };
            if w != 0 {
                edge(unsafe { &*box_of(w) }, v);
            }
        })
    }

    fn clear(&mut self) {
        if self.mt.is_null() {
            match self.data_mut() {
                ObjData::Method(m) => m.clear(),
                ObjData::Native(_) => {}
                ObjData::Op(f) => *f = Rc::new(|_, _| Ok(Value::Null)),
                ObjData::Cell(x) => *x = Value::Null,
                ObjData::Static(slot) => slot.clear(),
                ObjData::Pins(set) => {
                    set.addresses.clear();
                    set.owners.clear();
                }
                ObjData::Trace(t) => t.clear(),
            }
        } else {
            self.release_refs();
        }
    }

    fn sweep_weak(&mut self, _is_garbage: impl FnMut(&GcBox<Self>) -> bool) {}
}

// SAFETY: every managed reference word owns a count. Methods report their
// own upvalues and unique constants. Native closures keep counted roots.
// Pin sets trace each strong count once and only append while reachable.
unsafe impl lumen_vm::collect::compact::Counted for Obj {
    fn trace_bound(&self) -> usize {
        if !self.is_managed() {
            if let ObjData::Pins(set) = self.data() {
                return set.owners.len();
            }
        }
        usize::MAX
    }
}

impl lumen_vm::collect::compact::ThreadHeap for Obj {
    fn with_heap<R>(f: impl FnOnce(&Heap<Self>) -> R) -> R {
        CilHeap::with(|s| f(&s.heap))
    }
}

pub struct HeapState {
    pub heap: Heap<Obj>,
}

#[allow(clippy::arc_with_non_send_sync)]
fn new_heap_state() -> std::sync::Arc<HeapState> {
    std::sync::Arc::new(HeapState {
        // SAFETY: the heap lives in the `Arc` before it allocates.
        heap: unsafe { Heap::new() },
    })
}

lumen_vm::thread_state! {
    /// The current thread's CIL heap.
    pub struct CilHeap: HeapState = new_heap_state();
}

fn class_for(tail_bytes: usize) -> Option<usize> {
    let bytes = BOX_BYTES.checked_add(tail_bytes)?;
    SLOT_CLASSES.iter().position(|&s| s >= bytes)
}

/// A zeroed slot of class `class` holding an object with method table `mt`.
fn alloc_slot(class: usize, mt: *const MethodTable) -> Gc<Obj> {
    try_alloc_slot(class, mt).unwrap_or_else(|| std::alloc::handle_alloc_error(Layout::new::<GcBox<Obj>>()))
}

fn try_alloc_slot(class: usize, mt: *const MethodTable) -> Option<Gc<Obj>> {
    CilHeap::with(|s| try_alloc_slot_in(&s.heap, class, mt))
}

fn try_alloc_slot_in(heap: &Heap<Obj>, class: usize, mt: *const MethodTable) -> Option<Gc<Obj>> {
    let p = heap.try_alloc(class, usize::MAX).ok()?;
    // SAFETY: `p` is a fresh slot of `SLOT_CLASSES[class]` bytes. The box is
    // written whole before anything observes it, and the tail is zeroed.
    unsafe {
        p.write(GcBox::new(Obj { scratch: GcScratch::new(), sync: Cell::new(0), mt, mt_high: Default::default() }));
        let tail = (p as *mut u8).add(BOX_BYTES);
        std::ptr::write_bytes(tail, 0, SLOT_CLASSES[class] - BOX_BYTES);
        Some(Gc::from_raw(p))
    }
}

/// A function, native or cell object.
pub fn alloc(_ty: TypeId, data: ObjData) -> Gc<Obj> {
    let g = alloc_slot(1, std::ptr::null());
    // SAFETY: the tail of a class-1 slot holds exactly the pointer.
    unsafe { *(Gc::as_ptr(&g).cast::<u8>().add(BOX_BYTES) as *mut *mut ObjData) = Box::into_raw(Box::new(data)) };
    g
}

/// An object whose body starts `data_off` bytes after the reference and is `body_bytes` long,
/// in the smallest slot that holds it, or with the body outside the slot when it does not fit.
fn alloc_body(mt: *const MethodTable, data_off: usize, body_bytes: usize) -> Gc<Obj> {
    try_alloc_body(mt, data_off, body_bytes).unwrap_or_else(|| std::alloc::handle_alloc_error(Layout::new::<GcBox<Obj>>()))
}

fn try_alloc_body(mt: *const MethodTable, data_off: usize, body_bytes: usize) -> Option<Gc<Obj>> {
    if let Some(class) = class_for((data_off - 8).checked_add(body_bytes)?) {
        let g = try_alloc_slot(class, mt)?;
        account_allocation(data_off, body_bytes);
        return Some(g);
    }
    let ptr_off = (data_off + 7) & !7;
    let class = class_for(ptr_off)?;
    let layout = Layout::from_size_align(body_bytes.max(8), 8).ok()?;
    // Allocate the body first. Dropping a partial object would trace fields
    // outside the header before the external storage had been installed.
    let body = unsafe { std::alloc::alloc_zeroed(layout) };
    if body.is_null() {
        return None;
    }
    let Some(g) = try_alloc_slot(class, mt) else {
        // SAFETY: no object owns this allocation yet.
        unsafe { std::alloc::dealloc(body, layout) };
        return None;
    };
    // SAFETY: the pointer goes where `Obj::body` expects it, in the slot's zeroed tail.
    unsafe {
        let obj = &*(*Gc::as_ptr(&g)).as_ptr();
        *((obj.ref_addr() + ptr_off) as *mut *mut u8) = body;
        obj.sync.set(obj.sync.get() | EXTERNAL);
    }
    account_allocation(data_off, body_bytes);
    Some(g)
}

/// A zeroed instance of the class or box whose record is `mt` (`base_size` counts the sync
/// word, the method table word and the fields).
pub fn alloc_object(mt: &MethodTable) -> Gc<Obj> {
    alloc_body(mt, 8, (mt.base_size as usize).saturating_sub(16))
}

/// A zeroed single-dimensional array of `len` elements.
pub fn alloc_sz_array(mt: &MethodTable, len: usize) -> Gc<Obj> {
    try_alloc_sz_array(mt, len).unwrap_or_else(|| std::alloc::handle_alloc_error(Layout::new::<GcBox<Obj>>()))
}

pub(crate) fn try_alloc_sz_array(mt: &MethodTable, len: usize) -> Option<Gc<Obj>> {
    let word = u32::try_from(len).ok()?;
    let g = try_alloc_body(mt, 16, len.checked_mul(mt.component_size())?)?;
    // SAFETY: the length word is inline in every array.
    unsafe { *((Gc::as_ptr(&g).cast::<u8>().add(REF_BIAS + 8)) as *mut u32) = word };
    Some(g)
}

/// A zeroed multi-dimensional array: `dims` are the lengths, `bounds` the lower bounds.
pub fn alloc_md_array(mt: &MethodTable, dims: &[u32], bounds: &[i32]) -> Gc<Obj> {
    try_alloc_md_array(mt, dims, bounds).unwrap_or_else(|| std::alloc::handle_alloc_error(Layout::new::<GcBox<Obj>>()))
}

pub(crate) fn try_alloc_md_array(mt: &MethodTable, dims: &[u32], bounds: &[i32]) -> Option<Gc<Obj>> {
    let total = dims.iter().try_fold(1u32, |n, &d| n.checked_mul(d))?;
    let rank = dims.len();
    if rank != usize::from(mt.rank) || rank == 0 || rank > 32 {
        return None;
    }
    let g = try_alloc_body(mt, 16 + 8 * rank, (total as usize).checked_mul(mt.component_size())?)?;
    // SAFETY: the header words are inline.
    unsafe {
        let base = Gc::as_ptr(&g).cast::<u8>().add(REF_BIAS);
        *(base.add(8) as *mut u32) = total;
        for (i, &d) in dims.iter().enumerate() {
            *(base.add(16 + 4 * i) as *mut u32) = d;
            *(base.add(16 + 4 * rank + 4 * i) as *mut i32) = bounds.get(i).copied().unwrap_or(0);
        }
    }
    Some(g)
}

/// A string of `len` chars, all zero (and the terminating NUL).
pub fn alloc_string(mt: &MethodTable, len: usize) -> Gc<Obj> {
    debug_assert_eq!(mt.shape, Shape::String);
    string_length(alloc_body(mt, 12, (len + 1) * 2), len)
}

fn string_length(g: Gc<Obj>, len: usize) -> Gc<Obj> {
    // SAFETY: the length word of a fresh string is inline.
    unsafe { *((Gc::as_ptr(&g).cast::<u8>().add(REF_BIAS + 8)) as *mut u32) = len as u32 };
    g
}

/// Non-collectible inline string literals have no edges to trace. Keep
/// their slabs outside cycle collection, with the same counted handles
/// and layout as ordinary strings. A runtime with no literals pays for
/// no slabs. Larger strings stay on the ordinary allocation path.
#[cfg(feature = "frozen-literals")]
#[derive(Default)]
pub(super) struct FrozenStrings(OnceCell<Box<Heap<Obj>>>);

#[cfg(feature = "frozen-literals")]
impl FrozenStrings {
    pub(super) fn try_alloc(&self, mt: &MethodTable, len: usize) -> Option<Gc<Obj>> {
        debug_assert_eq!(mt.shape, Shape::String);
        let bytes = len.checked_add(1)?.checked_mul(2)?;
        let class = class_for(4usize.checked_add(bytes)?)?;
        // SAFETY: a boxed heap keeps a stable address. No allocation can
        // occur before it is in the box. Slabs detach on runtime teardown.
        let heap = self.0.get_or_init(|| Box::new(unsafe { Heap::new() }));
        let g = try_alloc_slot_in(heap, class, mt)?;
        g.set_flag();
        // GC.GetTotalMemory includes the live storage, even though no
        // thread allocated these bytes from the managed application heap.
        LIVE_BYTES.fetch_add(managed_size(12, bytes), Relaxed);
        Some(string_length(g, len))
    }
}

/// The payload of `g`, without a borrow guard.
///
/// # Safety
/// No mutable borrow of the object is live while the reference is used.
#[inline(always)]
pub unsafe fn payload(g: &Gc<Obj>) -> &Obj {
    &*(**g).as_ptr()
}

#[derive(Default)]
pub struct CilCollect;

impl CollectHost<Obj> for CilCollect {}

/// Run the shared cycle collector over the current thread's heap.
pub fn collect_garbage() -> Stats {
    CilHeap::with(|s| collect(&s.heap, &mut CilCollect))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::method_table::flags;

    #[test]
    fn count_managed_layouts_only_after_successful_allocation() {
        let object = Box::leak(MethodTable::new(0, 0, 24));
        let string = Box::leak(MethodTable::new(1, flags::HAS_COMPONENT_SIZE | 2, 22));
        string.data_off = 12;
        string.shape = Shape::String;
        let matrix = Box::leak(MethodTable::new(2, flags::HAS_COMPONENT_SIZE | 4, 40));
        matrix.shape = Shape::MdArray;
        matrix.rank = 2;
        matrix.data_off = 32;
        let start = thread_allocated_bytes();
        let _cell = alloc(NO_TYPE, ObjData::Cell(Value::Null));
        assert!(try_alloc_md_array(matrix, &[u32::MAX, 2], &[]).is_none());
        assert_eq!(thread_allocated_bytes(), start);
        let values = (alloc_object(object), alloc_string(string, 5), alloc_md_array(matrix, &[2, 3], &[]));
        let end = start + 24 + 32 + 64;
        assert_eq!(thread_allocated_bytes(), end);
        drop(values);
        assert_eq!(thread_allocated_bytes(), end);
        assert!(total_allocated_bytes() >= end);
    }

    #[cfg(feature = "frozen-literals")]
    #[test]
    fn frozen_literals_have_separate_storage_and_regular_counted_lifetimes() {
        let mt = Box::leak(MethodTable::new(1, flags::HAS_COMPONENT_SIZE | 2, 22));
        mt.data_off = 12;
        mt.shape = Shape::String;
        let literals = FrozenStrings::default();
        assert!(literals.try_alloc(mt, usize::MAX).is_none());
        assert!(literals.try_alloc(mt, SLOT_CLASSES[7]).is_none());
        assert!(literals.0.get().is_none());
        let before = thread_allocated_bytes();
        let g = literals.try_alloc(mt, 3).unwrap();
        assert_eq!(thread_allocated_bytes(), before);
        assert!(literals.0.get().unwrap().owns(&g));
        assert!(frozen(&g));
        let ordinary = alloc_string(mt, 3);
        assert_eq!(thread_allocated_bytes(), before + 32);
        assert!(!frozen(&ordinary));
        CilHeap::with(|state| {
            assert!(state.heap.owns(&ordinary));
            assert!(!state.heap.owns(&g));
        });
        let holder = alloc(NO_TYPE, ObjData::Cell(Value::Obj(g.clone())));
        for _ in 0..3 {
            collect_garbage();
            assert_eq!(g.gc_refs(), 0);
            assert!(!g.gc_marked());
        }
        let weak = Gc::downgrade(&g);
        drop(literals);
        drop(g);
        assert!(weak.upgrade().is_some());
        drop(holder);
        assert!(weak.upgrade().is_none());
    }

    #[test]
    fn managed_thread_allocations_are_separate_from_the_waiting_caller() {
        let mt = Box::leak(MethodTable::new(0, 0, 24));
        let start = thread_allocated_bytes();
        let total = total_allocated_bytes();
        let mut bytes = 0;
        {
            let _thread = enter_managed_thread(&mut bytes);
            assert_eq!(thread_allocated_bytes(), 0);
            let _first = alloc_object(mt);
            {
                let mut nested = 0;
                let _nested = enter_managed_thread(&mut nested);
                let _second = alloc_object(mt);
                assert_eq!(thread_allocated_bytes(), 24);
            }
            assert_eq!(thread_allocated_bytes(), 24);
        }
        assert_eq!(bytes, 24);
        {
            let _resume = enter_managed_thread(&mut bytes);
            assert_eq!(thread_allocated_bytes(), 24);
        }
        assert_eq!(thread_allocated_bytes(), start);
        assert!(total_allocated_bytes() >= total + 48);
    }

    #[test]
    fn static_slots_reload_the_declared_width_and_release_reference_words() {
        let short = StaticSlot::new(Store::I2, &Value::i4(-1));
        // SAFETY: this is the same address exposed by ldsflda for a short.
        unsafe { crate::corelib::mem::write(short.address(), 42_i16) };
        assert_eq!(short.get().as_i4(), Some(42));
        let mt = Box::leak(MethodTable::new(0, 0, 24));
        let g = alloc_object(mt);
        let slot = StaticSlot::new(Store::Ref, &Value::Obj(g.clone()));
        assert_eq!(Gc::strong_count(&g), 2);
        slot.set(&Value::Null);
        assert_eq!(Gc::strong_count(&g), 1);
        // SAFETY: a managed reference is written through a ref object.
        unsafe { crate::corelib::mem::store(slot.address(), Store::Ref, &Value::Obj(g.clone())) };
        assert_eq!(Gc::strong_count(&g), 2);
        drop(slot);
        assert_eq!(Gc::strong_count(&g), 1);
    }

    #[test]
    fn grouped_pins_deduplicate_and_release_counted_owners() {
        let mt = Box::leak(MethodTable::new(0, 0, 24));
        let first = alloc_object(mt);
        let other = alloc_object(mt);
        let start = thread_allocated_bytes();
        let mut group = Value::Null;
        for _ in 0..64 {
            group = pin_union(&group, &Value::Obj(first.clone()));
            group = pin_union(&group, &Value::Obj(other.clone()));
        }
        assert_eq!(Gc::strong_count(&first), 2);
        assert_eq!(Gc::strong_count(&other), 2);
        assert_eq!(thread_allocated_bytes(), start);
        collect_garbage();
        assert_eq!(Gc::strong_count(&first), 2);
        drop(group);
        assert_eq!(Gc::strong_count(&first), 1);
        assert_eq!(Gc::strong_count(&other), 1);
    }
}

