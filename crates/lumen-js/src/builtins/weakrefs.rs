//! Split out of builtins/mod.rs (behavior-preserving move).

use super::*;
use crate::embed_convert::{ArgCx, JsHost};
use crate::value::WeakGc;
use lumen_bind::{FromArg, Slot, This};

// WeakRef / FinalizationRegistry.
//
// Targets are held through `WeakGc`s in an interpreter side table ([`WeakState`]), so they die
// with the rest of the heap: by refcount, or in a cycle collection. Creating a WeakRef and
// `deref` keep the target alive until the end of the current job (AddToKeptObjects), which lumen
// ends at the next microtask checkpoint (ClearKeptObjects). After a collection, that checkpoint
// also finds the registrations whose targets died and queues one job per dead cell calling the
// registry's cleanup callback with the held value (the host-defined timing of
// HostEnqueueFinalizationRegistryCleanupJob — like Node, callbacks follow a GC; a throwing
// callback surfaces as an unhandled rejection). Symbols, the only other weakly holdable values,
// are never collected by lumen and are simply held strongly.

/// A weakly held value.
enum Weak {
    Obj(WeakGc),
    Sym(Value),
}

impl Weak {
    fn new(v: &Value) -> Weak {
        match v {
            Value::Obj(o) => Weak::Obj(Gc::downgrade(o)),
            other => Weak::Sym(other.clone()),
        }
    }
    fn get(&self) -> Option<Value> {
        match self {
            Weak::Obj(w) => w.upgrade().map(Value::Obj),
            Weak::Sym(v) => Some(v.clone()),
        }
    }
    fn alive(&self) -> bool {
        match self {
            Weak::Obj(w) => w.strong_count() > 0,
            Weak::Sym(_) => true,
        }
    }
    /// SameValue with `v` (a held `WeakGc` keeps its address from being reused).
    fn is(&self, v: &Value) -> bool {
        match (self, v) {
            (Weak::Obj(w), Value::Obj(o)) => w.as_ptr() == Gc::as_ptr(o),
            (Weak::Sym(s), v) => same_value(s, v),
            _ => false,
        }
    }
}

/// A FinalizationRegistry Cell record.
struct FrCell {
    target: Weak,
    held: Value,
    token: Option<Weak>,
}

struct Registry {
    this: WeakGc,
    cells: Vec<FrCell>,
}

/// The interpreter's weak-reference state (see the comment above).
#[derive(Default)]
pub(crate) struct WeakState {
    /// WeakRef object ptr → (the WeakRef, its [[WeakRefTarget]]).
    refs: crate::fasthash::FastMap<usize, (WeakGc, Weak)>,
    /// FinalizationRegistry ptr → its [[Cells]].
    registries: crate::fasthash::FastMap<usize, Registry>,
    /// [[KeptAlive]]: objects kept until the end of the current job, by address.
    kept: crate::fasthash::FastMap<usize, Gc>,
    /// A collection ran since the last scan for dead targets.
    scan_due: bool,
}

impl Interp {
    /// Whether `pointer` is a WeakRef or FinalizationRegistry.
    pub(crate) fn is_weak_ref_or_registry(&self, pointer: usize) -> bool {
        self.weak.refs.contains_key(&pointer) || self.weak.registries.contains_key(&pointer)
    }

    #[cfg(feature = "parallel")]
    pub(crate) fn is_weak_object(&self, pointer: usize) -> bool {
        self.weak.refs.contains_key(&pointer) || self.weak.registries.contains_key(&pointer)
    }

    /// AddToKeptObjects.
    fn keep_during_job(&mut self, v: &Value) {
        if let Value::Obj(o) = v {
            self.weak
                .kept
                .entry(Gc::as_ptr(o) as usize)
                .or_insert_with(|| o.clone());
        }
    }

    /// The collector ran: registered targets may have died.
    pub(crate) fn weak_note_collection(&mut self) {
        if !self.weak.registries.is_empty() || !self.weak.refs.is_empty() {
            self.weak.scan_due = true;
        }
    }

    /// The end of a job (a microtask checkpoint reaching quiescence): ClearKeptObjects, then —
    /// after a collection — queue the cleanup jobs of registrations whose targets died. Returns
    /// whether any job was queued.
    #[inline]
    pub(crate) fn weak_checkpoint(&mut self) -> bool {
        if !self.weak.kept.is_empty() {
            self.weak.kept.clear();
            lumen_common::fasthash::shrink_sparse(&mut self.weak.kept);
        }
        if !self.weak.scan_due {
            return false;
        }
        self.weak_scan()
    }

