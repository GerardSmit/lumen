//! Runtime services CoreLib asks of the VM: `Environment`, `GC`, `Thread`, `Debugger`,
//! the `SpanHelpers`/`Buffer` memory primitives and the last-P/Invoke-error slot.
//!
//! Managed threads share an OS thread. The scheduler saves each
//! worker's thread-local fields and last-error values while it is parked.

use std::cell::Cell;

use super::super::mem;
use crate::bind::{Addr, CilCtx};

type R<T> = Result<T, Value>;

/// Run the next queued work item of the single-thread run queue (a yield on one thread). Whether one ran.
fn run_one(rt: &mut CilCtx) -> R<bool> {
    // A cooperative yield must not expose a partly initialized type to
    // another thread. Explicit blocking waits drive their own queues.
    if rt.in_class_initializer() {
        rt.poll_interrupt()?;
        return Ok(false);
    }
    if rt.park_managed_thread(crate::async_rt::Ready::Now) { return Ok(true); }
    match rt.run_queue_item() {
        Some(r) => r.map(|()| true),
        None => Ok(false),
    }
}

use crate::value::Value;

thread_local! {
    static EXIT_CODE: Cell<i32> = const { Cell::new(0) };
    static LAST_PINVOKE_ERROR: Cell<i32> = const { Cell::new(0) };
    static COLLECTIONS: Cell<i32> = const { Cell::new(0) };
}

/// `Environment.ExitCode`, the status `Main` falls back to when it returns `void`.
pub fn exit_code() -> i32 {
    EXIT_CODE.with(Cell::get)
}

/// Record the error a `SetLastError` P/Invoke left (`Marshal.GetLastPInvokeError`).
pub(crate) fn store_last_pinvoke_error(e: i32) {
    LAST_PINVOKE_ERROR.with(|c| c.set(e));
}

#[lumen_bind::module(name = "runtime")]
pub mod runtime {
    use super::*;

    #[op(rename(cil = "System.Environment::get_ExitCode"))]
    pub fn get_exit_code() -> i32 {
        exit_code()
    }

    #[op(rename(cil = "System.Environment::set_ExitCode"))]
    pub fn set_exit_code(code: i32) {
        EXIT_CODE.with(|c| c.set(code));
    }

    #[op(rename(cil = "QCall!Environment_Exit"))]
    pub fn exit(rt: &mut CilCtx, code: i32) {
        rt.flush();
        std::process::exit(code);
    }

    #[op(rename(cil = "QCall!Environment_GetProcessorCount"))]
    pub fn processor_count() -> i32 {
        lumen_os::sysinfo::cpu_count().max(1) as i32
    }

    #[op(rename(cil = "System.GC::GetMaxGeneration"))]
    pub fn max_generation() -> i32 {
        2
    }

    #[op(rename(cil = "System.GC::GetGenerationInternal"))]
    pub fn generation_of(_object: Value) -> i32 {
        0
    }

    #[op(rename(cil = "System.GC::_CollectionCount"))]
    pub fn collection_count(_generation: i32, _get_special_gc_count: i32) -> i32 {
        COLLECTIONS.with(Cell::get)
    }

    #[op(rename(cil = "QCall!GCInterface_Collect"))]
    pub fn collect(rt: &mut CilCtx, _generation: i32, _mode: i32, _low_memory: u8) -> R<()> {
        rt.collect_managed();
        COLLECTIONS.with(|c| c.set(c.get() + 1));
        rt.yield_after_collection()
    }

    #[op(rename(cil = "QCall!GCInterface_WaitForPendingFinalizers"))]
    pub fn wait_for_pending_finalizers(rt: &mut CilCtx) -> R<()> {
        rt.drain_finalizers()
    }

    #[op(rename(cil = "System.GC::GetAllocatedBytesForCurrentThread"))]
    pub fn allocated_bytes() -> i64 {
        crate::heap::thread_allocated_bytes()
    }

    #[op(rename(cil = "System.GC::GetTotalAllocatedBytesApproximate"))]
    pub fn total_allocated_approximate() -> i64 {
        crate::heap::total_allocated_bytes()
    }

    #[op(rename(cil = "QCall!GCInterface_GetTotalAllocatedBytesPrecise"))]
    pub fn total_allocated_precise() -> i64 {
        crate::heap::total_allocated_bytes()
    }

    #[op(rename(cil = "QCall!GCInterface_GetTotalMemory"))]
    pub fn total_memory() -> i64 {
        crate::heap::live_bytes()
    }

    #[op(rename(cil = "QCall!GCInterface_AddMemoryPressure"))]
    pub fn add_memory_pressure(_bytes: u64) {}

