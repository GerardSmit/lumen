//! Bounded, single-threaded suspension at the managed ABI. No native
//! stack, heap borrow or pointer to a caller's output survives a pause.
//! The record, child and rejected value are ordinary counted heap edges.
//! A frame is borrowed only while inspecting or updating its state. The
//! callback can collect, resume another frame or try to resume itself.
use super::*;
use super::exception::Raised;
use crate::exec::Coroutine;
use core::{mem::size_of, ptr::NonNull};

#[cfg(feature = "aot-jobs")]
mod jobs;
#[cfg(feature = "aot-jobs")]
pub use jobs::*;
#[cfg(test)]
mod tests;

/// Context, frame, saved record, next pc, operation, input, result.
/// On SUSPENDED the callback has parked with lumen_v1_suspend or delegated
/// to a child. On EXCEPTION the context owns the exception.
pub type ResumeEntry = unsafe extern "C" fn(
    *mut Context, Handle, Handle, u32, u32, f64, *mut f64,
) -> u32;

/// The host's crash-report hook receives the original pending diagnostic.
/// Like an observer it must not unwind, reenter the VM or keep a borrow.
pub type Unhandled = unsafe extern "C" fn(u32);

pub(super) struct Domain {
    // Installed by the first factory. A link using only record/array
    // release must not retain the driver, catch logic or job execution.
    cleanup: Cell<Option<unsafe fn(*mut Context, Handle)>>,
    count: Cell<u32>,
    maximum: Cell<u32>,
    unhandled: Cell<Option<Unhandled>>,
    current: Cell<Handle>,
    #[cfg(feature = "aot-jobs")]
    jobs: jobs::Queue,
}

impl Domain {
    pub(super) fn new(max_live: u32) -> Self {
        Self {
            cleanup: Cell::new(None),
            count: Cell::new(0),
            maximum: Cell::new(max_live),
            unhandled: Cell::new(None),
            current: Cell::new(ptr::null()),
            #[cfg(feature = "aot-jobs")]
            jobs: jobs::Queue::default(),
        }
    }

    pub(super) unsafe fn release(&self, raw: *mut Context, h: Handle) {
        if self.count.get() != 0 {
            if let Some(cleanup) = self.cleanup.get() { cleanup(raw, h); }
        }
    }

    #[cfg(feature = "aot-jobs")]
    pub(super) fn idle(&self) -> bool { self.jobs.idle() }
}

struct Frame {
    // The pinned context outlives every payload, including victims of a
    // cycle sweep. Only this counter is accessed by the payload destructor.
    count: NonNull<Cell<u32>>,
    step: ResumeEntry,
    mode: u32,
    state: Coroutine<u32>,
    bank: Option<Gc<Payload>>,
    #[cfg(feature = "aot-delegate")]
    child: Option<Gc<Payload>>,
    failure: Option<Raised>,
    fault: Option<(u32, u32)>,
    result: f64,
    next: u32,
    reason: u32,
    #[cfg(feature = "aot-delegate")]
    attached: bool,
    queued: bool,
    observed: bool,
}

impl Frame {
    fn attached(&self) -> bool {
        #[cfg(feature = "aot-delegate")]
        return self.attached;
        #[cfg(not(feature = "aot-delegate"))]
        false
    }

    fn asynchronous(&self) -> bool { matches!(self.mode, TASK | PROMISE) }

    fn park(&mut self, pc: u32, reason: u32, value: f64) -> u32 {
        if !self.state.running() || self.next != 0 || pc == 0 { return INVALID; }
        self.next = pc;
        self.reason = reason;
        self.result = value;
        SUSPENDED
    }

    fn finish(&mut self) {
        self.state.finish();
        self.bank = None;
        #[cfg(feature = "aot-delegate")]
        { self.child = None; }
        self.next = 0;
        self.reason = 0;
    }
}

// Store the larger, infrequent state in its own aligned slot tail. Adding
// suspension to an image does not put a full frame in every array element.
pub(super) struct Saved(NonNull<Frame>);

impl Saved {
    pub(super) fn trace<V: Visitor<Payload>>(
        &self, from: usize, limit: usize, visitor: &mut V,
    ) -> Option<usize> {
        // SAFETY: the initialized Frame lives in this payload's tail.
        let f = unsafe { self.0.as_ref() };
        let thrown = match &f.failure { Some(Raised::Object(v)) => Some(v), _ => None };
        let edges = [f.bank.as_ref(), thrown,
            #[cfg(feature = "aot-delegate")]
            f.child.as_ref(),
        ];
        let end = from.saturating_add(limit).min(edges.len());
        for edge in edges.iter().take(end).skip(from).flatten() {
            unsafe { visitor.strong(&*Gc::as_ptr(edge)); }
        }
        (end < edges.len()).then_some(end)
    }
}

