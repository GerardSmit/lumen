//! Object model: values, heap objects and their payloads.

use crate::bytecode::Code;
use crate::dict::PyDict;
use crate::pyint::BigInt;
use crate::vm::{Frame, Interp};
pub use lumen_common::buffer::ByteStore;
use std::cell::{Cell, RefCell};
use lumen_vm::string::index::{CodePoints, PosIndex};
use lumen_vm::collect::generations::GenSlot;
use lumen_vm::heap::{Gc, GcBox, GcScratch, WeakGc};
use lumen_vm::string::Utf8Str;
use std::rc::Rc;

/// A Python object handle: a counted reference into the interpreter's heap
/// ([`crate::heap::PyHeap`]). It derefs straight to the [`Object`] payload, which is only
/// ever accessed shared (every mutable field is a `Cell` / `RefCell`), as an `Rc<Object>` did.
#[repr(transparent)]
#[derive(Clone)]
pub struct Obj(Gc<Object>);

impl std::ops::Deref for Obj {
    type Target = Object;
    #[inline(always)]
    fn deref(&self) -> &Object {
        self.0.get()
    }
}

impl Obj {
    #[inline(always)]
    pub(crate) fn from_gc(g: Gc<Object>) -> Obj {
        Obj(g)
    }

    #[inline(always)]
    pub fn gc(&self) -> &Gc<Object> {
        &self.0
    }

    /// The heap box (the collector's view of the object).
    #[inline(always)]
    pub fn gc_box(&self) -> &GcBox<Object> {
        &self.0
    }

    #[inline(always)]
    pub fn ptr_eq(a: &Obj, b: &Obj) -> bool {
        Gc::ptr_eq(&a.0, &b.0)
    }

    /// The payload's address: stable for the object's lifetime, usable as an identity.
    #[inline(always)]
    pub fn as_ptr(this: &Obj) -> *const Object {
        this.0.as_ptr()
    }

    #[inline]
    pub fn downgrade(this: &Obj) -> WeakObj {
        WeakObj(Gc::downgrade(&this.0))
    }

    #[inline]
    pub fn strong_count(this: &Obj) -> usize {
        Gc::strong_count(&this.0)
    }

    /// The payload, mutably, when this is the only handle (and no weak one exists).
    #[inline]
    pub fn get_mut(this: &mut Obj) -> Option<&mut Object> {
        Gc::get_mut(&mut this.0).map(GcBox::get_mut)
    }
}

/// A weak [`Obj`]: upgrades while the object is alive.
#[repr(transparent)]
#[derive(Clone, Default)]
pub struct WeakObj(WeakGc<Object>);

impl WeakObj {
    #[inline]
    pub fn new() -> WeakObj {
        WeakObj(WeakGc::new())
    }

    #[inline]
    pub fn upgrade(&self) -> Option<Obj> {
        self.0.upgrade().map(Obj)
    }

    #[inline]
    pub fn strong_count(&self) -> usize {
        self.0.strong_count()
    }

    #[inline]
    pub fn ptr_eq(&self, other: &WeakObj) -> bool {
        self.0.ptr_eq(&other.0)
    }
}

pub type R<T> = Result<T, Obj>;
pub type NativeFn = fn(&mut Interp, &[Value], &[(Obj, Value)]) -> R<Value>;

/// A Python value. The layout follows `lumen_vm::value`'s contract (16 bytes, tag at 0, payload
/// at 8) so the shared loop and its JIT can read it. `Unbound` is the empty value: a local or
/// register that holds nothing yet (never a Python-visible object).
#[derive(Clone, Default)]
#[cfg_attr(target_pointer_width = "64", repr(u8))]
#[cfg_attr(all(target_pointer_width = "32", not(target_arch = "x86")), repr(C, u8))]
#[cfg_attr(target_arch = "x86", repr(C, u64, align(8)))]
pub enum Value {
    #[default]
    Unbound = 0,
    None = 1,
    NotImplemented = 2,
    Ellipsis = 3,
    Bool(bool) = 4,
    Int(i64) = 5,
    Float(f64) = 6,
    Obj(Obj) = 7,
}

// SAFETY: 16 bytes, tag at 0, `i64` / `f64` / handle payloads at 8, `bool` at
// `VALUE_BOOL_OFFSET` (checked below); `Obj` is a one-pointer refcounted `Gc`; tag 0 is `Unbound`.
unsafe impl lumen_vm::value::VmValue for Value {
    const BOOL_TAG: u8 = 4;
}