    #[op(rename(cil = "QCall!GCInterface_RemoveMemoryPressure"))]
    pub fn remove_memory_pressure(_bytes: u64) {}

    #[op(rename(cil = "System.GC::SuppressFinalizeInternal"))]
    pub fn suppress_finalize(rt: &mut CilCtx, object: Value) {
        if let Value::Obj(g) = object {
            rt.finalizers.suppress(&g);
        }
    }

    #[op(rename(cil = "QCall!GCInterface_ReRegisterForFinalize"))]
    pub fn reregister_for_finalize(rt: &mut CilCtx, object: Addr) {
        let value = crate::corelib::natives::reflection::slot_value(object);
        if let Some(t) = rt.type_of_value(&value) {
            if let (Value::Obj(g), Some(m)) = (value, rt.ts.ty(t).obj.finalizer.get()) {
                rt.finalizers.register(&g, m);
            }
        }
    }

    #[op(rename(cil = "QCall!DebugDebugger_IsManagedDebuggerAttached"))]
    pub fn debugger_attached() -> i32 {
        0
    }

    #[op(rename(cil = "QCall!DebugDebugger_IsLoggingHelper"))]
    pub fn debugger_logging() -> i32 {
        0
    }

    #[op(rename(cil = "QCall!DebugDebugger_Launch"))]
    pub fn debugger_launch() -> i32 {
        0
    }

    #[op(rename(cil = "QCall!DebugDebugger_Break"))]
    pub fn debugger_break() {}

    #[op(rename(cil = "QCall!DebugDebugger_Log"))]
    pub fn debugger_log(_level: i32, _category: Addr, _message: Addr) {}

    #[op(rename(cil = "QCall!DebugDebugger_CustomNotification"))]
    pub fn debugger_notify(_data: Addr) {}

    #[op(rename(cil = "System.Threading.Thread::YieldInternal"))]
    pub fn yield_thread(rt: &mut CilCtx) -> R<bool> {
        run_one(rt)
    }

    #[op(rename(cil = "QCall!ThreadNative_YieldThread"))]
    pub fn yield_thread_qcall(rt: &mut CilCtx) -> R<bool> {
        run_one(rt)
    }

    #[op(rename(cil = "QCall!ThreadNative_SpinWait"))]
    pub fn spin_wait(rt: &mut CilCtx, _iterations: i32) -> R<()> {
        run_one(rt).map(|_| ())
    }

    #[op(rename(cil = "QCall!ThreadNative_Sleep"))]
    pub fn sleep(rt: &mut CilCtx, ms: i32) -> R<()> {
        rt.sleep_managed(ms as u32)
    }

    // Current Windows and Unix CoreLib builds implement SleepInternal
    // in IL. Older builds reach the same scheduler through the QCall.
    #[op(rename(cil = "override System.Threading.Thread::SleepInternal(i4)"))]
    pub fn sleep_internal(rt: &mut CilCtx, ms: i32) -> R<()> {
        sleep(rt, ms)
    }

    #[op(rename(cil = "override System.Threading.Thread::CatchAtSafePoint()"))]
    pub fn catch_at_safe_point() -> bool {
        false
    }

    #[op(rename(cil = "override System.Threading.Thread::PollGCInternal()"))]
    pub fn poll_gc() {}

    #[op(rename(cil = "override System.Threading.Thread::FastPollGC()"))]
    pub fn fast_poll_gc() {}

    #[op(rename(cil = "QCall!ThreadNative_SetWaitSleepJoinState"))]
    pub fn set_wait_sleep_join() {}

    #[op(rename(cil = "QCall!ThreadNative_ClearWaitSleepJoinState"))]
    pub fn clear_wait_sleep_join() {}

    #[op(rename(cil = "QCall!ThreadNative_InformThreadNameChange"))]
    pub fn thread_name_change(_thread: Addr, _name: Addr, _len: i32) {}

    #[op(rename(cil = "QCall!ThreadNative_SetPriority"))]
    pub fn set_priority(_thread: Addr, _priority: i32) {}

    #[op(rename(cil = "QCall!ThreadNative_GetCurrentOSThreadId"))]
    pub fn current_thread_id() -> u64 {
        1
    }

    #[op(rename(cil = "System.Threading.Thread::get_OptimalMaxSpinWaitsPerSpinIteration"))]
    pub fn max_spin_waits() -> i32 {
        1
    }

    #[op(rename(cil = "override System.Threading.Interlocked::MemoryBarrier()"))]
    pub fn memory_barrier() {}

    #[op(rename(cil = "override System.Threading.Interlocked::ReadMemoryBarrier()"))]
    pub fn read_memory_barrier() {}

