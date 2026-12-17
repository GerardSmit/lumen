//! Cooperative execution of managed Thread.Start bodies. A worker owns
//! its VM stack across pauses, including inside compiled calls. A scheduling
//! point never abandons a native Rust callback.

use super::*;
use crate::async_rt::{self, Ready};
use crate::runtime::VmThread;
use lumen_vm::exec::{Coroutine, Resume, Suspend};

mod classes;

// System.Threading.ThreadState flags.
pub(super) const BACKGROUND: i32 = 4;
const UNSTARTED: i32 = 8;
const STOPPED: i32 = 16;
const WAITING: i32 = 32;
const QUANTUM: Duration = Duration::from_millis(2);

pub(super) struct NativeThread {
    managed: i32,
    /// Weak except while a queued or running worker owns its Thread.
    object: isize,
    state: i32,
}

impl NativeThread {
    pub(super) fn new(managed: i32, object: isize) -> Self {
        let state = if managed == crate::corelib::bootstrap::MAIN_THREAD_ID { 0 } else { UNSTARTED };
        Self { managed, object, state }
    }
}

pub(super) fn handle_id(handle: Addr) -> i64 {
    // SAFETY: the managed ThreadHandle value contains the machine word
    // installed by attach_native_thread for the lifetime of the QCall.
    if handle.0 == 0 { return 0; }
    unsafe { crate::corelib::mem::read::<i64>(handle.0) }
}

fn object_id(rt: &mut Runtime, obj: &Value) -> Option<i64> {
    let Value::Obj(g) = obj else { return None };
    let ty = Runtime::obj_type(obj)?;
    let aux = super::super::methodinfo::field_aux(rt, ty, "_DONT_USE_InternalThread").ok()?;
    crate::objects::read_field(g, aux).as_integer()
}

pub(super) fn release(rt: &mut Runtime, obj: &Value) {
    if let Some(id) = object_id(rt, obj) {
        if let Some(record) = rt.threads.native.remove(&id) {
            rt.finalizers.handles.free(record.object);
        }
        rt.threads.interrupts.remove(&id);
    }
}

pub(super) fn state(rt: &Runtime, id: i64) -> i32 {
    rt.threads.native.get(&id).map_or(STOPPED, |t| t.state)
}

pub(super) fn set_flag(rt: &mut Runtime, id: i64, flag: i32, on: bool) {
    if let Some(t) = rt.threads.native.get_mut(&id) {
        if on { t.state |= flag; } else { t.state &= !flag; }
    }
}

pub(super) fn check_interrupt(rt: &mut Runtime, id: i64) -> R<()> {
    if rt.threads.interrupts.remove(&id) {
        return Err(throw(rt, "System.Threading.ThreadInterruptedException", "Thread was interrupted from a waiting state."));
    }
    Ok(())
}

pub(super) fn start(rt: &mut Runtime, id: i64) -> R<i32> {
    let Some(t) = rt.threads.native.get(&id) else { return Ok(0) };
    if t.state & UNSTARTED == 0 {
        return Err(throw(rt, "System.Threading.ThreadStateException", "Thread has already been started."));
    }
    let thread = rt.finalizers.handles.target(t.object);
    if thread.is_null() { return Ok(0); }
    let managed = t.managed;
    set_flag(rt, id, UNSTARTED, false);
    rt.threads.started += 1;
    let worker = Box::new(Worker { id, managed, thread, ..Worker::default() });
    worker.schedule(rt, Ready::Now);
    Ok(1)
}

pub(super) fn join(rt: &mut Runtime, obj: &Value, ms: i32) -> R<bool> {
    if ms < -1 {
        return Err(throw(rt, "System.ArgumentOutOfRangeException", "Timeout must be -1 or nonnegative."));
    }
    let Some(id) = object_id(rt, obj) else { return rt.null_ref() };
    if state(rt, id) & UNSTARTED != 0 {
        return Err(throw(rt, "System.Threading.ThreadStateException", "Thread has not been started."));
    }
    if state(rt, id) & STOPPED != 0 { return Ok(true); }
    if ms == 0 { return Ok(false); }
    let ready = Ready::Join { target: id, deadline: deadline(ms as u32) };
    Ok(rt.wait_managed(ready)? == WAIT_OBJECT_0)
}

pub(super) fn deadline(ms: u32) -> Option<Instant> {
    (ms != INFINITE).then(|| Instant::now() + Duration::from_millis(u64::from(ms)))
}