lumen_vm::assert_value_layout!(Value, num: Value::Float(-1.5), bool: Value::Bool(true));

/// An object's class (`None`: the builtin type implied by its kind), replaceable by `__class__`
/// assignment. Readers borrow it through `Deref`.
pub struct ClsCell(std::cell::UnsafeCell<Option<Obj>>);

impl ClsCell {
    pub fn new(cls: Option<Obj>) -> ClsCell {
        ClsCell(std::cell::UnsafeCell::new(cls))
    }

    /// Replaces the class and returns the old one, which the caller must keep alive for the
    /// rest of the run: a borrow taken before the call may still be read.
    pub fn replace(&self, cls: Option<Obj>) -> Option<Obj> {
        // SAFETY: single-threaded; the slot stays at the same address and the old class
        // outlives every borrow of it (see above).
        unsafe { std::mem::replace(&mut *self.0.get(), cls) }
    }
}

impl std::ops::Deref for ClsCell {
    type Target = Option<Obj>;
    fn deref(&self) -> &Option<Obj> {
        // SAFETY: only `replace` writes, see there.
        unsafe { &*self.0.get() }
    }
}

impl std::ops::DerefMut for ClsCell {
    fn deref_mut(&mut self) -> &mut Option<Obj> {
        self.0.get_mut()
    }
}

impl From<Option<Obj>> for ClsCell {
    fn from(cls: Option<Obj>) -> ClsCell {
        ClsCell::new(cls)
    }
}

pub struct Object {
    /// `None` means the exact builtin type implied by `kind`.
    pub cls: ClsCell,
    pub dict: RefCell<Option<Obj>>,
    /// Lazily assigned identity number; recycled on drop so that short-lived temporaries reuse
    /// ids the way CPython reuses addresses.
    pub id: Cell<u32>,
    pub gc: GcCell,
    pub kind: Kind,
}

/// The collector's per-object state: the place in the generation lists (whose `flags` byte
/// holds `GC_FINALIZED`) and the collector's scratch word.
pub struct GcCell {
    pub slot: GenSlot,
    pub scratch: GcScratch,
}

/// `__del__` / generator finalization already ran (PEP 442: it runs once per object).
pub const GC_FINALIZED: u8 = 1;

impl GcCell {
    pub const fn new() -> GcCell {
        GcCell {
            slot: GenSlot::new(),
            scratch: GcScratch::new(),
        }
    }
}

impl Default for GcCell {
    fn default() -> GcCell {
        GcCell::new()
    }
}

thread_local! {
    static FREE_IDS: RefCell<Vec<u32>> = const { RefCell::new(Vec::new()) };
    static NEXT_ID: Cell<u32> = const { Cell::new(1) };
}

/// The identity numbers this thread has recycled and its next fresh one; they follow the
/// interpreter from thread to thread as the GIL changes hands, so ids stay unique among its
/// live objects.
pub(crate) struct IdState {
    free: Vec<u32>,
    next: u32,
}

pub(crate) fn id_state_take() -> IdState {
    IdState {
        free: FREE_IDS.with(|f| std::mem::take(&mut *f.borrow_mut())),
        next: NEXT_ID.with(|n| n.replace(1)),
    }
}

pub(crate) fn id_state_put(state: IdState) {
    FREE_IDS.with(|f| *f.borrow_mut() = state.free);
    NEXT_ID.with(|n| n.set(state.next));
}

/// Set aside the identity numbers in `taken`, which objects that were loaded have: none is given to another one.
pub(crate) fn claim_ids(taken: &lumen_common::fasthash::FastSet<u32>) {
    FREE_IDS.with(|f| f.borrow_mut().retain(|id| !taken.contains(id)));
    let above = taken.iter().max().map_or(1, |id| id + 1);
    NEXT_ID.with(|n| n.set(n.get().max(above)));
}

/// Give back identity numbers that no object has any more.
pub(crate) fn release_ids(ids: impl Iterator<Item = u32>) {
    FREE_IDS.with(|f| f.borrow_mut().extend(ids));
}

impl Object {
    pub fn identity(&self) -> u32 {
        let cur = self.id.get();
        if cur != 0 {
            return cur;
        }
        let recycled = FREE_IDS.try_with(|f| f.borrow_mut().pop()).ok().flatten();
        let id = recycled.unwrap_or_else(|| {
            NEXT_ID.with(|n| {
                let v = n.get();
                n.set(v + 1);
                v
            })
        });
        self.id.set(id);
        id
    }
}

