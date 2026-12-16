//! Threads, waits and the thread pool on the single-thread run queue. A managed thread is a queued
//! coroutine ([`Runtime::spawn`]); a blocking wait runs queued work until its condition holds, and
//! a wait that nothing queued can ever satisfy is a deadlock.
//!
//! The Windows wait primitives (`kernel32` events, semaphores and mutexes) are what
//! `WaitHandle`, `Lock` and `Monitor.Wait` reach in the Windows flavour of CoreLib; the Unix
//! flavour builds its wait subsystem in managed code on `libSystem.Native`'s `LowLevelMonitor`
//! (a mutex with one condition variable), which is a [`Sync::Monitor`] here.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::bind::{throw, Addr, CilCtx};
use crate::corelib::bootstrap::corelib_method;
use crate::runtime::Runtime;
use crate::types::{FieldId, TypeId};
use crate::value::Value;

type R<T> = Result<T, Value>;

const WAIT_OBJECT_0: u32 = 0;
const WAIT_TIMEOUT: u32 = 0x102;
const WAIT_FAILED: u32 = 0xFFFF_FFFF;
const INFINITE: u32 = u32::MAX;
const EVENT_INITIAL_SET: u32 = 0x2;
const EVENT_MANUAL_RESET: u32 = 0x1;

enum Sync {
    Event { manual: bool, set: bool },
    Semaphore { count: i32, max: i32 },
    Mutex { holds: u32 },
    /// The lock is a no-op on the single thread; `signalled` is a pending condition signal.
    Monitor { signalled: bool },
}

thread_local! {
    static HANDLES: RefCell<HashMap<isize, Sync>> = RefCell::new(HashMap::new());
    static NEXT_HANDLE: Cell<isize> = const { Cell::new(0x4000) };
}

fn create(s: Sync) -> isize {
    let h = NEXT_HANDLE.with(|n| n.replace(n.get() + 4));
    HANDLES.with(|t| t.borrow_mut().insert(h, s));
    h
}

fn signalled(h: isize) -> Option<bool> {
    HANDLES.with(|t| {
        t.borrow().get(&h).map(|s| match s {
            Sync::Event { set, .. } => *set,
            Sync::Semaphore { count, .. } => *count > 0,
            Sync::Mutex { .. } => true,
            Sync::Monitor { signalled } => *signalled,
        })
    })
}

fn acquire(h: isize) {
    HANDLES.with(|t| match t.borrow_mut().get_mut(&h) {
        Some(Sync::Event { manual: false, set }) => *set = false,
        Some(Sync::Semaphore { count, .. }) => *count -= 1,
        Some(Sync::Mutex { holds }) => *holds += 1,
        Some(Sync::Monitor { signalled }) => *signalled = false,
        _ => {}
    });
}

fn with_handle<T>(h: isize, f: impl FnOnce(&mut Sync) -> T) -> Option<T> {
    HANDLES.with(|t| t.borrow_mut().get_mut(&h).map(f))
}

/// Wait for `handles` (all of them or any one); queued work runs while nothing is signalled.
fn wait(rt: &mut CilCtx, handles: &[isize], all: bool, ms: u32) -> R<u32> {
    if handles.iter().any(|&h| signalled(h).is_none()) {
        return Ok(WAIT_FAILED);
    }
    let end = (ms != INFINITE).then(|| Instant::now() + Duration::from_millis(u64::from(ms)));
    loop {
        let ready: Vec<usize> = handles.iter().enumerate().filter(|(_, &h)| signalled(h) == Some(true)).map(|(i, _)| i).collect();
        if all && ready.len() == handles.len() {
            handles.iter().for_each(|&h| acquire(h));
            return Ok(WAIT_OBJECT_0);
        }
        if !all {
            if let Some(&i) = ready.first() {
                acquire(handles[i]);
                return Ok(WAIT_OBJECT_0 + i as u32);
            }
        }
        if end.is_some_and(|e| Instant::now() >= e) {
            return Ok(WAIT_TIMEOUT);
        }
        match rt.run_queue_item() {
            Some(r) => r?,
            None => match end {
                Some(e) => {
                    rt.sleep_until(e)?;
                    return Ok(WAIT_TIMEOUT);
                }
                None => return Err(throw(rt, "System.Threading.SynchronizationLockException", "a wait can never be satisfied: every other thread is blocked or finished")),
            },
        }
    }
}

