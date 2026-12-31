//! What the threads of a process share. For a target without atomic operations that is plain memory: there a program
//! uses all of Lumen from one thread, also where its system has more of them.

#[cfg(all(feature = "alloc", target_has_atomic = "ptr"))]
pub use alloc::sync::Arc as Shared;

/// A value with owners in any thread.
#[cfg(all(feature = "alloc", not(target_has_atomic = "ptr")))]
#[derive(Debug, Default)]
pub struct Shared<T: ?Sized>(alloc::rc::Rc<T>);

// SAFETY: a program uses this from one thread, see above.
#[cfg(all(feature = "alloc", not(target_has_atomic = "ptr")))]
unsafe impl<T: ?Sized + Sync + Send> Sync for Shared<T> {}
// SAFETY: as above.
#[cfg(all(feature = "alloc", not(target_has_atomic = "ptr")))]
unsafe impl<T: ?Sized + Sync + Send> Send for Shared<T> {}

#[cfg(all(feature = "alloc", not(target_has_atomic = "ptr")))]
impl<T> Shared<T> {
    pub fn new(value: T) -> Self {
        Self(alloc::rc::Rc::new(value))
    }
}

#[cfg(all(feature = "alloc", not(target_has_atomic = "ptr")))]
impl<T: ?Sized> Clone for Shared<T> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

#[cfg(all(feature = "alloc", not(target_has_atomic = "ptr")))]
impl<T: ?Sized> core::ops::Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

#[cfg(target_has_atomic = "32")]
use core::sync::atomic::{AtomicU32, Ordering::Relaxed};

/// A number that any thread may read and change. It says nothing about when others see what else was written.
#[repr(transparent)]
#[derive(Debug, Default)]
pub struct Word(
    #[cfg(target_has_atomic = "32")] AtomicU32,
    #[cfg(not(target_has_atomic = "32"))] core::cell::Cell<u32>,
);

// SAFETY: a program uses this from one thread, see above.
#[cfg(not(target_has_atomic = "32"))]
unsafe impl Sync for Word {}

#[cfg(target_has_atomic = "32")]
impl Word {
    pub const fn new(n: u32) -> Self {
        Self(AtomicU32::new(n))
    }

    #[inline(always)]
    pub fn get(&self) -> u32 {
        self.0.load(Relaxed)
    }

    #[inline(always)]
    pub fn set(&self, n: u32) {
        self.0.store(n, Relaxed);
    }

    /// Change it to what `f` gives for it, unless that is `None`.
    #[inline(always)]
    pub fn update(&self, f: impl FnMut(u32) -> Option<u32>) {
        let _ = self.0.fetch_update(Relaxed, Relaxed, f);
    }

    pub fn as_ptr(&self) -> *mut u32 {
        self.0.as_ptr()
    }
}

#[cfg(not(target_has_atomic = "32"))]
impl Word {
    pub const fn new(n: u32) -> Self {
        Self(core::cell::Cell::new(n))
    }

    #[inline(always)]
    pub fn get(&self) -> u32 {
        self.0.get()
    }

    #[inline(always)]
    pub fn set(&self, n: u32) {
        self.0.set(n);
    }

    /// Change it to what `f` gives for it, unless that is `None`.
    #[inline(always)]
    pub fn update(&self, mut f: impl FnMut(u32) -> Option<u32>) {
        if let Some(n) = f(self.get()) {
            self.set(n);
        }
    }

    pub fn as_ptr(&self) -> *mut u32 {
        self.0.as_ptr()
    }
}

#[test]
fn changes_that_are_refused_leave_the_number() {
    let word = Word::new(3);
    word.update(|n| Some(n | 4));
    assert_eq!(word.get(), 7);
    word.update(|_| None);
    assert_eq!(word.get(), 7);
    word.set(1);
    // SAFETY: the word is alive and only this thread has it.
    assert_eq!(unsafe { *word.as_ptr() }, 1);
}
