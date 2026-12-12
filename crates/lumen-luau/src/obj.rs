//! Heap objects: one payload type ([`Obj`]) for every Luau object kind, allocated in the shared
//! `lumen_vm` heap of the current thread ([`LuauHeap`]) and collected by the shared cycle
//! collector ([`collect_garbage`]).

use crate::error::LuauError;
use crate::runtime::Runtime;
use crate::table::{Table, WEAK_KEYS, WEAK_VALUES};
use crate::value::Value;
use lumen_common::buffer::ByteStore;
use lumen_vm::collect::{collect, CollectHost, Stats};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Ref, RefMut, Visitor};
use std::any::Any;
use std::rc::Rc;


/// A native function: the arguments, and the vector its results go to (cleared by the caller).
pub type NativeFn = fn(&mut Runtime, &[Value], &mut Vec<Value>) -> Result<(), LuauError>;

/// What the bytecode side keeps per function prototype; opaque here. Prototypes are shared
/// by many closures and are not traced: their constants must not hold heap objects (Luau's
/// constants are nil, booleans, numbers, strings and vectors).
pub trait FuncProto: Any {
    /// The function's debug name, if it has one.
    fn debug_name(&self) -> Option<&str> {
        None
    }
    fn as_any(&self) -> &dyn Any;
}

/// A Luau function: its prototype, upvalue cells ([`ObjKind::Upval`] objects, shared between
/// closures) and environment table.
pub struct Closure {
    pub proto: Rc<dyn FuncProto>,
    pub upvals: Vec<Gc<Obj>>,
    pub env: Option<Gc<Obj>>,
}

/// A native function object, with values it keeps between calls (`gmatch`'s state).
pub struct NativeFunc {
    pub f: NativeFn,
    /// The name argument errors use (`invalid argument #1 to 'sub'`).
    pub name: &'static str,
    pub upvals: Vec<Value>,
}

/// The tag of `newproxy` userdata (Luau's `UTAG_PROXY`): `typeof` ignores their `__type`.
pub const UTAG_PROXY: u8 = 129;

/// A full userdata: a tag, a metatable and native state.
pub struct Userdata {
    pub tag: u8,
    pub meta: Option<Gc<Obj>>,
    pub data: Box<dyn Any>,
}

/// A coroutine. The frames belong to the dispatch loop (`data`, untraced); values it parks
/// for the collector to see go in `values`.
pub struct Thread {
    pub values: Vec<Value>,
    pub data: Option<Box<dyn Any>>,
}

/// A fixed-size byte buffer over the shared byte store (so it can be handed to other
/// languages without a copy).
pub struct Buffer {
    pub store: Rc<ByteStore>,
}

/// A closed upvalue cell.
pub struct Upval {
    pub value: Value,
}

pub enum ObjKind {
    Table(Table),
    Closure(Closure),
    Native(NativeFunc),
    Userdata(Userdata),
    Thread(Thread),
    Buffer(Buffer),
    Upval(Upval),
}

/// The heap payload.
pub struct Obj {
    scratch: GcScratch,
    pub kind: ObjKind,
}

impl Obj {
    pub fn new(kind: ObjKind) -> Obj {
        Obj {
            scratch: GcScratch::new(),
            kind,
        }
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
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Obj, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        match &self.kind {
            ObjKind::Table(t) => return t.trace(from, limit, v),
            ObjKind::Closure(c) => {
                c.upvals.iter().for_each(|u| v.strong(u));
                if let Some(e) = &c.env {
                    v.strong(e);
                }
            }
            ObjKind::Native(n) => n.upvals.iter().for_each(|x| val(x, v)),
            ObjKind::Userdata(u) => {
                if let Some(m) = &u.meta {
                    v.strong(m);
                }
            }
            ObjKind::Thread(t) => t.values.iter().for_each(|x| val(x, v)),
            ObjKind::Buffer(_) => {}
            ObjKind::Upval(u) => val(&u.value, v),
        }
        None
    }

    fn clear(&mut self) {
        match &mut self.kind {
            ObjKind::Table(t) => t.clear_refs(),
            ObjKind::Closure(c) => {
                drop(std::mem::take(&mut c.upvals));
                c.env = None;
            }
            ObjKind::Native(n) => drop(std::mem::take(&mut n.upvals)),
            ObjKind::Userdata(u) => u.meta = None,
            ObjKind::Thread(t) => {
                drop(std::mem::take(&mut t.values));
                t.data = None;
            }
            ObjKind::Buffer(_) => {}
            ObjKind::Upval(u) => u.value = Value::Nil,
        }
    }

    fn sweep_weak(&mut self, is_garbage: impl FnMut(&GcBox<Self>) -> bool) {
        if let ObjKind::Table(t) = &mut self.kind {
            t.sweep_weak(is_garbage);
        }
    }
}

/// Per-thread heap state.
pub struct HeapState {
    pub heap: Heap<Obj>,
}

