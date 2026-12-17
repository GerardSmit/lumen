//! Managed finalizers on the cooperative CIL thread. A registration owns one
//! count so even an acyclic object survives until the next managed collection.
//! Only the reachability pass may move it to the pending queue. Managed code
//! runs later, with no outstanding collector references to the graph.

mod handles;

use crate::heap::{CilHeap, Obj};
use crate::runtime::Runtime;
use crate::types::{MethodId, TypeSystem, CORELIB};
use crate::value::Value;
use lumen_vm::collect::{collect, CollectHost, Counter, Marker};
use lumen_vm::heap::Gc;
use std::collections::{HashMap, VecDeque};

struct Job {
    object: Gc<Obj>,
    method: MethodId,
}

impl Job {
    /// CoreCLR eagerly tears down exact WeakReference wrappers while
    /// scanning for finalization. A subclass still runs its managed body.
    fn take_weak_handle(&self, ts: &TypeSystem) -> Option<isize> {
        let object = self.object.borrow();
        if !object.is_managed() {
            return None;
        }
        let ty = ts.ty(object.type_id());
        let def = ts.ty(ty.generic_def.unwrap_or(ty.id));
        if !matches!(&*def.name, "System.WeakReference" | "System.WeakReference`1")
            || ts.universe.get(def.def?.asm).name != CORELIB
        {
            return None;
        }
        let field = ty.fields.iter().map(|&id| ts.field(id)).find(|f| {
            !f.is_static() && &*f.name == "_taggedHandle" && f.store == crate::types::Store::NInt
        })?;
        // SAFETY: this is CoreLib's native-sized handle field, accessed
        // exclusively on the collector thread while managed code is stopped.
        // Preserve the track-resurrection bit if a finalizer revives the wrapper.
        unsafe {
            let slot = object.body().add(field.offset as usize).cast::<isize>();
            let tagged = slot.read_unaligned();
            slot.write_unaligned(tagged & 1);
            Some(tagged & !3)
        }
    }
}

#[derive(Default)]
pub(crate) struct Finalizers {
    pub(crate) handles: handles::Handles,
    registered: HashMap<usize, Job>,
    pending: VecDeque<Job>,
    scheduled: bool,
    draining: bool,
}

impl Finalizers {
    pub(crate) fn register(&mut self, object: &Gc<Obj>, method: MethodId) {
        self.registered.entry(Gc::as_ptr(object) as usize).or_insert_with(|| Job {
            object: object.clone(),
            method,
        });
    }

    pub(crate) fn suppress(&mut self, object: &Gc<Obj>) {
        let key = Gc::as_ptr(object);
        self.registered.remove(&(key as usize));
        self.pending.retain(|job| Gc::as_ptr(&job.object) != key);
    }
}

struct Collection<'a> {
    state: &'a mut Finalizers,
    ts: &'a TypeSystem,
    promoted: bool,
    held: Vec<Value>,
}

impl CollectHost<Obj> for Collection<'_> {
    fn extra_edges(&mut self, counter: &mut Counter<Obj>) {
        // Discount exactly our own count. Jobs already pending are strong
        // roots, including during collections initiated by a finalizer.
        for job in self.state.registered.values() {
            counter.edge(&job.object);
        }
        self.state.handles.extra_edges(counter);
    }

    fn extra_roots(&mut self, marker: &mut Marker<Obj>) {
        self.state.handles.extra_roots(marker);
    }

    fn fixpoint(&mut self, marker: &mut Marker<Obj>) -> bool {
        if self.promoted {
            return false;
        }
        self.promoted = true;
        let Finalizers { registered, pending, handles, .. } = &mut *self.state;
        // The first closure of strong and dependent roots determines short
        // weak reachability. Finalizable objects cannot restore those slots.
        handles.sweep(marker, true, &mut self.held);
        let before = pending.len();
        registered.retain(|_, job| {
            if marker.is_marked(&job.object) {
                return true;
            }
            if let Some(handle) = job.take_weak_handle(self.ts) {
                handles.release_wrapper(handle, &mut self.held);
                self.held.push(Value::Obj(job.object.clone()));
                return false;
            }
            pending.push_back(Job {
                object: job.object.clone(),
                method: job.method,
            });
            marker.mark(&job.object);
            false
        });
        // Trace newly queued objects, their fields and any dependent chains
        // unlocked by those roots before the long weak pass.
        pending.len() != before
    }

    fn weak_pass(&mut self, marker: &Marker<Obj>) {
        self.state.handles.sweep(marker, false, &mut self.held);
    }

    fn after_drop(&mut self) {
        self.state.handles.prune_monitors();
        self.held.clear();
    }
}

impl Runtime {
    pub(crate) fn collect_managed(&mut self) {
        if self.finalizers.registered.is_empty() && self.finalizers.handles.is_empty() {
            crate::heap::collect_garbage();
        } else {
            let mut collection = Collection {
                state: &mut self.finalizers,
                ts: &self.ts,
                promoted: false,
                held: Vec::new(),
            };
            CilHeap::with(|s| collect(&s.heap, &mut collection));
        }
        if !self.finalizers.pending.is_empty() && !self.finalizers.scheduled && !self.finalizers.draining {
            self.finalizers.scheduled = true;
            self.enqueue(Box::new(|rt| {
                rt.finalizers.scheduled = false;
                rt.drain_finalizers()
            }));
        }
    }

