//! Threads, waits and the thread pool on the single-thread run queue. A managed thread is a queued
//! VM coroutine (see [`worker`]). A blocking wait runs queued work until its condition holds, and
//! a wait that no queued work or outstanding timer can satisfy is a deadlock.
//!
//! The Windows wait primitives (`kernel32` events, semaphores and mutexes) are what
//! `WaitHandle`, `Lock` and `Monitor.Wait` reach in the Windows flavour of CoreLib; the Unix
//! flavour builds its wait subsystem in managed code on `libSystem.Native`'s `LowLevelMonitor`
//! (a mutex with one condition variable), which is a [`Sync::Monitor`] here.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::{Rc, Weak};
use crate::async_rt::HandleWait;
use std::time::{Duration, Instant};

use crate::bind::{throw, Addr, CilCtx};
use crate::corelib::bootstrap::corelib_method;
use crate::runtime::Runtime;
use crate::types::{FieldId, TypeId};
use crate::value::Value;

mod monitors;
mod worker;

use worker::{Active, NativeThread};

type R<T> = Result<T, Value>;

const WAIT_OBJECT_0: u32 = 0;
const WAIT_ABANDONED: u32 = 0x80;
const WAIT_TIMEOUT: u32 = 0x102;
const WAIT_FAILED: u32 = 0xFFFF_FFFF;
const ERROR_INVALID_HANDLE: i32 = 6;
const ERROR_INVALID_PARAMETER: i32 = 87;
const ERROR_NOT_OWNER: i32 = 288;
const INFINITE: u32 = u32::MAX;
const EVENT_INITIAL_SET: u32 = 0x2;
const EVENT_MANUAL_RESET: u32 = 0x1;

enum Sync {
    Event { manual: bool, set: bool },
    Semaphore { count: i32, max: i32 },
    Mutex { owner: usize, holds: u32, abandoned: bool },
    /// The lock is a no-op on the single thread; `signalled` is a pending condition signal.
    Monitor { signalled: bool },
}

thread_local! {
    static HANDLES: RefCell<HashMap<isize, Sync>> = RefCell::new(HashMap::new());
    // Keep synchronization handles distinct from the aligned native thread
    // tokens and the PAL standard stream handles (3, 7 and 11).
    static NEXT_HANDLE: Cell<isize> = const { Cell::new(0x4004) };
}

fn create(s: Sync) -> isize {
    let h = NEXT_HANDLE.with(|n| n.replace(n.get() + 8));
    HANDLES.with(|t| t.borrow_mut().insert(h, s));
    h
}

pub(super) fn close_wait_handle(h: isize) {
    HANDLES.with(|t| {
        let mut handles = t.borrow_mut();
        if matches!(handles.get(&h), Some(Sync::Event { .. } | Sync::Semaphore { .. } | Sync::Mutex { .. })) {
            handles.remove(&h);
        }
    });
}

// A queued thread runs on the same host thread as the parent. Its managed
// Thread object stays rooted until it exits. Zero denotes the main thread.
fn current(rt: &CilCtx) -> usize {
    rt.threads.current.as_ref().map_or(0, Value::identity)
}

fn signalled(h: isize, me: usize) -> Option<bool> {
    HANDLES.with(|t| {
        t.borrow().get(&h).map(|s| match s {
            Sync::Event { set, .. } => *set,
            Sync::Semaphore { count, .. } => *count > 0,
            Sync::Mutex { owner, holds, .. } => *holds == 0 || *owner == me,
            Sync::Monitor { signalled } => *signalled,
        })
    })
}

/// Consume a previously observed signal. An abandoned mutex transfers
/// ownership even though CoreLib will report AbandonedMutexException.
fn acquire(h: isize, me: usize) -> bool {
    HANDLES.with(|t| {
        match t.borrow_mut().get_mut(&h) {
            Some(Sync::Event { manual: false, set }) => *set = false,
            Some(Sync::Semaphore { count, .. }) => *count -= 1,
            Some(Sync::Mutex { owner, holds, abandoned }) => {
                *owner = me;
                *holds += 1;
                return std::mem::take(abandoned);
            }
            Some(Sync::Monitor { signalled }) => *signalled = false,
            _ => {}
        }
        false
    })
}

