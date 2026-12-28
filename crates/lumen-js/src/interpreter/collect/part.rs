//! Collections in pieces (`lumen_vm::collect`): what is asked of the interpreter then.
//!
//! Only the edges that belong to one object are told, each with its object, and only for objects that
//! have entries in a table ([`Interp::gc_pin`], [`Interp::gc_track`]). What else refers to an object,
//! a scope or a realm for instance, counts as a holder from outside and keeps it until a whole
//! collection.
use super::Interp;
use crate::builtins::collection_data::CollectionKind;
use crate::interpreter::{GC_TRIGGER, SCOPE_GC_TRIGGER};
use crate::value::{self, Gc, Object, Value};
use lumen_vm::collect::{CollectHost, Counter, Marker, Stats};
use std::time::Duration;

/// Growth of the heap that makes a whole collection due although the pieces go on.
pub(crate) const WHOLE: i64 = 4 * GC_TRIGGER;

struct Part<'a> {
    interp: &'a mut Interp,
    /// The callees compiled call sites remember: bookkeeping, like a pin.
    #[cfg(feature = "jit")]
    callees: Option<lumen_vm::bytecode::jit::CallCaches<crate::bytecode::shared::JsLang>>,
    /// The weak collections looked at that are alive.
    weak: Vec<usize>,
    /// Entries of keys that die: held until these are out of the tables.
    removed: Vec<(Value, Value)>,
}

impl Interp {
    /// Whether the pieces find nearly all garbage: not that of cycles through scopes, realms or native
    /// objects that own identities, which only a whole collection knows.
    fn parts_find_all(&self) -> bool {
        #[cfg(feature = "embed")]
        if crate::embed_convert::has_native_identities(self) {
            return false;
        }
        !self.multi_realm() && value::scope_registry_len() < SCOPE_GC_TRIGGER
    }

    fn part(&mut self) -> Part<'_> {
        Part {
            interp: self,
            #[cfg(feature = "jit")]
            callees: None,
            weak: Vec::new(),
            removed: Vec::new(),
        }
    }

    /// Collect as much as the objects made since the last safe point ask for.
    #[cold]
    #[inline(never)]
    pub(crate) fn collect_part(&mut self) {
        let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::Gc);
        let mut host = self.part();
        let ended = value::with_gc_heap(|heap| heap.keep_up(&mut host));
        self.round_ended(ended);
    }

    /// Collect for `budget` at most, or until there is nothing worth doing: returns whether it came to
    /// that. For a program's spare time, such as that before the next frame, which then needs fewer
    /// pauses of its own.
    pub fn collect_garbage_for(&mut self, budget: Duration) -> bool {
        self.release_dead();
        let _phase = crate::cpuprof::phase(crate::cpuprof::Phase::Gc);
        let until = web_time::Instant::now() + budget;
        let mut host = self.part();
        let (done, ended) = value::with_gc_heap(|heap| heap.collect_until(&mut host, until));
        self.round_ended(ended);
        done
    }

    fn round_ended(&mut self, ended: Option<Stats>) {
        let Some(stats) = ended else { return };
        #[cfg(feature = "embed")]
        self.sweep_host_objects();
        let live = value::live_objects();
        self.gc_whole = (live + live.max(WHOLE)).min(self.live_limit);
        if std::env::var_os("LUMEN_GC_LOG").is_some() {
            eprintln!("[gc] round: live={live} garbage={}", stats.garbage);
        }
    }

    /// The number of live objects that makes a whole collection due.
    pub(crate) fn whole_at(&self) -> i64 {
        if self.parts_find_all() { self.gc_whole } else { self.gc_next }
    }
}

impl Part<'_> {
    #[inline(never)]
    fn count_tables(&self, o: &Gc, c: &mut Counter<Object>) {
        let ptr = Gc::as_ptr(o) as usize;
        let interp = &*self.interp;
        if interp.gc_pins.contains_key(&ptr) {
            c.edge(o);
        }
        if let Some(data) = interp.map_data.get(&ptr) {
            // A Set holds one reference per entry: its value is the key itself.
            let values = data.has_values();
            for (k, v) in data.iter() {
                if let Value::Obj(o) = &*k.get() {
                    c.edge(o);
                }
                if let (true, Value::Obj(o)) = (values, &*v.get()) {
                    c.edge(o);
                }
            }
        }
        interp.each_side_object(ptr, |o| c.edge(o));
    }
}