/// The reference slot an `ObjectHandleOnStack` (a pointer to a managed local) argument names.
fn handle_slot(h: Addr) -> usize {
    // SAFETY: the struct is `ObjectHandleOnStack { void* _ptr }` and `_ptr` addresses a live local.
    unsafe { crate::corelib::mem::read::<usize>(h.0) }
}

fn store_ref(slot: usize, v: &Value) {
    let w = crate::heap::ref_word(v);
    // SAFETY: `slot` is a reference slot that owns one count of what it holds; `w` is null or live.
    unsafe {
        if w != 0 {
            crate::heap::retain_word(w);
        }
        let old = crate::corelib::mem::read::<usize>(slot);
        crate::corelib::mem::write::<usize>(slot, w);
        if old != 0 {
            crate::heap::release_word(old);
        }
    }
}

fn load_ref(slot: usize) -> Value {
    // SAFETY: as in `store_ref`.
    unsafe { crate::heap::value_of_word(crate::corelib::mem::read::<usize>(slot)) }
}

/// The managed threads of one runtime.
#[derive(Default)]
pub struct Threads {
    main: Option<Value>,
    current: Option<Value>,
    /// `Thread` objects by native-thread handle.
    native: HashMap<i64, Value>,
    /// Interrupts awaiting the target's next interruptible wait.
    interrupts: HashSet<i64>,
    /// How many types were scanned for `[ThreadStatic]` fields, and the fields found so far.
    statics: (usize, Vec<FieldId>),
    /// Whether a dispatch of the thread pool's work queue is queued.
    worker_requested: bool,
}

/// Store `value` in the field `name` of the `Thread` object `obj` (an `int` or a `nint` field).
fn set_thread_field(rt: &mut CilCtx, obj: &Value, name: &str, value: i64) {
    let Some(t) = Runtime::obj_type(obj) else { return };
    let found = rt.ts.ty(t).fields.iter().copied().find(|&f| &*rt.ts.field(f).name == name).map(|f| (rt.ts.field(f).offset as usize, rt.ts.field(f).store));
    if let (Some((off, store)), Some(o)) = (found, crate::objects::obj_of(obj)) {
        let at = o.body() as usize + off;
        // SAFETY: `at` is the field of a live `Thread` object, `store.size()` bytes wide.
        unsafe {
            match store.size() {
                4 => crate::corelib::mem::write::<i32>(at, value as i32),
                _ => crate::corelib::mem::write::<i64>(at, value),
            }
        }
    }
}

thread_local! {
    static NEXT_NATIVE_THREAD: Cell<i64> = const { Cell::new(0x100) };
}

/// Give a `Thread` object the native-thread handle the managed code checks for.
fn attach_native_thread(rt: &mut CilCtx, obj: &Value) {
    let id = NEXT_NATIVE_THREAD.with(|n| n.replace(n.get() + 8));
    rt.threads.native.insert(id, obj.clone());
    set_thread_field(rt, obj, "_DONT_USE_InternalThread", id);
}

/// The `System.Threading.Thread` object of the one running thread, created on first use.
fn main_thread(rt: &mut CilCtx) -> R<Value> {
    if let Some(t) = rt.threads.main.clone() {
        return Ok(t);
    }
    let r = rt.ts.known_type("System.Threading.Thread");
    let t = rt.lift(r)?;
    let obj = rt.new_object(t)?;
    set_thread_field(rt, &obj, "_managedThreadId", 1);
    attach_native_thread(rt, &obj);
    rt.threads.main = Some(obj.clone());
    Ok(obj)
}

/// The reference stored in the field `name` of the object `obj`.
fn ref_field(rt: &mut CilCtx, obj: &Value, name: &str) -> Value {
    let Some(t) = Runtime::obj_type(obj) else { return Value::Null };
    let off = rt.ts.ty(t).fields.iter().copied().find(|&f| &*rt.ts.field(f).name == name).map(|f| rt.ts.field(f).offset as usize);
    match (off, crate::objects::obj_of(obj)) {
        (Some(off), Some(o)) => load_ref(o.body() as usize + off),
        _ => Value::Null,
    }
}