impl Ready {
    /// Queue inspection never consumes a handle or changes last-error.
    pub(crate) fn can_resume(&self, rt: &Runtime) -> bool {
        if self.deadline().is_some_and(|end| Instant::now() >= end) {
            return true;
        }
        match self {
            Self::Now => true,
            Self::Class { ty, .. } => !rt.threads.class_owners.contains_key(ty),
            Self::Sleep(_) => false,
            Self::Join { target, .. } => state(rt, *target) & STOPPED != 0,
            Self::Handles(w) => w.reserved.get().is_some()
                || !matches!(signalled_index(&w.ids, w.owner, w.all), Ok(None)),
        }
    }

    fn result(&self, rt: &Runtime) -> u32 {
        match self {
            Self::Join { target, .. } if state(rt, *target) & STOPPED != 0 => WAIT_OBJECT_0,
            Self::Handles(w) => w.reserved.get().or_else(|| {
                if w.deadline.is_some_and(|end| Instant::now() >= end) { None }
                else { acquire_ready(&w.ids, w.owner, w.all) }
            }).unwrap_or(WAIT_TIMEOUT),
            _ => WAIT_TIMEOUT,
        }
    }

    /// A signal already assigned to this wait wins over a later
    /// interrupt. That interrupt remains pending for the next wait.
    fn check_interrupted(&self, rt: &mut Runtime, id: i64) -> R<()> {
        if matches!(self, Self::Handles(w) if w.reserved.get().is_some()) { return Ok(()); }
        check_interrupt(rt, id)
    }

    /// The original call result is correct for an ordinary yield or a
    /// sleep. Other waits have a result only when the condition resolves.
    fn resume(&self, rt: &Runtime, value: Value) -> Value {
        match self {
            Self::Now | Self::Class { .. } | Self::Sleep(_) => value,
            Self::Handles(w) if !w.boolean => Value::i4(self.result(rt) as i32),
            Self::Join { .. } | Self::Handles(_) => Value::bool(self.result(rt) == WAIT_OBJECT_0),
        }
    }
}

pub(super) struct Active {
    id: i64,
    key: usize,
    end: Instant,
    park: Option<Ready>,
}

impl Runtime {
    /// Keep unsolicited callbacks out of initialization. Explicit blocking
    /// waits allow other workers to run, with class access checked separately.
    #[inline]
    pub(crate) fn in_class_initializer(&self) -> bool {
        self.threads.initializing
    }

    /// The process exit event follows the last foreground thread, even
    /// when Main did not join it explicitly. Background threads and other
    /// pending queue items do not keep the process alive.
    pub(crate) fn finish_foreground_threads(&mut self) -> R<()> {
        if self.threads.started == 0 { return Ok(()); }
        let done = self.run_until(|rt| !rt.threads.native.values().any(|t| {
            t.managed != crate::corelib::bootstrap::MAIN_THREAD_ID
                && t.state & (UNSTARTED | STOPPED | BACKGROUND) == 0
        }))?;
        if !done {
            return Err(throw(self, "System.Threading.SynchronizationLockException", "All foreground threads are blocked."));
        }
        Ok(())
    }

    /// Dispatch another worker only from a language safepoint. Native
    /// code must return to the dispatcher before a worker can park.
    #[inline]
    pub(crate) fn poll_managed_threads(&mut self, th: &mut VmThread) -> R<()> {
        if self.threads.started == 0 || th.nest() == 0 || self.in_class_initializer() {
            return Ok(());
        }
        if let Some(slice) = &self.threads.active {
            if slice.key == th as *mut _ as usize && Instant::now() >= slice.end {
                th.yield_at_poll();
            }
        } else if self.threads.current.is_none() {
            // A main thread can be in a synchronous JIT helper or an
            // async entry coroutine. It can dispatch without suspending
            // its own stack. Only active workers need nest == 1.
            let now = Instant::now();
            if self.threads.next_turn.is_none_or(|due| now >= due) {
                self.th = th;
                self.threads.next_turn = Some(now + QUANTUM);
                self.yield_after_collection()?;
            }
        }
        Ok(())
    }

    /// A native call can park only the active worker's outer loop.
    /// The caller consumes this request after the native has returned.
    pub(crate) fn park_managed_thread(&mut self, ready: Ready) -> bool {
        let Some(active) = &self.threads.active else { return false };
        if active.key != self.th as usize || self.thread().nest() != 1 || !self.thread().yieldable() {
            return false;
        }
        self.threads.active.as_mut().unwrap().park = Some(ready);
        true
    }

