//! Heap objects: one payload type ([`Obj`]) for every GDScript object kind, allocated in the
//! shared `lumen_vm` heap of the current thread and collected by the shared cycle collector.

use std::any::Any;
use std::rc::Rc;

use lumen_vm::bytecode::Closure as VmClosure;
use lumen_vm::collect::{collect, CollectHost, Stats};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Visitor};
use lumen_vm::table::OrderedMap;

use crate::class::{ClassObj, Instance};
use crate::runtime::Runtime;
use crate::types::TypeSpec;
use crate::value::{GStr, Value};

/// A native function: the arguments (a method's receiver first).
pub type NativeEntry = fn(&mut Runtime, &[Value]) -> Result<Value, Value>;

pub struct ArrayObj {
    pub items: Vec<Value>,
    /// The element type of a typed array.
    pub elem: Option<Rc<TypeSpec>>,
    pub read_only: bool,
}

pub struct DictObj {
    pub map: OrderedMap<Value, Value>,
    pub key: Option<Rc<TypeSpec>>,
    pub val: Option<Rc<TypeSpec>>,
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PackedKind {
    Byte,
    Int32,
    Int64,
    Float32,
    Float64,
    Str,
    Vector2,
    Vector3,
    Color,
    Vector4,
}

impl PackedKind {
    pub const ALL: [PackedKind; 10] = [
        PackedKind::Byte,
        PackedKind::Int32,
        PackedKind::Int64,
        PackedKind::Float32,
        PackedKind::Float64,
        PackedKind::Str,
        PackedKind::Vector2,
        PackedKind::Vector3,
        PackedKind::Color,
        PackedKind::Vector4,
    ];
    pub fn type_id(self) -> i64 {
        29 + self as i64
    }
    pub fn name(self) -> &'static str {
        crate::value::vt::NAMES[self.type_id() as usize]
    }
    pub fn by_name(n: &str) -> Option<PackedKind> {
        Self::ALL.iter().copied().find(|k| k.name() == n)
    }
    /// The class name of the elements of a packed array of host values.
    pub fn host_elem(self) -> Option<&'static str> {
        match self {
            PackedKind::Vector2 => Some("Vector2"),
            PackedKind::Vector3 => Some("Vector3"),
            PackedKind::Color => Some("Color"),
            PackedKind::Vector4 => Some("Vector4"),
            _ => None,
        }
    }
}

/// A packed array: scalars in their machine representation, strings and host values as values.
pub enum PackedData {
    Byte(Vec<u8>),
    Int32(Vec<i32>),
    Int64(Vec<i64>),
    Float32(Vec<f32>),
    Float64(Vec<f64>),
    Str(Vec<GStr>),
    Vals(PackedKind, Vec<Value>),
}

pub struct PackedObj {
    pub data: PackedData,
}