impl Drop for Saved {
    fn drop(&mut self) {
        // SAFETY: clear and ordinary destruction each consume the kind.
        // No callback runs from an object destructor during collection.
        unsafe {
            let count = self.0.as_ref().count.as_ref();
            count.set(count.get() - 1);
            self.0.as_ptr().drop_in_place();
        }
    }
}

unsafe fn edit<T>(handle: Handle, f: impl FnOnce(&mut Frame) -> T) -> Option<T> {
    let mut payload = (*handle).borrow_mut();
    let Kind::Frame(saved) = &mut payload.kind else { return None };
    Some(f(saved.0.as_mut()))
}

unsafe fn counted(handle: Handle) -> Gc<Payload> {
    Gc::increment_strong_count(handle);
    Gc::from_raw(handle)
}

/// # Safety
/// Follows the module contract. A lower limit may not orphan existing
/// frames. Both parked and completed-but-retained frames use this quota.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_frame_limit(raw: *mut Context, limit: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if limit < ctx.frames.count.get() || limit > ctx.limits.0 { return INVALID; }
    ctx.frames.maximum.set(limit);
    OK
}

/// # Safety
/// The callback must stay valid until detached or the context closes.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_set_unhandled(raw: *mut Context, hook: Option<Unhandled>) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    ctx.frames.unhandled.set(hook);
    OK
}

// A frame and even a one-slot record normally occupy different classes.
// Pack the two kinds in one class on purpose. Small heaps can then run
// multiple suspended calls with a single slab. Non-frame records retain
// their smaller slots. References and the collector still use Fields.
fn frame_bytes() -> usize { size_of::<Frame>().max(record::MAX_BYTES) }

/// # Safety
/// Same ownership and slot layout as lumen_v1_record_new. The unused
/// tail of a small record is private and cannot be indexed by the guest.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_frame_bank(raw: *mut Context, word: u32, out: *mut Handle) -> u32 {
    record::allocate(raw, word, out, frame_bytes())
}

/// # Safety
/// The bank is an ordinary record rooted through this call. The entry
/// remains live for the frame's lifetime. The output is empty. A generator
/// starts on the first resume. A task runs up to the first actual pause.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_frame_new(
    raw: *mut Context, bank: Handle, mode: u32, step: Option<ResumeEntry>, out: *mut Handle,
) -> u32 {
    let (Some(ctx), Some(step)) = (raw.as_ref(), step) else { return INVALID };
    if !ctx.owns(bank) || ctx.pending.get() != 0 || out.is_null()
        || !matches!((*bank).borrow().kind, Kind::Record(_)) { return INVALID; }
    match mode {
        GENERATOR | COROUTINE | TASK => {}
        #[cfg(feature = "aot-jobs")]
        PROMISE => {}
        _ => return UNSUPPORTED,
    }
    let count = &ctx.frames.count;
    if count.get() >= ctx.frames.maximum.get() { return ctx.fail(RESOURCE, FRAME_LIMIT); }
    let mut frame = ptr::null();
    let status = ctx.construct(0, frame_bytes(), &mut frame, |h| {
        let address = NonNull::new_unchecked(inline::storage(h).cast::<Frame>());
        address.as_ptr().write(Frame {
            count: NonNull::from(count), step, mode, state: Coroutine::new(0),
            bank: Some(counted(bank)), failure: None, fault: None, result: 0.0,
            #[cfg(feature = "aot-delegate")]
            child: None,
            next: 0, reason: 0, queued: false, observed: false,
            #[cfg(feature = "aot-delegate")]
            attached: false,
        });
        ctx.frames.cleanup.set(Some(last_owner));
        count.set(count.get() + 1);
        Ok(Kind::Frame(Saved(address)))
    });
    if status != OK { return status; }
    if matches!(mode, TASK | PROMISE) {
        let status = drive(raw, frame, NEXT, 0.0, &mut 0.0);
        if !matches!(status, OK | SUSPENDED) {
            lumen_v1_release(raw, frame);
            return status;
        }
    }
    out.write_unaligned(frame);
    OK
}

