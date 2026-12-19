//! The cycle collector: CPython's generational garbage collector, on the shared one of
//! `lumen_vm`.
//!
//! Reference counting frees everything that is not part of a cycle, immediately. Container
//! objects are additionally tracked in three generations (plus a permanent one for `gc.freeze`;
//! `lumen_vm::collect::generations`); a collection of generation `g` takes the objects of
//! generations `0..=g` as one set, and what only other members of the set keep alive is cyclic
//! garbage (`lumen_vm::collect::collect_set`). As in CPython (PEP 442) the garbage then gets its
//! weak references cleared and their callbacks called, its `__del__` / generator finalizers run
//! once ([`PyCollect::finalize`]), a recheck for resurrection, and finally `tp_clear`
//! ([`crate::heap::clear`]) on what is still unreachable, which lets the reference counts free it.
//!
//! `__del__` and generator close run on refcount death too: `Drop` has no interpreter, so a dying
//! object that needs finalizing is moved into a fresh allocation (keeping its identity and weak
//! references) and queued; the poll sites of the VM run the queue.

use crate::heap::{self, PyHeap};
use crate::object::*;
use crate::vm::*;
use lumen_vm::collect::generations::{GenStats, Generations, GENERATIONS, PERMANENT};
use lumen_vm::collect::CollectHost;
use lumen_vm::heap::Gc;
use std::cell::{Cell, RefCell};

/// Set while the object is in the garbage of a running collection.
const GC_UNREACH: u8 = 2;

pub const DEBUG_STATS: u32 = 1;
pub const DEBUG_COLLECTABLE: u32 = 2;
pub const DEBUG_UNCOLLECTABLE: u32 = 4;
pub const DEBUG_SAVEALL: u32 = 32;

#[inline(always)]
pub fn due() -> bool {
    heap::gc_due()
}

pub fn bump_epoch() {
    PyHeap::with(|s| s.epoch.set(s.epoch.get() + 1));
}

pub fn is_finalizing() -> bool {
    PyHeap::with(|s| s.finalizing.get())
}

fn type_has_del(cls: &Obj, now: u64) -> bool {
    let Kind::Type(td) = &cls.kind else { return false };
    let (epoch, cached) = td.del_cache.get();
    if epoch == now {
        return cached;
    }
    let h = hash_str("__del__");
    let mut found = false;
    if let Ok(mro) = td.mro.try_borrow() {
        for c in mro.iter() {
            let Ok(d) = c.dict.try_borrow() else { continue };
            let Some(Kind::Dict(dd)) = d.as_ref().map(|d| &d.kind) else { continue };
            let Ok(dd) = dd.try_borrow() else { continue };
            if let Some(i) = dd.find_str(h, "__del__") {
                found = !matches!(dd.get(i).map(|e| &e.val), Some(Value::None));
                break;
            }
        }
    }
    td.del_cache.set((now, found));
    found
}

/// Whether finalizing `o` runs something: a `__del__`, closing a suspended generator, or
/// the "never awaited" warning of a coroutine that never started.
fn wants_finalizer(o: &Object, epoch: u64) -> bool {
    match &o.kind {
        Kind::Generator(gd) => match gd.state.try_borrow() {
            Ok(s) => match s.state() {
                lumen_vm::exec::State::Suspended(_) => true,
                lumen_vm::exec::State::Created(_) => gd.kind == GenKind::Coroutine,
                _ => false,
            },
            Err(_) => false,
        },
        _ => o.cls.as_ref().is_some_and(|c| type_has_del(c, epoch)),
    }
}

/// Called from `Drop for Object` before anything is released: when the dying object has to be
/// finalized, moves it into a fresh allocation (same identity, weak references follow) and queues
/// that for the interpreter. Returns true when it did, and the caller then lets the husk go.
pub fn defer_finalizer(o: &mut Object) -> bool {
    if o.cls.is_none() && !matches!(o.kind, Kind::Generator(_)) {
        return false;
    }
    let Some(epoch) = PyHeap::try_with(|s| s.epoch.get()) else { return false };
    if !wants_finalizer(o, epoch) {
        return false;
    }
    let id = o.id.replace(0);
    let moved = Object {
        cls: o.cls.take().into(),
        dict: RefCell::new(o.dict.get_mut().take()),
        id: Cell::new(id),
        gc: GcCell::new(),
        kind: std::mem::replace(&mut o.kind, Kind::Instance),
    };
    moved.gc.slot.flags.set(GC_FINALIZED);
    let rc = Object::alloc(moved);
    if id != 0 {
        crate::weak::retarget(id, &rc);
    }
    PyHeap::with(|s| s.finalizers.borrow_mut().push(rc));
    crate::weak::mark_pending();
    true
}

