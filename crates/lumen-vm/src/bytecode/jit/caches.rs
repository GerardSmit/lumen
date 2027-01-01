//! The call-site caches of native code, as a collector sees them.
//!
//! A bound way of a [`CallCell`] keeps its callee alive, and with it everything the callee
//! captured, while the code outlives any number of the closures it called. A collector counts
//! these handles as references from inside the heap, so that they keep nothing alive, and
//! unbinds the ways of the callees that die ([`CallCaches`]). The code of a function that is
//! running is the exception: it may be using what it read through a way.
//!
//! The same goes for the natives that feedback and code know by their words ([`pin`]), in all code:
//! it only compares with the words. What a unit takes for given ([`Given`]) it also uses, so that
//! counts like the sites do.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::marker::PhantomData;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use lumen_common::fasthash::FastSet;

use super::super::thread::Thread;
use super::super::{Lang, Proto};
use super::{CallCell, Known, Pin, Steady, CALL_WAYS};
use crate::heap::{Flag, Signal};

/// What a unit's code addresses and drops with it.
pub(super) struct Kept<L: Lang> {
    pub sites: Vec<Box<[CallCell<L>; CALL_WAYS]>>,
    /// What it rests on.
    pub givens: Vec<Arc<Given<L>>>,
    pub _rest: Box<dyn Any>,
}

/// A call to native code from outside it, on the thread `th`.
struct Entry {
    th: *const (),
    /// Adds the prototypes with a frame on the thread.
    frames: unsafe fn(*const (), &mut FastSet<*const ()>),
    up: *const Entry,
    /// Direct calls keep only an address. The outermost entry owns everything
    /// unlinked during the call, including code replaced by a reentrant engine.
    retired: RefCell<Vec<Rc<dyn Any>>>,
}

thread_local! {
    /// The innermost [`Entry`].
    static ENTRIES: Cell<*const Entry> = const { Cell::new(std::ptr::null()) };
    /// The [`Kept`] of the installed units, with their prototypes.
    static UNITS: RefCell<Vec<(Weak<dyn Any>, *const ())>> = const { RefCell::new(Vec::new()) };
    /// The [`Values`] of every language.
    static PINS: RefCell<Vec<std::sync::Weak<dyn Any>>> = const { RefCell::new(Vec::new()) };
}

/// Values that something compares words with, so that the words stay theirs.
struct Values<L: Lang> {
    values: RefCell<Vec<L::Value>>,
    /// What keeps the words of those that died from becoming another value's.
    dead: RefCell<Vec<Box<dyn Any>>>,
}

/// The one value of `pin`, if it lives.
pub(super) fn pinned<L: Lang>(pin: &Pin) -> Option<L::Value> {
    pin.downcast_ref::<Values<L>>()?.values.borrow().first().cloned()
}

/// Keep the words of `values` theirs for as long as the result lives.
pub(super) fn pin<L: Lang>(values: Vec<L::Value>) -> Pin {
    // Only its count is for other threads.
    #[allow(clippy::arc_with_non_send_sync)]
    let pin: Pin = Arc::new(Values::<L> { values: RefCell::new(values), dead: RefCell::default() });
    PINS.with_borrow_mut(|pins| {
        if pins.len() == pins.capacity() {
            pins.retain(|p| p.strong_count() != 0);
        }
        pins.push(Arc::downgrade(&pin));
    });
    pin
}

/// What code rests on beside the functions it is of: values that it knows by their words or addresses,
/// and what it takes for given of them.
pub struct Given<L: Lang> {
    flag: Flag,
    /// Nothing may be taken for given.
    none: bool,
    pin: Pin,
    lang: PhantomData<L>,
}

impl<L: Lang> Given<L> {
    /// `none`: only values, no facts.
    #[allow(clippy::arc_with_non_send_sync)]
    pub(super) fn new(none: bool) -> Arc<Self> {
        Arc::new(Given { flag: Signal::flag(), none, pin: pin::<L>(Vec::new()), lang: PhantomData })
    }

    /// The flag to take something for given with.
    pub fn flag(&self) -> Option<&Flag> {
        (!self.none).then_some(&self.flag)
    }

    /// Whether everything that was taken for given holds.
    pub(super) fn holds(&self) -> bool {
        self.flag.holds()
    }

    /// Whether that is so and all values live.
    pub(super) fn lives(&self) -> bool {
        self.holds() && self.values().dead.borrow().is_empty()
    }

    fn values(&self) -> &Values<L> {
        self.pin.downcast_ref().expect("made of this language")
    }

    /// Have `v` live as long as the code does, for all that the code knows.
    pub fn keep(&self, v: L::Value) {
        self.values().values.borrow_mut().push(v);
    }

    /// `what` was taken for given with [`Given::flag`], or with that of something this [rests on](Given::rest_on).
    pub fn steady(&self, what: Known) -> Steady {
        Steady { what, flag: self.flag.at() }
    }

    /// This holds only as long as `of` does.
    pub(super) fn rest_on(&self, of: &Given<L>) {
        of.flag.carry(&self.flag);
    }
}

/// Run `f`, which enters native code on `th`.
#[inline(always)]
pub(super) fn entered<L: Lang, R>(th: *const Thread<L>, f: impl FnOnce() -> R) -> R {
    enter(th.cast(), frames::<L>, f)
}