    #[inline]
    pub(crate) fn managed_thread_parked(&self, th: &mut VmThread) -> bool {
        self.threads.active.as_ref().is_some_and(|a| {
            a.park.is_some() && a.key == th as *mut _ as usize && th.nest() == 1 && th.yieldable()
        })
    }

    pub(super) fn waiting_thread(&mut self) -> Option<i64> {
        match &self.threads.active {
            Some(active) => Some(active.id),
            None => self.threads.main.clone().and_then(|t| object_id(self, &t)),
        }
    }

    pub(crate) fn sleep_managed(&mut self, ms: u32) -> R<()> {
        self.wait_managed(Ready::Sleep(deadline(ms))).map(|_| ())
    }

    /// Sleeping and waiting use the same wakeups in a coroutine and on
    /// the main thread. A synchronous callback still has a Rust stack,
    /// so only the outermost worker loop can leave a pending result.
    pub(super) fn wait_managed(&mut self, ready: Ready) -> R<u32> {
        let id = self.waiting_thread();
        if let Some(id) = id { check_interrupt(self, id)?; }
        if self.park_managed_thread(ready.clone()) {
            // The caller yields before IL can inspect the placeholder.
            return Ok(WAIT_TIMEOUT);
        }

        if let Some(id) = id { set_flag(self, id, WAITING, true); }
        let result = self.wait_running(&ready, id);
        if let Some(id) = id { set_flag(self, id, WAITING, false); }
        result
    }

    fn wait_running(&mut self, ready: &Ready, id: Option<i64>) -> R<u32> {
        let deadline = ready.deadline();
        // Sleep(0) is a voluntary yield. Outside a .cctor it gives another
        // runnable thread a turn even though its deadline has passed.
        if matches!(ready, Ready::Sleep(_)) && ready.can_resume(self) && !self.in_class_initializer() {
            if let Some(run) = self.run_queue_item() { run?; }
        }
        loop {
            if let Some(id) = id { ready.check_interrupted(self, id)?; }
            if ready.can_resume(self) { return Ok(ready.result(self)); }
            if let Some(run) = self.run_queue_item() {
                run?;
            } else if !self.wait_for_timer(deadline)? {
                match deadline {
                    Some(end) => self.sleep_until(end)?,
                    None if matches!(ready, Ready::Sleep(_)) => {
                        // An intentional infinite sleep can be interrupted
                        // by the host even when there are no other workers.
                        self.sleep_until(Instant::now() + Duration::from_secs(1))?;
                    }
                    None => return Err(throw(self, "System.Threading.SynchronizationLockException",
                        "No runnable thread can satisfy this wait.")),
                }
            }
        }
    }
}

/// `co` stays in the same box across every resume. Its address keys
/// value-type storage, including byrefs into suspended frame blocks.
#[derive(Default)]
struct Worker {
    id: i64,
    managed: i32,
    thread: Value,
    co: Option<Coroutine<VmThread>>,
    // Each suspended parent keeps its VM stack at a stable address.
    initializers: Vec<classes::Activation>,
    yielded: Value,
    local: Vec<Value>,
    initializing: bool,
    unwind: crate::exceptions::ThreadUnwind,
    returned: crate::objects::ReturnState,
    allocated: u64,
    error: i32,
    pinvoke_error: i32,
}

impl Worker {
    fn schedule(self: Box<Self>, rt: &mut Runtime, wake: Ready) {
        rt.enqueue_thread(self.id, wake.clone(), Box::new(move |rt| self.run(rt, wake)));
    }

    fn switch(&mut self, rt: &mut Runtime) {
        std::mem::swap(&mut self.initializing, &mut rt.threads.initializing);
        // More types can be loaded during this turn. Give their new
        // thread-static slots the default value on the other thread.
        for (i, f) in thread_static_fields(rt).into_iter().enumerate() {
            if i == self.local.len() {
                self.local.push(default_static(rt, f));
            }
            self.local[i] = swap_static(rt, f, std::mem::take(&mut self.local[i]));
        }
        std::mem::swap(&mut self.unwind, &mut rt.eh.thread);
        self.returned.swap(rt);
        let old = super::super::sys::last_error();
        super::super::sys::set_last_error(self.error);
        self.error = old;
        let old = super::super::runtime::runtime::last_pinvoke_error();
        super::super::runtime::store_last_pinvoke_error(self.pinvoke_error);
        self.pinvoke_error = old;
    }

