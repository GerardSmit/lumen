//! The interpreter's object heap: every [`Object`] lives in a box of the shared `lumen_vm`
//! heap ([`PyHeap`], one per interpreter thread state, moved with the GIL), is reference counted
//! (an object dies, deterministically, when its last [`Obj`] goes) and, when it can take part in
//! a cycle, is tracked in the generation lists the cycle collector ([`crate::collect`]) works on.
//!
//! This module is the payload side of that contract: what every object references
//! ([`traverse`], CPython's `tp_traverse`) and how it drops those references ([`clear`],
//! `tp_clear`). `traverse` reports each strong reference exactly once and never reports a
//! reference that is not a real strong one: an unreported reference only makes its target look
//! externally held (a leak at worst), a spurious one could free a live object.

use crate::bind::Py;
use crate::dict::PyDict;
use crate::object::*;
use crate::vm::Frame;
use lumen_bind::{Class, Trace, Visit};
use lumen_vm::collect::generations::{Generational, Generations};
use lumen_vm::heap::{Gc, GcBox, GcPayload, Heap, SharedPayload, Visitor};
use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

/// One interpreter's heap and collector state. It follows the interpreter from thread to thread
/// as the GIL changes hands (`threads`): the generation lists hold raw pointers to every
/// container, so there must be one set, not one per OS thread.
pub struct PyHeapState {
    /// Objects whose finalizer is waiting for the interpreter (see
    /// [`crate::collect::defer_finalizer`]). First, so they die before the heap does.
    pub(crate) finalizers: RefCell<Vec<Obj>>,
    pub(crate) gens: Generations<Object>,
    /// Bumped when a type changes, invalidating the per-type `__del__` caches.
    pub(crate) epoch: Cell<u64>,
    /// `Py_FinalizeEx` is tearing the interpreter down (`sys.is_finalizing()`).
    pub(crate) finalizing: Cell<bool>,
    pub heap: Heap<Object>,
}

// The state is only ever touched by the thread holding the GIL (`thread_state!`, `threads`).
#[allow(clippy::arc_with_non_send_sync)]
fn new_state() -> Arc<PyHeapState> {
    Arc::new(PyHeapState {
        finalizers: RefCell::new(Vec::new()),
        gens: Generations::new(),
        epoch: Cell::new(0),
        finalizing: Cell::new(false),
        // SAFETY: the heap lives in the `Arc` before it allocates.
        heap: unsafe { Heap::new() },
    })
}

lumen_vm::thread_state! {
    /// The heap of the interpreter running on this thread.
    pub struct PyHeap: PyHeapState = new_state();
}

thread_local! {
    /// Mirrors the heap's "collection due" flag where `poll` reads it with one plain TLS load
    /// (it runs at every backward jump and call). Moves with the heap (`threads`).
    static GC_DUE: Cell<bool> = const { Cell::new(false) };
    /// The attention word of the shared thread running on this OS thread (null when none), so a
    /// collection that comes due inside a native loop runs at its next loop poll, as CPython's
    /// eval breaker does.
    static ATTN: Cell<*mut u32> = const { Cell::new(std::ptr::null_mut()) };
}

/// Whether allocations pushed generation 0 over its threshold since the last check.
#[inline(always)]
pub fn gc_due() -> bool {
    GC_DUE.get()
}

pub(crate) fn take_gc_due() -> bool {
    GC_DUE.replace(false)
}

pub(crate) fn put_gc_due(due: bool) {
    GC_DUE.set(due);
}

/// Installs `p` as the running shared thread's attention word; returns the previous one.
pub(crate) fn set_attention(p: *mut u32) -> *mut u32 {
    ATTN.replace(p)
}

#[cold]
fn gc_came_due() {
    GC_DUE.set(true);
    let p = ATTN.get();
    if !p.is_null() {
        // SAFETY: installed by the shared thread running on this OS thread, which outlives its
        // installation (`set_attention` is undone when it stops running).
        unsafe { *p |= ATTN_POLL };
    }
}

const ATTN_POLL: u32 = lumen_vm::bytecode::debug::attn::POLL;

/// A new object, tracked by the cycle collector when `track`.
#[inline]
pub fn alloc(o: Object, track: bool) -> Obj {
    PyHeap::with(|s| {
        let g = s.heap.alloc_box(o);
        if track && s.gens.track(&g) {
            gc_came_due();
        }
        Obj::from_gc(g)
    })
}

/// A dying tracked object leaves the generation lists.
#[inline]
pub(crate) fn freed(o: &Object) {
    PyHeap::try_with(|s| s.gens.freed(o));
}

/// Bytes of address space this thread's object slab holds.
pub fn slab_bytes() -> usize {
    PyHeap::with(|s| s.heap.chunk_count() * lumen_vm::heap::CHUNK_BYTES)
}