/// The objects waiting for their finalizer to run.
pub fn take_finalizers() -> Vec<Obj> {
    PyHeap::try_with(|s| std::mem::take(&mut *s.finalizers.borrow_mut())).unwrap_or_default()
}

// ---- the heap's public face (the `gc` module) -------------------------------------------------------

fn with_gens<X>(f: impl FnOnce(&Generations<Object>) -> X) -> X {
    PyHeap::with(|s| f(&s.gens))
}

pub fn enabled() -> bool {
    with_gens(|g| g.enabled())
}

pub fn set_enabled(on: bool) {
    with_gens(|g| g.set_enabled(on));
}

pub fn counts() -> [usize; GENERATIONS] {
    with_gens(|g| g.counts())
}

pub fn thresholds() -> [usize; GENERATIONS] {
    with_gens(|g| g.thresholds())
}

pub fn set_thresholds(t: [Option<usize>; GENERATIONS]) {
    with_gens(|g| g.set_thresholds(t));
}

pub fn stats() -> [GenStats; GENERATIONS] {
    with_gens(|g| g.stats())
}

pub fn generation_sizes() -> ([usize; GENERATIONS], usize) {
    with_gens(|g| g.sizes())
}

/// Strong handles to the objects of the generations `gens` (in that order).
fn members(gens: &[usize]) -> Vec<Obj> {
    heap::objs(with_gens(|g| g.members(gens)))
}

/// `gc.is_tracked`: whether the collector looks at `o`. Dicts count as tracked only once they hold
/// something that may be tracked, as in CPython.
pub fn is_tracked(o: &Obj) -> bool {
    if !o.gc.slot.is_tracked() {
        return false;
    }
    match &o.kind {
        Kind::Dict(d) => d.try_borrow().map(|d| {
            // Inline records own only exact strings and immediate numbers.
            d.row().is_none() && d.iter().any(|e| holds_tracked(&e.key) || holds_tracked(&e.val))
        }).unwrap_or(true),
        _ => true,
    }
}

fn holds_tracked(v: &Value) -> bool {
    matches!(v, Value::Obj(o) if o.gc.slot.is_tracked())
}

pub fn is_finalized(o: &Obj) -> bool {
    o.gc.slot.flags.get() & GC_FINALIZED != 0
}

/// `gc.get_objects`: the tracked objects of one generation, or of all three.
pub fn objects(generation: Option<usize>) -> Vec<Obj> {
    let gens: Vec<usize> = match generation {
        Some(g) => vec![g],
        None => vec![0, 1, 2],
    };
    members(&gens).into_iter().filter(is_tracked).collect()
}

/// `gc.get_referrers`: the tracked objects holding a reference to any of `targets`.
pub fn referrers(targets: &[Value]) -> Vec<Obj> {
    let wanted: Vec<*const Object> = targets.iter().filter_map(|v| v.as_obj().map(Obj::as_ptr)).collect();
    let mut out = Vec::new();
    for o in members(&[0, 1, 2, PERMANENT]) {
        let mut hit = false;
        heap::traverse(&o, &mut |t: &Obj| hit |= wanted.contains(&Obj::as_ptr(t)));
        if hit {
            out.push(o);
        }
    }
    out
}

/// `gc.freeze`: every tracked object moves to the permanent generation.
pub fn freeze() {
    with_gens(|g| g.freeze());
}

/// `gc.unfreeze`: the permanent generation joins the oldest one.
pub fn unfreeze() {
    with_gens(|g| g.unfreeze());
}

// ---- the collection -------------------------------------------------------------------------------

/// The collector's per-interpreter state.
#[derive(Default)]
pub struct GcState {
    pub debug: u32,
    /// `gc.garbage`.
    pub garbage: Option<Value>,
    /// `gc.callbacks`.
    pub callbacks: Option<Value>,
}

/// Takes a tuple that holds nothing collectable out of the lists (CPython's `untrack_tuples`).
fn untrack_if_atomic_tuple(gens: &Generations<Object>, g: &Gc<Object>) -> bool {
    let o = heap::view(g);
    let Kind::Tuple(items) = &o.kind else { return false };
    if items.iter().any(|v| matches!(v, Value::Obj(x) if x.gc.slot.is_tracked())) {
        return false;
    }
    gens.untrack(o);
    true
}