impl CollectHost<Object> for Part<'_> {
    #[inline(always)]
    fn count_node(&mut self, o: &Gc, c: &mut Counter<Object>) {
        if o.gc_side() {
            self.count_tables(o, c);
        }
    }

    fn extra_edges(&mut self, c: &mut Counter<Object>) {
        #[cfg(feature = "jit")]
        {
            let callees = lumen_vm::bytecode::jit::CallCaches::idle();
            callees.each(|f| {
                if let Value::Obj(o) = f {
                    c.edge(o);
                }
            });
            self.callees = Some(callees);
        }
        let _ = c;
    }

    fn trace_node(&mut self, o: &Gc, m: &mut Marker<Object>) {
        if !o.gc_side() {
            return;
        }
        let ptr = Gc::as_ptr(o) as usize;
        let interp = &*self.interp;
        if let Some(data) = interp.map_data.get(&ptr) {
            if !matches!(data.kind(), CollectionKind::WeakMap | CollectionKind::WeakSet) {
                for (k, v) in data.iter() {
                    for x in [k, v] {
                        if let Value::Obj(c) = &*x.get() {
                            m.mark(c);
                        }
                    }
                }
            } else if m.is_estimate() {
                m.note_weak_holder();
            } else {
                self.weak.push(ptr);
            }
        }
        interp.each_side_object(ptr, |o| m.mark(o));
    }

    /// A WeakMap value (a WeakSet member) is reachable only while its key is.
    fn fixpoint(&mut self, m: &mut Marker<Object>) -> bool {
        for ptr in &self.weak {
            for (k, v) in self.interp.map_data[ptr].iter() {
                let key_live = match &*k.get() {
                    Value::Obj(ko) => m.is_marked(ko),
                    _ => true,
                };
                if let (true, Value::Obj(vo)) = (key_live, &*v.get()) {
                    m.mark(vo);
                }
            }
        }
        m.has_work()
    }

    fn weak_pass(&mut self, m: &Marker<Object>) {
        for ptr in std::mem::take(&mut self.weak) {
            let data = self.interp.map_data.get_mut(&ptr).unwrap();
            let first = self.removed.len();
            self.removed.extend(
                data.iter()
                    .filter(|(k, _)| matches!(&*k.get(), Value::Obj(ko) if !m.is_marked(ko)))
                    .map(|(k, v)| (k.unpack(), v.unpack())),
            );
            for (k, _) in &self.removed[first..] {
                data.remove(k);
            }
        }
        #[cfg(feature = "jit")]
        if let Some(callees) = self.callees.take() {
            let gone = super::unbind(&callees, |o| !m.is_marked(o));
            self.removed.extend(gone.into_iter().map(|f| (f, Value::Undefined)));
        }
    }

    fn knows_only_sides(&self) -> bool {
        #[cfg(feature = "embed")]
        if crate::embed_convert::has_object_tables(self.interp) {
            return false;
        }
        true
    }

    fn evict_all(&mut self, garbage: &[Gc]) {
        if !garbage.is_empty() {
            self.interp.sweep_caches(garbage);
            // FinalizationRegistry targets may have died: the next checkpoint scans for them.
            self.interp.weak_note_collection();
        }
    }

    #[inline]
    fn evict(&mut self, o: &Gc) {
        self.interp.evict_garbage(o);
    }

    fn after_drop(&mut self) {
        self.removed.clear();
    }
}

impl Interp {
    /// The objects that the object at `ptr` refers to through its entries in tables other than that of
    /// the collections.
    fn each_side_object(&self, ptr: usize, mut f: impl FnMut(&Gc)) {
        if let Some(Value::Obj(buffer)) = self.ta_buffer.get(&ptr) {
            f(buffer);
        }
        if let Some((target, handler)) = self.proxies.get(&ptr) {
            for v in [target, handler] {
                if let Value::Obj(o) = v {
                    f(o);
                }
            }
        }
        if let Some(cells) = self.mapped_cells.get(&ptr) {
            cells.iter().flatten().for_each(f);
        }
    }
}
