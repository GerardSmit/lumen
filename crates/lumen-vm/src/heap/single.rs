//! Standalone heaps have neither TLS nor a guaranteed native stack size.
//! Destructors queue their children on the owning heap. On 32-bit machines
//! the link fits in the dead payload's scratch word, so even a wide cascade
//! of drops needs no allocation.

use super::{drop_box, slab, GcBox, GcPayload, RealmCounters, Shared};
use core::cell::Cell;
use core::ptr::NonNull;

pub(super) struct Drops<T> {
    // Chunks may outlive their heap. Keep their live counter valid until
    // even the last detached chunk is returned, without allocating a sink.
    pub(super) counters: Shared<RealmCounters>,
    active: Cell<bool>,
    /// Whether boxes may [wait](GcPayload::wait).
    pub(super) waits: Cell<bool>,
    #[cfg(target_pointer_width = "32")]
    head: Cell<*mut GcBox<T>>,
    #[cfg(not(target_pointer_width = "32"))]
    pending: core::cell::RefCell<alloc::vec::Vec<NonNull<GcBox<T>>>>,
}

impl<T> Drops<T> {
    pub(super) fn new(counters: Shared<RealmCounters>) -> Self {
        Self {
            counters,
            active: Cell::new(false),
            waits: Cell::new(false),
            #[cfg(target_pointer_width = "32")]
            head: Cell::new(core::ptr::null_mut()),
            #[cfg(not(target_pointer_width = "32"))]
            pending: Default::default(),
        }
    }
}

impl<T: GcPayload> Drops<T> {
    unsafe fn push(&self, p: NonNull<GcBox<T>>) {
        #[cfg(target_pointer_width = "32")]
        {
            // The dead payload's scratch cell is now a pointer-sized link.
            // Keep the pointer's provenance across the queue, even on targets
            // where the scratch word has weaker alignment than a pointer.
            p.as_ref()
                .gc_scratch()
                .as_ptr()
                .cast::<*mut GcBox<T>>()
                .write_unaligned(self.head.replace(p.as_ptr()));
        }
        #[cfg(not(target_pointer_width = "32"))]
        self.pending.borrow_mut().push(p);
    }

    unsafe fn pop(&self) -> Option<NonNull<GcBox<T>>> {
        #[cfg(target_pointer_width = "32")]
        {
            let p = NonNull::new(self.head.get())?;
            let link = p.as_ref().gc_scratch();
            self.head
                .set(link.as_ptr().cast::<*mut GcBox<T>>().read_unaligned());
            link.set(0);
            Some(p)
        }
        #[cfg(not(target_pointer_width = "32"))]
        self.pending.borrow_mut().pop()
    }
}

/// # Safety
/// The strong count just reached zero. The implicit weak reference pins the
/// slot until drop_box releases it. No collection traces a zero-strong box.
pub(super) unsafe fn drop_slow<T: GcPayload>(p: NonNull<GcBox<T>>) {
    // Most boxes die with another one, whose teardown is under way and has the queue.
    let running = slab::queue(p.as_ptr());
    if running.active.get() {
        running.push(p);
        return;
    }
    during(p, || end(p, running));
}

/// # Safety
/// As for [`drop_box`]. `queue` is that of the heap.
unsafe fn end<T: GcPayload>(p: NonNull<GcBox<T>>, queue: &Drops<T>) {
    let b = &*p.as_ptr();
    if queue.waits.get() && b.is_let_go() && T::wait(b.value.get(), drop) {
        return;
    }
    drop_box(p, drop);
}

/// Run `f` and then tear down the boxes that died in it.
///
/// # Safety
/// `p` is a box whose heap is there. No code of the program runs in `f`.
pub(super) unsafe fn during<T: GcPayload>(p: NonNull<GcBox<T>>, f: impl FnOnce()) {
    let queue = slab::drops(p.as_ptr());
    let running = queue.active.replace(true);
    f();
    if running {
        return;
    }
    while let Some(next) = queue.pop() {
        end(next, &queue);
    }
    queue.active.set(false);
}