impl PackedObj {
    pub fn kind(&self) -> PackedKind {
        match &self.data {
            PackedData::Byte(_) => PackedKind::Byte,
            PackedData::Int32(_) => PackedKind::Int32,
            PackedData::Int64(_) => PackedKind::Int64,
            PackedData::Float32(_) => PackedKind::Float32,
            PackedData::Float64(_) => PackedKind::Float64,
            PackedData::Str(_) => PackedKind::Str,
            PackedData::Vals(k, _) => *k,
        }
    }
    pub fn len(&self) -> usize {
        match &self.data {
            PackedData::Byte(v) => v.len(),
            PackedData::Int32(v) => v.len(),
            PackedData::Int64(v) => v.len(),
            PackedData::Float32(v) => v.len(),
            PackedData::Float64(v) => v.len(),
            PackedData::Str(v) => v.len(),
            PackedData::Vals(_, v) => v.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    pub fn get(&self, i: usize) -> Option<Value> {
        Some(match &self.data {
            PackedData::Byte(v) => Value::Int(*v.get(i)? as i64),
            PackedData::Int32(v) => Value::Int(*v.get(i)? as i64),
            PackedData::Int64(v) => Value::Int(*v.get(i)?),
            PackedData::Float32(v) => Value::Float(*v.get(i)? as f64),
            PackedData::Float64(v) => Value::Float(*v.get(i)?),
            PackedData::Str(v) => Value::Str(v.get(i)?.clone()),
            PackedData::Vals(_, v) => v.get(i)?.clone(),
        })
    }
    pub fn to_values(&self) -> Vec<Value> {
        (0..self.len()).filter_map(|i| self.get(i)).collect()
    }
    pub fn empty(kind: PackedKind) -> PackedObj {
        let data = match kind {
            PackedKind::Byte => PackedData::Byte(Vec::new()),
            PackedKind::Int32 => PackedData::Int32(Vec::new()),
            PackedKind::Int64 => PackedData::Int64(Vec::new()),
            PackedKind::Float32 => PackedData::Float32(Vec::new()),
            PackedKind::Float64 => PackedData::Float64(Vec::new()),
            PackedKind::Str => PackedData::Str(Vec::new()),
            k => PackedData::Vals(k, Vec::new()),
        };
        PackedObj { data }
    }
}

pub enum CallableObj {
    /// `Callable()`.
    Null,
    /// `obj.method` (also `Callable(obj, "method")`).
    Method { obj: Value, name: GStr },
    /// A lambda: its function and the `self` it captured.
    Lambda { func: Value, this: Value, name: GStr },
    /// A utility function or builtin method used as a value.
    Native { func: Value, this: Option<Value>, name: GStr },
    /// `bind(...)`.
    Bound { inner: Value, args: Vec<Value> },
    /// `unbind(n)`.
    Unbound { inner: Value, n: usize },
}

pub struct SignalObj {
    /// The object emitting it (`Nil` for `Signal()`).
    pub obj: Value,
    pub name: GStr,
}

/// A bytecode function: the dispatch loop's closure first (see [`GdFn::of`]).
#[repr(C)]
pub struct GdFn {
    pub cl: VmClosure<Runtime>,
}

impl GdFn {
    /// The function object around a closure the loop runs.
    ///
    /// # Safety
    /// `cl` is the `cl` field of a live `GdFn`.
    #[inline(always)]
    pub unsafe fn of(cl: &VmClosure<Runtime>) -> &GdFn {
        &*(cl as *const VmClosure<Runtime> as *const GdFn)
    }
}

pub struct NativeFn {
    pub f: NativeEntry,
    pub name: Rc<str>,
    /// Bound values the native reads (`Runtime::callee_upvals`).
    pub upvals: Vec<Value>,
    /// The declared parameters (for `get_argument_count`), when known.
    pub arity: Option<(u32, bool)>,
    /// The entry on plain words of a bound native.
    pub raw: Option<lumen_bind::RawEntry>,
    /// It runs no script code and does not read the upvalues.
    pub leaf: bool,
}

/// An instance of a host value type (`lumen-bind` class).
pub struct HostObj {
    /// Godot's `Variant::Type` id of the type.
    pub type_id: i64,
    /// The class object (members, operators).
    pub class: Gc<Obj>,
    pub data: Box<dyn Any>,
}

/// A suspended coroutine (`GDScriptFunctionState`).
pub struct FuncState {
    pub th: Option<Box<lumen_vm::bytecode::Thread<Runtime>>>,
    /// Coroutines and signal connections waiting for it to complete.
    pub waiters: Vec<Value>,
    pub done: bool,
    pub result: Value,
    pub name: Rc<str>,
}

#[repr(u8)]
pub enum ObjKind {
    Array(ArrayObj) = 0,
    /// A bytecode function (`repr(u8)`: the JIT reads the discriminant to call it directly).
    Closure(GdFn) = 1,
    Dict(DictObj),
    Packed(PackedObj),
    Instance(Instance),
    Class(ClassObj),
    Callable(CallableObj),
    Signal(SignalObj),
    Native(NativeFn),
    Cell(Value),
    Host(HostObj),
    State(FuncState),
    /// A coroutine function (contains `await`): called through `Lang::call_other`, never
    /// directly by native code.
    CoClosure(GdFn),
}

pub struct Obj {
    scratch: GcScratch,
    pub kind: ObjKind,
}

impl Obj {
    pub fn new(kind: ObjKind) -> Obj {
        Obj { scratch: GcScratch::new(), kind }
    }
}

#[inline]
fn val<V: Visitor<Obj>>(x: &Value, v: &mut V) {
    if let Some(g) = x.as_obj() {
        v.strong(g);
    }
}

// SAFETY: `scratch` is a `GcScratch` field; the default single slot class is used.
unsafe impl GcPayload for Obj {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Obj, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        use lumen_vm::collect::trace_slice;
        match &self.kind {
            ObjKind::Array(a) => return trace_slice(a.items.iter(), from, limit, |x| val(x, v)),
            ObjKind::Dict(d) => {
                // Resume by physical position, including removed entries.
                return trace_slice(0..d.map.slots(), from, limit, |pos| {
                    if let Some(e) = d.map.get(pos) {
                        val(&e.key, v);
                        val(&e.val, v);
                    } else if let Some(key) = d.map.key_at(pos) {
                        val(key, v);
                    }
                });
            }
            ObjKind::Packed(p) => {
                if let PackedData::Vals(_, xs) = &p.data {
                    return trace_slice(xs.iter(), from, limit, |x| val(x, v));
                }
            }
            ObjKind::Instance(i) => return i.trace(from, limit, v),
            ObjKind::Class(c) => return c.trace(from, limit, v),
            ObjKind::Callable(c) => match c {
                CallableObj::Null => {}
                CallableObj::Method { obj, .. } => val(obj, v),
                CallableObj::Lambda { func, this, .. } => {
                    val(func, v);
                    val(this, v);
                }
                CallableObj::Native { func, this, .. } => {
                    val(func, v);
                    if let Some(t) = this {
                        val(t, v);
                    }
                }
                CallableObj::Bound { inner, args } => {
                    if from == 0 {
                        val(inner, v);
                    }
                    return trace_slice(args.iter(), from, limit, |x| val(x, v));
                }
                CallableObj::Unbound { inner, .. } => val(inner, v),
            },
            ObjKind::Signal(s) => val(&s.obj, v),
            ObjKind::Closure(f) | ObjKind::CoClosure(f) => {
                return trace_slice(f.cl.upvals.iter(), from, limit, |x| val(x, v));
            }
            ObjKind::Native(n) => return trace_slice(n.upvals.iter(), from, limit, |x| val(x, v)),
            ObjKind::Cell(x) => val(x, v),
            ObjKind::Host(h) => v.strong(&h.class),
            ObjKind::State(s) => {
                if from == 0 {
                    val(&s.result, v);
                }
                return trace_slice(s.waiters.iter(), from, limit, |x| val(x, v));
            }
        }
        None
    }

    fn clear(&mut self) {
        match &mut self.kind {
            ObjKind::Array(a) => drop(std::mem::take(&mut a.items)),
            ObjKind::Dict(d) => d.map = OrderedMap::new(),
            ObjKind::Packed(p) => {
                if let PackedData::Vals(_, xs) = &mut p.data {
                    drop(std::mem::take(xs));
                }
            }
            ObjKind::Instance(i) => i.clear(),
            ObjKind::Class(c) => c.clear(),
            ObjKind::Callable(c) => *c = CallableObj::Null,
            ObjKind::Signal(s) => s.obj = Value::Nil,
            ObjKind::Closure(f) | ObjKind::CoClosure(f) => drop(std::mem::take(&mut f.cl.upvals)),
            ObjKind::Native(n) => drop(std::mem::take(&mut n.upvals)),
            ObjKind::Cell(x) => *x = Value::Nil,
            ObjKind::Host(_) => {}
            ObjKind::State(s) => {
                s.waiters.clear();
                s.result = Value::Nil;
                s.th = None;
            }
        }
    }

    fn sweep_weak(&mut self, _is_garbage: impl FnMut(&GcBox<Self>) -> bool) {}
}

// SAFETY: fields are counted edges. Shared method descriptors, prototypes,
// native state and suspended thread stacks retain external counted roots.
unsafe impl lumen_vm::collect::compact::Counted for Obj {
    fn trace_bound(&self) -> usize {
        match &self.kind {
            ObjKind::Array(a) => a.items.len(),
            ObjKind::Dict(d) => d.map.slots(),
            ObjKind::Packed(PackedObj { data: PackedData::Vals(_, xs) }) => xs.len(),
            ObjKind::Instance(i) => i.trace_len(),
            ObjKind::Class(c) => c.trace_len(),
            ObjKind::Callable(CallableObj::Bound { args, .. }) => args.len(),
            ObjKind::Closure(f) | ObjKind::CoClosure(f) => f.cl.upvals.len(),
            ObjKind::Native(n) => n.upvals.len(),
            ObjKind::State(s) => s.waiters.len(),
            _ => 0,
        }
    }
}

impl lumen_vm::collect::compact::ThreadHeap for Obj {
    fn with_heap<R>(f: impl FnOnce(&Heap<Self>) -> R) -> R {
        GdHeap::with(|s| f(&s.heap))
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
    /// The current thread's GDScript heap.
    pub struct GdHeap: HeapState = new_heap_state();
}

#[inline]
pub fn alloc(kind: ObjKind) -> Gc<Obj> {
    GdHeap::with(|s| s.heap.alloc_box(Obj::new(kind)))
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
pub struct GdCollect;

impl CollectHost<Obj> for GdCollect {}

/// Run the shared cycle collector over the current thread's heap.
pub fn collect_garbage() -> Stats {
    GdHeap::with(|s| collect(&s.heap, &mut GdCollect))
}

/// Collect for about `time`, as a program does with what a frame leaves: a part of the heap, or all of
/// it. Returns whether nothing is left that is worth it. The first call sees what is made after it.
pub fn collect_garbage_for(time: core::time::Duration) -> bool {
    GdHeap::with(|s| s.heap.collect_for(&mut GdCollect, time))
}
