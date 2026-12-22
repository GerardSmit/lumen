//! Heap objects: one payload type ([`Obj`]) for every Luau object kind, allocated in the shared
//! `lumen_vm` heap of the current thread ([`LuauHeap`]) and collected by the shared cycle
//! collector ([`collect_garbage`]).

use crate::error::LuauError;
use crate::runtime::Runtime;
use crate::table::{Table, WEAK_KEYS, WEAK_VALUES};
use crate::value::Value;
use lumen_common::buffer::ByteStore;
use lumen_vm::collect::compact::Counted;
use lumen_vm::collect::{collect, CollectHost, Stats};
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Ref, RefMut, Visitor};
use lumen_vm::bytecode::{Closure as VmClosure, Thread as VmThread};
use std::any::Any;
use std::rc::Rc;

/// A native function: the arguments, and the vector its results go to (cleared by the caller).
pub type NativeFn = fn(&mut Runtime, &[Value], &mut Vec<Value>) -> Result<(), LuauError>;

/// A Luau function: the dispatch loop's closure (prototype and upvalues; a captured-and-assigned
/// local is an [`ObjKind::Upval`] cell held as a `Value::Userdata`) and the function's
/// environment table. Prototypes are not traced: the heap objects their constants hold (class
/// objects, resolved imports) count as roots.
///
/// `repr(C)` with the closure first: the loop hands hooks a `&Closure`, and [`LuauFn::of`]
/// recovers the function object from it.
#[repr(C)]
pub struct LuauFn {
    pub cl: VmClosure<Runtime>,
    pub env: Option<Gc<Obj>>,
}

impl LuauFn {
    /// The function object around a closure the loop runs.
    ///
    /// # Safety
    /// `cl` is the `cl` field of a live `LuauFn` (every closure the loop sees is one:
    /// `Lang::callee` hands out no other).
    #[inline(always)]
    pub unsafe fn of(cl: &VmClosure<Runtime>) -> &LuauFn {
        &*(cl as *const VmClosure<Runtime> as *const LuauFn)
    }
}

/// A native function object, with values it keeps between calls (`gmatch`'s state).
pub struct NativeFunc {
    pub f: NativeFn,
    /// The name argument errors use (`invalid argument #1 to 'sub'`).
    pub name: &'static str,
    pub upvals: Vec<Value>,
    /// The entry on plain words of a bound native.
    pub raw: Option<lumen_bind::RawEntry>,
}

/// The tag of `newproxy` userdata (Luau's `UTAG_PROXY`): `typeof` ignores their `__type`.
pub const UTAG_PROXY: u8 = 129;

/// A full userdata: a tag, a metatable and native state.
pub struct Userdata {
    pub tag: u8,
    pub meta: Option<Gc<Obj>>,
    pub data: Box<dyn Any>,
}

/// Where a coroutine is (`coroutine.status` tells "running" from "normal" by the resume chain).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoStatus {
    /// Created, never resumed.
    Fresh,
    Suspended,
    /// Being resumed: its frames are out of the object, with the resumer.
    Active,
    Dead,
}

/// A coroutine: its body, and its frames (the dispatch loop's thread) while it is suspended.
/// The parked stack is not traced: the values on it hold references the collector counts as
/// roots.
pub struct Thread {
    pub func: Value,
    pub status: CoStatus,
    pub th: Option<Box<VmThread<Runtime>>>,
    /// The error that killed it (`coroutine.close` returns it).
    pub err: Option<Value>,
    /// `coroutine.finally` callbacks, in registration order (they run last first).
    pub finalizers: Vec<Value>,
    /// The finalizers being run by the `coroutine.resume` / `coroutine.close` that ended it.
    pub finishing: Option<Finishing>,
    /// The continuation of the native that suspended it ([`crate::Runtime::yield_with`]).
    pub cont: Option<crate::runtime::Cont>,
    /// The frames (function, line; innermost first) it had when an error killed it, for
    /// `debug.traceback` and `debug.info` (upstream keeps a dead coroutine's stack).
    pub dead_frames: Vec<(Value, u32)>,
    /// Suspended at a breakpoint (`lua_break`), its own or one in a coroutine it resumed.
    pub broken: bool,
    /// What the last resume of a broken coroutine produced, for the resume it interrupted.
    pub break_result: Option<Result<Vec<Value>, Value>>,
}

