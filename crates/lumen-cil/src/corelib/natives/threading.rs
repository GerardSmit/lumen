//! Threads, waits and the thread pool on the single-thread run queue. A managed thread is a queued
//! coroutine ([`Runtime::spawn`]); a blocking wait runs queued work until its condition holds, and
//! a wait that nothing queued can ever satisfy is a deadlock.
//!
//! The Windows wait primitives (`kernel32` events, semaphores and mutexes) are what
//! `WaitHandle`, `Lock` and `Monitor.Wait` reach in the Windows flavour of CoreLib.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::bind::{throw, Addr, CilCtx};
use crate::corelib::bootstrap::corelib_method;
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
}

thread_local! {
    static HANDLES: RefCell<HashMap<isize, Sync>> = RefCell::new(HashMap::new());
    static NEXT_HANDLE: Cell<isize> = const { Cell::new(0x4000) };
    static WORKER_REQUESTED: Cell<bool> = const { Cell::new(false) };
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
        })
    })
}

fn acquire(h: isize) {
    HANDLES.with(|t| match t.borrow_mut().get_mut(&h) {
        Some(Sync::Event { manual: false, set }) => *set = false,
        Some(Sync::Semaphore { count, .. }) => *count -= 1,
        Some(Sync::Mutex { holds }) => *holds += 1,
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
                    std::thread::sleep(e.saturating_duration_since(Instant::now()));
                    return Ok(WAIT_TIMEOUT);
                }
                None => return Err(throw(rt, "System.Threading.SynchronizationLockException", "a wait can never be satisfied: every other thread is blocked or finished")),
            },
        }
    }
}

/// Queue one dispatch of the managed thread-pool work queue unless one is already queued.
fn request_dispatch(rt: &mut CilCtx) -> R<()> {
    if WORKER_REQUESTED.with(|r| r.replace(true)) {
        return Ok(());
    }
    let dispatch = corelib_method(rt, "System.Threading", "ThreadPoolWorkQueue", "Dispatch", 0).map_err(|e| throw(rt, "System.InvalidProgramException", &e))?;
    let f = rt.method_value(dispatch);
    rt.enqueue(Box::new(move |rt| {
        WORKER_REQUESTED.with(|r| r.set(false));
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
        });
        wait(rt, &[target], false, ms)
    }

    #[op(rename(cil = "QCall!ThreadNative_Start"))]
    pub fn start_thread(rt: &mut CilCtx, _handle: Value, _stack: i32, _priority: i32, _pool: i32, _name: Addr, thread: Value) -> R<i32> {
        let start = corelib_method(rt, "System.Threading", "Thread", "StartCallback", 1).map_err(|e| throw(rt, "System.InvalidProgramException", &e))?;
        let f = rt.method_value(start);
        rt.spawn(f, vec![thread]);
        Ok(1)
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