    #[inline(never)]
    fn weak_scan(&mut self) -> bool {
        self.weak.scan_due = false;
        // A WeakRef whose target (or itself) is gone needs no entry: `deref` then reads undefined.
        self.weak
            .refs
            .retain(|_, (r, t)| r.strong_count() > 0 && t.alive());
        let mut due: Vec<(Value, Value)> = Vec::new();
        self.weak.registries.retain(|_, reg| {
            // A registry that was itself collected runs no cleanup.
            let Some(r) = reg.this.upgrade() else {
                return false;
            };
            let callback = r.borrow().props.get("\u{0}fr").map(|p| p.value());
            reg.cells.retain(|c| {
                if c.target.alive() {
                    return true;
                }
                if let Some(cb) = &callback {
                    due.push((cb.clone(), c.held.clone()));
                }
                false
            });
            !reg.cells.is_empty()
        });
        lumen_common::fasthash::shrink_sparse(&mut self.weak.refs);
        lumen_common::fasthash::shrink_sparse(&mut self.weak.registries);
        let mut queued = false;
        for (handler, held) in due {
            if !handler.is_callable() {
                continue;
            }
            let result = self.new_promise();
            self.microtasks.push_back(crate::interpreter::Job {
                handler,
                result,
                value: held,
                fulfilled: true,
                kind: 0,
                idx: 0,
                context: crate::value::PackedValue::pack(Value::Undefined),
            });
            queued = true;
        }
        queued
    }
}

/// What a WeakRef or a FinalizationRegistry has beside its properties.
#[cfg(feature = "compiler")]
pub(crate) enum WeakParts {
    /// The target, if it is still there.
    Ref(Option<Value>),
    /// The target, held value and token of each registration.
    Registry(Vec<(Value, Value, Option<Value>)>),
}

#[cfg(feature = "compiler")]
impl Interp {
    pub(crate) fn weak_parts(&self, o: &Gc) -> Option<WeakParts> {
        let at = Gc::as_ptr(o) as usize;
        if let Some((_, target)) = self.weak.refs.get(&at) {
            return Some(WeakParts::Ref(target.get()));
        }
        let cells = &self.weak.registries.get(&at)?.cells;
        // What is left of a registration whose target is gone is the job that it is due.
        let cell = |c: &FrCell| Some((c.target.get()?, c.held.clone(), c.token.as_ref().and_then(Weak::get)));
        Some(WeakParts::Registry(cells.iter().filter_map(cell).collect()))
    }

    pub(crate) fn give_weak_parts(&mut self, o: &Gc, parts: WeakParts) {
        self.gc_track(o);
        let at = Gc::as_ptr(o) as usize;
        match parts {
            WeakParts::Ref(None) => {}
            WeakParts::Ref(Some(target)) => {
                self.weak.refs.insert(at, (Gc::downgrade(o), Weak::new(&target)));
            }
            WeakParts::Registry(cells) => {
                let cell = |(target, held, token): (Value, Value, Option<Value>)| FrCell {
                    target: Weak::new(&target),
                    held,
                    token: token.as_ref().map(Weak::new),
                };
                self.weak.registries.insert(at, Registry { this: Gc::downgrade(o), cells: cells.into_iter().map(cell).collect() });
            }
        }
    }
}

/// A WeakRef as a receiver.
struct Referring(Gc);

impl<'a> FromArg<'a, JsHost> for Referring {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        match v {
            Value::Obj(o) if o.borrow().props.contains("\u{0}weakref-target") => Ok(Referring(o.clone())),
            _ => Err(cx.interp().make_error("TypeError", "deref called on a non-WeakRef")),
        }
    }
}

/// A FinalizationRegistry as a receiver.
struct Registering(Gc);

impl<'a> FromArg<'a, JsHost> for Registering {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        match v {
            Value::Obj(o) if o.borrow().props.contains("\u{0}fr") => Ok(Registering(o.clone())),
            _ => Err(cx.interp().make_error("TypeError", format!("{} called on a non-FinalizationRegistry", cx.label()))),
        }
    }
}

#[lumen_bind::module(name = "WeakRef")]
mod weak_ref {
    use super::*;

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn deref(i: &mut Interp, this: This<Referring>) -> Value {
        let target = i.weak.refs.get(&(Gc::as_ptr(&this.0.0) as usize)).and_then(|(_, t)| t.get());
        match target {
            Some(t) => {
                i.keep_during_job(&t);
                t
            }
            None => Value::Undefined,
        }
    }
}