/// Every `[ThreadStatic]` field of the types loaded so far, oldest first.
fn thread_static_fields(rt: &mut CilCtx) -> Vec<FieldId> {
    let (scanned, mut found) = std::mem::take(&mut rt.threads.statics);
    let total = rt.ts.type_count();
    for i in scanned..total {
        for f in rt.ts.ty(TypeId(i as u32)).fields.clone() {
            let fd = rt.ts.field(f);
            if fd.is_static() && !fd.is_literal() && rt.ts.field_has_attribute(f, "System.ThreadStaticAttribute") {
                found.push(f);
            }
        }
    }
    rt.threads.statics = (total, found.clone());
    found
}

/// Replace the value of static field `f`, returning the old one.
fn swap_static(rt: &mut CilCtx, f: FieldId, v: Value) -> Value {
    let (owner, slot) = {
        let fd = rt.ts.field(f);
        (fd.owner, fd.slot as usize)
    };
    std::mem::replace(&mut rt.ts.statics_of(owner).borrow_mut()[slot], v)
}

fn default_static(rt: &mut CilCtx, f: FieldId) -> Value {
    let (asm, ty) = {
        let fd = rt.ts.field(f);
        (fd.asm, fd.ty.clone())
    };
    rt.ts.default_value(asm, &ty)
}

/// What the runtime does on a new thread: run the `StartHelper` the managed `Thread` was given.
/// The thread sees default values in every `[ThreadStatic]` field, and the thread that waits for
/// it gets its own values back afterwards.
fn run_thread_body(rt: &mut CilCtx, thread: &Value) -> R<()> {
    let fields = thread_static_fields(rt);
    let saved: Vec<Value> = fields
        .iter()
        .map(|&f| {
            let fresh = default_static(rt, f);
            swap_static(rt, f, fresh)
        })
        .collect();
    let r = run_thread_start(rt, thread);
    for (i, f) in thread_static_fields(rt).into_iter().enumerate() {
        let v = match saved.get(i) {
            Some(v) => v.clone(),
            None => default_static(rt, f),
        };
        swap_static(rt, f, v);
    }
    r
}

fn run_thread_start(rt: &mut CilCtx, thread: &Value) -> R<()> {
    let helper = ref_field(rt, thread, "_startHelper");
    let Some(ht) = Runtime::obj_type(&helper) else { return Ok(()) };
    let run = rt.ts.ty(ht).methods.iter().copied().find(|&m| rt.ts.method(m).name == "Run" && rt.ts.method(m).sig().params.is_empty());
    let Some(run) = run else { return rt.bad_program("Thread.StartHelper.Run is missing") };
    let f = rt.method_value(run);
    let previous = rt.threads.current.replace(thread.clone());
    let th = rt.th;
    // SAFETY: the main thread outlives every queued item.
    let r = lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f, &[helper]).map(|_| ());
    rt.threads.current = previous;
    r
}

/// Queue one dispatch of the managed thread-pool work queue unless one is already queued.
fn request_dispatch(rt: &mut CilCtx) -> R<()> {
    if std::mem::replace(&mut rt.threads.worker_requested, true) {
        return Ok(());
    }
    let dispatch = corelib_method(rt, "System.Threading", "ThreadPoolWorkQueue", "Dispatch", 0).map_err(|e| throw(rt, "System.InvalidProgramException", &e))?;
    let f = rt.method_value(dispatch);
    rt.enqueue(Box::new(move |rt| {
        rt.threads.worker_requested = false;
        let th = rt.th;
        let mark = rt.frame_stack_mark();
        // SAFETY: the main thread outlives every queued item.
        let r = lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f, &[]).map(|_| ());
        if r.is_err() {
            rt.frame_stack_restore(mark);
        }
        r
    }));
    Ok(())
}

#[lumen_bind::module(name = "threading")]
pub mod threading {
    use super::*;

    #[op(rename(cil = "kernel32!CreateEventExW"))]
    pub fn create_event(_attrs: Addr, _name: Addr, flags: u32, _access: u32) -> isize {
        create(Sync::Event { manual: flags & EVENT_MANUAL_RESET != 0, set: flags & EVENT_INITIAL_SET != 0 })
    }

    #[op(rename(cil = "kernel32!SetEvent"))]
    pub fn set_event(h: isize) -> i32 {
        with_handle(h, |s| {
            if let Sync::Event { set, .. } = s {
                *set = true;
            }
        })
        .is_some() as i32
    }

    #[op(rename(cil = "kernel32!ResetEvent"))]
    pub fn reset_event(h: isize) -> i32 {
        with_handle(h, |s| {
            if let Sync::Event { set, .. } = s {
                *set = false;
            }
        })
        .is_some() as i32
    }