/// # Safety
/// Called once by the active resume entry immediately before it returns.
/// The PC is local to that entry. A wait token is a scalar, never an address.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_suspend(
    raw: *mut Context, handle: Handle, reason: u32, pc: u32, value: f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.frames.current.get() != handle || handle.is_null() || ctx.pending.get() != 0 { return INVALID; }
    edit(handle, |frame| {
        let valid = match reason {
            YIELDED => matches!(frame.mode, GENERATOR | COROUTINE),
            WAITING => frame.mode != GENERATOR,
            #[cfg(feature = "aot-jobs")]
            READY_JOB => frame.mode == PROMISE,
            _ => false,
        };
        if !valid { return INVALID; }
        frame.park(pc, reason, value)
    }).unwrap_or(INVALID)
}

/// Run the leaf first. The caller remains in Running state for the whole
/// operation, including when a child invokes an arbitrary host callback.
unsafe fn drive(raw: *mut Context, h: Handle, action: u32, input: f64, out: &mut f64) -> u32 {
    let ctx = &*raw;
    ctx.with_depth(|| {
        let Some(Some((pc, first, step, bank))) = edit(h, |f| {
            let bank = Gc::as_ptr(f.bank.as_ref()?);
            let (pc, first) = f.state.begin()?;
            f.next = 0;
            Some((pc, first, f.step, bank))
        }) else { return INVALID };
        let mut value = 0.0;
        let mut status = OK;
        #[cfg(not(feature = "aot-delegate"))]
        let (sent, op) = (input, action);
        #[cfg(feature = "aot-delegate")]
        let (mut sent, mut op) = (input, action);
        #[cfg(feature = "aot-delegate")]
        if let Some(Some(inner)) = edit(h, |f| f.child.as_ref().map(Gc::as_ptr)) {
            status = drive(raw, inner, op, sent, &mut value);
            if status == SUSPENDED {
                let reason = edit(inner, |f| f.reason).unwrap_or(0);
                edit(h, |f| { f.state.park(pc); f.reason = reason; f.result = value; });
                *out = value;
                return SUSPENDED;
            }
            edit(inner, |f| f.attached = false);
            edit(h, |f| f.child = None);
            if status == EXCEPTION && ctx.pending.get() == THROWN_NUMBER {
                status = lumen_v1_catch_f64(raw, &mut sent);
                op = THROW;
            } else if op != CLOSE {
                sent = value;
                op = NEXT;
            }
        }
        if status == OK {
            status = match (first, op) {
                (true, CLOSE) => { value = sent; OK }
                (true, THROW) => lumen_v1_throw_f64(raw, sent),
                _ => {
                    let previous = ctx.frames.current.replace(h);
                    let status = step(raw, h, bank, pc, op, if first { 0.0 } else { sent }, &mut value);
                    ctx.frames.current.set(previous);
                    status
                }
            };
        }
        if matches!(status, OK | SUSPENDED) && ctx.pending.get() != 0 { status = INVALID; }
        if status == OK && edit(h, |f| f.next != 0) == Some(true) {
            status = ctx.fail(EXCEPTION, FRAME_STATE);
        }
        if status == SUSPENDED {
            let Some((next, reason, result)) = edit(h, |f| (f.next, f.reason, f.result))
                else { return INVALID };
            if next != 0 && action != CLOSE {
                edit(h, |f| f.state.park(next));
                #[cfg(feature = "aot-jobs")]
                if reason == READY_JOB {
                    let queued = jobs::enqueue(ctx, h, NEXT, result);
                    if queued != OK {
                        edit(h, |f| {
                            f.finish();
                            f.fault = Some((queued, ctx.pending.get()));
                        });
                        return queued;
                    }
                }
                let _ = reason;
                *out = result;
                return SUSPENDED;
            }
            status = ctx.fail(EXCEPTION, FRAME_STATE);
        }
        edit(h, |f| {
            f.finish();
            if status == OK {
                f.result = value;
                *out = value;
            } else if status == EXCEPTION && f.asynchronous() && action != CLOSE &&
                matches!(ctx.pending.get(), THROWN_NUMBER | THROWN_OBJECT) {
                // Async calls return a rejected task normally. Awaiting or
                // disposing it determines where the saved exception goes.
                f.failure = ctx.raised.take();
                ctx.pending.set(0);
                status = OK;
            } else {
                f.fault = Some((status, ctx.pending.get()));
            }
        });
        status
    })
}

