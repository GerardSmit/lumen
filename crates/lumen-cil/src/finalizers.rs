//! Managed finalizers on the cooperative CIL thread. A registration owns one
//! count so even an acyclic object survives until the next managed collection.
//! Only the reachability pass may move it to the pending queue. Managed code
//! runs later, with no outstanding collector references to the graph.

use crate::heap::{CilHeap, Obj};
use crate::runtime::Runtime;
use crate::types::MethodId;
use crate::value::Value;
use lumen_vm::collect::{collect, CollectHost, Counter, Marker};
use lumen_vm::heap::Gc;
use std::collections::{HashMap, VecDeque};

struct Job {
    object: Gc<Obj>,
    method: MethodId,
}

#[derive(Default)]
pub(crate) struct Finalizers {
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

impl CollectHost<Obj> for Finalizers {
    fn extra_edges(&mut self, counter: &mut Counter<Obj>) {
        // Discount exactly our own count. Jobs already pending are strong
        // roots, including during collections initiated by a finalizer.
        for job in self.registered.values() {
            counter.edge(&job.object);
        }
    }

    fn fixpoint(&mut self, marker: &mut Marker<Obj>) -> bool {
        let before = self.pending.len();
        self.registered.retain(|_, job| {
            if marker.is_marked(&job.object) {
                return true;
            }
            self.pending.push_back(Job {
                object: job.object.clone(),
                method: job.method,
            });
            marker.mark(&job.object);
            false
        });
        // Trace the newly queued objects and their fields before sweeping.
        self.pending.len() != before
    }
}

impl Runtime {
    pub(crate) fn collect_managed(&mut self) {
        if self.finalizers.registered.is_empty() {
            crate::heap::collect_garbage();
            return;
        }
        CilHeap::with(|s| collect(&s.heap, &mut self.finalizers));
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