    #[op(rename(cil = "kernel32!CreateIoCompletionPort"))]
    pub fn create_io_completion_port(_file: isize, _existing: isize, _key: usize, _threads: i32) -> isize {
        create(Sync::Event { manual: true, set: false })
    }

    #[op(rename(cil = "kernel32!CreateSemaphoreExW"))]
    pub fn create_semaphore(_attrs: Addr, initial: i32, max: i32, _name: Addr, _flags: u32, _access: u32) -> isize {
        create(Sync::Semaphore { count: initial, max })
    }

    #[op(rename(cil = "kernel32!ReleaseSemaphore"))]
    pub fn release_semaphore(h: isize, release: i32, previous: Addr) -> i32 {
        let prev = with_handle(h, |s| match s {
            Sync::Semaphore { count, max } if count.saturating_add(release) <= *max => {
                let p = *count;
                *count += release;
                Some(p)
            }
            _ => None,
        })
        .flatten();
        match prev {
            Some(p) => {
                if previous.0 != 0 {
                    // SAFETY: the caller passes room for an `int`.
                    unsafe { crate::corelib::mem::write::<i32>(previous.0, p) };
                }
                1
            }
            None => 0,
        }
    }

    #[op(rename(cil = "kernel32!CreateMutexExW"))]
    pub fn create_mutex(_attrs: Addr, _name: Addr, flags: u32, _access: u32) -> isize {
        create(Sync::Mutex { holds: u32::from(flags & 1 != 0) })
    }

    #[op(rename(cil = "kernel32!ReleaseMutex"))]
    pub fn release_mutex(h: isize) -> i32 {
        with_handle(h, |s| match s {
            Sync::Mutex { holds } if *holds > 0 => {
                *holds -= 1;
                1
            }
            _ => 0,
        })
        .unwrap_or(0)
    }

    #[op(rename(cil = "kernel32!WaitForSingleObject"))]
    pub fn wait_one(rt: &mut CilCtx, h: isize, ms: u32) -> R<u32> {
        wait(rt, &[h], false, ms)
    }

    #[op(rename(cil = "kernel32!WaitForSingleObjectEx"))]
    pub fn wait_one_ex(rt: &mut CilCtx, h: isize, ms: u32, _alertable: i32) -> R<u32> {
        wait(rt, &[h], false, ms)
    }

    #[op(rename(cil = "kernel32!WaitForMultipleObjectsEx"))]
    pub fn wait_many(rt: &mut CilCtx, count: u32, handles: Addr, all: i32, ms: u32, _alertable: i32) -> R<u32> {
        let hs: Vec<isize> = (0..count as usize)
            // SAFETY: the caller passes `count` handles.
            .map(|i| unsafe { crate::corelib::mem::read::<isize>(handles.0 + i * std::mem::size_of::<isize>()) })
            .collect();
        wait(rt, &hs, all != 0, ms)
    }