impl Drop for Object {
    fn drop(&mut self) {
        crate::watch::object_dropped(self);
        if self.gc.slot.is_tracked() {
            crate::heap::freed(self);
        }
        if self.gc.slot.flags.get() & GC_FINALIZED == 0 && crate::collect::defer_finalizer(self) {
            return;
        }
        let id = self.id.get();
        if id != 0 {
            crate::weak::on_object_drop(id);
            let _ = FREE_IDS.try_with(|f| f.borrow_mut().push(id));
        }
    }
}

pub fn hash_bytes(b: &[u8]) -> i64 {
    match lumen_common::fasthash::hash_bytes(b) as i64 {
        -1 => -2,
        h => h,
    }
}

pub fn hash_str(s: &str) -> i64 {
    hash_bytes(s.as_bytes())
}

/// Strings longer than this (in bytes) and not all ASCII get a code-point position index.
const INDEX_MIN: usize = 128;

pub struct PyStr {
    pub s: Utf8Str,
    pub ascii: bool,
    pub nchars: usize,
    hash: Cell<i64>,
    hashed: Cell<bool>,
    index: std::cell::OnceCell<PosIndex<CodePoints>>,
}

impl PyStr {
    pub fn new(s: &str) -> PyStr {
        PyStr::from_utf8(Utf8Str::from(s))
    }

    pub fn from_box(s: Box<str>) -> PyStr {
        PyStr::new(&s)
    }

    pub fn from_utf8(s: Utf8Str) -> PyStr {
        let ascii = s.ascii_hint() || s.is_ascii();
        let nchars = if ascii {
            s.mark_ascii();
            s.len()
        } else {
            lumen_common::smuggle::count_code_points(&s)
        };
        PyStr::with_counts(s, ascii, nchars)
    }

    fn with_counts(s: Utf8Str, ascii: bool, nchars: usize) -> PyStr {
        PyStr {
            s,
            ascii,
            nchars,
            hash: Cell::new(0),
            hashed: Cell::new(false),
            index: std::cell::OnceCell::new(),
        }
    }

    /// `a + b` (code-point strings concatenate as plain bytes): a lazy concatenation when long (the counts add up without reading either side).
    pub fn concat(a: &PyStr, b: &PyStr) -> PyStr {
        match Utf8Str::cons(&a.s, &b.s) {
            Some(s) => PyStr::with_counts(s, a.ascii && b.ascii, a.nchars + b.nchars),
            None => PyStr::with_counts(
                Utf8Str::concat2(&a.s, &b.s),
                a.ascii && b.ascii,
                a.nchars + b.nchars,
            ),
        }
    }

    /// `a + b` copied into a buffer with room for further appends.
    pub fn grown(a: &PyStr, b: &PyStr) -> PyStr {
        PyStr::with_counts(a.s.concat_grown(&b.s), a.ascii && b.ascii, a.nchars + b.nchars)
    }

    /// Appends `x` in place when this string is the only reference and has room; false
    /// (nothing changed) otherwise.
    pub fn append_in_place(&mut self, x: &PyStr) -> bool {
        if !self.s.append_in_place(&x.s) {
            return false;
        }
        self.ascii &= x.ascii;
        self.nchars += x.nchars;
        self.hashed.set(false);
        self.index = std::cell::OnceCell::new();
        true
    }

    pub fn hash(&self) -> i64 {
        if !self.hashed.get() {
            self.hash.set(hash_str(&self.s));
            self.hashed.set(true);
        }
        self.hash.get()
    }

    fn index(&self) -> Option<&PosIndex<CodePoints>> {
        if self.ascii || self.s.len() < INDEX_MIN {
            return None;
        }
        Some(self.index.get_or_init(|| PosIndex::new(&self.s)))
    }

    pub fn byte_offset(&self, char_idx: usize) -> usize {
        if self.ascii {
            char_idx
        } else if let Some(ix) = self.index() {
            ix.locate(&self.s, char_idx).0
        } else {
            lumen_common::smuggle::code_point_offset(&self.s, char_idx)
        }
    }

    /// The code point at index `i`.
    pub fn char_at(&self, i: usize) -> Option<u32> {
        if self.ascii {
            self.s.as_bytes().get(i).map(|&b| b as u32)
        } else if let Some(ix) = self.index() {
            ix.code_point_at(&self.s, i)
        } else {
            lumen_common::smuggle::code_points(&self.s).nth(i)
        }
    }

