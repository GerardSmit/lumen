//! Heap objects: one payload type ([`Obj`]) for every kind, allocated in the shared `lumen_vm`
//! heap of the current thread and collected by the shared cycle collector.

use std::any::Any;
use std::rc::Rc;

use lumen_bind::{Class, FnDesc, Trace, Visit};
use lumen_vm::bytecode::Closure as VmClosure;
use lumen_vm::collect::{collect, CollectHost, Stats};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Visitor};

use crate::ast::Pos;
use crate::runtime::Runtime;
use crate::value::Value;

/// A native function: the arguments (a method's receiver first). A `var` or `out` argument is a
/// `Value::Cell` or `Value::Ref`.
pub type NativeEntry = fn(&mut Runtime, &[Value]) -> Result<Value, Value>;

pub struct NativeFn {
    pub f: NativeEntry,
    pub name: Rc<str>,
    pub desc: &'static FnDesc,
    /// It runs no Pascal code.
    pub leaf: bool,
}

/// A bytecode function: the dispatch loop's closure first.
#[repr(C)]
pub struct PasFn {
    pub cl: VmClosure<Runtime>,
}

/// An instance of a host class.
pub struct HostObj {
    /// Index in `Env::classes`.
    pub class: u32,
    pub data: Box<dyn HostData>,
}

/// The Rust value of an instance, with the objects it refers to.
pub trait HostData {
    fn any(&self) -> &dyn Any;
    fn any_mut(&mut self) -> &mut dyn Any;
    fn trace(&self, v: &mut dyn Visit);
    fn clear(&mut self);
}

impl<T: Class> HostData for T {
    fn any(&self) -> &dyn Any {
        self
    }
    fn any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn trace(&self, v: &mut dyn Visit) {
        self.gc_trace(v);
    }
    fn clear(&mut self) {
        self.gc_clear();
    }
}

/// Passes the objects a host class reports to the collector.
struct Edges<'a, V>(&'a mut V);

impl<V: Visitor<Obj>> Visit for Edges<'_, V> {
    fn edge(&mut self, target: &dyn Any) {
        if let Some(x) = target.downcast_ref::<Value>() {
            val(x, self.0);
        }
    }
}

impl Trace for Value {
    fn trace(&self, v: &mut dyn Visit) {
        v.edge(self);
    }
    fn clear(&mut self) {
        *self = Value::Nil;
    }
}

/// What a `var` argument that is no simple variable refers to.
pub enum RefObj {
    /// Element of an array, counted from 0.
    Elem(Value, usize),
    /// Field of a record.
    Field(Value, usize),
    /// A global slot of the runtime.
    Global(u32),
    /// The container that indexes the global slots of the runtime.
    Globals,
}

pub struct ExcObj {
    /// The ordinal of `TIFException`.
    pub kind: u8,
    pub param: Rc<str>,
    /// Where it was thrown (line 0: not known yet).
    pub pos: Pos,
    /// The procedure that threw it (empty in the main block).
    pub proc: Rc<str>,
    /// Ends the script: no handler receives it (an interrupt).
    pub fatal: bool,
}

/// Ordinals 0..=255.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SetBits(pub [u64; 4]);

impl SetBits {
    pub fn has(&self, n: i64) -> bool {
        (0..256).contains(&n) && self.0[n as usize / 64] >> (n % 64) & 1 == 1
    }
    /// With or without ordinal `n` (one outside 0..=255 is ignored).
    pub fn set(&mut self, n: i64, on: bool) {
        if (0..256).contains(&n) {
            let bit = 1u64 << (n % 64);
            let w = &mut self.0[n as usize / 64];
            *w = if on { *w | bit } else { *w & !bit };
        }
    }
}

#[repr(u8)]
pub enum ObjKind {
    /// A static or dynamic array.
    Array(Vec<Value>) = 0,
    /// A bytecode function (`repr(u8)`: the JIT reads the discriminant to call it directly).
    Closure(PasFn) = 1,
    /// Fields in declaration order.
    Record(Vec<Value>),
    Set(SetBits),
    Native(NativeFn),
    Host(HostObj),
    Cell(Value),
    Ref(RefObj),
    Exc(ExcObj),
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
        match &self.kind {
            ObjKind::Array(a) | ObjKind::Record(a) => {
                return lumen_vm::collect::trace_slice(a.iter(), from, limit, |x| val(x, v));
            }
            ObjKind::Closure(f) => {
                return lumen_vm::collect::trace_slice(f.cl.upvals.iter(), from, limit, |x| val(x, v));
            }
            ObjKind::Cell(x) => val(x, v),
            ObjKind::Ref(RefObj::Elem(x, _) | RefObj::Field(x, _)) => val(x, v),
            ObjKind::Host(h) if from == 0 => h.data.trace(&mut Edges(v)),
            ObjKind::Ref(RefObj::Global(_) | RefObj::Globals) | ObjKind::Set(_) | ObjKind::Native(_) | ObjKind::Host(_) | ObjKind::Exc(_) => {}
        }
        None
    }

    fn clear(&mut self) {
        match &mut self.kind {
            ObjKind::Array(a) | ObjKind::Record(a) => drop(std::mem::take(a)),
            ObjKind::Closure(f) => drop(std::mem::take(&mut f.cl.upvals)),
            ObjKind::Cell(x) => *x = Value::Nil,
            ObjKind::Ref(r) => *r = RefObj::Global(u32::MAX),
            ObjKind::Host(h) => h.data.clear(),
            ObjKind::Set(_) | ObjKind::Native(_) | ObjKind::Exc(_) => {}
        }
    }

    fn sweep_weak(&mut self, _is_garbage: impl FnMut(&GcBox<Self>) -> bool) {}
}

// SAFETY: arrays, records, closure upvalues, references and host classes own one count
// per stored object. Shared prototypes and native state keep external roots.
unsafe impl lumen_vm::collect::compact::Counted for Obj {
    fn trace_bound(&self) -> usize {
        match &self.kind {
            ObjKind::Array(a) | ObjKind::Record(a) => a.len(),
            ObjKind::Closure(f) => f.cl.upvals.len(),
            _ => 0,
        }
    }
}

impl lumen_vm::collect::compact::ThreadHeap for Obj {
    fn with_heap<R>(f: impl FnOnce(&Heap<Self>) -> R) -> R {
        PasHeap::with(|s| f(&s.heap))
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
    /// The current thread's Pascal heap.
    pub struct PasHeap: HeapState = new_heap_state();
}

#[inline]
pub fn alloc(kind: ObjKind) -> Gc<Obj> {
    PasHeap::with(|s| s.heap.alloc_box(Obj::new(kind)))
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
pub struct PasCollect;

impl CollectHost<Obj> for PasCollect {}

/// Run the shared cycle collector over the current thread's heap.
pub fn collect_garbage() -> Stats {
    PasHeap::with(|s| collect(&s.heap, &mut PasCollect))
}

/// Collect for about `time`, as a program does with what a frame leaves: a part of the heap, or all of
/// it. Returns whether nothing is left that is worth it. The first call sees what is made after it.
pub fn collect_garbage_for(time: core::time::Duration) -> bool {
    PasHeap::with(|s| s.heap.collect_for(&mut PasCollect, time))
}
