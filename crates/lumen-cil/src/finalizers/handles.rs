//! The first word of a GCHandle and of a DependentHandle is directly read
//! by release CoreLib as `*(object*)handle`. Keep that word at a stable
//! address, with the same counted-reference rules as a managed static.
//! Freeing a handle, or dropping its Runtime, releases the owned words.

use crate::heap::{frozen, ref_word, Obj, StaticSlot};
use crate::types::Store;
use crate::value::Value;
use lumen_vm::collect::{Counter, Marker};
use lumen_vm::heap::Visitor;
use std::collections::HashMap;

enum Kind {
    Short,
    Long,
    Strong, // Normal and Pinned. The CIL heap is non-moving.
    Dependent(StaticSlot),
}

struct Handle {
    target: Box<StaticSlot>,
    kind: Kind,
}

#[derive(Default)]
pub(crate) struct Handles {
    entries: HashMap<isize, Handle>,
    /// Object identity to dependent handle. The key stays allocated
    /// until sweep, so its address cannot be recycled under this entry.
    monitors: HashMap<usize, isize>,
}

impl Handles {
    fn insert(&mut self, value: &Value, kind: Kind) -> isize {
        let target = Box::new(StaticSlot::new(Store::Ref, value));
        let address = target.address() as isize;
        // CoreLib reserves the low two bits for WeakReference and GCHandle.
        debug_assert_eq!(address & 3, 0);
        self.entries.insert(address, Handle { target, kind });
        address
    }

    pub(crate) fn alloc(&mut self, value: &Value, kind: i32) -> isize {
        // System.Runtime.InteropServices.GCHandleType
        let kind = match kind {
            0 => Kind::Short,
            1 => Kind::Long,
            _ => Kind::Strong,
        };
        self.insert(value, kind)
    }

    pub(crate) fn alloc_dependent(&mut self, target: &Value, value: &Value) -> isize {
        let dependent = StaticSlot::new(Store::Ref, if target.is_null() { &Value::Null } else { value });
        self.insert(target, Kind::Dependent(dependent))
    }

    pub(crate) fn monitor(&self, obj: &Value) -> Option<Value> {
        self.monitors.get(&ref_word(obj)).map(|&h| self.dependent(h))
    }

    pub(crate) fn attach_monitor(&mut self, obj: &Value, lock: Value) -> Value {
        if let Some(current) = self.monitor(obj) {
            return current;
        }
        let handle = self.alloc_dependent(obj, &lock);
        self.monitors.insert(ref_word(obj), handle);
        lock
    }

    pub(super) fn prune_monitors(&mut self) {
        self.monitors.retain(|_, h| {
            if self.entries.get(h).is_some_and(|entry| !entry.target.get().is_null()) {
                return true;
            }
            self.entries.remove(h);
            false
        });
    }

    pub(crate) fn free(&mut self, handle: isize) -> bool {
        self.entries.remove(&handle).is_some()
    }

    pub(crate) fn make_weak(&mut self, handle: isize) {
        if let Some(entry) = self.entries.get_mut(&handle) {
            if matches!(entry.kind, Kind::Strong) {
                entry.kind = Kind::Long;
            }
        }
    }

    pub(crate) fn target(&self, handle: isize) -> Value {
        self.entries.get(&handle).map_or(Value::Null, |entry| entry.target.get())
    }

    pub(crate) fn set_target(&self, handle: isize, value: &Value) {
        if let Some(entry) = self.entries.get(&handle) {
            if let Kind::Dependent(dependent) = &entry.kind {
                // A dependent key can only be cleared, never replaced.
                if !value.is_null() {
                    return;
                }
                dependent.set(&Value::Null);
            }
            entry.target.set(value);
        }
    }

    pub(crate) fn compare_exchange(&self, handle: isize, value: &Value, comparand: &Value) -> Value {
        let previous = self.target(handle);
        if ref_word(&previous) == ref_word(comparand) {
            self.set_target(handle, value);
        }
        previous
    }

    pub(crate) fn dependent(&self, handle: isize) -> Value {
        match self.entries.get(&handle) {
            Some(Handle { kind: Kind::Dependent(slot), .. }) => slot.get(),
            _ => Value::Null,
        }
    }

    pub(crate) fn set_dependent(&self, handle: isize, value: &Value) {
        if let Some(Handle { target, kind: Kind::Dependent(slot) }) = self.entries.get(&handle) {
            if !target.get().is_null() {
                slot.set(value);
            }
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn extra_edges(&self, counter: &mut Counter<Obj>) {
        for entry in self.entries.values() {
            if matches!(entry.kind, Kind::Strong) {
                continue;
            }
            if let Value::Obj(target) = entry.target.get() {
                if !frozen(&target) {
                    counter.edge(&target);
                }
            }
            if let Kind::Dependent(slot) = &entry.kind {
                if let Value::Obj(dependent) = slot.get() {
                    if !frozen(&dependent) {
                        counter.edge(&dependent);
                    }
                }
            }
        }
    }

    pub(super) fn extra_roots(&self, marker: &mut Marker<Obj>) {
        for entry in self.entries.values() {
            if let Kind::Dependent(slot) = &entry.kind {
                if let (Value::Obj(key), Value::Obj(value)) = (entry.target.get(), slot.get()) {
                    // The shared marker follows guarded edges to a fixed point,
                    // both before and after the finalizer queue becomes live.
                    if !frozen(&value) {
                        if frozen(&key) {
                            marker.mark(&value);
                        } else {
                            marker.guarded(&value, &key);
                        }
                    }
                }
            }
        }
    }

    /// A slot holds the last count of many acyclic objects. Keep the removed
    /// count alive until after sweep, even when the object is unmarked.
    pub(super) fn sweep(&self, marker: &Marker<Obj>, short: bool, held: &mut Vec<Value>) {
        for entry in self.entries.values() {
            if matches!(entry.kind, Kind::Strong) || matches!(entry.kind, Kind::Short) != short {
                continue;
            }
            let target = entry.target.get();
            if let Value::Obj(key) = &target {
                if frozen(key) || marker.is_marked(key) {
                    continue;
                }
                held.push(target);
                entry.target.set(&Value::Null);
                if let Kind::Dependent(slot) = &entry.kind {
                    held.push(slot.get());
                    slot.set(&Value::Null);
                }
            }
        }
    }

    pub(super) fn release_wrapper(&mut self, handle: isize, held: &mut Vec<Value>) {
        if let Some(entry) = self.entries.remove(&handle) {
            held.push(entry.target.get());
            if let Kind::Dependent(slot) = &entry.kind {
                held.push(slot.get());
            }
        }
    }
}