    #[op(rename(cil = "kernel32!SignalObjectAndWait"))]
    pub fn signal_and_wait(rt: &mut CilCtx, signal: isize, target: isize, ms: u32, _alertable: i32) -> R<u32> {
        with_handle(signal, |s| match s {
            Sync::Event { set, .. } => *set = true,
            Sync::Semaphore { count, .. } => *count += 1,
            Sync::Mutex { holds } => *holds = holds.saturating_sub(1),
            Sync::Monitor { signalled } => *signalled = true,
        });
        wait(rt, &[target], false, ms)
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Create"))]
    pub fn monitor_create() -> isize {
        create(Sync::Monitor { signalled: false })
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Destroy"))]
    pub fn monitor_destroy(h: isize) {
        HANDLES.with(|t| t.borrow_mut().remove(&h));
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Acquire"))]
    pub fn monitor_acquire(_h: isize) {}

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Release"))]
    pub fn monitor_release(_h: isize) {}

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Signal_Release"))]
    pub fn monitor_signal_release(h: isize) {
        with_handle(h, |s| {
            if let Sync::Monitor { signalled } = s {
                *signalled = true;
            }
        });
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Wait"))]
    pub fn monitor_wait(rt: &mut CilCtx, h: isize) -> R<()> {
        wait(rt, &[h], false, INFINITE).map(|_| ())
    }

    /// Whether the monitor was signalled before `ms` milliseconds passed.
    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_TimedWait"))]
    pub fn monitor_timed_wait(rt: &mut CilCtx, h: isize, ms: i32) -> R<i32> {
        let ms = if ms < 0 { INFINITE } else { ms as u32 };
        Ok((wait(rt, &[h], false, ms)? == WAIT_OBJECT_0) as i32)
    }

    #[op(rename(cil = "QCall!ThreadNative_Start"))]
    pub fn start_thread(rt: &mut CilCtx, handle: Addr, _stack: i32, _priority: i32, _pool: i32, _name: Addr, thread: Addr) -> R<i32> {
        let _ = thread;
        // SAFETY: `ThreadHandle` is a struct holding the native-thread handle `attach_native_thread` stored.
        let id = unsafe { crate::corelib::mem::read::<i64>(handle.0) };
        let Some(thread) = rt.threads.native.get(&id).cloned() else { return Ok(0) };
        rt.enqueue(Box::new(move |rt| run_thread_body(rt, &thread)));
        Ok(1)
    }
    #[op(rename(cil = "QCall!ThreadNative_GetCurrentThread"))]
    pub fn current_thread(rt: &mut CilCtx, out: Addr) -> R<()> {
        let t = match rt.threads.current.clone() {
            Some(t) => t,
            None => main_thread(rt)?,
        };
        store_ref(handle_slot(out), &t);
        Ok(())
    }

    #[op(rename(cil = "QCall!ThreadNative_Initialize"))]
    pub fn initialize_thread(rt: &mut CilCtx, thread: Addr) {
        let obj = load_ref(handle_slot(thread));
        attach_native_thread(rt, &obj);
    }

    #[op(rename(cil = "QCall!ThreadNative_GetThreadState"))]
    pub fn thread_state(_handle: Value) -> i32 {
        0
    }

    #[op(rename(cil = "QCall!ThreadNative_GetApartmentState"))]
    pub fn apartment_state(_thread: Addr) -> i32 {
        // A cooperative managed thread has no native COM apartment.
        2 // ApartmentState.Unknown
    }

    #[op(rename(cil = "QCall!ThreadNative_Interrupt"))]
    pub fn interrupt(rt: &mut CilCtx, handle: Addr) {
        // SAFETY: the managed ThreadHandle contains the ID installed by attach_native_thread.
        let id = unsafe { crate::corelib::mem::read::<i64>(handle.0) };
        if rt.threads.native.contains_key(&id) {
            rt.threads.interrupts.insert(id);
        }
    }

    #[op(rename(cil = "QCall!ThreadNative_CheckForPendingInterrupt"))]
    pub fn check_interrupt(rt: &mut CilCtx, handle: Addr) -> R<()> {
        // SAFETY: same ThreadHandle contract as ThreadNative_Interrupt.
        let id = unsafe { crate::corelib::mem::read::<i64>(handle.0) };
        if rt.threads.interrupts.remove(&id) {
            return Err(throw(rt, "System.Threading.ThreadInterruptedException", "Thread was interrupted from a waiting state."));
        }
        Ok(())
    }

    #[op(rename(cil = "QCall!ThreadNative_GetIsBackground"))]
    pub fn is_background(_handle: Value) -> i32 {
        0
    }

    #[op(rename(cil = "QCall!ThreadNative_SetIsBackground"))]
    pub fn set_background(_handle: Value, _on: i32) {}

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::_InternalAlloc"))]
    pub fn gc_handle_alloc(obj: Value, _kind: i32) -> isize {
        let slot = crate::corelib::mem::malloc(8, 8, true);
        store_ref(slot, &obj);
        slot as isize
    }

    #[op(rename(cil = "QCall!GCHandle_InternalAllocWithGCTransition"))]
    pub fn gc_handle_alloc_qcall(obj: Addr, _kind: i32) -> isize {
        let v = load_ref(handle_slot(obj));
        gc_handle_alloc(v, 0)
    }

    #[op(rename(cil = "QCall!QCall_GetGCHandleForTypeHandle"))]
    pub fn gc_handle_for_type_handle(handle: Addr, _kind: i32) -> isize {
        let _ = handle;
        gc_handle_alloc(Value::Null, 0)
    }
    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::_InternalFree"))]
    pub fn gc_handle_free(handle: isize) -> bool {
        let slot = handle as usize;
        store_ref(slot, &Value::Null);
        crate::corelib::mem::free(slot);
        true
    }

    #[op(rename(cil = "QCall!GCHandle_InternalFreeWithGCTransition"))]
    pub fn gc_handle_free_qcall(handle: isize) {
        gc_handle_free(handle);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalSet"))]
    pub fn gc_handle_set(handle: isize, obj: Value) {
        store_ref(handle as usize, &obj);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalCompareExchange"))]
    pub fn gc_handle_compare_exchange(handle: isize, obj: Value, comparand: Value) -> Value {
        let current = load_ref(handle as usize);
        if crate::heap::ref_word(&current) == crate::heap::ref_word(&comparand) {
            store_ref(handle as usize, &obj);
        }
        current
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalAlloc"))]
    pub fn dependent_alloc(target: Value, dependent: Value) -> isize {
        let h = crate::corelib::mem::malloc(16, 8, true);
        store_ref(h, &target);
        store_ref(h + 8, &dependent);
        h as isize
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetTarget"))]
    pub fn dependent_target(handle: isize) -> Value {
        load_ref(handle as usize)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetDependent"))]
    pub fn dependent_dependent(handle: isize) -> Value {
        load_ref(handle as usize + 8)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetTargetAndDependent"))]
    pub fn dependent_target_and_dependent(handle: isize, dependent: Addr) -> Value {
        store_ref(dependent.0, &load_ref(handle as usize + 8));
        load_ref(handle as usize)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetTarget"))]
    pub fn dependent_set_target(handle: isize, target: Value) {
        store_ref(handle as usize, &target);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetDependent"))]
    pub fn dependent_set_dependent(handle: isize, dependent: Value) {
        store_ref(handle as usize + 8, &dependent);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalFree"))]
    pub fn dependent_free(handle: isize) {
        store_ref(handle as usize, &Value::Null);
        store_ref(handle as usize + 8, &Value::Null);
        crate::corelib::mem::free(handle as usize);
    }

    #[op(rename(cil = "QCall!DependentHandle_InternalAllocWithGCTransition"))]
    pub fn dependent_alloc_qcall(target: Addr, dependent: Addr) -> isize {
        dependent_alloc(load_ref(handle_slot(target)), load_ref(handle_slot(dependent)))
    }

    #[op(rename(cil = "QCall!DependentHandle_InternalFreeWithGCTransition"))]
    pub fn dependent_free_qcall(handle: isize) {
        dependent_free(handle);
    }

    #[op(rename(cil = "QCall!GCInterface_AllocateNewArray"))]
    pub fn allocate_new_array(rt: &mut CilCtx, array_type: isize, length: i32, _flags: i32, out: Addr) -> R<()> {
        // SAFETY: `array_type` is the `MethodTable*` of an array type.
        let id = unsafe { (*(array_type as *const crate::types::MethodTable)).type_id };
        let arr = rt.new_array(crate::types::TypeId(id), i64::from(length))?;
        store_ref(handle_slot(out), &arr);
        Ok(())
    }
    #[op(rename(cil = "override System.Threading.Thread::Join(i4)"))]
    pub fn join(rt: &mut CilCtx, _this: Value, _timeout_ms: i32) -> R<bool> {
        while let Some(r) = rt.run_queue_item() {
            r?;
        }
        Ok(true)
    }
    #[op(rename(cil = "override System.Threading.ThreadPool::EnsureWorkerRequested()"))]
    pub fn ensure_worker_requested(rt: &mut CilCtx) -> R<()> {
        request_dispatch(rt)
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<threading::Module>(table);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_semaphores_and_mutexes_signal_and_acquire() {
        let ev = create(Sync::Event { manual: false, set: false });
        assert_eq!(signalled(ev), Some(false));
        threading::set_event(ev);
        assert_eq!(signalled(ev), Some(true));
        acquire(ev);
        assert_eq!(signalled(ev), Some(false));

        let manual = create(Sync::Event { manual: true, set: true });
        acquire(manual);
        assert_eq!(signalled(manual), Some(true));

        let sem = create(Sync::Semaphore { count: 1, max: 2 });
        let mut prev = 0i32;
        assert_eq!(threading::release_semaphore(sem, 1, Addr(&mut prev as *mut i32 as usize)), 1);
        assert_eq!(prev, 1);
        assert_eq!(threading::release_semaphore(sem, 1, Addr(0)), 0);
        assert_eq!(signalled(isize::MAX), None);
    }
}

