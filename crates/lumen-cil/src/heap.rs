//! Heap objects: one payload type ([`Obj`]) for every CIL object kind, allocated in the shared
//! `lumen_vm` heap of the current thread and collected by the shared cycle collector.
//!
//! A managed object is `Obj { ty, data: ObjData::Fields(slots) }`: a type handle and one value
//! slot per instance field, in layout order (`FieldDesc::slot`). Slots hold stack-typed values
//! (`int32` for every narrow integer), so loads and stores need no per-field decode. P1-1 adds
//! the array and boxed-value kinds, P1-2 the by-value struct storage, P1-5 delegates; each is a
//! new [`ObjData`] variant with its `trace` / `clear` arms below.

use std::cell::OnceCell;
use std::rc::Rc;

use lumen_vm::bytecode::Closure;
use lumen_vm::collect::{collect, CollectHost, Stats};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Visitor};

use crate::runtime::Runtime;
use crate::types::{MethodId, MethodTable, TypeId};
use crate::value::Value;

/// A native: the arguments (`this` first for instance methods). Void natives return `Null`.
pub type NativeEntry = fn(&mut Runtime, &[Value]) -> Result<Value, Value>;

/// A managed method as a callable value. The closure is built the first time the method is
/// called (translation is lazy); until then the value is `Callee::Other` and `call_other`
/// translates it and retries.
pub struct MethodFn {
    pub method: MethodId,
    pub closure: OnceCell<Closure<Runtime>>,
    /// An async method's own body (as its async callers run it) rather than its Task-returning
    /// entry (`async_rt`).
    pub body: bool,
}

pub struct NativeFn {
    pub f: NativeEntry,
    pub name: Rc<str>,
}

/// A closure the runtime made itself (an async continuation, a thread start): callable like a
/// function, with the call's arguments.
pub type OpFn = dyn Fn(&mut Runtime, &[Value]) -> Result<Value, Value>;

pub enum ObjData {
    Fields(Box<[Value]>),
    /// A struct value (also a boxed struct): one value slot per instance field, a nested struct
    /// in an object of its own. The `ty` of the object is the struct type.
    Struct(Box<[Value]>),
    /// Unmanaged memory (`stackalloc`, address-taken blittable locals): zeroed, 8-byte aligned,
    /// never moved, so its address is the pointer's value.
    Raw(Box<[u64]>),
    /// Borrowed value slots owned elsewhere (the statics of a type), so a managed pointer can
    /// name them. The storage never moves and lives as long as the runtime.
    Slots(*mut Value, usize),
    Method(MethodFn),
    Native(NativeFn),
    Cell(Value),
    Op(Rc<OpFn>),
}

/// repr(C) with the method table first: the payload address of a managed object (what a
/// reference is) points at its MethodTable* word, as CoreLib's RawData expects. Instance
/// fields and array elements follow inline in P1-1 (ObjData::Fields holds them until then).
#[repr(C)]
pub struct Obj {
    pub mt: *const MethodTable,
    scratch: GcScratch,
    pub ty: TypeId,
    pub data: ObjData,
}

/// The type handle of objects that are not instances of a managed type (functions, cells).
pub const NO_TYPE: TypeId = TypeId(u32::MAX);

impl Obj {
    pub fn new(ty: TypeId, data: ObjData) -> Obj {
        Obj { mt: std::ptr::null(), scratch: GcScratch::new(), ty, data }
    }

    pub fn with_mt(mt: *const MethodTable, ty: TypeId, data: ObjData) -> Obj {
        Obj { mt, scratch: GcScratch::new(), ty, data }
    }
}

#[inline]
fn val<V: Visitor<Obj>>(x: &Value, v: &mut V) {
    match x {
        Value::Obj(g) | Value::Func(g) | Value::Cell(g) | Value::Ref { obj: g, .. } => v.strong(g),
        _ => {}
    }
}

// SAFETY: `scratch` is a `GcScratch` field; the default single slot class is used.
unsafe impl GcPayload for Obj {
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Obj, scratch);

    fn trace<V: Visitor<Self>>(&self, _from: usize, _limit: usize, v: &mut V) -> Option<usize> {
        match &self.data {
            ObjData::Fields(f) | ObjData::Struct(f) => f.iter().for_each(|x| val(x, v)),
            ObjData::Method(m) => {
                if let Some(c) = m.closure.get() {
                    c.upvals.iter().for_each(|x| val(x, v));
                    c.proto.consts.iter().for_each(|x| val(x, v));
                }
            }
            ObjData::Native(_) | ObjData::Op(_) | ObjData::Raw(_) | ObjData::Slots(..) => {}
            ObjData::Cell(x) => val(x, v),
        }
        None
    }

    fn clear(&mut self) {
        match &mut self.data {
            ObjData::Fields(f) | ObjData::Struct(f) => drop(std::mem::take(f)),
            ObjData::Method(m) => drop(m.closure.take()),
            ObjData::Native(_) => {}
            ObjData::Op(f) => *f = Rc::new(|_, _| Ok(Value::Null)),
            ObjData::Cell(x) => *x = Value::Null,
            ObjData::Raw(_) | ObjData::Slots(..) => {}
        }
    }

    fn sweep_weak(&mut self, _is_garbage: impl FnMut(&GcBox<Self>) -> bool) {}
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

#[inline]
pub fn alloc(ty: TypeId, data: ObjData) -> Gc<Obj> {
    CilHeap::with(|s| s.heap.alloc_box(Obj::new(ty, data)))
}

/// A zero-initialised instance of `ty` with `slots` fields holding `defaults`.
pub fn alloc_instance(ty: TypeId, defaults: Vec<Value>) -> Gc<Obj> {
    alloc(ty, ObjData::Fields(defaults.into_boxed_slice()))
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
