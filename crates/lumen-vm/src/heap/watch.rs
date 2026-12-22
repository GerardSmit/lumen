//! Boxes compiled code took a value from for as long as they do not change: the next exclusive
//! borrow of one clears its flag.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

struct Watch {
    at: usize,
    flag: Arc<AtomicU32>,
    /// How often it changed while watched.
    ended: u8,
}

static WATCHES: Mutex<Vec<Watch>> = Mutex::new(Vec::new());

/// The most boxes watched.
const MOST: usize = 1024;
/// A box that changed this often is not watched again.
const TRIES: u8 = 2;

/// The flag of the box at `at`, which reads 1 until [`end`]; `on`: it is watched already.
pub(super) fn start(at: usize, on: bool) -> Option<Arc<AtomicU32>> {
    let mut all = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = all.iter_mut().find(|w| w.at == at) {
        if !on {
            if w.ended >= TRIES {
                return None;
            }
            w.flag = Arc::new(AtomicU32::new(1));
        }
        return Some(w.flag.clone());
    }
    if all.len() >= MOST {
        return None;
    }
    let flag = Arc::new(AtomicU32::new(1));
    all.push(Watch { at, flag: flag.clone(), ended: 0 });
    Some(flag)
}

#[cold]
pub(super) fn end(at: usize) {
    let mut all = WATCHES.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(w) = all.iter_mut().find(|w| w.at == at) {
        w.flag.store(0, Relaxed);
        w.ended = w.ended.saturating_add(1);
    }
}