/// A `coroutine.resume` / `coroutine.close` running the finalizers of the coroutine it ended.
pub struct Finishing {
    /// "finished", "error" or "cancelled".
    pub status: &'static str,
    /// The values passed to each finalizer after the status.
    pub args: Vec<Value>,
    /// The callbacks left, run from the end.
    pub left: Vec<Value>,
    /// What the resume / close returns.
    pub result: Vec<Value>,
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

/// `repr(u8)`: the discriminant is the first byte and a variant's field follows it at its own
/// alignment, which the shared JIT relies on to call Luau functions directly (`lang::JIT`).
#[repr(u8)]
pub enum ObjKind {
    Table(Table) = 0,
    Closure(LuauFn) = 1,
    Native(NativeFunc),
    Userdata(Userdata),
    Thread(Thread),
    Buffer(Buffer),
    Upval(Upval),
    Class(crate::class::LuauClass),
    Object(crate::class::LuauObject),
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

// Skip by position in slices, including a thread's disjoint stacks. A
// resumed position can be beyond the end if the mutator shrank the object.
fn trace_values<'a>(
    values: impl Iterator<Item = &'a Value>,
    from: usize,
    limit: usize,
    v: &mut impl Visitor<Obj>,
) -> Option<usize> {
    lumen_vm::collect::trace_slice(values, from, limit, |x| val(x, v))
}

// SAFETY: `scratch` is a `GcScratch` field; the default single slot class is used.
unsafe impl GcPayload for Obj {
    type HandleAlign = lumen_vm::heap::Align8;
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Obj, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        match &self.kind {
            ObjKind::Table(t) => t.trace(from, limit, v),
            ObjKind::Closure(c) => {
                if from == 0 {
                    if let Some(e) = &c.env {
                        v.strong(e);
                    }
                }
                trace_values(c.cl.upvals.iter(), from, limit, v)
            }
            ObjKind::Native(n) => trace_values(n.upvals.iter(), from, limit, v),
            ObjKind::Userdata(u) => {
                if let Some(m) = &u.meta {
                    v.strong(m);
                }
                None
            }
            ObjKind::Thread(t) => {
                if from == 0 {
                    val(&t.func, v);
                    if let Some(e) = &t.err {
                        val(e, v);
                    }
                }
                let frames = t.finalizers.iter().chain(t.dead_frames.iter().map(|(f, _)| f));
                if let Some(fin) = &t.finishing {
                    let values = frames.chain(&fin.args).chain(&fin.left).chain(&fin.result);
                    trace_values(values, from, limit, v)
                } else {
                    trace_values(frames, from, limit, v)
                }
            }
            ObjKind::Buffer(_) => None,
            ObjKind::Upval(u) => {
                val(&u.value, v);
                None
            }
            ObjKind::Class(c) => {
                if from == 0 {
                    for g in c.sup.iter().chain(&c.meta).chain(&c.inst_meta) {
                        v.strong(g);
                    }
                }
                trace_values(c.statics.iter(), from, limit, v)
            }
            ObjKind::Object(o) => {
                if from == 0 {
                    v.strong(&o.class);
                }
                trace_values(o.members.iter(), from, limit, v)
            }
        }
    }