/// The Python side of a collection: weak references, finalizers, `gc.garbage`.
struct PyCollect<'a> {
    it: &'a mut Interp,
    debug: u32,
}

fn by_seq(garbage: &[Gc<Object>]) -> Vec<&Obj> {
    let mut v: Vec<&Obj> = garbage.iter().map(heap::view).collect();
    v.sort_by_key(|o| o.gc.slot.seq());
    v
}

impl CollectHost<Object> for PyCollect<'_> {
    const FINALIZES: bool = true;

    /// CPython's `handle_weakrefs` and `finalize_garbage`, in allocation order.
    fn finalize(&mut self, garbage: &[Gc<Object>]) -> bool {
        let order = by_seq(garbage);
        for o in &order {
            o.gc.slot.flags.set(o.gc.slot.flags.get() | GC_UNREACH);
        }
        self.it.gc_handle_weakrefs(&order);
        let epoch = PyHeap::with(|s| s.epoch.get());
        for o in &order {
            if o.gc.slot.flags.get() & GC_FINALIZED == 0 && wants_finalizer(o, epoch) {
                o.gc.slot.flags.set(o.gc.slot.flags.get() | GC_FINALIZED);
                self.it.finalize_object(o);
            }
        }
        for o in &order {
            o.gc.slot.flags.set(o.gc.slot.flags.get() & !GC_UNREACH);
        }
        true
    }

    /// What is still garbage is cleared (and dies) in allocation order; under `DEBUG_SAVEALL`
    /// it goes to `gc.garbage` instead.
    fn retain(&mut self, garbage: &mut Vec<Gc<Object>>) {
        garbage.sort_by_key(|g| heap::view(g).gc.slot.seq());
        if self.debug & DEBUG_COLLECTABLE != 0 {
            for g in garbage.iter() {
                let line = self.it.gc_object_line("collectable", heap::view(g));
                self.it.gc_debug_line(line);
            }
        }
        if self.debug & DEBUG_SAVEALL != 0 {
            let saved: Vec<Value> = garbage.drain(..).map(|g| Value::Obj(Obj::from_gc(g))).collect();
            if let Some(Value::Obj(list)) = self.it.native_state::<GcState>().garbage.clone() {
                if let Kind::List(l) = &list.kind {
                    l.borrow_mut().extend(saved);
                }
            }
        }
    }
}

impl Interp {
    pub fn bump_type_epoch(&mut self) {
        self.type_epoch += 1;
        bump_epoch();
    }

    /// Runs a collection when allocations pushed generation 0 over its threshold (called from
    /// `poll`).
    #[cold]
    #[inline(never)]
    pub fn gc_auto(&mut self) {
        heap::take_gc_due();
        if let Some(g) = with_gens(|g| g.scheduled()) {
            self.gc_collect_checked(g);
        }
    }

    /// `gc.collect(generation)`: the number of unreachable objects found, 0 when a collection is
    /// already running.
    pub fn gc_collect_checked(&mut self, generation: usize) -> usize {
        if !with_gens(|g| g.begin_collecting()) {
            return 0;
        }
        self.gc_callbacks("start", generation, 0, 0);
        let (m, n) = self.gc_run(generation);
        self.gc_callbacks("stop", generation, m, n);
        with_gens(|g| g.end_collecting());
        self.run_weak_callbacks();
        m + n
    }

    /// A full collection without callbacks, for shutdown and for reclaiming memory.
    pub fn gc_collect_quiet(&mut self) -> usize {
        if !with_gens(|g| g.begin_collecting()) {
            return 0;
        }
        let (m, n) = self.gc_run(GENERATIONS - 1);
        with_gens(|g| g.end_collecting());
        self.run_weak_callbacks();
        m + n
    }

    /// Before a `MemoryError` for the heap budget: whether collecting cycles may have freed some.
    pub fn gc_reclaim(&mut self) -> bool {
        enabled() && self.gc_collect_quiet() > 0
    }

    fn gc_callbacks(&mut self, phase: &str, generation: usize, collected: usize, uncollectable: usize) {
        let Some(Value::Obj(list)) = self.native_state::<GcState>().callbacks.clone() else { return };
        let cbs: Vec<Value> = match &list.kind {
            Kind::List(l) => l.borrow().clone(),
            _ => return,
        };
        if cbs.is_empty() {
            return;
        }
        let info = self.new_dict();
        dict_set_str(&info, "generation", Value::Int(generation as i64));
        dict_set_str(&info, "collected", Value::Int(collected as i64));
        dict_set_str(&info, "uncollectable", Value::Int(uncollectable as i64));
        for cb in cbs {
            let args = vec![Value::str(phase), Value::Obj(info.clone())];
            if let Err(e) = self.call(&cb, args, Vec::new()) {
                self.write_unraisable(&e, None, Some(&cb));
            }
        }
    }