// The state is only ever touched by the thread it is bound to (`thread_state!`).
#[allow(clippy::arc_with_non_send_sync)]
fn new_heap_state() -> std::sync::Arc<HeapState> {
    std::sync::Arc::new(HeapState {
        // SAFETY: the heap lives in the `Arc` before it allocates.
        heap: unsafe { Heap::new() },
    })
}

lumen_vm::thread_state! {
    /// The current thread's Luau heap.
    pub struct LuauHeap: HeapState = new_heap_state();
}

/// A new object in the current thread's heap.
#[inline]
pub fn alloc(kind: ObjKind) -> Gc<Obj> {
    LuauHeap::with(|s| s.heap.alloc_box(Obj::new(kind)))
}

pub fn new_table(t: Table) -> Value {
    Value::Table(alloc(ObjKind::Table(t)))
}

pub fn new_native(name: &'static str, f: NativeFn, upvals: Vec<Value>) -> Value {
    Value::Function(alloc(ObjKind::Native(NativeFunc { f, name, upvals })))
}

pub fn new_buffer(store: ByteStore) -> Value {
    Value::Buffer(alloc(ObjKind::Buffer(Buffer {
        store: Rc::new(store),
    })))
}

pub fn new_userdata(tag: u8, meta: Option<Gc<Obj>>, data: Box<dyn Any>) -> Value {
    Value::Userdata(alloc(ObjKind::Userdata(Userdata { tag, meta, data })))
}

/// Live objects in the current thread's heap.
pub fn live_objects() -> i64 {
    LuauHeap::with(|s| s.heap.live_objects())
}

// ---- typed access ------------------------------------------------------------------------------

/// The table payload of `g`, borrowed. Panics if `g` is not a table (callers dispatch on the
/// `Value` variant first).
#[inline]
pub fn table(g: &Gc<Obj>) -> TableRef<'_> {
    TableRef(g.borrow())
}

#[inline]
pub fn table_mut(g: &Gc<Obj>) -> TableMut<'_> {
    TableMut(g.borrow_mut())
}

pub struct TableRef<'a>(Ref<'a, Obj>);
pub struct TableMut<'a>(RefMut<'a, Obj>);

impl std::ops::Deref for TableRef<'_> {
    type Target = Table;
    #[inline]
    fn deref(&self) -> &Table {
        match &self.0.kind {
            ObjKind::Table(t) => t,
            _ => unreachable!("not a table"),
        }
    }
}

impl std::ops::Deref for TableMut<'_> {
    type Target = Table;
    #[inline]
    fn deref(&self) -> &Table {
        match &self.0.kind {
            ObjKind::Table(t) => t,
            _ => unreachable!("not a table"),
        }
    }
}

impl std::ops::DerefMut for TableMut<'_> {
    #[inline]
    fn deref_mut(&mut self) -> &mut Table {
        match &mut self.0.kind {
            ObjKind::Table(t) => t,
            _ => unreachable!("not a table"),
        }
    }
}

/// The metatable of an object that has its own (table, userdata).
pub fn own_metatable(v: &Value) -> Option<Gc<Obj>> {
    match v {
        Value::Table(g) => table(g).meta.clone(),
        Value::Userdata(g) => match &g.borrow().kind {
            ObjKind::Userdata(u) => u.meta.clone(),
            _ => None,
        },
        _ => None,
    }
}

// ---- collection --------------------------------------------------------------------------------

/// The collector host: Luau keeps no side tables; weak modes are read from the metatables
/// before marking.
#[derive(Default)]
pub struct LuauCollect {
    pub last: Stats,
}

impl CollectHost<Obj> for LuauCollect {
    fn after_sweep(&mut self, stats: &Stats) {
        self.last = *stats;
    }
}

fn mode_of(meta: &Gc<Obj>) -> u8 {
    let ObjKind::Table(mt) = &meta.borrow().kind else {
        return 0;
    };
    match mt.get_str(b"__mode") {
        Value::Str(s) => {
            let b = s.as_bytes();
            (if b.contains(&b'k') { WEAK_KEYS } else { 0 })
                | (if b.contains(&b'v') { WEAK_VALUES } else { 0 })
        }
        _ => 0,
    }
}

/// Run the shared cycle collector over the current thread's heap. Weak tables (`__mode`) drop
/// entries whose key or value was collected; weak-keyed entries are ephemerons.
pub fn collect_garbage() -> Stats {
    LuauHeap::with(|s| {
        s.heap.for_each_live_gc(|g| {
            let meta = match &g.borrow().kind {
                ObjKind::Table(t) => Some(t.meta.clone()),
                _ => None,
            };
            if let Some(meta) = meta {
                let mode = meta.as_ref().map_or(0, mode_of);
                if let ObjKind::Table(t) = &mut g.borrow_mut().kind {
                    t.mode = mode;
                }
            }
        });
        let mut host = LuauCollect::default();
        collect(&s.heap, &mut host)
    })
}