fn abandon_mutexes(thread: usize) {
    HANDLES.with(|t| {
        for handle in t.borrow_mut().values_mut() {
            if let Sync::Mutex { owner, holds, abandoned } = handle {
                if *holds != 0 && *owner == thread {
                    *holds = 0;
                    *abandoned = true;
                }
            }
        }
    });
}

fn wait_error(code: i32) -> u32 {
    super::sys::set_last_error(code);
    super::runtime::store_last_pinvoke_error(code);
    WAIT_FAILED
}

fn with_handle<T>(h: isize, f: impl FnOnce(&mut Sync) -> T) -> Option<T> {
    HANDLES.with(|t| t.borrow_mut().get_mut(&h).map(f))
}

/// Observe a complete wait without consuming any signal. This is safe
/// even when polling the queue on behalf of another managed thread.
fn signalled_index(handles: &[isize], me: usize, all: bool) -> Result<Option<usize>, i32> {
    let mut first = None;
    let mut ready = true;
    for (i, &h) in handles.iter().enumerate() {
        match signalled(h, me) {
            None => return Err(ERROR_INVALID_HANDLE),
            Some(false) => ready = false,
            Some(true) if first.is_none() => first = Some(i),
            Some(true) => {}
        }
    }
    Ok(if all && !ready { None } else { first })
}

/// Consumption and last-error writes happen only after the owner has
/// resumed. A wait-all never consumes a subset of the requested signals.
fn acquire_ready(handles: &[isize], me: usize, all: bool) -> Option<u32> {
    let index = match signalled_index(handles, me, all) {
        Ok(i) => i?,
        Err(code) => return Some(wait_error(code)),
    };
    let mut abandoned = false;
    if all {
        for &h in handles {
            abandoned |= acquire(h, me);
        }
    } else {
        abandoned = acquire(handles[index], me);
    }
    let base = if abandoned { WAIT_ABANDONED } else { WAIT_OBJECT_0 };
    Some(base + index as u32)
}

fn wait(rt: &mut CilCtx, handles: &[isize], all: bool, ms: u32) -> R<u32> {
    wait_handles(rt, handles, all, ms, false)
}