    fn clear(&mut self) {
        match &mut self.kind {
            ObjKind::Table(t) => t.clear_refs(),
            ObjKind::Closure(c) => {
                drop(std::mem::take(&mut c.cl.upvals));
                c.env = None;
            }
            ObjKind::Native(n) => drop(std::mem::take(&mut n.upvals)),
            ObjKind::Userdata(u) => u.meta = None,
            ObjKind::Thread(t) => {
                t.func = Value::Nil;
                t.err = None;
                t.finalizers.clear();
                t.finishing = None;
                t.cont = None;
                t.dead_frames.clear();
                t.th = None;
            }
            ObjKind::Buffer(_) => {}
            ObjKind::Upval(u) => u.value = Value::Nil,
            ObjKind::Class(c) => {
                c.sup = None;
                c.meta = None;
                c.inst_meta = None;
                drop(std::mem::take(&mut c.statics));
            }
            ObjKind::Object(o) => drop(std::mem::take(&mut o.members)),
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
    Value::Function(alloc(ObjKind::Native(NativeFunc { f, name, upvals, raw: None })))
}

/// A native bound with `lumen_bind`.
pub fn new_bound(name: &'static str, f: NativeFn, desc: &'static lumen_bind::FnDesc) -> Value {
    Value::Function(alloc(ObjKind::Native(NativeFunc { f, name, upvals: Vec::new(), raw: desc.raw })))
}

pub fn new_buffer(store: ByteStore) -> Value {
    Value::Buffer(alloc(ObjKind::Buffer(Buffer {
        store: Rc::new(store),
    })))
}

pub fn new_userdata(tag: u8, meta: Option<Gc<Obj>>, data: Box<dyn Any>) -> Value {
    Value::Userdata(alloc(ObjKind::Userdata(Userdata { tag, meta, data })))
}

/// Bytes of slab chunks the current thread's heap has mapped.
pub fn slab_bytes() -> usize {
    LuauHeap::with(|s| s.heap.chunk_count() * lumen_vm::heap::CHUNK_BYTES)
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

// SAFETY: Obj and Table report counted strong and weak edges only. Suspended
// stacks and native state keep ordinary counted roots. Table positions are
// clamped to the current lengths on every trace, even after a resize.
unsafe impl Counted for Obj {
    fn trace_bound(&self) -> usize {
        match &self.kind {
            ObjKind::Table(t) => t.array_len() + t.hash_len(),
            ObjKind::Closure(c) => c.cl.upvals.len(),
            ObjKind::Native(n) => n.upvals.len(),
            ObjKind::Thread(t) => {
                t.finalizers.len() + t.dead_frames.len() + t.finishing.as_ref().map_or(0, |f| {
                    f.args.len() + f.left.len() + f.result.len()
                })
            }
            ObjKind::Class(c) => c.statics.len(),
            ObjKind::Object(o) => o.members.len(),
            ObjKind::Buffer(_) | ObjKind::Upval(_) | ObjKind::Userdata(_) => 0,
        }
    }

    fn prepare(node: &Gc<Obj>) {
        let mode = {
            let obj = node.borrow();
            let ObjKind::Table(t) = &obj.kind else { return };
            let mode = t.meta.as_ref().map_or(0, mode_of);
            if t.mode == mode {
                return;
            }
            mode
        };
        // The table can be its own metatable. Release both shared borrows first.
        table_mut(node).mode = mode;
    }
}

impl lumen_vm::collect::compact::ThreadHeap for Obj {
    fn with_heap<R>(f: impl FnOnce(&Heap<Self>) -> R) -> R {
        LuauHeap::with(|s| f(&s.heap))
    }
}

/// Run the shared cycle collector over the current thread's heap. Weak tables (`__mode`) drop
/// entries whose key or value was collected; as in Luau, the values of a weak-keyed table are
/// strong (no ephemerons).
pub fn collect_garbage() -> Stats {
    LuauHeap::with(|s| {
        s.heap.for_each_live_gc(Obj::prepare);
        let mut host = LuauCollect::default();
        collect(&s.heap, &mut host)
    })
}