    fn gc_debug_line(&mut self, text: String) {
        self.print_to_sys_stderr(&text);
    }

    /// `gc_collect_main`: collects generation `gen` (and the younger ones); returns the number of
    /// objects freed and of uncollectable ones.
    fn gc_run(&mut self, gen: usize) -> (usize, usize) {
        let debug = self.native_state::<GcState>().debug;
        let t0 = self.platform.borrow().monotonic_ns();
        if debug & DEBUG_STATS != 0 {
            let (sizes, perm) = generation_sizes();
            self.gc_debug_line(format!(
                "gc: collecting generation {gen}...\ngc: objects in each generation: {} {} {}\ngc: objects in permanent generation: {perm}\n",
                sizes[0], sizes[1], sizes[2]
            ));
        }
        // Held across the collection: finalizers may hand the GIL (and this thread's binding of
        // the heap) to another thread.
        let st = PyHeap::handle();
        let mut host = PyCollect { it: self, debug };
        let stats = st.gens.collect(&st.heap, gen, &mut host, |g| !untrack_if_atomic_tuple(&st.gens, g));
        let collected = stats.garbage + stats.retained;
        let uncollectable = 0;
        if debug & DEBUG_STATS != 0 {
            let t1 = self.platform.borrow().monotonic_ns();
            let secs = t1.saturating_sub(t0) as f64 / 1e9;
            self.gc_debug_line(format!("gc: done, {} unreachable, {uncollectable} uncollectable, {secs:.4}s elapsed\n", collected + uncollectable));
        }
        (collected, uncollectable)
    }

    fn gc_object_line(&mut self, what: &str, o: &Obj) -> String {
        let v = Value::Obj(o.clone());
        let t = self.type_name_of(&v);
        format!("gc: {what} <{t} {:#x}>\n", self.id_of(&v))
    }

    /// `handle_weakrefs`: clears the weak references to the garbage and calls the callbacks of
    /// those that are not garbage themselves.
    fn gc_handle_weakrefs(&mut self, garbage: &[&Obj]) {
        let mut calls: Vec<Obj> = Vec::new();
        for o in garbage {
            let id = o.id.get();
            if id == 0 {
                continue;
            }
            for wr in crate::weak::clear_refs(id) {
                if wr.gc.slot.flags.get() & GC_UNREACH == 0 && crate::weak::has_callback(&wr) {
                    calls.push(wr);
                }
            }
        }
        for wr in calls {
            if let Some(cb) = crate::weak::take_callback(&wr) {
                if let Err(e) = self.call(&cb, vec![Value::Obj(wr.clone())], Vec::new()) {
                    self.write_unraisable(&e, None, Some(&cb));
                }
            }
        }
    }

    /// Runs the finalizer of `o`: its `__del__`, or the close (or never-awaited warning) of a
    /// generator.
    pub fn finalize_object(&mut self, o: &Obj) {
        if let Kind::Generator(gd) = &o.kind {
            self.finalize_generator(o, gd);
            return;
        }
        let Some(cls) = o.cls.clone() else { return };
        let Some(del) = self.lookup_mro(&cls, "__del__") else { return };
        if del.is_none() {
            return;
        }
        let this = Value::Obj(o.clone());
        let r = match self.bind_descr(&del, &this, &cls) {
            Ok(bound) => self.call(&bound, Vec::new(), Vec::new()),
            Err(e) => Err(e),
        };
        if let Err(e) = r {
            self.write_unraisable(&e, None, Some(&del));
        }
    }

    fn finalize_generator(&mut self, o: &Obj, gd: &GenData) {
        let created = matches!(gd.state.borrow().state(), lumen_vm::exec::State::Created(_));
        let this = Value::Obj(o.clone());
        if gd.kind == GenKind::Coroutine && created {
            gd.end();
            let name = gd.qualname.borrow().to_string();
            let msg = format!("coroutine '{name}' was never awaited");
            if let Err(e) = crate::builtins::warningsm::warn_category(self, "RuntimeWarning", &msg, 1) {
                self.write_unraisable(&e, None, Some(&this));
            }
            return;
        }
        if gd.kind == GenKind::AsyncGen && gd.hooks_inited.get() {
            let finalizer = self.native_state::<crate::builtins::genm::AsyncGenHooks>().finalizer.clone();
            if let Some(f) = finalizer {
                if let Err(e) = self.call(&f, vec![this.clone()], Vec::new()) {
                    self.write_unraisable(&e, None, Some(&f));
                }
                return;
            }
        }
        if let Err(e) = self.gen_close(o) {
            self.write_unraisable(&e, None, Some(&this));
        }
    }