    #[op(rename(cil = "QCall!Interlocked_MemoryBarrierProcessWide"))]
    pub fn process_wide_barrier() {}

    #[op(rename(cil = "System.Runtime.CompilerServices.RuntimeHelpers::TryEnsureSufficientExecutionStack"))]
    pub fn sufficient_stack(rt: &mut CilCtx) -> bool {
        rt.thread().depth() < crate::runtime::MAX_DEPTH.saturating_sub(64) as usize
    }

    #[op(rename(cil = "System.Runtime.InteropServices.Marshal::GetLastPInvokeError"))]
    pub fn last_pinvoke_error() -> i32 {
        LAST_PINVOKE_ERROR.with(Cell::get)
    }

    #[op(rename(cil = "System.Runtime.InteropServices.Marshal::SetLastPInvokeError"))]
    pub fn set_last_pinvoke_error(e: i32) {
        store_last_pinvoke_error(e);
    }

    #[op(rename(cil = "QCall!memmove"))]
    pub fn memmove(dst: Addr, src: Addr, len: usize) -> Addr {
        // SAFETY: the managed caller passes ranges of `len` valid bytes.
        unsafe { mem::copy(dst.0, src.0, len) };
        dst
    }

    #[op(rename(cil = "QCall!memset"))]
    pub fn memset(dst: Addr, value: i32, len: usize) -> Addr {
        // SAFETY: the managed caller passes `len` writable bytes.
        unsafe { mem::fill(dst.0, value as u8, len) };
        dst
    }

    /// `Buffer.Memmove<T>` over a `T` that holds references (the translator passes `T`'s type
    /// id): the moved references are counted and the overwritten ones released.
    #[op(rename(cil = "System.Buffer::MemmoveRefs"))]
    pub fn memmove_refs(rt: &mut CilCtx, dst: Addr, src: Addr, count: usize, ty: i32) {
        move_elements(rt, dst.0, src.0, count, crate::types::TypeId(ty as u32));
    }

    /// `Array.Copy` between arrays whose elements hold references: `bytes` of elements of
    /// `array`'s element type move from `src` to `dst`.
    #[op(rename(cil = "System.Array::BulkMoveRefs"))]
    pub fn array_move_refs(rt: &mut CilCtx, dst: Addr, src: Addr, bytes: usize, array: Value) {
        let Some(elem) = rt.type_of_value(&array).and_then(|t| rt.ts.ty(t).element) else { return };
        let size = element_size(rt, elem);
        move_elements(rt, dst.0, src.0, bytes / size, elem);
    }

    #[op(rename(cil = "System.Array::GetCorElementTypeOfElementType()"))]
    pub fn array_element_type(rt: &mut CilCtx, array: Value) -> R<i32> {
        let Some(elem) = rt.type_of_value(&array).and_then(|t| rt.ts.ty(t).element) else {
            return rt.null_ref();
        };
        Ok(crate::corelib::natives::reflection::cor_element(rt, elem, false))
    }

    fn element_size(rt: &CilCtx, t: crate::types::TypeId) -> usize {
        match rt.ts.ty(t).kind {
            crate::types::TypeKind::Struct => rt.ts.ty(t).obj.size.get() as usize,
            _ => 8,
        }
    }

    fn move_elements(rt: &CilCtx, dst: usize, src: usize, count: usize, t: crate::types::TypeId) {
        let td = rt.ts.ty(t);
        let (size, refs): (usize, Vec<u32>) = match td.kind {
            crate::types::TypeKind::Struct => (td.obj.size.get() as usize, td.mt.ref_offsets().to_vec()),
            _ => (8, vec![0]),
        };
        if dst == src || count == 0 {
            return;
        }
        let backward = dst > src && dst < src + count * size;
        for k in 0..count {
            let i = if backward { count - 1 - k } else { k };
            // SAFETY: the managed caller passes `count` elements of `T` at both addresses.
            unsafe { crate::valuetypes::copy_value(dst + i * size, src + i * size, size, &refs) };
        }
    }

    #[op(rename(cil = "System.Buffer::BulkMoveWithWriteBarrierInternal"))]
    pub fn bulk_move(dst: Addr, src: Addr, len: usize) {
        // The range has no element type here, so integer words cannot be told from references. The
        // typed callers (`Buffer.Memmove<T>` as a translator intrinsic, `Array.Copy` as a native)
        // count references from the element's GC map before they get here; this is the bare move.
        // SAFETY: the managed caller passes ranges of `len` valid bytes.
        unsafe { mem::copy(dst.0, src.0, len) };
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<runtime::Module>(table);
}