/// Live objects in this thread's heap.
pub fn live_objects() -> i64 {
    PyHeap::with(|s| s.heap.live_objects())
}

// SAFETY: `gc.scratch` is a `GcScratch` field; the default single slot class is used.
unsafe impl GcPayload for Object {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Object, gc) + std::mem::offset_of!(GcCell, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, _limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            traverse_edges(self, &mut |t: &Obj| v.strong(t.gc_box()), false);
        }
        None
    }

    fn clear(&mut self) {
        clear(self);
    }

    fn clear_box(this: &GcBox<Self>) {
        clear(this.get());
    }

    fn sweep_weak_box(_this: &GcBox<Self>, _is_garbage: impl FnMut(&GcBox<Self>) -> bool) {}
}

// SAFETY: objects are only reached through `Obj` (shared) or `Obj::get_mut` (the sole handle);
// the collector clears them through `clear_box`, by interior mutability.
unsafe impl SharedPayload for Object {}

// SAFETY: `gc.slot` is a `GenSlot`; `Drop for Object` untracks first thing (`freed`).
unsafe impl Generational for Object {
    const GEN_SLOT_OFFSET: usize = std::mem::offset_of!(Object, gc) + std::mem::offset_of!(GcCell, slot);
}

/// A borrowed handle to a live box (never dropped).
pub(crate) fn view(g: &Gc<Object>) -> &Obj {
    // SAFETY: `Obj` is a transparent wrapper of `Gc<Object>`.
    unsafe { &*(g as *const Gc<Object>).cast::<Obj>() }
}

/// Owned handles from heap handles.
pub(crate) fn objs(v: Vec<Gc<Object>>) -> Vec<Obj> {
    v.into_iter().map(Obj::from_gc).collect()
}

// ---- traverse / clear ---------------------------------------------------------------------------

/// An object handle is one edge (a `#[class]` field holding an object).
impl Trace for Obj {
    fn trace(&self, v: &mut dyn Visit) {
        v.edge(self);
    }
}

impl Trace for Value {
    fn trace(&self, v: &mut dyn Visit) {
        if let Value::Obj(o) = self {
            v.edge(o);
        }
    }

    fn clear(&mut self) {
        *self = Value::None;
    }
}

impl<T: Class> Trace for Py<T> {
    fn trace(&self, v: &mut dyn Visit) {
        self.value().trace(v);
    }

    fn clear(&mut self) {
        self.release();
    }
}

impl Trace for PyDict {
    fn trace(&self, v: &mut dyn Visit) {
        for e in self.iter() {
            e.key.trace(v);
            e.val.trace(v);
        }
    }

    fn clear(&mut self) {
        PyDict::clear(self);
    }
}

/// A [`Visit`] that hands the objects among the edges to a closure.
struct Sink<'a>(&'a mut dyn FnMut(&Obj));

impl Visit for Sink<'_> {
    fn edge(&mut self, target: &dyn Any) {
        if let Some(o) = target.downcast_ref::<Obj>() {
            (self.0)(o);
        }
    }
}

#[derive(Clone, Copy)]
struct Hooks {
    trace: fn(&dyn Any, &mut dyn Visit),
    clear: fn(&mut dyn Any),
}

/// The hooks are plain function pointers keyed by type, shared by every thread.
static HOOKS: std::sync::Mutex<Option<HashMap<TypeId, Hooks>>> = std::sync::Mutex::new(None);

fn hooks_table() -> std::sync::MutexGuard<'static, Option<HashMap<TypeId, Hooks>>> {
    HOOKS.lock().unwrap_or_else(|e| e.into_inner())
}

fn trace_hook<T: Class>(state: &dyn Any, v: &mut dyn Visit) {
    if let Some(t) = state.downcast_ref::<T>() {
        t.gc_trace(v);
    }
}

fn clear_hook<T: Class>(state: &mut dyn Any) {
    if let Some(t) = state.downcast_mut::<T>() {
        t.gc_clear();
    }
}

/// Makes the native state of class `T` visible to the collector (called when `T`'s type object is
/// created).
pub fn register<T: Class>() {
    hooks_table().get_or_insert_with(HashMap::new).entry(TypeId::of::<T>()).or_insert(Hooks { trace: trace_hook::<T>, clear: clear_hook::<T> });
}

fn hooks_for(state: &dyn Any) -> Option<Hooks> {
    let id = state.type_id();
    hooks_table().as_ref().and_then(|h| h.get(&id).copied())
}

fn val(v: &Value, visit: &mut dyn FnMut(&Obj)) {
    if let Value::Obj(o) = v {
        visit(o);
    }
}

