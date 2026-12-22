//! The call-site caches of native code, as a collector sees them.
//!
//! A bound way of a [`CallCell`] keeps its callee alive, and with it everything the callee
//! captured, while the code outlives any number of the closures it called. A collector counts
//! these handles as references from inside the heap, so that they keep nothing alive, and
//! unbinds the ways of the callees that die ([`CallCaches`]). The code of a function that is
//! running is the exception: it may be using what it read through a way.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};

use lumen_common::fasthash::FastSet;

use super::super::thread::Thread;
use super::super::{Lang, Proto};
use super::{CallCell, CALL_WAYS};

/// What a unit's code addresses and drops with it.
pub(super) struct Kept<L: Lang> {
    pub sites: Vec<Box<[CallCell<L>; CALL_WAYS]>>,
    pub _rest: Box<dyn Any>,
}

/// A call to native code from outside it, on the thread `th`.
struct Entry {
    th: *const (),
    /// Adds the prototypes with a frame on the thread.
    frames: unsafe fn(*const (), &mut FastSet<*const ()>),
    up: *const Entry,
}

thread_local! {
    /// The innermost [`Entry`].
    static ENTRIES: Cell<*const Entry> = const { Cell::new(std::ptr::null()) };
    /// The [`Kept`] of the installed units, with their prototypes.
    static UNITS: RefCell<Vec<(Weak<dyn Any>, *const ())>> = const { RefCell::new(Vec::new()) };
}

/// Run `f`, which enters native code on `th`.
#[inline(always)]
pub(super) fn entered<L: Lang, R>(th: *const Thread<L>, f: impl FnOnce() -> R) -> R {
    struct Leave(*const Entry);
    impl Drop for Leave {
        #[inline(always)]
        fn drop(&mut self) {
            ENTRIES.set(self.0);
        }
    }
    let here = Entry { th: th.cast(), frames: frames::<L>, up: ENTRIES.get() };
    ENTRIES.set(&here);
    let _leave = Leave(here.up);
    f()
}

/// Add the prototypes the `Thread<L>` at `th` has a frame of to `to`.
///
/// # Safety
/// `th` points at a live thread whose native code, if any, is in a helper.
unsafe fn frames<L: Lang>(th: *const (), to: &mut FastSet<*const ()>) {
    to.extend((*th.cast::<Thread<L>>()).frames.iter().map(|f| (f.proto() as *const Proto<L>).cast()));
}

/// The prototypes whose code may be running.
fn running() -> FastSet<*const ()> {
    let mut all = FastSet::default();
    let mut at = ENTRIES.get();
    // SAFETY: an entry is on the stack of the call it stands for, like its thread.
    while let Some(e) = unsafe { at.as_ref() } {
        unsafe { (e.frames)(e.th, &mut all) };
        at = e.up;
    }
    all
}

/// A unit of `p` was installed. (The quick code of a unit and the optimized one share what they
/// keep, whose handles are to be counted once.)
pub(super) fn installed<L: Lang>(p: &Proto<L>, kept: &Rc<dyn Any>) {
    UNITS.with_borrow_mut(|units| {
        if units.iter().any(|(u, _)| std::ptr::addr_eq(u.as_ptr(), Rc::as_ptr(kept))) {
            return;
        }
        if units.len() == units.capacity() {
            units.retain(|(u, _)| u.strong_count() != 0);
        }
        units.push((Rc::downgrade(kept), p as *const Proto<L> as *const ()));
    });
}

/// The call-site caches of the code of `L` on this thread that is not running.
pub struct CallCaches<L: Lang> {
    units: Vec<Rc<dyn Any>>,
    lang: PhantomData<L>,
}

impl<L: Lang> CallCaches<L> {
    pub fn idle() -> Self {
        let running = running();
        let units = UNITS.with_borrow(|units| {
            units.iter().filter_map(|(u, p)| u.upgrade().filter(|k| k.is::<Kept<L>>() && !running.contains(p))).collect()
        });
        CallCaches { units, lang: PhantomData }
    }

    /// The first way of every site.
    fn sites(&self) -> impl Iterator<Item = *mut CallCell<L>> + '_ {
        self.units.iter().filter_map(|u| u.downcast_ref::<Kept<L>>()).flat_map(|k| &k.sites).map(|site| site.as_ptr().cast_mut())
    }

    /// The callees they hold, one per handle.
    pub fn each(&self, mut f: impl FnMut(&L::Value)) {
        for site in self.sites() {
            // SAFETY: a site is an array of its ways, and the code that writes them is not running.
            for way in unsafe { std::slice::from_raw_parts(site, CALL_WAYS) } {
                if way.key != 0 {
                    f(&way.pin);
                }
            }
        }
    }

    /// Unbind the ways of the callees `dead` tells, and hand out their handles.
    pub fn unbind(&self, dead: impl Fn(&L::Value) -> bool) -> Vec<L::Value> {
        let mut out = Vec::new();
        for site in self.sites() {
            // SAFETY: as in `each`.
            let ways = unsafe { std::slice::from_raw_parts_mut(site, CALL_WAYS) };
            for k in 0..CALL_WAYS {
                if ways[k].key != 0 && dead(&ways[k].pin) {
                    out.push(ways[k].unbind());
                    ways[0].rebinds = ways[0].rebinds.saturating_sub(1);
                }
            }
        }
        out
    }
}
