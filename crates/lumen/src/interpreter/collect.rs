//! The cycle collector.
//!
//! An object whose strong count exceeds the references it receives from other heap nodes has an
//! *external* holder — the Rust stack, a scope, the global, a side table — so it and everything
//! it reaches is live; everything else is referenced only from unreachable cycles and is
//! reclaimed by breaking its references. No root enumeration is needed, so a collection may run
//! in the middle of evaluation.
//!
//! The collector allocates almost nothing: it walks the slab chunks and the scope registry in
//! place, keeps its per-node scratch inside the nodes (an object's `gc_internal` word, 16 bits
//! of padding in a scope's binding map), visits edges through callbacks instead of collecting
//! them, and marks with a stack of raw pointers that steps through large property maps in
//! bounded chunks. Only the garbage itself is held (strongly) across the sweep, so its
//! destructors cannot free a node whose side-table entries are still to be evicted.
use super::{Callable, Env, Exotic, Interp, Scope};
use crate::fasthash::{FastMap, FastSet};
use crate::value::gc_edges::{visit_object_head, visit_object_refs};
use crate::value::{self, Gc, ObjCell, Value};
use std::cell::{Cell, RefCell};
use std::mem::ManuallyDrop;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

type ScopePtr = *const RefCell<Scope>;

const SCOPE_MARK: u16 = 1 << 15;
const SCOPE_COUNT_MAX: u16 = SCOPE_MARK - 1;

/// Property slots one mark step visits before yielding, so the pending stack of a million-element
/// array stays small.
const MARK_STEP: usize = 1024;

/// Set while a collection runs: one that unwound leaves node scratch dirty, which the next
/// collection (on any thread) clears before trusting it.
static IN_COLLECTION: AtomicBool = AtomicBool::new(false);

fn reset_scratch() {
    value::gc_for_each_live(|o| o.gc_reset());
    value::scope_registry_with(|reg| {
        for w in reg {
            // SAFETY: the registry holds only live scopes.
            unsafe { scope_scratch(w.as_ptr()) }.set(0);
        }
    });
}

/// The scratch word of a scope.
///
/// # Safety
/// `p` points at a live scope.
#[inline]
unsafe fn scope_scratch<'a>(p: ScopePtr) -> &'a Cell<u16> {
    (*(*p).as_ptr()).vars.gc_scratch()
}

/// Whether the scope is in the registry the collector walks (`register_scope` numbers it).
///
/// # Safety
/// `p` points at a live scope.
#[inline]
unsafe fn scope_registered(p: ScopePtr) -> bool {
    (*(*p).as_ptr()).serial != 0
}