fn frame(fr: &Frame, visit: &mut dyn FnMut(&Obj)) {
    for v in fr.locals.iter().flatten() {
        val(v, visit);
    }
    for c in &fr.cells {
        visit(c);
    }
    visit(&fr.globals);
    if let Some(n) = &fr.names {
        visit(n);
    }
    if let Some(f) = &fr.func {
        visit(f);
    }
    if let Some(th) = &fr.sh {
        for v in th.values() {
            val(v, visit);
        }
    }
}

fn iter_state(st: &IterState, visit: &mut dyn FnMut(&Obj)) {
    match st {
        IterState::List { list: o, .. }
        | IterState::Tuple { tup: o, .. }
        | IterState::Str { s: o, .. }
        | IterState::Bytes { b: o, .. }
        | IterState::Dict { dict: o, .. }
        | IterState::Set { set: o, .. } => visit(o),
        IterState::Seq { obj: v, .. } | IterState::Reversed { seq: v, .. } | IterState::Enumerate { it: v, .. } => val(v, visit),
        IterState::CallIter { f, sentinel, .. } => {
            val(f, visit);
            val(sentinel, visit);
        }
        IterState::Zip { its, .. } => {
            for v in its {
                val(v, visit);
            }
        }
        IterState::Map { f, its, .. } => {
            val(f, visit);
            for v in its {
                val(v, visit);
            }
        }
        IterState::Filter { f, it } => {
            val(f, visit);
            val(it, visit);
        }
        IterState::Range { .. } | IterState::Native(_) | IterState::Running | IterState::Empty => {}
    }
}

/// Calls `visit` once for every strong reference `o` holds to an object.
pub fn traverse(o: &Object, visit: &mut dyn FnMut(&Obj)) {
    traverse_edges(o, visit, true);
}

fn traverse_edges(o: &Object, visit: &mut dyn FnMut(&Obj), reentrant: bool) {
    if let Some(c) = &*o.cls {
        visit(c);
    }
    if let Ok(d) = o.dict.try_borrow() {
        if let Some(d) = &*d {
            visit(d);
        }
    }
    match &o.kind {
        Kind::Tuple(items) => {
            for v in items {
                val(v, visit);
            }
        }
        Kind::List(l) => {
            if let Ok(l) = l.try_borrow() {
                for v in l.iter() {
                    val(v, visit);
                }
            }
        }
        Kind::Dict(d) | Kind::Set(d) | Kind::FrozenSet(d) => {
            if let Ok(d) = d.try_borrow() {
                if let Some(row) = d.row() {
                    // A public visitor can call d.get() while inspecting a key.
                    // That materializes the entries and moves the original keys.
                    // Release the row borrow first. GC tracing visits the actual
                    // edges without copying or changing their reference counts.
                    let snapshot;
                    let keys = if reentrant {
                        snapshot = row.clone();
                        drop(row);
                        &snapshot
                    } else {
                        &*row
                    };
                    for key in keys.keys() {
                        visit(key);
                    }
                } else {
                    for e in d.iter() {
                        val(&e.key, visit);
                        val(&e.val, visit);
                    }
                }
            }
        }
        Kind::Type(td) => {
            if let Ok(b) = td.bases.try_borrow() {
                for c in b.iter() {
                    visit(c);
                }
            }
            if let Ok(m) = td.mro.try_borrow() {
                for c in m.iter() {
                    visit(c);
                }
            }
        }
        Kind::Function(f) => {
            visit(&f.globals);
            if let Ok(d) = f.defaults.try_borrow() {
                for v in d.iter() {
                    val(v, visit);
                }
            }
            if let Ok(d) = f.kwdefaults.try_borrow() {
                for (k, v) in d.iter() {
                    visit(k);
                    val(v, visit);
                }
            }
            for c in &f.closure {
                visit(c);
            }
            for v in f.shared.upvals().iter().chain(f.shared.twin_upvals()) {
                val(v, visit);
            }
            if let Ok(a) = f.annotations.try_borrow() {
                if let Some(a) = &*a {
                    visit(a);
                }
            }
            if let Ok(a) = f.annotate.try_borrow() {
                if let Some(a) = &*a {
                    visit(a);
                }
            }
            if let Ok(t) = f.type_params.try_borrow() {
                if let Some(t) = &*t {
                    val(t, visit);
                }
            }
        }
        Kind::Method(a, b) => {
            val(a, visit);
            val(b, visit);
        }
        Kind::Native(nd) => {
            if let Some(NativeOwner::Class(c)) = &nd.owner {
                visit(c);
            }
        }
        Kind::Cell(c) => {
            if let Ok(c) = c.try_borrow() {
                if let Some(v) = &*c {
                    val(v, visit);
                }
            }
        }
        Kind::Generator(gd) => {
            if let Ok(s) = gd.state.try_borrow() {
                if let Some(fr) = s.frame() {
                    frame(fr, visit);
                }
            }
        }
        Kind::Exception(e) => {
            if let Ok(e) = e.try_borrow() {
                val(&e.args, visit);
                if let Some(c) = &e.cause {
                    visit(c);
                }
                if let Some(c) = &e.context {
                    visit(c);
                }
                for t in &e.tb {
                    visit(&t.globals);
                }
                if let Some((_, tb)) = &e.tb_cache {
                    val(tb, visit);
                }
            }
        }
        Kind::Slice(a, b, c) | Kind::Super(a, b, c) => {
            val(a, visit);
            val(b, visit);
            val(c, visit);
        }
        Kind::Iter(st) => {
            if let Ok(st) = st.try_borrow() {
                iter_state(&st, visit);
            }
        }
        Kind::Property(p) => {
            val(&p.fget, visit);
            val(&p.fset, visit);
            val(&p.fdel, visit);
            val(&p.doc, visit);
        }
        Kind::StaticMethod(v) | Kind::ClassMethod(v) | Kind::AsyncGenValue(v) => val(v, visit),
        Kind::DictView(d, _) => visit(d),
        Kind::Opaque(cell) => {
            if let Ok(b) = cell.try_borrow() {
                let state: &dyn Any = &**b;
                if let Some(h) = hooks_for(state) {
                    (h.trace)(state, &mut Sink(&mut *visit));
                }
            }
        }
        Kind::Instance
        | Kind::Str(_)
        | Kind::Int(_)
        | Kind::Float(_)
        | Kind::Complex(..)
        | Kind::Bytes(_)
        | Kind::ByteArray(_)
        | Kind::Module
        | Kind::Code(_)
        | Kind::Range(_)
        | Kind::BigRange(_)
        | Kind::Frame => {}
    }
}