fn wait_handles(rt: &mut CilCtx, handles: &[isize], all: bool, ms: u32, boolean: bool) -> R<u32> {
    let owner = current(rt);
    if handles.is_empty() || (all && handles.iter().enumerate().any(|(i, h)| handles[..i].contains(h))) {
        return Ok(wait_error(ERROR_INVALID_PARAMETER));
    }
    if let Some(result) = acquire_ready(handles, owner, all) {
        return Ok(result);
    }
    if ms == 0 { return Ok(WAIT_TIMEOUT); }
    let request = Rc::new(HandleWait {
        ids: handles.into(),
        owner,
        thread: rt.waiting_thread(),
        all,
        boolean,
        deadline: worker::deadline(ms),
        reserved: Cell::new(None),
    });
    rt.threads.handle_waits.retain(|w| w.strong_count() != 0);
    rt.threads.handle_waits.push(Rc::downgrade(&request));
    rt.wait_managed(crate::async_rt::Ready::Handles(request))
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
    native: HashMap<i64, NativeThread>,
    next_id: i32,
    active: Option<Active>,
    started: usize,
    next_turn: Option<Instant>,
    /// True while the current thread executes one or more .cctors.
    initializing: bool,
    /// Closed types currently owned by the main thread (0) or by a
    /// worker's rooted Thread identity, plus class-to-class wait edges.
    class_owners: HashMap<TypeId, usize>,
    class_waits: HashMap<usize, TypeId>,
    /// Interrupts awaiting the target's next interruptible wait.
    interrupts: HashSet<i64>,
    /// Includes synchronous parents below nested queue dispatches.
    handle_waits: Vec<Weak<HandleWait>>,
    /// How many types were scanned for `[ThreadStatic]` fields, and the fields found so far.
    statics: (usize, Vec<FieldId>),
    /// Whether a dispatch of the thread pool's work queue is queued.
    worker_requested: bool,
    /// One wakeup per managed TimerQueue. The queue stays rooted until
    /// the work item is submitted even if the caller drops its timer.
    timers: Vec<(Instant, Value)>,
    lock_methods: HashMap<(&'static str, usize), crate::types::MethodId>,
}

impl Threads {
    /// Transfer permits in registration order at the instant a signal
    /// occurs. A manual-reset event can release every waiting thread,
    /// while each auto-reset signal can satisfy only one request.
    fn signal_waiters(&mut self) {
        if self.handle_waits.is_empty() { return; }
        let now = Instant::now();
        self.handle_waits.retain(|weak| {
            let Some(request) = weak.upgrade() else { return false };
            if request.deadline.is_some_and(|end| now >= end)
                || request.thread.is_some_and(|id| self.interrupts.contains(&id))
            {
                return false;
            }
            // An invalid handle reports an error on the waiting thread,
            // never on the one that raised an unrelated signal.
            if !matches!(signalled_index(&request.ids, request.owner, request.all), Ok(Some(_))) {
                return true;
            }
            request.reserved.set(acquire_ready(&request.ids, request.owner, request.all));
            false
        });
    }

    fn schedule_timer(&mut self, queue: Value, due: Instant) {
        if let Some((old_due, _)) = self.timers.iter_mut().find(|(_, q)| q.identity() == queue.identity()) {
            *old_due = due;
        } else {
            self.timers.push((due, queue));
        }
    }

    fn next_timer(&self) -> Option<(usize, Instant)> {
        self.timers.iter().enumerate().min_by_key(|(_, (due, _))| *due).map(|(i, (due, _))| (i, *due))
    }
}

impl Runtime {
    /// An empty work queue is not a deadlock if a timer is still armed.
    /// Sleep interruptibly, never past the timeout of the enclosing wait.
    /// The caller rechecks its condition before taking another work item.
    pub(crate) fn wait_for_timer(&mut self, deadline: Option<Instant>) -> R<bool> {
        let timer = self.threads.next_timer().map(|(_, deadline)| deadline);
        let Some(due) = timer.into_iter().chain(self.next_wakeup()).min() else { return Ok(false) };
        if deadline.is_some_and(|end| due >= end) {
            return Ok(false);
        }
        self.sleep_until(due)?;
        Ok(true)
    }

    /// Perform one iteration of CoreLib's portable timer thread on the
    /// cooperative scheduler. Never enter its infinite managed wait loop.
    /// Remove the wakeup *before* calling managed code, so a repeating
    /// timer or callback can schedule this queue again immediately.
    pub(crate) fn run_due_timer(&mut self) -> Option<R<()>> {
        let (i, due) = self.threads.next_timer()?;
        if due > Instant::now() {
            return None;
        }
        let (_, queue) = self.threads.timers.swap_remove(i);
        Some(enqueue_timer(self, queue))
    }
}

fn enqueue_timer(rt: &mut CilCtx, queue: Value) -> R<()> {
    let m = corelib_method(rt, "System.Threading", "ThreadPool", "UnsafeQueueHighPriorityWorkItemInternal", 1)
        // Earlier CoreLibs without this entry point can execute the same
        // managed callback directly on the scheduler.
        .or_else(|_| corelib_method(rt, "System.Threading", "TimerQueue", "FireNextTimers", 0))
        .map_err(|e| throw(rt, "System.InvalidProgramException", &e))?;
    let f = rt.method_value(m);
    run_pool_work(rt, f, &[queue])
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
fn attach_native_thread(rt: &mut CilCtx, obj: &Value, managed: i32) {
    let id = NEXT_NATIVE_THREAD.with(|n| n.replace(n.get() + 8));
    let object = rt.finalizers.handles.alloc(obj, 0);
    rt.threads.native.insert(id, NativeThread::new(managed, object));
    set_thread_field(rt, obj, "_managedThreadId", i64::from(managed));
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
    attach_native_thread(rt, &obj, crate::corelib::bootstrap::MAIN_THREAD_ID);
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

fn run_pool_work(rt: &mut CilCtx, f: Value, args: &[Value]) -> R<()> {
    let th = rt.th;
    let mark = rt.frame_stack_mark();
    // SAFETY: the current thread is live for this synchronous managed call.
    let result = lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f, args).map(|_| ());
    if result.is_err() {
        rt.frame_stack_restore(mark);
    }
    result
}

/// Queue one dispatch of the managed thread-pool work queue unless one is already queued.
fn request_dispatch(rt: &mut CilCtx) -> R<()> {
    if rt.threads.worker_requested {
        return Ok(());
    }
    let dispatch = corelib_method(rt, "System.Threading", "ThreadPoolWorkQueue", "Dispatch", 0).map_err(|e| throw(rt, "System.InvalidProgramException", &e))?;
    let f = rt.method_value(dispatch);
    rt.threads.worker_requested = true;
    rt.enqueue(Box::new(move |rt| {
        rt.threads.worker_requested = false;
        run_pool_work(rt, f, &[])
    }));
    Ok(())
}

/// A collectible loader context relinquishes its temporary strong handle
/// when the last private image is gone. Keep its slot valid for the binder.
pub(crate) fn gc_handle_make_weak(rt: &mut CilCtx, handle: isize) {
    rt.finalizers.handles.make_weak(handle);
}

#[lumen_bind::module(name = "threading")]
pub mod threading {
    use super::*;

    /// Replace the OS wakeup only. CoreLib owns the individual timers,
    /// cancellation, periodic rescheduling and callback execution.
    #[op(rename(cil = "override System.Threading.TimerQueue::SetTimer(u4)"))]
    pub fn set_timer(rt: &mut CilCtx, queue: Value, duration: u32) -> bool {
        let due = Instant::now() + Duration::from_millis(u64::from(duration));
        rt.threads.schedule_timer(queue, due);
        true
    }

    #[op(rename(cil = "kernel32!CreateEventExW"))]
    pub fn create_event(_attrs: Addr, _name: Addr, flags: u32, _access: u32) -> isize {
        create(Sync::Event { manual: flags & EVENT_MANUAL_RESET != 0, set: flags & EVENT_INITIAL_SET != 0 })
    }

    #[op(rename(cil = "kernel32!SetEvent"))]
    pub fn set_event(rt: &mut CilCtx, h: isize) -> i32 {
        if with_handle(h, |s| match s {
            Sync::Event { set, .. } => { *set = true; true }
            _ => false,
        }) != Some(true) { return 0; }
        rt.threads.signal_waiters();
        1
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
    pub fn release_semaphore(rt: &mut CilCtx, h: isize, release: i32, previous: Addr) -> i32 {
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
                rt.threads.signal_waiters();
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
    pub fn create_mutex(rt: &mut CilCtx, _attrs: Addr, _name: Addr, flags: u32, _access: u32) -> isize {
        create(Sync::Mutex { owner: current(rt), holds: u32::from(flags & 1 != 0), abandoned: false })
    }

    #[op(rename(cil = "kernel32!ReleaseMutex"))]
    pub fn release_mutex(rt: &mut CilCtx, h: isize) -> i32 {
        let me = current(rt);
        let result = with_handle(h, |s| match s {
            Sync::Mutex { owner, holds, .. } if *holds > 0 && *owner == me => {
                *holds -= 1;
                Ok(())
            }
            Sync::Mutex { .. } => Err(ERROR_NOT_OWNER),
            _ => Err(ERROR_INVALID_HANDLE),
        });
        if let Err(code) = result.unwrap_or(Err(ERROR_INVALID_HANDLE)) {
            wait_error(code);
            return 0;
        }
        rt.threads.signal_waiters();
        1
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
        let me = current(rt);
        if signalled(target, me).is_none() {
            return Ok(wait_error(ERROR_INVALID_HANDLE));
        }
        let result = with_handle(signal, |s| {
            match s {
                Sync::Event { set, .. } => *set = true,
                Sync::Semaphore { count, max } => *count = count.saturating_add(1).min(*max),
                Sync::Mutex { owner, holds, .. } if *holds != 0 && *owner != me => return Err(ERROR_NOT_OWNER),
                Sync::Mutex { holds, .. } => *holds = holds.saturating_sub(1),
                Sync::Monitor { signalled } => *signalled = true,
            }
            Ok(())
        });
        if let Err(code) = result.unwrap_or(Err(ERROR_INVALID_HANDLE)) {
            return Ok(wait_error(code));
        }
        rt.threads.signal_waiters();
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
    pub fn monitor_signal_release(rt: &mut CilCtx, h: isize) {
        with_handle(h, |s| {
            if let Sync::Monitor { signalled } = s {
                *signalled = true;
            }
        });
        rt.threads.signal_waiters();
    }

    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_Wait"))]
    pub fn monitor_wait(rt: &mut CilCtx, h: isize) -> R<()> {
        wait(rt, &[h], false, INFINITE).map(|_| ())
    }

    /// Whether the monitor was signalled before `ms` milliseconds passed.
    #[op(rename(cil = "libSystem.Native!SystemNative_LowLevelMonitor_TimedWait"))]
    pub fn monitor_timed_wait(rt: &mut CilCtx, h: isize, ms: i32) -> R<i32> {
        let ms = if ms < 0 { INFINITE } else { ms as u32 };
        Ok((wait_handles(rt, &[h], false, ms, true)? == WAIT_OBJECT_0) as i32)
    }

    #[op(rename(cil = "QCall!ThreadNative_Start"))]
    pub fn start_thread(rt: &mut CilCtx, handle: Addr, _stack: i32, _priority: i32, _pool: i32, _name: Addr, thread: Addr) -> R<i32> {
        let _ = thread;
        worker::start(rt, worker::handle_id(handle))
    }

    #[op(rename(cil = "System.Threading.Thread::InternalFinalize"))]
    pub fn finalize_thread(rt: &mut CilCtx, this: Value) {
        worker::release(rt, &this);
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
        // ID 1 is reserved even if Thread.CurrentThread was never requested.
        rt.threads.next_id = rt.threads.next_id.max(crate::corelib::bootstrap::MAIN_THREAD_ID) + 1;
        let managed = rt.threads.next_id;
        attach_native_thread(rt, &obj, managed);
    }

    #[op(rename(cil = "QCall!ThreadNative_GetThreadState"))]
    pub fn thread_state(rt: &mut CilCtx, handle: Addr) -> i32 {
        worker::state(rt, worker::handle_id(handle))
    }

    #[op(rename(cil = "QCall!ThreadNative_GetApartmentState"))]
    pub fn apartment_state(_thread: Addr) -> i32 {
        // A cooperative managed thread has no native COM apartment.
        2 // ApartmentState.Unknown
    }

    #[op(rename(cil = "QCall!ThreadNative_Interrupt"))]
    pub fn interrupt(rt: &mut CilCtx, handle: Addr) {
        let id = worker::handle_id(handle);
        if rt.threads.native.contains_key(&id) {
            rt.threads.interrupts.insert(id);
            rt.wake_thread(id);
        }
    }

    #[op(rename(cil = "QCall!ThreadNative_CheckForPendingInterrupt"))]
    pub fn check_interrupt(rt: &mut CilCtx, handle: Addr) -> R<()> {
        worker::check_interrupt(rt, worker::handle_id(handle))
    }

    #[op(rename(cil = "QCall!ThreadNative_GetIsBackground"))]
    pub fn is_background(rt: &mut CilCtx, handle: Addr) -> i32 {
        i32::from(worker::state(rt, worker::handle_id(handle)) & worker::BACKGROUND != 0)
    }

    #[op(rename(cil = "QCall!ThreadNative_SetIsBackground"))]
    pub fn set_background(rt: &mut CilCtx, handle: Addr, on: i32) {
        worker::set_flag(rt, worker::handle_id(handle), worker::BACKGROUND, on != 0);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::_InternalAlloc"))]
    pub fn gc_handle_alloc(rt: &mut CilCtx, obj: Value, kind: i32) -> isize {
        rt.finalizers.handles.alloc(&obj, kind)
    }

    #[op(rename(cil = "QCall!GCHandle_InternalAllocWithGCTransition"))]
    pub fn gc_handle_alloc_qcall(rt: &mut CilCtx, obj: Addr, kind: i32) -> isize {
        gc_handle_alloc(rt, load_ref(handle_slot(obj)), kind)
    }

    #[op(rename(cil = "QCall!QCall_GetGCHandleForTypeHandle"))]
    pub fn gc_handle_for_type_handle(rt: &mut CilCtx, _type_handle: Addr, kind: i32) -> isize {
        gc_handle_alloc(rt, Value::Null, kind)
    }

    #[op(rename(cil = "QCall!QCall_FreeGCHandleForTypeHandle"))]
    pub fn gc_handle_free_for_type_handle(rt: &mut CilCtx, _type_handle: Addr, handle: isize) -> isize {
        gc_handle_free(rt, handle);
        0
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::_InternalFree"))]
    pub fn gc_handle_free(rt: &mut CilCtx, handle: isize) -> bool {
        rt.finalizers.handles.free(handle)
    }

    #[op(rename(cil = "QCall!GCHandle_InternalFreeWithGCTransition"))]
    pub fn gc_handle_free_qcall(rt: &mut CilCtx, handle: isize) {
        gc_handle_free(rt, handle);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalGet"))]
    pub fn gc_handle_get(rt: &mut CilCtx, handle: isize) -> Value {
        rt.finalizers.handles.target(handle)
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalSet"))]
    pub fn gc_handle_set(rt: &mut CilCtx, handle: isize, obj: Value) {
        rt.finalizers.handles.set_target(handle, &obj);
    }

    #[op(rename(cil = "System.Runtime.InteropServices.GCHandle::InternalCompareExchange"))]
    pub fn gc_handle_compare_exchange(rt: &mut CilCtx, handle: isize, obj: Value, comparand: Value) -> Value {
        rt.finalizers.handles.compare_exchange(handle, &obj, &comparand)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalAlloc"))]
    pub fn dependent_alloc(rt: &mut CilCtx, target: Value, dependent: Value) -> isize {
        rt.finalizers.handles.alloc_dependent(&target, &dependent)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetTarget"))]
    pub fn dependent_target(rt: &mut CilCtx, handle: isize) -> Value {
        rt.finalizers.handles.target(handle)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetDependent"))]
    pub fn dependent_dependent(rt: &mut CilCtx, handle: isize) -> Value {
        rt.finalizers.handles.dependent(handle)
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalGetTargetAndDependent"))]
    pub fn dependent_target_and_dependent(rt: &mut CilCtx, handle: isize, dependent: Addr) -> Value {
        let target = rt.finalizers.handles.target(handle);
        store_ref(dependent.0, &rt.finalizers.handles.dependent(handle));
        target
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetTargetToNull"))]
    pub fn dependent_clear(rt: &mut CilCtx, handle: isize) {
        rt.finalizers.handles.set_target(handle, &Value::Null);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetTarget"))]
    pub fn dependent_set_target(rt: &mut CilCtx, handle: isize, target: Value) {
        rt.finalizers.handles.set_target(handle, &target);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalSetDependent"))]
    pub fn dependent_set_dependent(rt: &mut CilCtx, handle: isize, dependent: Value) {
        rt.finalizers.handles.set_dependent(handle, &dependent);
    }

    #[op(rename(cil = "System.Runtime.DependentHandle::InternalFree"))]
    pub fn dependent_free(rt: &mut CilCtx, handle: isize) -> bool {
        rt.finalizers.handles.free(handle)
    }

    #[op(rename(cil = "QCall!DependentHandle_InternalAllocWithGCTransition"))]
    pub fn dependent_alloc_qcall(rt: &mut CilCtx, target: Addr, dependent: Addr) -> isize {
        dependent_alloc(rt, load_ref(handle_slot(target)), load_ref(handle_slot(dependent)))
    }

    #[op(rename(cil = "QCall!DependentHandle_InternalFreeWithGCTransition"))]
    pub fn dependent_free_qcall(rt: &mut CilCtx, handle: isize) {
        dependent_free(rt, handle);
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
    pub fn join(rt: &mut CilCtx, this: Value, timeout_ms: i32) -> R<bool> {
        worker::join(rt, &this, timeout_ms)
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
    fn timer_queue_wakeups_replace_deadlines_without_duplicating_work() {
        let mut threads = Threads::default();
        let now = Instant::now();
        let first = now + Duration::from_secs(1);
        let second = now + Duration::from_secs(2);
        let last = now + Duration::from_secs(3);
        threads.schedule_timer(Value::Ptr(1), last);
        threads.schedule_timer(Value::Ptr(2), second);
        assert_eq!(threads.next_timer(), Some((1, second)));
        threads.schedule_timer(Value::Ptr(1), first);
        assert_eq!(threads.next_timer(), Some((0, first)));
        threads.schedule_timer(Value::Ptr(1), last);
        assert_eq!(threads.next_timer(), Some((1, second)));
        assert_eq!(threads.timers.len(), 2);
    }

    #[test]
    fn finite_wait_cannot_sleep_through_its_deadline_for_a_later_timer() {
        let mut rt = Runtime::new(crate::metadata::Universe::new());
        let deadline = Instant::now();
        rt.threads.schedule_timer(Value::Ptr(1), deadline + Duration::from_secs(60));
        assert!(!rt.wait_for_timer(Some(deadline)).unwrap());
        assert!(rt.run_queue_item().is_none());
        let event = create(Sync::Event { manual: false, set: false });
        rt.enqueue(Box::new(move |rt| {
            threading::set_event(rt, event);
            Ok(())
        }));
        assert_eq!(wait(&mut rt, &[event], false, 0).unwrap(), WAIT_TIMEOUT);
        assert_eq!(wait(&mut rt, &[event], false, INFINITE).unwrap(), WAIT_OBJECT_0);
        assert_eq!(signalled(event, 0), Some(false));
    }

    #[test]
    fn a_signal_belongs_to_the_waiter_before_the_next_reset_or_set() {
        let mut rt = Runtime::new(crate::metadata::Universe::new());
        let manual = create(Sync::Event { manual: true, set: false });
        rt.enqueue(Box::new(move |rt| {
            assert_eq!(threading::set_event(rt, manual), 1);
            assert_eq!(threading::reset_event(manual), 1);
            Ok(())
        }));
        assert_eq!(wait(&mut rt, &[manual], false, INFINITE).unwrap(), WAIT_OBJECT_0);
        assert_eq!(wait(&mut rt, &[manual], false, 0).unwrap(), WAIT_TIMEOUT);

        let auto = create(Sync::Event { manual: false, set: false });
        rt.enqueue(Box::new(move |rt| {
            assert_eq!(threading::set_event(rt, auto), 1);
            assert_eq!(threading::set_event(rt, auto), 1);
            Ok(())
        }));
        assert_eq!(wait(&mut rt, &[manual, auto], false, INFINITE).unwrap(), WAIT_OBJECT_0 + 1);
        assert_eq!(wait(&mut rt, &[auto], false, 0).unwrap(), WAIT_OBJECT_0);
        assert_eq!(wait(&mut rt, &[auto], false, 0).unwrap(), WAIT_TIMEOUT);
        close_wait_handle(manual);
        close_wait_handle(auto);
    }

    #[test]
    fn wait_handles_respect_ownership_and_abandonment() {
        let mut rt = Runtime::new(crate::metadata::Universe::new());
        let h = threading::create_mutex(&mut rt, Addr(0), Addr(0), 1, 0);
        let ev = create(Sync::Event { manual: false, set: true });
        assert_eq!(threading::wait_one(&mut rt, h, 0).unwrap(), WAIT_OBJECT_0);
        assert_eq!(threading::release_mutex(&mut rt, h), 1);
        rt.threads.current = Some(Value::Ptr(23));
        assert_eq!(wait(&mut rt, &[ev, h], true, 0).unwrap(), WAIT_TIMEOUT);
        assert_eq!(wait(&mut rt, &[h, ev], false, 0).unwrap(), WAIT_OBJECT_0 + 1);
        assert_eq!(threading::release_mutex(&mut rt, h), 0);
        rt.threads.current = None;
        assert_eq!(threading::release_mutex(&mut rt, h), 1);
        rt.threads.current = Some(Value::Ptr(23));
        assert_eq!(threading::wait_one(&mut rt, h, 0).unwrap(), WAIT_OBJECT_0);
        abandon_mutexes(23);
        rt.threads.current = None;
        assert_eq!(wait(&mut rt, &[ev, h], false, 0).unwrap(), WAIT_ABANDONED + 1);
        assert_eq!(threading::release_mutex(&mut rt, h), 1);
        assert_eq!(threading::wait_one(&mut rt, h, 0).unwrap(), WAIT_OBJECT_0);
        close_wait_handle(h);
        close_wait_handle(ev);
        assert_eq!(threading::wait_one(&mut rt, h, 0).unwrap(), WAIT_FAILED);
    }

    #[test]
    fn events_semaphores_and_mutexes_signal_and_acquire() {
        let ev = create(Sync::Event { manual: false, set: false });
        assert_eq!(signalled(ev, 0), Some(false));
        let mut rt = Runtime::new(crate::metadata::Universe::new());
        threading::set_event(&mut rt, ev);
        assert_eq!(signalled(ev, 0), Some(true));
        acquire(ev, 0);
        assert_eq!(signalled(ev, 0), Some(false));

        let manual = create(Sync::Event { manual: true, set: true });
        acquire(manual, 0);
        assert_eq!(signalled(manual, 0), Some(true));

        let sem = create(Sync::Semaphore { count: 1, max: 2 });
        let mut prev = 0i32;
        assert_eq!(threading::release_semaphore(&mut rt, sem, 1, Addr(&mut prev as *mut i32 as usize)), 1);
        assert_eq!(prev, 1);
        assert_eq!(threading::release_semaphore(&mut rt, sem, 1, Addr(0)), 0);
        assert_eq!(signalled(isize::MAX, 0), None);
    }
}