/// # Safety
/// Follows the module contract. A delegated generator or coroutine belongs
/// to its parent until completion. Re-entering either frame is rejected.
#[cfg(feature = "aot-delegate")]
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_delegate(
    raw: *mut Context, parent: Handle, child: Handle, pc: u32, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if pc == 0 || out.is_null() || ctx.pending.get() != 0 || parent == child || ctx.frames.current.get() != parent
        || !ctx.owns(parent) || !ctx.owns(child) { return INVALID; }
    if edit(parent, |f| f.state.running() && f.next == 0 && f.child.is_none()) != Some(true)
        || edit(child, |f| !f.asynchronous() && !f.attached() && !f.state.started() &&
            !f.state.running() && !f.state.done()) != Some(true) { return INVALID; }
    let mut value = 0.0;
    let status = drive(raw, child, NEXT, 0.0, &mut value);
    if status == OK {
        out.write_unaligned(value);
    } else if status == SUSPENDED {
        let Some(reason) = edit(child, |f| { f.attached = true; f.reason }) else { return INVALID };
        return edit(parent, |f| {
            f.child = Some(counted(child));
            f.park(pc, reason, value)
        }).unwrap_or(INVALID);
    }
    status
}

/// # Safety
/// The caller keeps one owner alive through the call. A suspended outcome
/// transfers a yielded value or a wait token, never the saved frame itself.
/// Promise completion is delivered only by a checkpoint.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_resume(
    raw: *mut Context, handle: Handle, action: u32, input: f64, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if out.is_null() || !ctx.owns(handle) || ctx.pending.get() != 0
        || !matches!(action, NEXT | THROW | CLOSE) { return INVALID; }
    let Some((available, queued, promise)) = edit(handle, |f| {
        (!f.attached() && !f.state.running() && !f.state.done(), f.queued, f.mode == PROMISE)
    }) else { return INVALID };
    if !available || action != CLOSE && (promise || queued) { return INVALID; }
    #[cfg(feature = "aot-jobs")]
    if queued { jobs::remove(ctx, handle); }
    let mut result = 0.0;
    let status = drive(raw, handle, action, input, &mut result);
    if matches!(status, OK | SUSPENDED) { out.write_unaligned(result); }
    status
}

/// # Safety
/// Query an outer, parked frame while retaining its owner. No continuation
/// runs. Both outputs are untouched for a fresh, running or completed frame.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_paused(
    raw: *mut Context, handle: Handle, reason: *mut u32, value: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !ctx.owns(handle) || reason.is_null() || value.is_null() { return INVALID; }
    edit(handle, |f| {
        if f.attached() || !f.state.started() || f.state.running() || f.state.done() { return INVALID; }
        reason.write_unaligned(f.reason);
        value.write_unaligned(f.result);
        OK
    }).unwrap_or(INVALID)
}

/// # Safety
/// A returned error copies its saved count to the context. Repeated
/// observations of the task must preserve the identity of the exception.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_task_result(
    raw: *mut Context, handle: Handle, out: *mut f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if !ctx.owns(handle) || ctx.pending.get() != 0 || out.is_null() { return INVALID; }
    edit(handle, |f| {
        if !f.asynchronous() { return INVALID; }
        if !f.state.done() { return SUSPENDED; }
        f.observed = true;
        if let Some((status, code)) = f.fault { return ctx.fail(status, code); }
        if let Some(problem) = &f.failure { return ctx.raise_record(problem.clone()); }
        out.write_unaligned(f.result);
        OK
    }).unwrap_or(INVALID)
}

/// Run the language close path before the final external count goes away.
/// Other roots (particularly the ready queue) postpone this work. Never
/// call a finalizer from the collector or replace a failure being unwound.
unsafe fn last_owner(raw: *mut Context, h: Handle) {
    let borrowed = ManuallyDrop::new(Gc::from_raw(h));
    if Gc::strong_count(&borrowed) != 1 { return; }
    let Some((close, unobserved)) = edit(h, |f| {
        let code = match &f.failure {
            Some(Raised::Number(_)) => THROWN_NUMBER,
            Some(Raised::Object(_)) => THROWN_OBJECT,
            None => 0,
        };
        (f.state.started() && !f.state.running() && !f.state.done(), if f.observed { 0 } else { code })
    }) else { return };
    let ctx = &*raw;
    let mut crash = unobserved;
    if close {
        let saved = (ctx.pending.take(), ctx.raised.take());
        let status = drive(raw, h, CLOSE, 0.0, &mut 0.0);
        if status != OK {
            crash = ctx.pending.get();
            if crash == 0 { crash = FRAME_STATE; }
        }
        ctx.pending.set(saved.0);
        ctx.raised.set(saved.1);
    }
    if crash != 0 {
        if let Some(hook) = ctx.frames.unhandled.get() { hook(crash); }
        else { ctx.fail(EXCEPTION, UNHANDLED); }
    }
}