/// The objects `o` refers to, one entry per reference.
pub fn referents(o: &Object) -> Vec<Obj> {
    let mut out = Vec::new();
    traverse(o, &mut |t| out.push(t.clone()));
    out
}

/// Drops the references `o` holds that can be dropped (CPython's `tp_clear`), breaking the cycles
/// it is part of. What is taken out is released only after every borrow of `o`'s state ended.
pub fn clear(o: &Object) {
    let dict = o.dict.try_borrow_mut().ok().and_then(|mut d| d.take());
    match &o.kind {
        Kind::List(l) => {
            let old = l.try_borrow_mut().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
            drop(old);
        }
        Kind::Dict(d) | Kind::Set(d) | Kind::FrozenSet(d) => {
            let old = d.try_borrow_mut().map(|mut b| b.take_all()).ok();
            drop(old);
        }
        Kind::Type(td) => {
            let bases = td.bases.try_borrow_mut().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
            let mro = td.mro.try_borrow_mut().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
            drop((bases, mro));
        }
        Kind::Function(f) => {
            let defaults = f.defaults.try_borrow_mut().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
            let kwdefaults = f.kwdefaults.try_borrow_mut().map(|mut b| std::mem::take(&mut *b)).unwrap_or_default();
            let ann = f.annotations.try_borrow_mut().ok().and_then(|mut b| b.take());
            let annotate = f.annotate.try_borrow_mut().ok().and_then(|mut b| b.take());
            let params = f.type_params.try_borrow_mut().ok().and_then(|mut b| b.take());
            drop((defaults, kwdefaults, ann, annotate, params));
        }
        Kind::Cell(c) => {
            let old = c.try_borrow_mut().ok().and_then(|mut b| b.take());
            drop(old);
        }
        Kind::Generator(gd) => {
            let old = match gd.state.try_borrow_mut() {
                Ok(mut s) if s.frame().is_some() => s.finish(),
                _ => None,
            };
            drop(old);
        }
        Kind::Exception(e) => {
            let old = e.try_borrow_mut().ok().map(|mut e| {
                let args = std::mem::replace(&mut e.args, Value::tuple(Vec::new()));
                (args, e.cause.take(), e.context.take(), std::mem::take(&mut e.tb), e.tb_cache.take())
            });
            drop(old);
        }
        Kind::Iter(st) => {
            let old = match st.try_borrow_mut() {
                Ok(mut s) if !matches!(&*s, IterState::Running) => Some(std::mem::replace(&mut *s, IterState::Empty)),
                _ => None,
            };
            drop(old);
        }
        Kind::Opaque(cell) => {
            if let Ok(mut b) = cell.try_borrow_mut() {
                let state: &mut dyn Any = &mut **b;
                if let Some(h) = hooks_for(&*state) {
                    (h.clear)(state);
                }
            }
        }
        _ => {}
    }
    drop(dict);
}
