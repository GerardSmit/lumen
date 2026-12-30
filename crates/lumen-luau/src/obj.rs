//! Heap objects: one payload type ([`Obj`]) for every Luau object kind, allocated in the shared
//! `lumen_vm` heap that is the thread's now ([`LuauHeap`]) and collected by the shared cycle
//! collector ([`collect_garbage`]).

use crate::error::LuauError;
use crate::runtime::{Continuation, Runtime};
use crate::table::{Table, WEAK_KEYS, WEAK_VALUES};
use crate::value::Value;
use lumen_common::buffer::ByteStore;
use lumen_common::fasthash::FastMap;
use lumen_vm::collect::compact::{Counted, Workspace};
use lumen_vm::collect::Stats;
use lumen_vm::heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Ref, RefMut, Visitor};
use lumen_vm::bytecode::{Captured, Captures, Closure as VmClosure, Given, Proto, Thread as VmThread};
use std::any::Any;
use std::cell::{Cell, RefCell};
use std::mem::MaybeUninit;
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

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
    /// Where the closure has what it captured, when that is little ([`new_closure`]).
    near: [MaybeUninit<Value>; NEAR],
}

/// So many values fit in an object, which has the size of a table.
const NEAR: usize = if usize::BITS == 64 { 4 } else { 1 };

impl LuauFn {
    /// A function object with what `cl` has, which is not beside another one.
    pub fn new(cl: VmClosure<Runtime>, env: Option<Gc<Obj>>) -> LuauFn {
        LuauFn { cl, env, near: [const { MaybeUninit::uninit() }; NEAR] }
    }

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
    pub raw: Option<&'static lumen_bind::RawEntry>,
    pub leaf: Option<NativeLeaf>,
    /// [`BoundFn::path`].
    pub(crate) path: &'static str,
    /// It makes its calls through [`Runtime::step`], so the script can be paused in them. Only the native that
    /// the script called knows what is left to do in it, whatever functions of the library it uses.
    pub(crate) steps: bool,
}

impl NativeFunc {
    pub(crate) fn bound(name: &'static str, f: BoundFn, desc: &'static lumen_bind::FnDesc) -> NativeFunc {
        let steps = desc.hint("luau", "steps").is_some();
        NativeFunc { raw: desc.raw.as_ref(), leaf: f.leaf, steps, ..NativeFunc::plain(name, f, Vec::new()) }
    }

    pub(crate) fn plain(name: &'static str, f: BoundFn, upvals: Vec<Value>) -> NativeFunc {
        NativeFunc { f: f.call, name, upvals, raw: None, leaf: None, path: f.path, steps: false }
    }

    /// The same function with other values of its own.
    pub(crate) fn with(&self, upvals: Vec<Value>) -> NativeFunc {
        NativeFunc { upvals, ..*self }
    }
}

/// Runs a native that calls no script, without what an ordinary call sets up: its first result.
pub type NativeLeaf = fn(&mut Runtime, &[Value]) -> Result<Value, crate::error::LuauError>;

/// The entries of a native bound with `lumen_bind`.
#[derive(Clone, Copy)]
pub struct BoundFn {
    pub call: NativeFn,
    pub leaf: Option<NativeLeaf>,
    /// The function in Rust that this is, by which saved states know it. Empty where only its address is known.
    pub path: &'static str,
}

/// The [`BoundFn`] of a function that is not bound with `lumen_bind`.
macro_rules! entry_of {
    ($f:expr) => {
        $crate::obj::BoundFn { call: $f, leaf: None, path: std::any::type_name_of_val(&$f) }
    };
}
pub(crate) use entry_of;

/// The tag of `newproxy` userdata (Luau's `UTAG_PROXY`): `typeof` ignores their `__type`.
pub const UTAG_PROXY: u8 = 129;