    pub(crate) fn drain_finalizers(&mut self) -> Result<(), Value> {
        if self.finalizers.draining {
            return Ok(());
        }
        self.finalizers.draining = true;
        let result = (|| {
            while let Some(job) = self.finalizers.pending.pop_front() {
                let f = self.method_value(job.method);
                self.call_func(f, &[Value::Obj(job.object)])?;
                self.poll_interrupt()?;
            }
            Ok(())
        })();
        self.finalizers.draining = false;
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::heap::{alloc, ObjData, NO_TYPE};
    use crate::metadata::Universe;

    fn node(next: Value) -> Value {
        Value::Obj(alloc(NO_TYPE, ObjData::Cell(next)))
    }

    #[test]
    fn handle_words_are_stable_counted_and_owned_by_the_runtime() {
        let object = alloc(NO_TYPE, ObjData::Cell(Value::Null));
        let value = Value::Obj(object.clone());
        let mut rt = Runtime::new(Universe::new());
        let handles = &mut rt.finalizers.handles;
        let pinned = handles.alloc(&value, 3);
        assert_eq!(pinned & 3, 0);
        assert_eq!(Gc::strong_count(&object), 3);
        for _ in 0..256 {
            handles.alloc(&Value::Null, 2);
        }
        // SAFETY: pinned is a live handle. Release CoreLib performs this
        // direct read even after the backing hash table has grown.
        let read = unsafe { crate::corelib::mem::load(pinned as usize, crate::types::Store::Ref) };
        assert_eq!(read.identity(), value.identity());
        drop(read);
        let other = node(Value::Null);
        assert_eq!(handles.compare_exchange(pinned, &other, &Value::Null).identity(), value.identity());
        assert_eq!(handles.compare_exchange(pinned, &other, &value).identity(), value.identity());
        assert_eq!(Gc::strong_count(&object), 2);
        assert!(handles.free(pinned));
        assert!(!handles.free(pinned));
        handles.alloc(&value, 2);
        handles.alloc(&value, 1);
        handles.alloc_dependent(&value, &value);
        assert_eq!(Gc::strong_count(&object), 6);
        drop(rt);
        assert_eq!(Gc::strong_count(&object), 2);
    }

    #[test]
    fn dependent_chain_does_not_root_a_cycle_through_its_last_value() {
        let mut rt = Runtime::new(Universe::new());
        let key = node(Value::Null);
        let first = node(Value::Null);
        let last = node(key.clone());
        let handles = &mut rt.finalizers.handles;
        let tail = handles.alloc_dependent(&first, &last);
        let head = handles.alloc_dependent(&key, &first);
        let weak = handles.alloc(&last, 0);
        let keeper = handles.alloc(&key, 2);
        drop((first, last, key));
        rt.collect_managed();
        let handles = &mut rt.finalizers.handles;
        assert!(!handles.target(weak).is_null());
        assert_eq!(handles.dependent(head).identity(), handles.target(tail).identity());
        assert_eq!(handles.dependent(tail).identity(), handles.target(weak).identity());
        handles.make_weak(keeper);
        rt.collect_managed();
        let handles = &rt.finalizers.handles;
        for handle in [head, tail, weak, keeper] {
            assert!(handles.target(handle).is_null());
            assert!(handles.dependent(handle).is_null());
        }
        handles.set_dependent(head, &node(Value::Null));
        assert!(handles.dependent(head).is_null());
    }

    #[test]
    fn dependent_chain_of_pending_finalizer_only_restores_long_weak_roots() {
        let mut rt = Runtime::new(Universe::new());
        let key = node(Value::Null);
        let first = node(Value::Null);
        let last = node(Value::Null);
        let receiver = alloc(NO_TYPE, ObjData::Cell(key.clone()));
        rt.finalizers.register(&receiver, MethodId(0));
        let handles = &mut rt.finalizers.handles;
        let head = handles.alloc_dependent(&key, &first);
        let tail = handles.alloc_dependent(&first, &last);
        let short = handles.alloc(&last, 0);
        let long = handles.alloc(&last, 1);
        drop((key, first, last, receiver));
        rt.collect_managed();
        assert_eq!(rt.finalizers.pending.len(), 1);
        assert!(rt.finalizers.handles.target(short).is_null());
        assert!(!rt.finalizers.handles.target(long).is_null());
        assert!(!rt.finalizers.handles.dependent(tail).is_null());
        // Simulate the end of a finalizer that did not resurrect its receiver.
        rt.finalizers.pending.clear();
        rt.collect_managed();
        assert!(rt.finalizers.handles.target(long).is_null());
        assert!(rt.finalizers.handles.target(head).is_null());
        assert!(rt.finalizers.handles.dependent(tail).is_null());
    }
}
