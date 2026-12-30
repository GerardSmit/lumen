//! Asking the scripts that run to poll, about every millisecond. An engine counts turns of loops and calls between
//! its polls; that says little about the time when some of them take milliseconds.
//!
//! Every OS thread that runs such a script has a bell, on which the engine hangs the [`Requests`] of the script. One
//! timer of the [scheduler](super::current) rings all of them while anything hangs there.

use std::cell::OnceCell;
use std::ptr::{null, null_mut, without_provenance_mut};
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering::*};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use lumen_common::work::Requests;

const BEAT: Duration = Duration::from_millis(1);
/// Beats without a script to ask before the timer stops until there is one.
const PATIENCE: u32 = 50;

/// The requests of the script that runs on one OS thread, null without any.
struct Bell(AtomicPtr<Requests>);

/// In [`Bell`] while it is rung, so that its script stays in place.
const RINGING: *mut Requests = without_provenance_mut(1);

impl Bell {
    fn hang(&self, requests: *mut Requests) -> *mut Requests {
        loop {
            let old = self.0.load(Relaxed);
            if old == RINGING {
                std::thread::yield_now();
            } else if self.0.compare_exchange_weak(old, requests, SeqCst, Relaxed).is_ok() {
                return old;
            }
        }
    }

    fn hangs(&self) -> bool {
        !self.0.load(SeqCst).is_null()
    }

    fn ring(&self) -> bool {
        if !self.hangs() {
            return false;
        }
        let requests = self.0.swap(RINGING, SeqCst);
        // SAFETY: what hangs here is valid until its thread takes it down, which waits for the store below.
        if let Some(requests) = unsafe { requests.as_ref() } {
            requests.ask();
        }
        self.0.store(requests, SeqCst);
        true
    }
}

thread_local! {
    static MINE: OnceCell<Arc<Bell>> = const { OnceCell::new() };
}

static BELLS: Mutex<Vec<Arc<Bell>>> = Mutex::new(Vec::new());
static ASLEEP: AtomicBool = AtomicBool::new(true);
/// Beats without a script to ask.
static IDLE: AtomicU32 = AtomicU32::new(0);

fn bells() -> MutexGuard<'static, Vec<Arc<Bell>>> {
    BELLS.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cold]
fn new_bell() -> Arc<Bell> {
    let bell = Arc::new(Bell(AtomicPtr::new(null_mut())));
    bells().push(bell.clone());
    bell
}

/// From now on `requests`, unless null, are those of the script that runs on this OS thread, and it is asked to poll.
/// Returns the ones before.
///
/// # Safety
/// They stay valid until this is called again on this thread.
#[inline]
pub unsafe fn remind(requests: *const Requests) -> *const Requests {
    if cfg!(target_family = "wasm") {
        return null();
    }
    let old = MINE.try_with(|mine| mine.get_or_init(new_bell).hang(requests.cast_mut()));
    if !requests.is_null() && ASLEEP.load(SeqCst) {
        wake();
    }
    old.map_or(null(), |old| old.cast_const())
}

/// Do something that takes no time of the script on this OS thread, such as to sleep.
pub fn silently<R>(f: impl FnOnce() -> R) -> R {
    // SAFETY: nothing is asked meanwhile, and then what was valid before.
    let requests = unsafe { remind(null()) };
    let result = f();
    // SAFETY: as above.
    unsafe { remind(requests) };
    result
}

#[cold]
fn wake() {
    if ASLEEP.swap(false, SeqCst) {
        IDLE.store(0, Relaxed);
        beat_later();
    }
}

/// Without a timer scripts poll as often as they count on.
fn beat_later() {
    if let Ok(timer) = super::current().after(BEAT, Box::new(beat)) {
        timer.detach();
    }
}

fn beat() {
    let mut bells = bells();
    bells.retain(|bell| Arc::strong_count(bell) > 1);
    let rung = bells.iter().filter(|bell| bell.ring()).count();
    let idle = if rung > 0 { 0 } else { IDLE.load(Relaxed) + 1 };
    IDLE.store(idle, Relaxed);
    if idle >= PATIENCE {
        ASLEEP.store(true, SeqCst);
        // One that was hung just before did not wake this timer.
        if !bells.iter().any(|bell| bell.hangs()) || !ASLEEP.swap(false, SeqCst) {
            return;
        }
        IDLE.store(0, Relaxed);
    }
    drop(bells);
    beat_later();
}

/// Run `fork`, after which the child has only the thread that called it: no timer runs there, and `is_child` tells
/// from the result that this is the child.
pub(crate) fn across_fork<T>(fork: impl FnOnce() -> T, is_child: impl FnOnce(&T) -> bool) -> T {
    let bells = bells();
    let result = fork();
    if is_child(&result) {
        ASLEEP.store(false, SeqCst);
    }
    drop(bells);
    result
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use std::time::Instant;

    use super::*;

    fn asked(requests: &Requests, within: Duration) -> bool {
        requests.remove(u32::MAX);
        let began = Instant::now();
        while requests.get() == 0 && began.elapsed() < within {
            std::hint::spin_loop();
        }
        requests.get() != 0
    }

    #[test]
    fn a_script_is_asked_to_poll_while_it_runs() {
        const LONG: Duration = Duration::from_secs(5);
        const SHORT: Duration = Duration::from_millis(20);
        // SAFETY: both outlive what hangs, on each thread.
        let hang = |requests: &Requests| unsafe { remind(requests) };
        let threads: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let (outer, inner) = (Requests::default(), Requests::default());
                    assert!(hang(&outer).is_null());
                    assert!(asked(&outer, LONG) && asked(&outer, LONG));
                    assert!(std::ptr::eq(hang(&inner), &outer));
                    assert!(asked(&inner, LONG) && !asked(&outer, SHORT));
                    assert!(std::ptr::eq(hang(&outer), &inner));
                    assert!(asked(&outer, LONG) && !asked(&inner, SHORT));
                    assert!(!silently(|| asked(&outer, SHORT)));
                    assert!(asked(&outer, LONG));
                    // SAFETY: nothing hangs.
                    unsafe { remind(null()) };
                    assert!(!asked(&outer, SHORT));
                    std::thread::sleep(2 * PATIENCE * BEAT);
                    hang(&outer);
                    assert!(asked(&outer, LONG));
                    // SAFETY: as above.
                    unsafe { remind(null()) };
                })
            })
            .collect();
        threads.into_iter().for_each(|thread| thread.join().unwrap());
    }

    #[cfg(unix)]
    #[test]
    fn a_child_process_has_no_timer_and_does_not_wait_for_one() {
        let requests = Requests::default();
        // SAFETY: the requests outlive what hangs; the child only does what is safe in one, and ends.
        unsafe {
            remind(&requests);
            for _ in 0..20 {
                let child = crate::proc::fork().unwrap();
                if child == 0 {
                    remind(null());
                    remind(&requests);
                    drop(new_bell());
                    libc::_exit(7);
                }
                let mut status = 0;
                assert_eq!(libc::waitpid(child, &mut status, 0), child);
                assert_eq!(libc::WEXITSTATUS(status), 7);
            }
            remind(null());
        }
    }
}
