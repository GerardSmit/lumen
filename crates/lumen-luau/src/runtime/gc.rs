//! Luau collection scheduling. Allocation paths charge debt and poll only after
//! rooting the new value.

use super::{LResult, Obj, ObjKind, Runtime, Table, Value};
use crate::lang::payload;
use crate::obj::{table, table_mut};
use crate::table::KeyError;
use lumen_vm::collect::{compact::Workspace, Stats};
use lumen_vm::heap::{Gc, GcBox, Profile, MIN_GC_DEBT, PROFILE, SPARE_CHUNKS};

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

impl Runtime {
    fn live_bytes(&self) -> usize {
        (self.heap.heap.live_objects().max(0) as usize).saturating_mul(OBJECT_BYTES)
    }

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
        let _in = self.enter();
        let returned = self.gc.workspace.release_unused();
        returned.saturating_add(self.heap.heap.release_unused())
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

    /// Count the function `f`, which was just made.
    #[inline]
    pub(crate) fn made_function(&mut self, f: Value) -> Value {
        self.gc_object();
        if let Value::Function(g) = &f {
            // SAFETY: an object never changes kind; `f` keeps it alive.
            if let ObjKind::Closure(c) = unsafe { &payload(g).kind } {
                let bytes = c.cl.upvals.bytes();
                if bytes != 0 {
                    lumen_vm::footprint::count(bytes);
                }
            }
        }
        f
    }

    /// Have the function `f` until the next collection, or until many others were made: a program that
    /// makes it over and over then gets the same one, also where nothing else has it in between.
    pub(crate) fn stay(&mut self, f: &Value) {
        const MOST: usize = 64;
        let (all, next) = &mut self.staying;
        if all.len() < MOST {
            all.push(f.clone());
            return;
        }
        *next = (*next + 1) % MOST;
        let last = std::mem::replace(&mut all[*next], f.clone());
        drop(last);
    }

    /// The script's table constructors are fallible safe points. If storage
    /// or slab growth fails, release temporaries and collect before one retry.
    pub(crate) fn script_table(&mut self, na: usize, nh: usize, fill: &Value) -> LResult<Value> {
        let bytes = Table::storage_bytes(na, nh).map_err(KeyError::error)?;
        let heap = self.heap.clone();
        let allocate = || {
            let left = heap.left().checked_sub(bytes).ok_or(KeyError::Memory)?;
            let t = Table::try_filled(na, nh, fill)?;
            heap.heap.try_alloc_box(Obj::new(ObjKind::Table(t)), heap.heap.slab_bytes().saturating_add(left))
                .map(Value::Table)
                .map_err(|_| KeyError::Memory)
        };
        let table = match allocate() {
            Err(KeyError::Memory) => {
                self.tidy()?;
                self.measure();
                allocate().map_err(KeyError::error)?
            }
            other => other.map_err(KeyError::error)?,
        };
        self.gc_debt(OBJECT_BYTES.saturating_add(bytes));
        Ok(table)
    }

    /// [`Runtime::quick_fields`] in every case. `pattern` gets the pattern for the names if it has none.
    pub(crate) fn fields_table(&mut self, pattern: &Value, pairs: &[Value]) -> LResult<Value> {
        let made = self.script_table(0, pairs.len() / 2, &Value::Nil)?;
        let (Value::Table(t), Value::Table(pattern)) = (&made, pattern) else { unreachable!("tables") };
        if table(pattern).hash_len() == 0 {
            *table_mut(pattern) = Table::pattern(pairs).map_err(KeyError::error)?;
        }
        let mut t = table_mut(t);
        if table(pattern).is_pattern(pairs) {
            t.lay_out(&table(pattern), pairs);
        } else {
            for pair in pairs.chunks_exact(2) {
                t.set(pair[0].clone(), pair[1].clone()).map_err(KeyError::error)?;
            }
        }
        drop(t);
        Ok(made)
    }

    /// The table that a constructor makes of `pairs`, names and their values by turns, laid out as
    /// `pattern`, when it needs no collection and that is the pattern for those names.
    #[inline]
    pub(crate) fn quick_fields(&mut self, pattern: &Table, pairs: &[Value]) -> Option<Gc<Obj>> {
        if !pattern.is_pattern(pairs) {
            return None;
        }
        let made = self.quick_table(0, pairs.len() / 2)?;
        table_mut(&made).lay_out(pattern, pairs);
        Some(made)
    }

    /// [`Runtime::script_table`], when it needs no collection.
    #[inline]
    pub(crate) fn quick_table(&mut self, na: usize, nh: usize) -> Option<Gc<Obj>> {
        let bytes = Table::storage_bytes(na, nh).ok()?;
        let debt = self.gc.debt.saturating_add(OBJECT_BYTES.saturating_add(bytes));
        if self.gc.failed || debt >= self.gc.threshold && !self.gc_stopped {
            return None;
        }
        let left = self.heap.left().checked_sub(bytes)?;
        let t = Table::try_filled(na, nh, &Value::Nil).ok()?;
        let heap = &self.heap.heap;
        let table = heap.try_alloc_box(Obj::new(ObjKind::Table(t)), heap.slab_bytes().saturating_add(left)).ok()?;
        self.gc.debt = debt;
        self.gc_check();
        Some(table)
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
            self.heap.heap.trim_if_emptied(SPARE_CHUNKS);
        }
    }

    /// Estimated box bytes plus allocation debt, for gcinfo/collectgarbage.
    /// Use heap_used for all that scripts hold.
    pub fn heap_bytes(&self) -> usize {
        self.live_bytes().saturating_add(self.gc.debt)
    }

    pub(crate) fn update_gc_threshold(&mut self) {
        let target = self.live_bytes().saturating_mul(self.gc.goal) / 100;
        self.gc.threshold = target.max(MIN_GC_DEBT);
        if self.heap.is_limited() {
            self.gc.threshold = self.gc.threshold.min((self.heap.limit() / 4).max(1));
        }
    }

    fn collected(&mut self) {
        self.gc.failed = false;
        self.gc.debt = 0;
        self.update_gc_threshold();
    }

    /// Run an exact collection of the runtime's heap. Call at a safe point with
    /// no outstanding object borrows.
    pub fn collect_gc(&mut self) -> LResult<Stats> {
        let _in = self.enter();
        self.staying.0.clear();
        let stats = self.gc.workspace.collect(&self.heap.heap)
            .map_err(|_| KeyError::Memory.error())?;
        self.collected();
        Ok(stats)
    }

    /// Advance the shared heap walk by up to `work` slot/trace units. Returns
    /// Some after the atomic verification and sweep. Like collect_gc, call
    /// this between frames or at another safe point with no object borrows.
    pub fn step_gc(&mut self, work: usize) -> LResult<Option<Stats>> {
        let _in = self.enter();
        let result = self.gc.workspace.step(&self.heap.heap, work)
            .map_err(|_| KeyError::Memory.error())?;
        if result.is_some() {
            self.collected();
            self.staying.0.clear();
        }
        Ok(result)
    }
}
