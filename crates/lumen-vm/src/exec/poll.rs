//! The poll word: request bits any thread may raise to stop running code at its next safepoint
//! (every loop backedge, in the interpreter and in native code, while any bit is set). The
//! check is one load and branch; the bits are level-triggered, so whoever raised a bit lowers
//! it. Several threads of one program share a word (`Poll` is a shared handle).

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;

/// Run the language's safepoint at every backedge (interrupt and heap-limit polling).
pub const POLL_SAFEPOINT: u32 = 1;
/// Reserved for debuggers (break requests, single-stepping).
pub const POLL_DEBUG: u32 = 2;
/// Free for the language.
pub const POLL_LANG: u32 = 4;

#[derive(Clone, Default, Debug)]
pub struct Poll(Arc<AtomicU32>);

impl Poll {
    pub fn new() -> Poll {
        Poll::default()
    }
    #[inline]
    pub fn raise(&self, bits: u32) {
        self.0.fetch_or(bits, Ordering::Relaxed);
    }
    #[inline]
    pub fn lower(&self, bits: u32) {
        self.0.fetch_and(!bits, Ordering::Relaxed);
    }
    #[inline(always)]
    pub fn bits(&self) -> u32 {
        self.0.load(Ordering::Relaxed)
    }
    /// The word native code loads (stable while any handle lives).
    pub fn word(&self) -> *const AtomicU32 {
        Arc::as_ptr(&self.0)
    }
}