    fn run(mut self: Box<Self>, rt: &mut Runtime, wake: Ready) -> R<()> {
        let previous = rt.threads.current.replace(self.thread.clone());
        let outer = rt.threads.active.take();
        self.switch(rt);
        let mut bytes = self.allocated;
        let allocation_guard = crate::heap::enter_managed_thread(&mut bytes);
        let mut result = self.resume(rt, wake);
        if !matches!(result, Ok(Some(_))) {
            abandon_mutexes(self.thread.identity());
            rt.threads.signal_waiters();
            rt.threads.started -= 1;
            if let Some(t) = rt.threads.native.get_mut(&self.id) {
                t.state = STOPPED;
            }
            // CoreLib marks _isDead and runs the platform's exit hooks
            // while CurrentThread still names the departing thread.
            if let Some(m) = Runtime::obj_type(&self.thread).and_then(|t| rt.ts.method_named(t, "OnThreadExited", 0)) {
                let f = rt.method_value(m);
                // The worker's coroutine has finished. The parent
                // could be in an entry poll with live outgoing args.
                // Never run exit hooks on the parent's stack.
                let mut cleanup = VmThread::new();
                let saved = std::mem::replace(&mut rt.th, &mut cleanup);
                let exit = run_pool_work(rt, f, std::slice::from_ref(&self.thread));
                rt.th = saved;
                if let Err(e) = exit {
                    if result.is_ok() { result = Err(e); }
                }
            }
        }
        drop(allocation_guard);
        self.allocated = bytes;
        self.switch(rt);
        rt.threads.current = previous;
        rt.threads.active = outer;
        match result {
            Ok(Some(ready)) => self.schedule(rt, ready),
            Ok(None) => {}
            Err(e) => return Err(rt.uncaught_worker(e)),
        }
        Ok(())
    }

    fn resume(&mut self, rt: &mut Runtime, wake: Ready) -> R<Option<Ready>> {
        if self.co.is_none() {
            crate::corelib::bootstrap::set_thread_id(rt, self.managed);
            let helper = ref_field(rt, &self.thread, "_startHelper");
            let Some(ht) = Runtime::obj_type(&helper) else { return rt.bad_program("Missing thread start helper") };
            let Some(run) = rt.ts.method_named(ht, "Run", 0) else { return rt.bad_program("Thread.StartHelper.Run is missing") };
            let f = rt.method_value(run);
            self.co = Some(async_rt::coroutine(rt, f, &[helper])?);
            if let Some(t) = Runtime::obj_type(&self.thread) {
                super::super::methodinfo::set_named(rt, &self.thread, t, "_startHelper", Value::Null)?;
            }
        }
        if matches!(wake, Ready::Class { .. }) {
            let me = current(rt);
            rt.threads.class_waits.remove(&me);
        }
        let waking = state(rt, self.id) & WAITING != 0;
        set_flag(rt, self.id, WAITING, false);
        let value = std::mem::take(&mut self.yielded);
        let mut signal = if let Ready::Class { ty, call: true } = wake {
            // A completed native guard has no instruction to retry. Check
            // the owner's result, which may be a cached initialization error.
            self.begin_initializer(rt, ty, true)
        } else if waking {
            match wake.check_interrupted(rt, self.id) {
                Err(e) => Resume::Throw(e),
                Ok(()) => Resume::Next(wake.resume(rt, value)),
            }
        } else {
            Resume::Next(value)
        };
        let end = Instant::now() + QUANTUM;
        loop {
            let id = self.id;
            let co = self.running_coroutine();
            let key = co.frame_mut().expect("runnable VM thread") as *mut VmThread as usize;
            rt.threads.active = Some(Active { id, key, end, park: None });
            let result = async_rt::drive_coroutine(rt, co, signal);
            let active = rt.threads.active.take().expect("active managed thread");
            if let Suspend::Yield(value) = result {
                let ready = active.park.unwrap_or_default();
                if let Ready::Class { ty, call } = ready {
                    if !rt.class_blocked(ty) {
                        signal = self.begin_initializer(rt, ty, call);
                        continue;
                    }
                    let me = current(rt);
                    rt.threads.class_waits.insert(me, ty);
                } else {
                    set_flag(rt, id, WAITING, !matches!(ready, Ready::Now));
                }
                self.yielded = value;
                return Ok(Some(ready));
            }
            rt.frame_stack_restore((key, 0));
            let outcome = match result {
                Suspend::Throw(e) => Err(e),
                Suspend::Done(_) => Ok(()),
                _ => rt.bad_program("Unexpected suspension in a synchronous thread entry"),
            };
            let Some(frame) = self.initializers.pop() else { return outcome.map(|()| None) };
            signal = self.end_initializer(rt, frame, outcome.err());
        }
    }
}
