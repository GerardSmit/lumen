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

use lumen_common::fasthash::FastSet;

use super::super::thread::Thread;
use super::super::{Lang, Proto};
use super::{CallCell, Known, Steady, CALL_WAYS};
use crate::heap::Flag;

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
    /// The [`Pin`]s of every language, with the prototype whose code uses the values.
    static PINS: RefCell<Vec<(Weak<dyn Any>, *const ())>> = const { RefCell::new(Vec::new()) };
}

/// Values that something compares words with, so that the words stay theirs.
struct Pin<L: Lang> {
    values: RefCell<Vec<L::Value>>,
    /// What keeps the words of those that died from becoming another value's.
    dead: RefCell<Vec<Box<dyn Any>>>,
}

/// The one value of `pin`, if it lives.
pub(super) fn pinned<L: Lang>(pin: &Rc<dyn Any>) -> Option<L::Value> {
    pin.downcast_ref::<Pin<L>>()?.values.borrow().first().cloned()
}

/// Keep the words of `values` theirs for as long as the result lives.
pub(super) fn pin<L: Lang>(values: Vec<L::Value>) -> Rc<dyn Any> {
    pin_for::<L>(values, std::ptr::null())
}

fn pin_for<L: Lang>(values: Vec<L::Value>, by: *const ()) -> Rc<dyn Any> {
    let pin: Rc<dyn Any> = Rc::new(Pin::<L> { values: RefCell::new(values), dead: RefCell::default() });
    PINS.with_borrow_mut(|pins| {
        if pins.len() == pins.capacity() {
            pins.retain(|(p, _)| p.strong_count() != 0);
        }
        pins.push((Rc::downgrade(&pin), by));
    });
    pin
}

/// What the code of a unit rests on beside the functions it is of: values that it knows by their words
/// or addresses, and what it takes for given of them for as long as [`Steady::flag`] reads 1.
pub struct Given<L: Lang> {
    flag: Flag,
    /// Nothing may be taken for given.
    none: bool,
    pin: Rc<dyn Any>,
    lang: PhantomData<L>,
}

impl<L: Lang> Given<L> {
    /// For code of `p`. `none`: only values, no facts.
    pub(super) fn new(p: &Proto<L>, none: bool) -> Self {
        Given { flag: Flag::new(1.into()), none, pin: pin_for::<L>(Vec::new(), std::ptr::from_ref(p).cast()), lang: PhantomData }
    }

    /// The flag to take something for given with.
    pub fn flag(&self) -> Option<&Flag> {
        (!self.none).then_some(&self.flag)
    }

    /// Whether everything that was taken for given holds.
    pub(super) fn holds(&self) -> bool {
        self.flag.load(std::sync::atomic::Ordering::Relaxed) == 1
    }

    /// Have `v` live as long as the code does, for all that the code knows.
    pub fn keep(&self, v: L::Value) {
        let pin = self.pin.downcast_ref::<Pin<L>>().expect("made of this language");
        pin.values.borrow_mut().push(v);
    }

    /// What was taken for given with [`Given::flag`].
    pub fn steady(&self, what: Known) -> Steady {
        Steady { what, flag: self.flag.as_ptr() }
    }

    /// What the code has to keep, on the thread of the values.
    pub(super) fn kept(&self) -> Rc<dyn Any> {
        Rc::new((self.flag.clone(), self.pin.clone()))
    }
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

/// The call-site caches of the code of `L` on this thread that is not running, and its pins.
pub struct CallCaches<L: Lang> {
    units: Vec<Rc<dyn Any>>,
    pins: Vec<Rc<dyn Any>>,
    lang: PhantomData<L>,
}

impl<L: Lang> CallCaches<L> {
    pub fn idle() -> Self {
        let running = running();
        let units = UNITS.with_borrow(|units| {
            units.iter().filter_map(|(u, p)| u.upgrade().filter(|k| k.is::<Kept<L>>() && !running.contains(p))).collect()
        });
        let pins = PINS.with_borrow(|pins| {
            pins.iter().filter_map(|(p, by)| p.upgrade().filter(|p| p.is::<Pin<L>>() && !running.contains(by))).collect()
        });
        CallCaches { units, pins, lang: PhantomData }
    }

    /// The first way of every site.
    fn sites(&self) -> impl Iterator<Item = *mut CallCell<L>> + '_ {
        self.units.iter().filter_map(|u| u.downcast_ref::<Kept<L>>()).flat_map(|k| &k.sites).map(|site| site.as_ptr().cast_mut())
    }

    fn pins(&self) -> impl Iterator<Item = &Pin<L>> {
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
