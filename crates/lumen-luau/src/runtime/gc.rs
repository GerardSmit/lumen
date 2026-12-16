//! Luau collection scheduling. Allocation paths charge debt and poll only after
//! rooting the new value. The heap owns the in-progress walk, so two runtimes
//! sharing a thread cannot keep conflicting marks on the same objects.

use super::{LResult, Obj, ObjKind, Runtime, Table, Value};
use crate::obj::{live_objects, LuauHeap};
use crate::table::KeyError;
use lumen_vm::collect::{compact::Workspace, Stats};
use lumen_vm::heap::{GcBox, Profile, MIN_GC_DEBT, PROFILE, SPARE_CHUNKS};

pub(crate) const OBJECT_BYTES: usize = std::mem::size_of::<GcBox<Obj>>();

pub(super) struct Schedule {
    debt: usize,
    threshold: usize,
    goal: usize,
    step_mul: usize,
    step_kib: usize,
    workspace: Workspace<Obj>,
    // Lang::gc_step has no error return. Deliver automatic failures at the
    // next fallible poll instead of silently abandoning the collection.
    pub(super) failed: bool,
}

impl Default for Schedule {
    fn default() -> Self {
        Self {
            debt: 0,
            threshold: MIN_GC_DEBT,
            goal: 200,
            step_mul: 200,
            step_kib: 2,
            workspace: Workspace::default(),
            failed: false,
        }
    }
}

fn live_bytes() -> usize {
    (live_objects().max(0) as usize).saturating_mul(OBJECT_BYTES)
}

impl Runtime {
    /// Set a fixed collector workspace in bytes (0 restores grow-on-demand).
    /// Reserve it before running scripts. A full collection needs one Gc handle
    /// per live box, a step only one per remaining candidate. If the reservation
    /// fails the previous workspace stays in effect.
    pub fn set_gc_workspace_limit(&mut self, bytes: usize) -> LResult<()> {
        self.gc.workspace = if bytes == 0 {
            Workspace::default()
        } else {
            Workspace::fixed(bytes).map_err(|_| KeyError::Memory.error())?
        };
        self.gc.failed = false;
        Ok(())
    }

    /// Bytes reserved for candidate handles, excluding allocator metadata.
    pub fn gc_workspace_bytes(&self) -> usize {
        self.gc.workspace.capacity_bytes()
    }

    /// Release empty slabs, reclaimable pages and growable GC storage. Use
    /// after a scene unload. A fixed workspace remains available for retries.
    pub fn release_gc_memory(&mut self) -> usize {
        let returned = self.gc.workspace.release_unused();
        returned.saturating_add(LuauHeap::with(|s| s.heap.release_unused()))
    }

    /// Allocation goal as a percentage of the live object estimate.
    pub fn set_gc_goal(&mut self, percent: usize) -> usize {
        let old = std::mem::replace(&mut self.gc.goal, percent);
        self.update_gc_threshold();
        old
    }

    /// Scale the work done for a KiB of requested progress (in percent).
    pub fn set_gc_step_mul(&mut self, percent: usize) -> usize {
        std::mem::replace(&mut self.gc.step_mul, percent)
    }

    /// Work per automatic poll, in KiB before applying the step multiplier.
    pub fn set_gc_step_size(&mut self, kib: usize) -> usize {
        std::mem::replace(&mut self.gc.step_kib, kib)
    }

    #[inline]
    pub(crate) fn gc_debt(&mut self, bytes: usize) {
        self.gc.debt = self.gc.debt.saturating_add(bytes);
    }

    #[inline]
    pub(crate) fn gc_object(&mut self) {
        self.gc_debt(OBJECT_BYTES);
    }

    /// The script's table constructors are fallible safe points. If storage
    /// or slab growth fails, release temporaries and collect before one retry.
    pub(crate) fn script_table(&mut self, na: usize, nh: usize, fill: &Value) -> LResult<Value> {
        let bytes = Table::storage_bytes(na, nh).map_err(KeyError::error)?;
        let allocate = |rt: &Self| {
            let ceiling = if rt.heap.is_set() {
                let remaining = rt
                    .heap
                    .limit()
                    .checked_sub(rt.heap_used())
                    .and_then(|n| n.checked_sub(bytes))
                    .ok_or(KeyError::Memory)?;
                crate::obj::slab_bytes()
                    .max(rt.slab_base)
                    .saturating_add(remaining)
            } else {
                usize::MAX
            };
            let t = Table::try_filled(na, nh, fill)?;
            LuauHeap::with(|s| s.heap.try_alloc_box(Obj::new(ObjKind::Table(t)), ceiling))
                .map(Value::Table)
                .map_err(|_| KeyError::Memory)
        };
        let table = match allocate(self) {
            Err(KeyError::Memory) => {
                self.collect_gc()?;
                self.release_gc_memory();
                allocate(self).map_err(KeyError::error)?
            }
            other => other.map_err(KeyError::error)?,
        };
        self.gc_debt(OBJECT_BYTES.saturating_add(bytes));
        Ok(table)
    }

    pub(crate) fn gc_step_work(&self, kib: usize) -> usize {
        // Use the physical box size on this ABI to translate Luau's KiB to
        // probe units. Always advance, even with zero or sub-object budgets.
        (kib.saturating_mul(1024).saturating_mul(self.gc.step_mul) / 100 / OBJECT_BYTES).max(1)
    }

    #[inline]
    pub(crate) fn gc_check(&mut self) {
        if self.gc_stopped || self.gc.failed {
            return;
        }
        if self.gc.debt >= self.gc.threshold {
            let work = self.gc_step_work(self.gc.step_kib);
            if self.step_gc(work).is_err() {
                self.gc.failed = true;
            }
        } else if PROFILE != Profile::Standard {
            // Short-lived acyclic objects may empty chunks without a cycle GC.
            LuauHeap::with(|s| s.heap.trim_if_emptied(SPARE_CHUNKS));
        }
    }

    /// Estimated box bytes plus allocation debt, for gcinfo/collectgarbage.
    /// Use heap_used for the runtime's allocator/slab budget.
    pub fn heap_bytes(&self) -> usize {
        live_bytes().saturating_add(self.gc.debt)
    }

    pub(super) fn update_gc_threshold(&mut self) {
        let target = live_bytes().saturating_mul(self.gc.goal) / 100;
        self.gc.threshold = target.max(MIN_GC_DEBT);
        if self.heap.is_set() {
            self.gc.threshold = self.gc.threshold.min((self.heap.limit() / 4).max(1));
        }
    }

    fn collected(&mut self) {
        self.gc.failed = false;
        self.gc.debt = 0;
        self.update_gc_threshold();
    }

    /// Run an exact collection of the current thread's Luau heap. Call at a
    /// safe point with no outstanding object borrows.
    pub fn collect_gc(&mut self) -> LResult<Stats> {
        let stats = LuauHeap::with(|s| self.gc.workspace.collect(&s.heap))
            .map_err(|_| KeyError::Memory.error())?;
        self.collected();
        Ok(stats)
    }

    /// Advance the shared heap walk by up to `work` slot/trace units. Returns
    /// Some after the atomic verification and sweep. Like collect_gc, call
    /// this between frames or at another safe point with no object borrows.
    pub fn step_gc(&mut self, work: usize) -> LResult<Option<Stats>> {
        let result = LuauHeap::with(|s| self.gc.workspace.step(&s.heap, work))
            .map_err(|_| KeyError::Memory.error())?;
        if result.is_some() {
            self.collected();
        }
        Ok(result)
    }
}