#[lumen_bind::module(name = "FinalizationRegistry")]
mod registry {
    use super::*;

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn register(
        i: &mut Interp,
        this: This<Registering>,
        target: Value,
        held: Value,
        #[default(Value::Undefined)] token: Value,
    ) -> Result<(), Value> {
        // The target is weakly holdable and distinct from its held value, and so is any unregister token.
        if !can_be_held_weakly(i, &target) {
            return Err(i.make_error("TypeError", "target cannot be held weakly"));
        }
        if same_value(&target, &held) {
            return Err(i.make_error("TypeError", "target and held value must not be the same"));
        }
        if !matches!(token, Value::Undefined) && !can_be_held_weakly(i, &token) {
            return Err(i.make_error("TypeError", "unregister token cannot be held weakly"));
        }
        let o = &this.0.0;
        let cell = FrCell {
            target: Weak::new(&target),
            held,
            token: (!matches!(token, Value::Undefined)).then(|| Weak::new(&token)),
        };
        i.weak
            .registries
            .entry(Gc::as_ptr(o) as usize)
            .or_insert_with(|| Registry { this: Gc::downgrade(o), cells: Vec::new() })
            .cells
            .push(cell);
        Ok(())
    }

    #[op(leaf, atomic, hint(js(builtin)))]
    pub fn unregister(i: &mut Interp, this: This<Registering>, token: Value) -> Result<bool, Value> {
        if !can_be_held_weakly(i, &token) {
            return Err(i.make_error("TypeError", "unregister token cannot be held weakly"));
        }
        let Some(reg) = i.weak.registries.get_mut(&(Gc::as_ptr(&this.0.0) as usize)) else {
            return Ok(false);
        };
        let before = reg.cells.len();
        reg.cells.retain(|c| !c.token.as_ref().is_some_and(|t| t.is(&token)));
        Ok(reg.cells.len() != before)
    }
}

pub(super) fn install_weak_refs(it: &mut Interp) {
    let wr_proto = Object::new(Some(it.object_proto.clone()));
    it.install_builtins::<weak_ref::Module>(&wr_proto);
    let wr_ctor = it.make_native("WeakRef", 1, |i, _t, a| {
        if !i.constructing {
            return Err(i.make_error("TypeError", "WeakRef requires 'new'"));
        }
        let target = arg(a, 0);
        if !can_be_held_weakly(i, &target) {
            return Err(i.make_error("TypeError", "WeakRef target must be an object or symbol"));
        }
        let obj = new_from_ctor(i, "WeakRef")?;
        // The brand key is \0-prefixed so it is invisible to every own-property enumeration
        // path; the target itself is held weakly in the side table.
        set_internal(&obj, "\u{0}weakref-target", Value::Bool(true));
        i.keep_during_job(&target);
        i.weak.refs.insert(
            Gc::as_ptr(&obj) as usize,
            (Gc::downgrade(&obj), Weak::new(&target)),
        );
        Ok(Value::Obj(obj))
    });
    it.extra_protos.insert("WeakRef", wr_proto.clone());
    wr_ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(wr_proto.clone()), false, false, false),
    );
    wr_proto.borrow_mut().props.insert(
        "constructor",
        Property::builtin(Value::Obj(wr_ctor.clone())),
    );
    if let Some(key) = well_known_key(it, "toStringTag") {
        wr_proto.borrow_mut().props.insert(
            key,
            Property::data(Value::str("WeakRef"), false, false, true),
        );
    }
    set_builtin(&it.global, "WeakRef", Value::Obj(wr_ctor));

    let fr_proto = Object::new(Some(it.object_proto.clone()));
    it.install_builtins::<registry::Module>(&fr_proto);
    let fr_ctor = it.make_native("FinalizationRegistry", 1, |i, _t, a| {
        if !i.constructing {
            return Err(i.make_error("TypeError", "FinalizationRegistry requires 'new'"));
        }
        if !arg(a, 0).is_callable() {
            return Err(i.make_error("TypeError", "cleanup callback must be callable"));
        }
        let obj = new_from_ctor(i, "FinalizationRegistry")?;
        // [[CleanupCallback]] (and the brand).
        set_internal(&obj, "\u{0}fr", arg(a, 0));
        Ok(Value::Obj(obj))
    });
    it.extra_protos
        .insert("FinalizationRegistry", fr_proto.clone());
    fr_ctor.borrow_mut().props.insert(
        "prototype",
        Property::data(Value::Obj(fr_proto.clone()), false, false, false),
    );
    fr_proto.borrow_mut().props.insert(
        "constructor",
        Property::builtin(Value::Obj(fr_ctor.clone())),
    );
    if let Some(key) = well_known_key(it, "toStringTag") {
        fr_proto.borrow_mut().props.insert(
            key,
            Property::data(Value::str("FinalizationRegistry"), false, false, true),
        );
    }
    set_builtin(&it.global, "FinalizationRegistry", Value::Obj(fr_ctor));
}