    pub fn slice(&self, start: usize, end: usize) -> &str {
        if start >= end {
            return "";
        }
        let b = self.byte_offset(start);
        let e = self.byte_offset(end);
        &self.s[b..e]
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Layout {
    Object,
    Int,
    Float,
    Complex,
    Str,
    Tuple,
    List,
    Dict,
    Set,
    FrozenSet,
    Bytes,
    ByteArray,
    Exception,
    Type,
    Module,
    Function,
    Other,
}

pub const TF_HEAP: u32 = 1;
pub const TF_NO_INSTANCE_DICT: u32 = 2;
pub const TF_ABSTRACT: u32 = 4;
/// Special methods defined in the type's own dict are dispatched like those of a heap class.
pub const TF_DISPATCH: u32 = 8;
/// The type cannot be subclassed (no `Py_TPFLAGS_BASETYPE`).
pub const TF_FINAL: u32 = 16;
/// A core builtin type: setting or deleting its attributes is a TypeError.
pub const TF_IMMUTABLE: u32 = 32;
/// `Py_TPFLAGS_METHOD_DESCRIPTOR`: instances bind like functions.
pub const TF_METHOD_DESCRIPTOR: u32 = 64;
/// `Py_TPFLAGS_HAVE_VECTORCALL`.
pub const TF_VECTORCALL: u32 = 128;
/// Watched by a type watcher (`PyType_Watch`).
pub const TF_WATCHED: u32 = 256;

pub struct TypeData {
    pub name: RefCell<Rc<str>>,
    /// `__qualname__`, when it differs from `name` (taken out of the class namespace).
    pub qualname: RefCell<Option<Rc<str>>>,
    pub bases: RefCell<Vec<Obj>>,
    pub mro: RefCell<Vec<Obj>>,
    pub layout: Cell<Layout>,
    pub flags: Cell<u32>,
    pub hooks: Cell<(u64, u8)>,
    /// The (mangled) names a class statement's `__slots__` declares; `None` without `__slots__`.
    pub slots: RefCell<Option<Rc<[Rc<str>]>>>,
    /// `tp_version_tag`: the type-cache epoch in the high half, the tag in the low half; valid
    /// only while the epoch is current ([`crate::watch::type_version`]).
    pub version: Cell<u64>,
    /// The type watchers (`tp_watched`), one bit each.
    pub watched: Cell<u8>,
    /// Whether instances have a `__del__`, as of the type epoch in the first field.
    pub del_cache: Cell<(u64, bool)>,
}

pub struct Function {
    pub code: RefCell<Rc<Code>>,
    pub globals: Obj,
    pub defaults: RefCell<Vec<Value>>,
    pub kwdefaults: RefCell<Vec<(Obj, Value)>>,
    pub closure: Vec<Obj>,
    pub name: RefCell<Rc<str>>,
    pub qualname: RefCell<Rc<str>>,
    pub annotations: RefCell<Option<Obj>>,
    /// `__annotate__` (PEP 649): computes `__annotations__` on first access.
    pub annotate: RefCell<Option<Obj>>,
    /// `__type_params__`; `None` means the empty tuple.
    pub type_params: RefCell<Option<Value>>,
    /// The function on the shared loop (made on its first call).
    pub shared: crate::shared::FnSlot,
}

pub struct NativeData {
    pub name: &'static str,
    pub f: NativeFn,
    pub method: bool,
    /// Set for natives bound with `lumen_bind` (`__text_signature__`, `__module__`, ...).
    pub desc: Option<&'static lumen_bind::FnDesc>,
    /// The module or class a hand-registered native belongs to (`desc` gives it for bound ones).
    pub owner: Option<NativeOwner>,
    /// It runs no Python code, unless converting an argument does.
    pub leaf: bool,
}

pub enum NativeOwner {
    Module(Rc<str>),
    Class(Obj),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GenKind {
    Generator,
    Coroutine,
    AsyncGen,
}

/// A generator or coroutine body: its parked frame and where it is in its life.
pub type GenState = lumen_vm::exec::Coroutine<Box<Frame>>;

pub struct GenData {
    pub state: RefCell<GenState>,
    pub kind: GenKind,
    pub name: RefCell<Rc<str>>,
    pub qualname: RefCell<Rc<str>>,
    pub running_async: Cell<bool>,
    pub hooks_inited: Cell<bool>,
}

impl GenData {
    /// Parks the frame of a body that suspended.
    pub fn park(&self, frame: Box<Frame>) {
        self.state.borrow_mut().park(frame);
    }

    /// Marks the body finished and drops its frame.
    pub fn end(&self) {
        let old = self.state.borrow_mut().finish();
        drop(old);
    }
}

#[derive(Clone)]
pub struct TbEntry {
    pub file: Rc<str>,
    pub line: u32,
    /// Index of the instruction that raised (`tb_lasti` is twice this, as in CPython's
    /// 2-byte code units).
    pub lasti: u32,
    pub name: Rc<str>,
    pub code: Rc<Code>,
    pub globals: Obj,
    /// The frame object, when one existed while the exception passed through the frame
    /// (`tb_frame` keeps its locals alive, as in CPython).
    pub frame: Option<Obj>,
}

pub struct ExcData {
    pub args: Value,
    pub cause: Option<Obj>,
    pub context: Option<Obj>,
    pub suppress_context: bool,
    pub ctx_set: bool,
    pub tb: Vec<TbEntry>,
    /// The traceback chain built from the first `n` entries of `tb`, extended as the exception
    /// unwinds further so reading `__traceback__` stays cheap in deep recursion.
    pub tb_cache: Option<(usize, Value)>,
}

pub struct PropData {
    pub fget: Value,
    pub fset: Value,
    pub fdel: Value,
    pub doc: Value,
    /// `__name__`: set by `__set_name__` or assignment; `None` falls back to the getter's name.
    pub name: RefCell<Option<Value>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ViewKind {
    Keys,
    Values,
    Items,
}

pub enum IterState {
    List {
        list: Obj,
        idx: usize,
    },
    Tuple {
        tup: Obj,
        idx: usize,
    },
    Str {
        s: Obj,
        pos: usize,
    },
    Bytes {
        b: Obj,
        idx: usize,
    },
    Range {
        cur: i64,
        stop: i64,
        step: i64,
    },
    Dict {
        dict: Obj,
        pos: usize,
        len: usize,
        kind: ViewKind,
    },
    Set {
        set: Obj,
        pos: usize,
        len: usize,
    },
    Seq {
        obj: Value,
        idx: i64,
    },
    CallIter {
        f: Value,
        sentinel: Value,
        done: bool,
    },
    Reversed {
        seq: Value,
        idx: i64,
    },
    Enumerate {
        it: Value,
        idx: i64,
    },
    Zip {
        its: Vec<Value>,
        strict: bool,
    },
    Map {
        f: Value,
        its: Vec<Value>,
        strict: bool,
    },
    Filter {
        f: Value,
        it: Value,
    },
    Native(Box<dyn FnMut(&mut Interp) -> R<Option<Value>>>),
    /// A `Native` iterator whose step is running (its closure is out of the cell).
    Running,
    Empty,
}

pub struct RangeData {
    pub start: i64,
    pub stop: i64,
    pub step: i64,
}

/// The native subscript guard reads the one-byte discriminant before
/// accessing the dictionary payload.
pub(crate) const STR_KIND: u8 = 1;
pub(crate) const DICT_KIND: u8 = 7;
pub(crate) const MODULE_KIND: u8 = 16;

// A repr(u8) payload variant has the layout of its C tag/payload pair.
#[cfg(feature = "jit")]
#[repr(C)]
struct StrVariant(u8, PyStr);
#[cfg(feature = "jit")]
pub(crate) const STR_CORE: usize = std::mem::offset_of!(StrVariant, 1) + std::mem::offset_of!(PyStr, s);

#[repr(u8)]
pub enum Kind {
    Instance,
    Str(PyStr) = STR_KIND,
    Int(BigInt),
    Float(f64),
    Complex(f64, f64),
    Tuple(Vec<Value>),
    List(RefCell<Vec<Value>>),
    Dict(RefCell<PyDict>) = DICT_KIND,
    Set(RefCell<PyDict>),
    FrozenSet(RefCell<PyDict>),
    Bytes(Vec<u8>),
    /// A growable store, shared with the memoryviews that export it.
    ByteArray(Rc<ByteStore>),
    Type(TypeData),
    Function(Box<Function>),
    Method(Value, Value),
    Native(NativeData),
    Module = MODULE_KIND,
    Cell(RefCell<Option<Value>>),
    Code(Rc<Code>),
    Generator(Box<GenData>),
    Exception(RefCell<ExcData>),
    Slice(Value, Value, Value),
    Range(RangeData),
    BigRange(Box<[BigInt; 3]>),
    Iter(RefCell<IterState>),
    Property(PropData),
    StaticMethod(Value),
    ClassMethod(Value),
    Super(Value, Value, Value),
    DictView(Obj, ViewKind),
    Frame,
    AsyncGenValue(Value),
    /// Native state owned by a builtin extension type (deque, partial, weakref, ...).
    Opaque(RefCell<Box<dyn std::any::Any>>),
}

impl Object {
    /// Allocates `o` and registers it with the cycle collector when it can be part of a cycle.
    #[inline]
    pub fn alloc(o: Object) -> Obj {
        let track = o.cls.is_some() || o.dict.borrow().is_some() || kind_tracked(&o.kind);
        crate::heap::alloc(o, track)
    }

    /// Allocates `o` without tracking it (builtin static types, as in CPython).
    pub fn alloc_untracked(o: Object) -> Obj {
        crate::heap::alloc(o, false)
    }

    pub fn new(kind: Kind) -> Obj {
        Object::alloc(Object {
            cls: None.into(),
            dict: RefCell::new(None),
            id: Cell::new(0),
            gc: GcCell::new(),
            kind,
        })
    }

    pub fn with_cls(cls: Obj, kind: Kind) -> Obj {
        Object::alloc(Object {
            cls: Some(cls).into(),
            dict: RefCell::new(None),
            id: Cell::new(0),
            gc: GcCell::new(),
            kind,
        })
    }

    pub fn with_dict(kind: Kind, dict: Obj) -> Obj {
        Object::alloc(Object {
            cls: None.into(),
            dict: RefCell::new(Some(dict)),
            id: Cell::new(0),
            gc: GcCell::new(),
            kind,
        })
    }

    pub fn type_data(&self) -> Option<&TypeData> {
        match &self.kind {
            Kind::Type(t) => Some(t),
            _ => None,
        }
    }
}

/// Literal conversions (binding defaults: `#[default(0)] start: Value`).
impl From<i32> for Value {
    fn from(i: i32) -> Value {
        Value::Int(i as i64)
    }
}

impl From<i64> for Value {
    fn from(i: i64) -> Value {
        Value::Int(i)
    }
}

impl From<f64> for Value {
    fn from(x: f64) -> Value {
        Value::Float(x)
    }
}

impl From<bool> for Value {
    fn from(b: bool) -> Value {
        Value::Bool(b)
    }
}

impl From<&str> for Value {
    fn from(s: &str) -> Value {
        Value::str(s)
    }
}

impl Value {
    pub fn str(s: &str) -> Value {
        Value::Obj(Object::new(Kind::Str(PyStr::new(s))))
    }

    pub fn string(s: String) -> Value {
        Value::Obj(Object::new(Kind::Str(PyStr::from_box(s.into_boxed_str()))))
    }

    pub fn tuple(v: Vec<Value>) -> Value {
        Value::Obj(Object::new(Kind::Tuple(v)))
    }

    pub fn list(v: Vec<Value>) -> Value {
        Value::Obj(Object::new(Kind::List(RefCell::new(v))))
    }

    pub fn dict(d: PyDict) -> Value {
        Value::Obj(Object::new(Kind::Dict(RefCell::new(d))))
    }

    pub fn bytes(v: Vec<u8>) -> Value {
        Value::Obj(Object::new(Kind::Bytes(v)))
    }

    pub fn bytearray(v: Vec<u8>) -> Value {
        Value::Obj(Object::new(Kind::ByteArray(ba_store(v))))
    }

    pub fn big(b: BigInt) -> Value {
        match b.to_i64() {
            Some(i) => Value::Int(i),
            None => Value::Obj(Object::new(Kind::Int(b))),
        }
    }

    pub fn from_obj(o: Obj) -> Value {
        Value::Obj(o)
    }

    pub fn as_obj(&self) -> Option<&Obj> {
        match self {
            Value::Obj(o) => Some(o),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Obj(o) => match &o.kind {
                Kind::Str(s) => Some(&s.s),
                _ => None,
            },
            _ => None,
        }
    }

    /// The text of an exact `str` (not a subclass instance, whose `__str__` may differ).
    pub fn as_exact_str(&self) -> Option<&str> {
        match self {
            Value::Obj(o) if o.cls.is_none() => self.as_str(),
            _ => None,
        }
    }

    pub fn as_pystr(&self) -> Option<&PyStr> {
        match self {
            Value::Obj(o) => match &o.kind {
                Kind::Str(s) => Some(s),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn is_none(&self) -> bool {
        matches!(self, Value::None)
    }

    pub fn is(&self, o: &Value) -> bool {
        match (self, o) {
            (Value::None, Value::None)
            | (Value::NotImplemented, Value::NotImplemented)
            | (Value::Ellipsis, Value::Ellipsis) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Int(a), Value::Int(b)) => a == b,
            (Value::Float(a), Value::Float(b)) => a.to_bits() == b.to_bits(),
            (Value::Obj(a), Value::Obj(b)) => Obj::ptr_eq(a, b),
            _ => false,
        }
    }

    pub fn tuple_items(&self) -> Option<&[Value]> {
        match self {
            Value::Obj(o) => match &o.kind {
                Kind::Tuple(t) => Some(t),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn is_type(&self) -> bool {
        matches!(self, Value::Obj(o) if matches!(o.kind, Kind::Type(_)))
    }

    /// Integer payload for ints, bools and int subclasses.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Int(i) => Some(*i),
            Value::Bool(b) => Some(*b as i64),
            _ => None,
        }
    }

    pub fn as_bigint(&self) -> Option<BigInt> {
        match self {
            Value::Int(i) => Some(BigInt::from_i64(*i)),
            Value::Bool(b) => Some(BigInt::from_i64(*b as i64)),
            Value::Obj(o) => match &o.kind {
                Kind::Int(b) => Some(b.clone()),
                _ => None,
            },
            _ => None,
        }
    }

    pub fn is_int_like(&self) -> bool {
        match self {
            Value::Int(_) | Value::Bool(_) => true,
            Value::Obj(o) => matches!(o.kind, Kind::Int(_)),
            _ => false,
        }
    }
}

pub fn list_of(v: &Value) -> Option<&RefCell<Vec<Value>>> {
    match v {
        Value::Obj(o) => match &o.kind {
            Kind::List(l) => Some(l),
            _ => None,
        },
        _ => None,
    }
}

pub fn dict_of(v: &Value) -> Option<&RefCell<PyDict>> {
    match v {
        Value::Obj(o) => match &o.kind {
            Kind::Dict(d) => Some(d),
            _ => None,
        },
        _ => None,
    }
}

pub fn set_of(v: &Value) -> Option<&RefCell<PyDict>> {
    match v {
        Value::Obj(o) => match &o.kind {
            Kind::Set(d) | Kind::FrozenSet(d) => Some(d),
            _ => None,
        },
        _ => None,
    }
}

/// The store of a new `bytearray` holding `v`.
pub fn ba_store(v: Vec<u8>) -> Rc<ByteStore> {
    Rc::new(ByteStore::new(v).growable())
}

/// Whether objects of this kind can take part in a reference cycle (CPython's `PyObject_IS_GC`
/// types); tuples only when they hold something that can.
pub fn kind_tracked(k: &Kind) -> bool {
    match k {
        Kind::Str(_)
        | Kind::Int(_)
        | Kind::Float(_)
        | Kind::Complex(..)
        | Kind::Bytes(_)
        | Kind::ByteArray(_)
        | Kind::Code(_)
        | Kind::Range(_)
        | Kind::BigRange(_)
        | Kind::Frame => false,
        Kind::Tuple(items) => items.iter().any(|v| matches!(v, Value::Obj(_))),
        _ => true,
    }
}

/// The `str` objects of names, one per text, of an interpreter.
pub(crate) type SharedNames = std::rc::Rc<RefCell<lumen_vm::table::Names<Obj>>>;

/// Whether a `str` constant is shared as a name (`all_name_chars` in `codeobject.c`).
pub(crate) fn is_name(text: &[u8]) -> bool {
    text.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}

impl lumen_vm::table::Name for Obj {
    fn new(text: &[u8]) -> Obj {
        let text = std::str::from_utf8(text).expect("the text of a name");
        let Value::Obj(name) = Value::str(text) else { unreachable!("a str is an object") };
        name
    }

    fn text(&self) -> &[u8] {
        self.as_str_kind().expect("a name is a str").as_bytes()
    }

    fn kept(&self) -> bool {
        Obj::strong_count(self) > 1
    }
}