#[inline(always)]
fn enter<R>(th: *const (), frames: unsafe fn(*const (), &mut FastSet<*const ()>), f: impl FnOnce() -> R) -> R {
    struct Leave(*const Cell<*const Entry>, *const Entry);
    impl Drop for Leave {
        #[inline(always)]
        fn drop(&mut self) {
            // SAFETY: the cell has no destructor, so it is there as long as the thread.
            unsafe { (*self.0).set(self.1) };
        }
    }
    let entries: *const Cell<*const Entry> = ENTRIES.with(|entries| entries as *const _);
    // SAFETY: as above.
    let here = Entry { th, frames, up: unsafe { (*entries).get() }, retired: RefCell::default() };
    unsafe { (*entries).set(&here) };
    // Restore the chain before dropping the retired units, including on unwind.
    let _leave = Leave(entries, here.up);
    f()
}

/// The entry no longer names this code. An earlier direct or tail call can
/// still be in it, or in one of its helpers. Once back outside native code
/// every new call loads the current entry and these addresses can be reused.
pub(super) fn retire(code: Rc<dyn Any>) {
    let mut at = ENTRIES.get();
    // SAFETY: as in `running`, each entry is live on this thread's stack.
    while let Some(entry) = unsafe { at.as_ref() } {
        if entry.up.is_null() {
            entry.retired.borrow_mut().push(code);
            return;
        }
        at = entry.up;
    }
}

#[test]
fn replaced_code_lives_until_the_outermost_native_call_returns() {
    let call = |f: &dyn Fn()| enter(std::ptr::null(), |_, _| {}, f);
    let code = Rc::new(1);
    let weak = Rc::downgrade(&code);
    call(&|| {
        call(&|| retire(code.clone()));
        assert_eq!(weak.strong_count(), 2);
    });
    assert_eq!(weak.strong_count(), 1);
    retire(code);
    assert!(weak.upgrade().is_none());
}

#[test]
fn unwinding_restores_the_chain_before_releasing_code() {
    let code = Rc::new(1);
    let weak = Rc::downgrade(&code);
    let result = std::panic::catch_unwind(|| enter(std::ptr::null(), |_, _| {}, || {
        retire(code);
        panic!("leaving a native call");
    }));
    assert!(result.is_err());
    assert!(ENTRIES.get().is_null());
    assert!(weak.upgrade().is_none());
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

/// The call-site caches of the code of `L` on this thread that is not running, and its pins.
pub struct CallCaches<L: Lang> {
    units: Vec<Rc<dyn Any>>,
    pins: Vec<Pin>,
    lang: PhantomData<L>,
}

impl<L: Lang> CallCaches<L> {
    pub fn idle() -> Self {
        let running = running();
        let (mut units, mut used) = (Vec::new(), FastSet::default());
        // Both lists can go before an engine when their thread ends. Handles that are not found keep what they hold.
        let _ = UNITS.try_with(|all| {
            for (unit, p) in &*all.borrow() {
                let Some(unit) = unit.upgrade() else { continue };
                let Some(kept) = unit.downcast_ref::<Kept<L>>() else { continue };
                if running.contains(p) {
                    used.extend(kept.givens.iter().map(|given| Arc::as_ptr(&given.pin).cast::<()>()));
                } else {
                    units.push(unit);
                }
            }
        });
        let idle = |p: &Pin| p.is::<Values<L>>() && !used.contains(&Arc::as_ptr(p).cast());
        let pins = PINS.try_with(|pins| pins.borrow().iter().filter_map(std::sync::Weak::upgrade).filter(idle).collect()).unwrap_or_default();
        CallCaches { units, pins, lang: PhantomData }
    }

    /// The first way of every site.
    fn sites(&self) -> impl Iterator<Item = *mut CallCell<L>> + '_ {
        self.units.iter().filter_map(|u| u.downcast_ref::<Kept<L>>()).flat_map(|k| &k.sites).map(|site| site.as_ptr().cast_mut())
    }

    fn pins(&self) -> impl Iterator<Item = &Values<L>> {
        self.pins.iter().filter_map(|p| p.downcast_ref())
    }

    /// The callees they hold, one per handle.
    pub fn each(&self, mut f: impl FnMut(&L::Value)) {
        for pin in self.pins() {
            pin.values.borrow().iter().for_each(&mut f);
        }
        for site in self.sites() {
            // SAFETY: a site is an array of its ways, and the code that writes them is not running.
            for way in unsafe { std::slice::from_raw_parts(site, CALL_WAYS) } {
                if way.key != 0 {
                    f(&way.pin);
                }
            }
        }
    }

    /// Unbind the ways of the callees `dead` tells, and hand out their handles. `keep` gives what
    /// keeps the words of a callee from becoming another value's, but not the callee.
    pub fn unbind(&self, dead: impl Fn(&L::Value) -> bool, keep: impl Fn(&L::Value) -> Box<dyn Any>) -> Vec<L::Value> {
        let mut out = Vec::new();
        for pin in self.pins() {
            for v in pin.values.borrow_mut().iter_mut().filter(|v| dead(v)) {
                pin.dead.borrow_mut().push(keep(v));
                out.push(std::mem::take(v));
            }
        }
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