/// A full userdata: a tag, a metatable and native state.
pub struct Userdata {
    pub tag: u8,
    pub meta: Option<Gc<Obj>>,
    pub data: Box<dyn Any>,
    /// How many methods have `data` borrowed, or -1 while one has it mutably. They may run scripts,
    /// so the object itself is not borrowed then.
    pub borrows: Cell<i32>,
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

/// A coroutine: its body, and its frames (the dispatch loop's thread) while it is suspended. A
/// suspended thread owns every value on its stack, so those are traced like others. What a closure
/// that is the continuation of a native keeps is not, and counts as reachable.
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
    pub cont: Option<Continuation>,
    /// The frames (function, line; innermost first) it had when an error killed it, for
    /// `debug.traceback` and `debug.info` (upstream keeps a dead coroutine's stack).
    pub dead_frames: Vec<(Value, u32)>,
    /// Suspended at a breakpoint (`lua_break`), its own or one in a coroutine it resumed.
    pub broken: bool,
    /// It is suspended as the budget was spent, or a coroutine it resumed is.
    pub(crate) paused: bool,
    /// What it was given as the budget was spent already: it takes that once there are ticks again.
    pub(crate) given: Option<Vec<Value>>,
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
/// Every object is as big as the biggest kind, so rare big ones are out of line.
#[repr(u8)]
pub enum ObjKind {
    Table(Table) = 0,
    Closure(LuauFn) = 1,
    Native(NativeFunc),
    Userdata(Userdata),
    Thread(Box<Thread>),
    Buffer(Buffer),
    Upval(Upval),
    Class(Box<crate::class::LuauClass>),
    Object(crate::class::LuauObject),
    /// A native in which a script is paused, or that yielded.
    Unfinished(Box<crate::steps::Unfinished>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(size_of::<ObjKind>() <= 104);

/// The heap payload.
pub struct Obj {
    scratch: GcScratch,
    /// The hash that it has as a key, if that has to stay what it is wherever the object is. 0: it is that
    /// of the address.
    hash: Cell<u32>,
    pub kind: ObjKind,
}

impl Obj {
    pub fn new(kind: ObjKind) -> Obj {
        Obj {
            scratch: GcScratch::new(),
            hash: Cell::new(0),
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
                    match &t.cont {
                        Some(Continuation::Resumed(co, _)) => v.strong(co),
                        Some(Continuation::Call(f)) => val(f, v),
                        Some(Continuation::Run(_)) | None => {}
                    }
                }
                let stack = t.th.iter().flat_map(|th| th.held());
                let given = t.given.iter().flatten();
                let frames = t.finalizers.iter().chain(t.dead_frames.iter().map(|(f, _)| f)).chain(stack).chain(given);
                if let Some(fin) = &t.finishing {
                    let values = frames.chain(&fin.args).chain(&fin.left).chain(&fin.result);
                    trace_values(values, from, limit, v)
                } else {
                    trace_values(frames, from, limit, v)
                }
            }
            ObjKind::Buffer(_) => None,
            ObjKind::Unfinished(u) => {
                let kept = u.kept();
                if from == 0 {
                    kept.objects.iter().for_each(|g| v.strong(g));
                }
                trace_values(kept.each_value(), from, limit, v)
            }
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
                t.given = None;
                t.th = None;
            }
            ObjKind::Buffer(_) => {}
            ObjKind::Unfinished(u) => u.clear(),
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

/// The heap of a runtime, which is the thread's while that runs.
pub struct HeapState {
    pub heap: Heap<Obj>,
    pub(crate) meter: crate::memory::Meter,
    pub(crate) shown: Shown,
}

/// What scripts were shown of the objects that were loaded with a state, for which they have to stay the same.
#[derive(Default)]
pub(crate) struct Shown {
    /// By address.
    pub ids: RefCell<FastMap<usize, u64>>,
    /// How often the state was loaded: other objects may be now where scripts saw some before.
    pub loads: Cell<u16>,
}

// The state is only ever touched by the thread it is bound to (`thread_state!`).
#[allow(clippy::arc_with_non_send_sync)]
pub(crate) fn new_heap_state() -> std::sync::Arc<HeapState> {
    std::sync::Arc::new(HeapState {
        // SAFETY: the heap lives in the `Arc` before it allocates.
        heap: unsafe { Heap::new() },
        meter: Default::default(),
        shown: Default::default(),
    })
}

lumen_vm::thread_state! {
    /// The current thread's Luau heap.
    pub struct LuauHeap: HeapState = new_heap_state();
}

/// Whether a state was loaded in this process, so that objects may have a [hash](Obj::hash) of their own.
static LOADED: AtomicBool = AtomicBool::new(false);

fn own_hash(g: &Gc<Obj>) -> &Cell<u32> {
    // SAFETY: `g` keeps the object, and only cells are in this field, which nobody borrows.
    unsafe { &*std::ptr::addr_of!((*(**g).as_ptr()).hash) }
}

/// The hash of the object `g` as a key.
#[inline]
pub(crate) fn hash_of(g: &Gc<Obj>) -> u32 {
    if LOADED.load(Ordering::Relaxed) {
        let kept = own_hash(g).get();
        if kept != 0 {
            return kept;
        }
    }
    address_hash(g)
}

fn address_hash(g: &Gc<Obj>) -> u32 {
    crate::table::pointer_hash(Gc::as_ptr(g) as usize).max(1)
}

/// Have the object `g`, which was just loaded, hash as it did before.
pub(crate) fn keep_hash(g: &Gc<Obj>, hash: u32) {
    LOADED.store(true, Ordering::Relaxed);
    if own_hash(g).replace(hash) == 0 {
        // Another one was there.
        LuauHeap::with(|heap| heap.shown.ids.borrow_mut().remove(&(Gc::as_ptr(g) as usize)));
    }
}

/// Have the object `g`, which was just loaded, be shown as `id`.
pub(crate) fn keep_shown_id(g: &Gc<Obj>, id: u64) {
    if own_hash(g).get() == 0 {
        own_hash(g).set(address_hash(g));
    }
    LuauHeap::with(|heap| heap.shown.ids.borrow_mut().insert(Gc::as_ptr(g) as usize, id));
}

/// What tells the object `g` from all others in what scripts see, also after its state was loaded.
pub(crate) fn shown_id(g: &Gc<Obj>) -> u64 {
    let at = Gc::as_ptr(g) as usize;
    LuauHeap::with(|heap| {
        let Shown { ids, loads } = &heap.shown;
        let hash = own_hash(g);
        if hash.get() == 0 {
            hash.set(address_hash(g));
            // Another one was there.
            ids.borrow_mut().remove(&at);
        }
        let here = || at as u64 | u64::from(loads.get()) << 48;
        ids.borrow().get(&at).copied().unwrap_or_else(here)
    })
}

/// [`shown_id`], if a script may have seen it.
pub(crate) fn id_seen(g: &Gc<Obj>) -> Option<u64> {
    (own_hash(g).get() != 0).then(|| shown_id(g))
}

/// A new object in the current thread's heap.
#[inline]
pub fn alloc(kind: ObjKind) -> Gc<Obj> {
    LuauHeap::with(|s| s.heap.alloc_box(Obj::new(kind)))
}

/// A new function of `proto` in `heap`, with the values of `captured`. A few of them have a place in the
/// object, which stays where it is until it dies.
#[inline]
pub(crate) fn new_closure(
    heap: &Heap<Obj>, proto: &Rc<Proto<Runtime>>, captured: impl ExactSizeIterator<Item: Captured<Runtime>>, env: Option<Gc<Obj>>,
) -> Value {
    let n = captured.len();
    let new = |upvals| heap.alloc_box(Obj::new(ObjKind::Closure(LuauFn::new(VmClosure::over(proto.clone(), upvals), env))));
    if n == 0 || n > NEAR {
        return Value::Function(new(captured.map(Captured::take).collect()));
    }
    let g = new(Captures::default());
    // SAFETY: nothing else knows the object yet.
    let ObjKind::Closure(f) = (unsafe { &mut (*(*g).as_ptr()).kind }) else { unreachable!() };
    capture(f, captured);
    Value::Function(g)
}

/// Make `g`, which nothing looks at yet, the function of `proto` with `captured`.
pub(crate) fn become_closure(g: &Gc<Obj>, proto: Rc<Proto<Runtime>>, captured: Vec<Value>, env: Option<Gc<Obj>>) {
    let near = (1..=NEAR).contains(&captured.len());
    let (own, beside) = if near { (Vec::new(), captured) } else { (captured, Vec::new()) };
    let mut object = g.borrow_mut();
    object.kind = ObjKind::Closure(LuauFn::new(VmClosure::new(proto, own.into_boxed_slice()), env));
    let ObjKind::Closure(f) = &mut object.kind else { unreachable!() };
    if near {
        capture(f, beside.into_iter().map(Given));
    }
}

/// Put `captured` in the place that `f` has for a few values. Its object stays where it is.
#[inline(always)]
fn capture(f: &mut LuauFn, captured: impl Iterator<Item: Captured<Runtime>>) {
    let at = NonNull::from(&mut f.near).cast::<Value>();
    let mut len = 0;
    for v in captured.take(NEAR) {
        // SAFETY: there is room for as many.
        unsafe { at.add(len).write(v.take()) };
        len += 1;
    }
    // SAFETY: they were just written, and `near` does not drop them.
    f.cl.upvals = unsafe { Captures::beside(at, len) };
}

pub fn new_table(t: Table) -> Value {
    Value::Table(alloc(ObjKind::Table(t)))
}

pub fn new_native(name: &'static str, f: NativeFn, upvals: Vec<Value>) -> Value {
    new_entry(name, BoundFn { call: f, leaf: None, path: "" }, upvals)
}

/// [`new_native`] of a function that saved states tell from others with the same `name`.
pub fn new_entry(name: &'static str, f: BoundFn, upvals: Vec<Value>) -> Value {
    Value::Function(alloc(ObjKind::Native(NativeFunc::plain(name, f, upvals))))
}

/// A native in whose calls the script can be paused ([`crate::steps`]).
pub(crate) fn new_steps_native(name: &'static str, f: BoundFn, upvals: Vec<Value>) -> Value {
    Value::Function(alloc(ObjKind::Native(NativeFunc { steps: true, ..NativeFunc::plain(name, f, upvals) })))
}

/// A native bound with `lumen_bind`.
pub fn new_bound(name: &'static str, f: BoundFn, desc: &'static lumen_bind::FnDesc) -> Value {
    Value::Function(alloc(ObjKind::Native(NativeFunc::bound(name, f, desc))))
}

pub fn new_buffer(store: ByteStore) -> Value {
    lumen_vm::footprint::count(store.len());
    Value::Buffer(alloc(ObjKind::Buffer(Buffer {
        store: Rc::new(store),
    })))
}

pub fn new_userdata(tag: u8, meta: Option<Gc<Obj>>, data: Box<dyn Any>) -> Value {
    Value::Userdata(alloc(ObjKind::Userdata(Userdata { tag, meta, data, borrows: Cell::new(0) })))
}

/// Bytes of slab chunks that the thread's heap has mapped, which is that of the runtime that ran last.
pub fn slab_bytes() -> usize {
    LuauHeap::with(|s| s.heap.slab_bytes())
}

/// Live objects in the thread's heap, as [`slab_bytes`].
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

// SAFETY: Obj and Table report counted strong and weak edges only. Native state
// keeps ordinary counted roots. Table positions are clamped to the current
// lengths on every trace, even after a resize.
unsafe impl Counted for Obj {
    fn trace_bound(&self) -> usize {
        match &self.kind {
            ObjKind::Table(t) => t.array_len() + t.hash_len(),
            ObjKind::Closure(c) => c.cl.upvals.len(),
            ObjKind::Native(n) => n.upvals.len(),
            ObjKind::Thread(t) => {
                t.finalizers.len() + t.dead_frames.len() + t.finishing.as_ref().map_or(0, |f| {
                    f.args.len() + f.left.len() + f.result.len()
                }) + t.th.as_ref().map_or(0, |th| th.held().count())
                    + t.given.as_ref().map_or(0, Vec::len)
            }
            ObjKind::Class(c) => c.statics.len(),
            ObjKind::Object(o) => o.members.len(),
            ObjKind::Unfinished(u) => u.kept().each_value().count(),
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
    LuauHeap::with(|s| Workspace::default().collect(&s.heap).expect("memory for a collection"))
}