    /// Runs the queued finalizers and weak-reference callbacks of objects that died since the
    /// last check.
    pub fn run_weak_callbacks(&mut self) {
        while crate::weak::has_pending() {
            let finalizers = take_finalizers();
            let dead = crate::weak::take_pending();
            for o in finalizers {
                self.finalize_object(&o);
            }
            for r in dead {
                if let Some(cb) = crate::weak::take_callback(&r) {
                    if let Err(e) = self.call(&cb, vec![Value::Obj(r.clone())], Vec::new()) {
                        self.write_unraisable(&e, None, Some(&cb));
                    }
                }
            }
        }
    }

    // ---- shutdown -----------------------------------------------------------------------------

    /// `Py_FinalizeEx` after the exit hooks ran: a collection, then the modules are torn down
    /// the way CPython does (`sys.modules` emptied, module dicts overwritten with `None` in
    /// reverse import order, `sys` and `builtins` last), collecting in between so `__del__`
    /// methods and weakref callbacks run in CPython's order.
    pub fn finalize_modules(&mut self) {
        PyHeap::with(|s| s.finalizing.set(true));
        self.gc_collect_quiet();

        let modules = self.modules.clone();
        let entries: Vec<(Value, Value)> = match &modules.kind {
            Kind::Dict(d) => d.borrow().iter().map(|e| (e.key.clone(), e.val.clone())).collect(),
            _ => Vec::new(),
        };
        let sys = self.sys_module.clone();
        let mut weaklist: Vec<WeakObj> = Vec::new();
        for (name, m) in &entries {
            if let (Value::Obj(mo), Some(n)) = (m, name.as_obj()) {
                let special = sys.as_ref().is_some_and(|s| Obj::ptr_eq(s, mo)) || name.as_str() == Some("builtins");
                if matches!(mo.kind, Kind::Module) && !special {
                    weaklist.push(Obj::downgrade(mo));
                }
                dict_set_name(&modules, n, Value::None);
            }
        }
        drop(entries);
        if let Kind::Dict(d) = &modules.kind {
            let old = d.borrow_mut().take_all();
            drop(old);
        }
        self.main_globals = None;
        self.run_weak_callbacks();
        self.gc_collect_quiet();

        for w in weaklist.iter().rev() {
            if let Some(m) = w.upgrade() {
                let d = self.module_dict(&m);
                self.clear_module_dict(&d);
            }
        }
        drop(weaklist);
        self.gc_collect_quiet();
        crate::builtins::iom::flush_std_streams(self);

        if let Some(sys) = self.sys_module.clone() {
            let d = self.module_dict(&sys);
            for name in ["path", "argv", "meta_path", "path_hooks", "path_importer_cache"] {
                if let Value::Obj(n) = Value::str(name) {
                    dict_del_name(&d, &n);
                }
            }
            self.run_weak_callbacks();
            self.clear_module_dict(&d);
        }
        let builtins = self.builtins.clone();
        self.clear_module_dict(&builtins);
        self.gc_collect_quiet();
        self.run_weak_callbacks();
        self.flush_out();
    }

    /// `_PyModule_ClearDict`: names with a single leading underscore become `None` first, then
    /// everything except `__builtins__`.
    fn clear_module_dict(&mut self, d: &Obj) {
        let keys: Vec<Obj> = match &d.kind {
            Kind::Dict(dd) => dd.borrow().iter().filter_map(|e| e.key.as_obj().cloned()).collect(),
            _ => return,
        };
        let names: Vec<(Obj, String)> = keys.into_iter().filter_map(|k| k.kind_str().map(|s| (k.clone(), s))).collect();
        for pass in 0..2 {
            for (key, name) in &names {
                let hit = if pass == 0 {
                    name.starts_with('_') && !name.starts_with("__")
                } else {
                    name != "__builtins__"
                };
                if hit && dict_get_name(d, key).is_some() {
                    dict_set_name(d, key, Value::None);
                    self.run_weak_callbacks();
                }
            }
        }
    }
}

impl Object {
    fn kind_str(&self) -> Option<String> {
        match &self.kind {
            Kind::Str(s) => Some(s.s.to_string()),
            _ => None,
        }
    }
}