enum Edge<'a> {
    Obj(&'a Gc),
    Scope(&'a Env),
}

fn visit_scope_edges(scope: &Scope, f: &mut impl FnMut(Edge)) {
    if let Some(parent) = &scope.parent {
        f(Edge::Scope(parent));
    }
    if let Some(Value::Obj(o)) = scope.with_obj() {
        f(Edge::Obj(o));
    }
    for bind in scope.vars.values() {
        if let Value::Obj(o) = &bind.value {
            f(Edge::Obj(o));
        }
    }
    for import in scope.import_envs() {
        f(Edge::Scope(import));
    }
}

/// Internal reference counts of scopes: 15 bits in the scope itself, the rest (a scope shared
/// by tens of thousands of closures) here.
#[derive(Default)]
struct ScopeCounts {
    overflow: FastMap<usize, u32>,
}

impl ScopeCounts {
    #[inline]
    fn add(&mut self, p: ScopePtr) {
        // SAFETY: edges lead to live scopes.
        unsafe {
            if !scope_registered(p) {
                return;
            }
            let c = scope_scratch(p);
            let v = c.get();
            if v & SCOPE_COUNT_MAX == SCOPE_COUNT_MAX {
                *self.overflow.entry(p as usize).or_insert(0) += 1;
            } else {
                c.set(v + 1);
            }
        }
    }

    fn get(&self, p: ScopePtr) -> usize {
        // SAFETY: `p` is a live registry entry.
        let n = unsafe { scope_scratch(p).get() & SCOPE_COUNT_MAX } as usize;
        if n == SCOPE_COUNT_MAX as usize {
            n + self.overflow.get(&(p as usize)).copied().unwrap_or(0) as usize
        } else {
            n
        }
    }
}

/// Record `parent` (an object address, or a scope address with the low bit set) as the first
/// holder of the nodes the last trace step pushed.
fn note_parents(parents: &mut FastMap<usize, usize>, parent: usize, tr: &Tracer, objects_from: usize, scopes_from: usize) {
    for c in &tr.objects[objects_from.min(tr.objects.len())..] {
        parents.entry(*c as usize).or_insert(parent);
    }
    for c in &tr.scopes[scopes_from.min(tr.scopes.len())..] {
        parents.entry(*c as usize | 1).or_insert(parent);
    }
}

#[derive(Default)]
struct Tracer {
    // Native callable dispatch identifies its realm through Function.prototype.
    // Preserve that reverse edge only when the prototype is actually reached.
    realm_function_prototypes: FastMap<usize, usize>,
    // Objects some per-object side table (proxies, host identity owners, class caches, intrinsic
    // caches, WindowProxies, realms) can produce edges for. Marking runs no author code, so the
    // set built before it starts stays complete.
    anchors: FastSet<usize>,
    objects: Vec<*const ObjCell>,
    wide: Vec<(*const ObjCell, usize)>,
    scopes: Vec<ScopePtr>,
    marked: usize,
}

impl Tracer {
    #[inline]
    fn mark_obj(&mut self, g: &Gc) {
        if !g.gc_marked() {
            g.gc_set_mark();
            self.marked += 1;
            self.objects.push(Gc::as_ptr(g));
        }
    }

    #[inline]
    fn mark_scope(&mut self, p: ScopePtr) {
        // SAFETY: edges lead to live scopes.
        unsafe {
            if !scope_registered(p) {
                return;
            }
            let c = scope_scratch(p);
            let v = c.get();
            if v & SCOPE_MARK == 0 {
                c.set(v | SCOPE_MARK);
                self.scopes.push(p);
            }
        }
    }
}

impl Interp {
    /// The scopes `o` refers to: a user function's closure environment, a mapped `arguments`
    /// object's aliased parameter scope, and a class constructor's field-initializer environment.
    fn visit_object_scopes(&self, o: &Gc, f: &mut impl FnMut(&Env)) {
        if let Some(bindings) = self.module_ns.get(&(Gc::as_ptr(o) as usize)) {
            for binding in bindings.values() {
                if let crate::modules::NsBinding::Live(environment, _) = binding { f(environment); }
            }
        }
        #[cfg(feature = "aot-native")]
        if let Some(class) = self.native_classes.get(&(Gc::as_ptr(o) as usize)) {
            f(&class.env);
        }
        // Only a user function (a class constructor) can have `class_info`, and only an
        // arguments exotic object `mapped_arguments`: the rest of the heap skips both probes.
        let (user, arguments) = {
            let b = o.borrow();
            let user = if let Callable::User(user) = &b.call {
                f(&user.env);
                true
            } else {
                #[cfg(feature = "aot-native")]
                if let Callable::Aot(native) = &b.call {
                    f(&native.env);
                }
                false
            };
            (user, matches!(b.exotic, Exotic::Arguments))
        };
        if !(user && !self.class_info.is_empty() || arguments && !self.mapped_arguments.is_empty())
        {
            return;
        }
        let ptr = Gc::as_ptr(o) as usize;
        if let Some((env, _)) = self.mapped_arguments.get(&ptr) {
            f(env);
        }
        if let Some(ci) = self.class_info.get(&ptr) {
            f(&ci.field_env);
        }
    }

    fn trace_object(&self, p: *const ObjCell, tr: &mut Tracer, weak_live: &mut Vec<usize>) {
        // SAFETY: a marked object is alive and nothing is released during marking.
        let o = ManuallyDrop::new(unsafe { Gc::from_raw(p) });
        if let Some(realm) = tr.realm_function_prototypes.get(&(p as usize)).and_then(|key|self.realms.get(key)) {
            tr.mark_obj(&realm.global);
        }
        {
            let b = o.borrow();
            visit_object_head(&b, true, &mut |c| tr.mark_obj(c));
            if let Some(next) = b
                .props
                .visit_object_refs(0, MARK_STEP, &mut |c| tr.mark_obj(c))
            {
                tr.wide.push((p, next));
            }
        }
        if !self.map_data.is_empty() {
            let ptr = p as usize;
            if let Some(data) = self.map_data.get(&ptr) {
                use crate::builtins::collection_data::CollectionKind as K;
                if matches!(data.kind(), K::WeakMap | K::WeakSet) {
                    weak_live.push(ptr);
                } else {
                    for (k, v) in data.iter() {
                        for x in [k, v] {
                            if let Value::Obj(c) = &*x.get() {
                                tr.mark_obj(c);
                            }
                        }
                    }
                }
            }
        }
        self.visit_object_scopes(&o, &mut |e| tr.mark_scope(Rc::as_ptr(e)));
        for record in self.module_recs.for_settings(p as usize) {
            tr.mark_scope(Rc::as_ptr(record.environment()));
            record.visit_values(|value| {
                if let Value::Obj(object) = value { tr.mark_obj(object); }
            });
        }
        for value in self.deferred_ns_objs.for_settings(p as usize) {
            if let Value::Obj(object) = value { tr.mark_obj(object); }
        }
        for value in self.modules.for_settings(p as usize) {
            if let Value::Obj(object) = value { tr.mark_obj(object); }
        }
        if let Some(bindings) = self.module_ns.get(&(p as usize)) {
            for binding in bindings.values() {
                if let crate::modules::NsBinding::Static(Value::Obj(object)) = binding { tr.mark_obj(object); }
            }
        }
        #[cfg(feature = "aot-native")]
        if let Some(class) = self.native_classes.get(&(p as usize)) {
            class.visit_values(|value| {
                if let Value::Obj(object) = value {
                    tr.mark_obj(object);
                }
            });
        }
        if tr.anchors.contains(&(p as usize)) {
            self.trace_anchor_edges(p as usize, tr);
        }
    }

    fn trace_anchor_edges(&self, ptr: usize, tr: &mut Tracer) {
        if let Some((t, h)) = self.proxies.get(&ptr) {
            for v in [t, h] {
                if let Value::Obj(c) = v {
                    tr.mark_obj(c);
                }
            }
        }
        #[cfg(feature = "embed")]
        crate::embed_convert::trace_host_identity_owner(self, ptr, &mut |value| {
            if let Value::Obj(object) = value {
                tr.mark_obj(object);
            }
        });
        #[cfg(feature = "embed")]
        crate::embed_convert::trace_host_class_cache(self, ptr, &mut |object| tr.mark_obj(object));
        self.lang.trace_intrinsic_edges(ptr, &mut |object| tr.mark_obj(object));
        #[cfg(feature = "embed")]
        if let Some(target) = self.window_proxy_target(ptr) {
            if let Value::Obj(target) = target {
                tr.mark_obj(&target);
            }
        }
        if self.multi_realm() {
            if let Some(r) = self.realms.get(&ptr).filter(|r| r.collectable) {
                r.for_each_object(|c| tr.mark_obj(c));
                tr.mark_scope(Rc::as_ptr(&r.global_env));
            }
        }
    }

    fn gc_anchors(&self, host_owners: &[usize]) -> FastSet<usize> {
        let mut out = Vec::new();
        out.extend(self.proxies.keys().copied());
        self.lang.intrinsic_anchors(&mut out);
        if self.multi_realm() {
            out.extend(self.realms.iter().filter(|(_, r)| r.collectable).map(|(k, _)| *k));
        }
        #[cfg(feature = "embed")]
        {
            out.extend_from_slice(host_owners);
            crate::embed_convert::host_class_cache_anchors(self, &mut out);
            self.window_proxy_anchors(&mut out);
        }
        #[cfg(not(feature = "embed"))]
        let _ = host_owners;
        out.into_iter().collect()
    }

    #[cfg(target_arch = "wasm32")]
    pub(crate) fn gc_collect(&mut self) {
        self.gc_collect_cycles();
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn gc_collect(&mut self) {
        use crate::gc_log::{GcEvent, GcObserver};
        let Some(epoch) = self.host_state.get::<GcObserver>().map(|o| o.epoch) else {
            return self.gc_collect_cycles();
        };
        let start = std::time::Instant::now();
        self.gc_collect_cycles();
        let duration = start.elapsed();
        let Some(observer) = self.host_state.get_mut::<GcObserver>() else {
            return;
        };
        let forced = std::mem::take(&mut observer.forced_next);
        observer.events.push(GcEvent {
            start: start.saturating_duration_since(epoch),
            duration,
            forced,
        });
        if !std::mem::replace(&mut observer.queued, true) {
            let callback = observer.callback.clone();
            self.queue_microtask(callback);
        }
    }

    fn gc_collect_cycles(&mut self) {
        let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::Gc);
        #[cfg(feature = "embed")]
        crate::embed_convert::retain_host_identities(self);
        self.str_units.clear();
        #[cfg(feature = "embed")]
        let host_owners = {
            let mut owners = Vec::new();
            crate::embed_convert::host_identity_owner_keys(self, &mut owners);
            owners
        };
        #[cfg(not(feature = "embed"))]
        let host_owners: Vec<usize> = Vec::new();
        super::GC_EPOCH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);

        // Count references between heap nodes (objects and scopes). Scopes are nodes too: a
        // closure's captured environment references objects (its bindings) and vice versa
        // (`Callable::User`), so cycles routinely pass through them. The scratch of every node
        // is zero here: collections and allocation leave it so.
        if IN_COLLECTION.swap(true, Ordering::Relaxed) {
            reset_scratch();
        }
        let mut counts = ScopeCounts::default();
        value::gc_for_each_live(|o| {
            visit_object_refs(&o.borrow(), &mut |c| c.gc_add_ref());
            self.visit_object_scopes(o, &mut |e| counts.add(Rc::as_ptr(e)));
            #[cfg(feature = "aot-native")]
            if let Some(class) = self.native_classes.get(&(Gc::as_ptr(o) as usize)) {
                class.visit_values(|value| {
                    if let Value::Obj(object) = value {
                        object.gc_add_ref();
                    }
                });
            }
        });
        // The first registry walk purges dead entries; the later ones rely on that.
        value::scope_registry_with(|reg| {
            for w in reg {
                // SAFETY: the registry holds only live scopes and nothing releases one here.
                let b = unsafe { &*w.as_ptr() }.borrow();
                visit_scope_edges(&b, &mut |edge| match edge {
                    Edge::Obj(o) => o.gc_add_ref(),
                    Edge::Scope(e) => counts.add(Rc::as_ptr(e)),
                });
            }
        });
        // A typed array's buffer object is one of its edges (traced when the view is marked).
        for buffer in self.ta_buffer.values() {
            if let Value::Obj(o) = buffer {
                o.gc_add_ref();
            }
        }
        // A pin is bookkeeping, not a real holder: count it like an internal reference so a
        // pinned-but-unreachable object is still collectable (the sweep evicts its entries).
        for o in self.gc_pins.values() {
            o.gc_add_ref();
        }
        // These are physical handles in settings-owned maps, not external VM
        // roots. A reached global traces its own map; a reached namespace traces
        // its bindings through visit_object_scopes/trace_object above.
        for record in self.module_recs.all_values() {
            counts.add(Rc::as_ptr(record.environment()));
            record.visit_values(|value| {
                if let Value::Obj(object) = value { object.gc_add_ref(); }
            });
        }
        for value in self.deferred_ns_objs.all_values() {
            if let Value::Obj(object) = value { object.gc_add_ref(); }
        }
        for value in self.modules.all_values() {
            if let Value::Obj(object) = value { object.gc_add_ref(); }
        }
        for bindings in self.module_ns.values() {
            for binding in bindings.values() {
                if let crate::modules::NsBinding::Static(Value::Obj(object)) = binding { object.gc_add_ref(); }
            }
        }
        self.lang.count_intrinsic_edges(&mut |object| object.gc_add_ref());
        #[cfg(feature = "embed")]
        crate::embed_convert::count_host_class_cache_edges(self, &mut |object| object.gc_add_ref());
        #[cfg(feature = "embed")]
        crate::embed_convert::count_host_identity_owner_pins(self, &host_owners, &mut |value| {
            if let Value::Obj(object) = value {
                object.gc_add_ref();
            }
        });
        // A proxy's target and handler are edges of the proxy object (traced when it is marked),
        // so a cycle through them (a `vm` context's global proxy) is collectable.
        for (t, h) in self.proxies.values() {
            for v in [t, h] {
                if let Value::Obj(o) = v {
                    o.gc_add_ref();
                }
            }
        }
        // A WindowProxy registry entry owns exactly one strong RealmHandle global. Count that
        // reference as an internal edge here and trace it only when its holder is marked; the
        // holder's gc_pins entry is separately counted above and is removed in the same sweep.
        #[cfg(feature = "embed")]
        if let Some(registry) = self
            .host_state
            .get::<crate::embed_realms::WindowProxyRegistry>()
        {
            for entry in registry.entries.values() {
                if let Value::Obj(target) = entry.target.global() {
                    target.gc_add_ref();
                }
            }
        }
        // VM/host realm registry entries are bookkeeping too: they are traced from reachable
        // globals/scopes and dropped with them.
        let vm_realms = self.multi_realm() && self.realms.values().any(|r| r.collectable);
        if vm_realms {
            // Per-realm `arguments` templates are rebuilt on demand; they must not pin a realm.
            self.args_tpls.clear();
            self.legacy_fn_cache.borrow_mut().clear();
            for r in self.realms.values().filter(|r| r.collectable) {
                r.for_each_object(|o| o.gc_add_ref());
                counts.add(Rc::as_ptr(&r.global_env));
            }
        }
        // A Map/Set/WeakMap/WeakSet's entries are edges of the collection object (the table is
        // its [[MapData]] slot), not external holders: a collection in a cycle, and whatever a
        // weak collection holds, must not root its entries. Strong collections trace them when
        // marked; weak ones as ephemerons (below).
        for data in self.map_data.values() {
            // A Set holds one reference per entry: its value is the key itself.
            let values = data.has_values();
            for (k, v) in data.iter() {
                if let Value::Obj(o) = &*k.get() {
                    o.gc_add_ref();
                }
                if let (true, Value::Obj(o)) = (values, &*v.get()) {
                    o.gc_add_ref();
                }
            }
        }

        // Roots: nodes with a reference from outside the heap graph (the Rust call stack, the
        // Interp's own fields, module/realm registries, coroutine threads).
        let mut tr = Tracer::default();
        tr.anchors = self.gc_anchors(&host_owners);
        if vm_realms {
            tr.realm_function_prototypes.extend(self.realms.iter().filter(|(_, realm)|realm.collectable)
                .map(|(key, realm)|(Gc::as_ptr(&realm.function_proto) as usize,*key)));
        }
        #[cfg(all(feature = "compiler", feature = "jit"))]
        if let Some(units) = &self.snapshot_cjs {
            for unit in units.borrow().iter().flatten() {
                tr.mark_scope(Rc::as_ptr(&unit.env));
                if let Value::Obj(module) = &unit.module {
                    tr.mark_obj(module);
                }
                if let Value::Obj(require) = &unit.require {
                    tr.mark_obj(require);
                }
            }
        }
        #[cfg(feature = "aot-native")]
        for unit in self.native_units.values().flatten() {
            tr.mark_scope(Rc::as_ptr(&unit.env));
            if let Value::Obj(namespace) = &unit.namespace {
                tr.mark_obj(namespace);
            }
            if let Some(Value::Obj(promise)) = &unit.evaluation {
                tr.mark_obj(promise);
            }
        }
        value::gc_for_each_live(|o| {
            if Gc::strong_count(o) > o.gc_refs() as usize {
                tr.mark_obj(o);
            }
        });
        value::scope_registry_view(|reg| {
            for w in reg {
                let p = w.as_ptr();
                if w.strong_count() > counts.get(p) {
                    tr.mark_scope(p);
                }
            }
        });
        if std::env::var_os("LUMEN_GC_DUMP").is_some() {
            self.gc_dump_roots(&counts);
        }
        drop(counts);

        // Mark everything reachable from the roots, across both node types. Live weak
        // collections are gathered for the ephemeron pass: a WeakMap value (a WeakSet member)
        // is reachable only while its key is, however the value refers back to the key.
        let mut weak_live: Vec<usize> = Vec::new();
        let retain_min = std::env::var("LUMEN_GC_RETAIN").ok().and_then(|v| v.parse::<usize>().ok());
        let mut parents: Option<FastMap<usize, usize>> = retain_min.map(|_| FastMap::default());
        loop {
            if let Some(p) = tr.objects.pop() {
                let (no, ns) = (tr.objects.len(), tr.scopes.len());
                self.trace_object(p, &mut tr, &mut weak_live);
                if let Some(par) = &mut parents {
                    note_parents(par, p as usize, &tr, no, ns);
                }
                continue;
            }
            if let Some((p, from)) = tr.wide.pop() {
                // SAFETY: as in `trace_object`.
                let o = ManuallyDrop::new(unsafe { Gc::from_raw(p) });
                let (no, ns) = (tr.objects.len(), tr.scopes.len());
                let next = o
                    .borrow()
                    .props
                    .visit_object_refs(from, MARK_STEP, &mut |c| tr.mark_obj(c));
                if let Some(next) = next {
                    tr.wide.push((p, next));
                }
                if let Some(par) = &mut parents {
                    note_parents(par, p as usize, &tr, no, ns);
                }
                continue;
            }
            if let Some(p) = tr.scopes.pop() {
                let (no, ns) = (tr.objects.len(), tr.scopes.len());
                // SAFETY: a marked scope is alive and nothing is released during marking.
                let b = unsafe { &*p }.borrow();
                visit_scope_edges(&b, &mut |edge| match edge {
                    Edge::Obj(o) => tr.mark_obj(o),
                    Edge::Scope(e) => tr.mark_scope(Rc::as_ptr(e)),
                });
                drop(b);
                if let Some(par) = &mut parents {
                    note_parents(par, p as usize | 1, &tr, no, ns);
                }
                continue;
            }
            // A retained closure may keep a retired realm's global environment alive after its
            // WindowProxy has navigated to another global. Preserve that realm's intrinsics when
            // its root environment is reached, even though the old backing global is no longer
            // reachable from the proxy.
            if vm_realms {
                let mut retained_realm = false;
                for realm in self.realms.values() {
                    if realm.collectable && !realm.global.gc_marked() {
                        // SAFETY: the scope belongs to a live RealmState in this registry.
                        let global_env_marked = unsafe {
                            scope_scratch(Rc::as_ptr(&realm.global_env)).get() & SCOPE_MARK != 0
                        };
                        if global_env_marked {
                            tr.mark_obj(&realm.global);
                            retained_realm = true;
                        }
                    }
                }
                if retained_realm {
                    continue;
                }
            }
            // Ephemerons: mark the values of live weak collections whose keys are marked,
            // then resume marking from them until nothing changes.
            for ptr in &weak_live {
                for (k, v) in self.map_data[ptr].iter() {
                    let key_live = match &*k.get() {
                        Value::Obj(ko) => ko.gc_marked(),
                        _ => true,
                    };
                    if let (true, Value::Obj(vo)) = (key_live, &*v.get()) {
                        tr.mark_obj(vo);
                    }
                }
            }
            for (view, buffer) in self.ta_buffer.iter() {
                if let Value::Obj(b) = buffer {
                    // SAFETY: a view with a side-table entry is pinned, so it is alive.
                    let view = ManuallyDrop::new(unsafe { Gc::from_raw(*view as *const ObjCell) });
                    if view.gc_marked() {
                        let (no, ns) = (tr.objects.len(), tr.scopes.len());
                        tr.mark_obj(b);
                        if let Some(par) = &mut parents {
                            note_parents(par, Gc::as_ptr(&view) as usize, &tr, no, ns);
                        }
                    }
                }
            }
            if tr.objects.is_empty() {
                break;
            }
        }
        if let (Some(min), Some(parents)) = (retain_min, &parents) {
            self.gc_dump_retainers(min, parents);
        }
        drop(tr.objects);
        drop(tr.wide);
        drop(tr.scopes);
        let marked = tr.marked;
        // Realms whose global died go with their objects (held until the sweep is over).
        let mut dead_realms = Vec::new();
        let mut dead_module_maps = Vec::new();
        let mut dead_deferred_maps = Vec::new();
        let mut dead_namespaces = Vec::new();
        if vm_realms {
            let dead: Vec<usize> = self
                .realms
                .iter()
                .filter(|(_, r)| r.collectable && !r.global.gc_marked())
                .map(|(k, _)| *k)
                .collect();
            for k in dead {
                self.module_fetch_loaders.remove(&k);
                self.import_maps.remove(&k);
                self.module_api_bases.remove(&k);
                self.module_synthetic_factories.remove(&k);
                self.async_module_import_handlers.remove(&k);
                if let Some(map) = self.module_recs.remove_settings(k) { dead_module_maps.push(map); }
                if let Some(map) = self.deferred_ns_objs.remove_settings(k) { dead_deferred_maps.push(map); }
                if let Some(map) = self.modules.remove_settings(k) { dead_namespaces.push(map); }
                if let Some(r) = self.realms.remove(&k) {
                    if let Some(ef) = &r.eval_fn {
                        self.eval_realm_fns.remove(&(Gc::as_ptr(ef) as usize));
                    }
                    dead_realms.push(r);
                }
            }
        }

        // Entries of live weak collections whose key died go now: the key (and a value only
        // it kept alive) is swept below, and nothing may observe it through the table. The
        // removed entries are held until the sweep is over: a garbage object must not be freed
        // before its side-table entries are evicted.
        let mut removed: Vec<(Value, Value)> = Vec::new();
        for ptr in &weak_live {
            let data = self.map_data.get_mut(ptr).unwrap();
            let first = removed.len();
            removed.extend(
                data.iter()
                    .filter(|(k, _)| matches!(&*k.get(), Value::Obj(ko) if !ko.gc_marked()))
                    .map(|(k, v)| (k.unpack(), v.unpack())),
            );
            for (k, _) in &removed[first..] {
                data.remove(k);
            }
        }

        // Collect the garbage, holding it strongly, and reset the scratch of every node for the
        // next collection.
        let mut garbage: Vec<Gc> =
            Vec::with_capacity((value::live_objects().max(0) as usize).saturating_sub(marked));
        value::gc_for_each_live(|o| {
            if !o.gc_marked() {
                garbage.push(o.clone());
            }
            o.gc_reset();
        });
        let mut dead_scopes: Vec<Env> = Vec::new();
        value::scope_registry_view(|reg| {
            for w in reg {
                // SAFETY: the registry holds only live scopes.
                let c = unsafe { scope_scratch(w.as_ptr()) };
                if c.get() & SCOPE_MARK == 0 {
                    dead_scopes.extend(w.upgrade());
                }
                c.set(0);
            }
        });

        // Sweep: clear unmarked (garbage) objects to break their cycles; once `garbage` drops,
        // their refcounts hit zero and they are freed. Also evict them from pointer-keyed side
        // tables so a future object reusing the address can't inherit stale metadata.
        #[cfg(not(target_arch = "wasm32"))]
        let garbage_count = garbage.len();
        #[cfg(feature = "embed")]
        crate::embed_convert::sweep_host_class_cache(self, &garbage);
        self.lang.sweep_intrinsics(&garbage);
        self.ta_cache_clear();
        for o in &garbage {
            let ptr = Gc::as_ptr(o) as usize;
            #[cfg(feature = "embed")]
            crate::embed_convert::sweep_host_identity_owner_pin(self, ptr);
            // Most tables are empty in most programs: skip them without hashing.
            macro_rules! evict {
                ($($t:ident),*) => {$(
                    if !self.$t.is_empty() {
                        self.$t.remove(&ptr);
                    }
                )*};
            }
            evict!(
                class_info,
                map_data,
                typed_arrays,
                data_views,
                regexps,
                proxies,
                temporal,
                array_buffers,
                ta_buffer,
                shared_buffers,
                generators,
                async_gens,
                async_gen_busy,
                async_gen_queue,
                mapped_arguments,
                deferred_ns,
                module_ns,
                gc_pins
            );
            #[cfg(feature = "embed")]
            if let Some(registry) = self
                .host_state
                .get_mut::<crate::embed_realms::WindowProxyRegistry>()
            {
                registry.sweep(ptr);
            }
            #[cfg(feature = "aot-native")]
            self.native_classes.remove(&ptr);
            let mut b = o.borrow_mut();
            b.props.clear();
            b.proto = None;
            b.call = Callable::None;
            b.exotic = Exotic::None;
        }
        self.shrink_side_tables();
        // Sweep garbage scopes the same way: emptying them breaks env-involving cycles.
        for e in &dead_scopes {
            let imports = {
                let mut b = e.borrow_mut();
                b.vars.clear();
                b.parent = None;
                b.clear_rare_edges()
            };
            drop(imports);
        }
        // Release the garbage first: only then do swept objects and their property buffers
        // reach the allocator's free lists. A high threshold confines the expensive platform
        // pressure-relief call to phase changes, not ordinary generational churn.
        IN_COLLECTION.store(false, Ordering::Relaxed);
        drop(garbage);
        drop(dead_scopes);
        drop(removed);
        drop(dead_realms);
        // Class instances whose objects were just collected still hold their Rust payloads until
        // the next sweep, which creation alone defers until the table has grown by half.
        #[cfg(feature = "embed")]
        self.sweep_host_objects();
        // FinalizationRegistry targets may have died: the next checkpoint scans for them.
        self.weak_note_collection();
        value::gc_trim_heap();
        // Function bodies that ran (a module initialiser, a one-shot setup path) and then sat
        // untouched for a whole collection interval are released here and re-parsed if they
        // are ever called again. This runs on every collection rather than only the ones that
        // trim: the pass is a flat loop over one `Weak` per lazily-parsed function (sub-
        // millisecond at 100k entries), and the bodies it frees are the bulk of a bundle's
        // retained AST, which no other pass would reclaim.
        let flushed = value::flush_cold_lazy_bodies();
        if flushed > 0 && std::env::var_os("LUMEN_GC_LOG").is_some() {
            eprintln!("[gc] released {flushed} cold function bodies");
        }
        if std::env::var_os("LUMEN_HEAP_CENSUS").is_some() {
            self.heap_census();
        }
        // Rate-limited: a steady cyclic-garbage churn collects every few milliseconds, and
        // draining the allocator cache each time turned every later allocation into a system
        // heap call until the cache refilled.
        #[cfg(not(target_arch = "wasm32"))]
        if (garbage_count >= 50_000 || flushed >= 512) && value::gc_allocator_trim_due() {
            crate::fastalloc::trim();
        }
        // An OOM-killed guest cannot print the normal-exit memory report. Opt-in
        // checkpoints expose retained structures while the process is still alive.
        if crate::memstats::enabled() && std::env::var_os("LUMEN_MEM_GC").is_some() {
            self.mem_report();
        }
    }

    /// Pointer-keyed side tables keep their peak capacity after a burst of short-lived buffers
    /// or views; give the space back once they are mostly empty.
    fn shrink_side_tables(&mut self) {
        use lumen_common::fasthash::shrink_sparse as shrink;
        shrink(&mut self.array_buffers);
        shrink(&mut self.typed_arrays);
        shrink(&mut self.ta_buffer);
        shrink(&mut self.data_views);
        shrink(&mut self.gc_pins);
        shrink(&mut self.class_info);
        shrink(&mut self.map_data);
        shrink(&mut self.proxies);
        shrink(&mut self.generators);
        shrink(&mut self.regexps);
        shrink(&mut self.temporal);
        shrink(&mut self.shared_buffers);
        shrink(&mut self.mapped_arguments);
        shrink(&mut self.deferred_ns);
        shrink(&mut self.module_ns);
        shrink(&mut self.async_gen_queue);
        lumen_common::fasthash::shrink_sparse_set(&mut self.async_gens);
        lumen_common::fasthash::shrink_sparse_set(&mut self.async_gen_busy);
    }

    /// Debug: `LUMEN_GC_RETAIN=<bytes>` prints, for every live ArrayBuffer of at least that many
    /// bytes, the chain of holders that kept it reachable in the last mark (first-found path).
    fn gc_dump_retainers(&self, min: usize, parents: &FastMap<usize, usize>) {
        fn describe_obj(p: usize) -> String {
            // SAFETY: a marked object is alive and nothing is released during marking.
            let o = ManuallyDrop::new(unsafe { Gc::from_raw(p as *const ObjCell) });
            let b = o.borrow();
            let keys: Vec<Rc<str>> = b.props.iter().take(5).map(|(k, _)| k).collect();
            let name = b.props.get("name").map(|pr| pr.value());
            let kind = match &b.call {
                Callable::None => "object",
                Callable::User(_) => "function",
                _ => "native",
            };
            match name {
                Some(Value::Str(n)) if kind != "object" => format!("{kind} {n} {p:#x}"),
                _ => format!("{kind} {p:#x} keys={keys:?}"),
            }
        }
        for (ptr, store) in self.array_buffers.iter() {
            if store.len() < min {
                continue;
            }
            eprintln!("[gc-retain] ArrayBuffer {ptr:#x} {} bytes", store.len());
            let mut cur = *ptr;
            for _ in 0..80 {
                let Some(&parent) = parents.get(&cur) else {
                    eprintln!("[gc-retain]   <- root (external strong reference)");
                    break;
                };
                if parent & 1 == 1 {
                    // SAFETY: a marked scope is alive.
                    let b = unsafe { &*((parent & !1) as ScopePtr) }.borrow();
                    let via = b.vars.iter().find_map(|(k, bind)| match &bind.value {
                        Value::Obj(o) if Gc::as_ptr(o) as usize == cur => Some(k.to_string()),
                        _ => None,
                    });
                    let vars: Vec<&str> = b.vars.keys().take(8).map(|k| &**k).collect();
                    eprintln!("[gc-retain]   <- scope {:#x} var {via:?} (vars {vars:?})", parent & !1);
                } else {
                    // SAFETY: as above.
                    let o = ManuallyDrop::new(unsafe { Gc::from_raw(parent as *const ObjCell) });
                    let via = o.borrow().props.iter().find_map(|(k, pr)| match pr.value() {
                        Value::Obj(c) if Gc::as_ptr(&c) as usize == cur => Some(k.to_string()),
                        _ => None,
                    });
                    eprintln!("[gc-retain]   <- {} prop {via:?}", describe_obj(parent));
                }
                cur = parent;
            }
        }
    }

    /// Debug: `LUMEN_GC_DUMP=1` prints each external-rooted node's shape (its first prop names)
    /// with strong/internal counts — the fastest way to see WHAT pins a leaked graph.
    fn gc_dump_roots(&self, counts: &ScopeCounts) {
        let limit=std::env::var("LUMEN_GC_DUMP_LIMIT").ok()
            .and_then(|value|value.parse::<usize>().ok()).unwrap_or(60).min(65_536);
        let mut shown = 0;
        value::gc_for_each_live(|o| {
            if !o.gc_marked() || Gc::strong_count(o) <= o.gc_refs() as usize || shown >= limit {
                return;
            }
            let b = o.borrow();
            let keys: Vec<Rc<str>> = b.props.iter().take(4).map(|(k, _)| k).collect();
            eprintln!(
                "[gc-dump] root identity={:#x} strong={} internal={} props={keys:?}",
                Gc::as_ptr(o) as usize,
                Gc::strong_count(o),
                o.gc_refs(),
            );
            shown += 1;
        });
        let mut shown = 0;
        value::scope_registry_view(|reg| {
            for w in reg {
                let internal = counts.get(w.as_ptr());
                let strong = w.strong_count();
                if strong <= internal || shown >= limit {
                    continue;
                }
                let b = unsafe { &*w.as_ptr() }.borrow();
                let vars: Vec<&str> = b.vars.keys().take(6).map(|k| &**k).collect();
                eprintln!("[gc-dump] scope-root identity={:#x} strong={strong} internal={internal} vars={vars:?}",w.as_ptr() as usize);
                shown += 1;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(interp: &mut Interp, src: &str) {
        let body = crate::parser::parse_script(src, false).expect("parse");
        assert!(interp.run_program_parsed(&body).is_ok(), "script threw");
    }

    /// Side-table names with an entry whose key is no live object. `regexps` is exempt: its
    /// entries are tied to a weak handle and pruned lazily.
    fn stale_side_tables(interp: &Interp) -> Vec<&'static str> {
        let mut live = std::collections::HashSet::new();
        value::gc_for_each_live(|o| {
            live.insert(Gc::as_ptr(o) as usize);
        });
        let mut stale = Vec::new();
        macro_rules! check {
            ($($table:ident),*) => {$(
                if interp.$table.keys().any(|k| !live.contains(k)) {
                    stale.push(stringify!($table));
                }
            )*};
        }
        check!(
            class_info,
            map_data,
            typed_arrays,
            data_views,
            proxies,
            temporal,
            array_buffers,
            ta_buffer,
            shared_buffers,
            generators,
            mapped_arguments,
            deferred_ns,
            module_ns,
            gc_pins
        );
        stale
    }

    /// A sweep frees a marked object only when a garbage object's own entry or closure was its
    /// sole holder; such an object has no entries of its own, because anything with a side-table
    /// entry is pinned (`gc_pin`) and so dies only in a sweep that evicts the entries first.
    #[test]
    fn objects_freed_with_their_garbage_holder_leave_no_side_table_entries() {
        let mut interp = Interp::new();
        run(
            &mut interp,
            "(function () {
               for (let round = 0; round < 3; round++) {
                 for (let i = 0; i < 200; i++) {
                   const m = new Map([[i, i]]), s = new Set([m]), w = new WeakMap([[m, s]]);
                   const px = new Proxy(m, {});
                   const ta = new Uint8Array(new ArrayBuffer(8));
                   const dv = new DataView(ta.buffer);
                   const arrayBuffer = new ArrayBuffer(4), view = new Int8Array(arrayBuffer);
                   function* g() { yield px; }
                   const it = g(); it.next();
                   class C { static #p = m; x = s; }
                   const args = (function (a) { return arguments; })(1);
                   const bound = function () {}.bind(null, m, px, ta, dv);
                   const hold = { m, s, w, px, ta, dv, it, C, args, bound, view };
                   hold.self = hold; m.set('hold', hold); px.hold = hold;
                 }
                 $262.gc();
               }
             })();",
        );
        for _ in 0..3 {
            interp.gc_collect();
        }
        assert_eq!(stale_side_tables(&interp), Vec::<&str>::new());
    }

    #[test]
    fn anchored_side_table_edges_survive_collection() {
        let mut interp = Interp::new();
        run(
            &mut interp,
            "globalThis.px = (function () {
               const target = { value: 41, self: null }, handler = { get(t, k) { return t[k]; } };
               target.self = target; handler.target = target;
               return new Proxy(target, handler);
             })();
             for (const x of [1, 2, 3]) {}
             [1, 2].map(function (x) { return x; });
             globalThis.done = 0;
             Promise.resolve(1).then(function () { globalThis.done = 1; });",
        );
        for _ in 0..3 {
            interp.gc_collect();
        }
        run(
            &mut interp,
            "if (px.value !== 41 || px.self.value !== 41) throw new Error('proxy edges lost');
             let sum = 0;
             for (const x of [1, 2, 3]) sum += x;
             if (sum !== 6 || [1, 2].map(function (x) { return x * 2; })[1] !== 4) throw new Error('array caches lost');
             Promise.resolve(2).then(function () { globalThis.done = 2; });",
        );
        for _ in 0..3 {
            interp.gc_collect();
        }
        run(&mut interp, "Promise.resolve().then(function () { if (!(done >= 1)) throw new Error('promise lost'); });");
    }
}
