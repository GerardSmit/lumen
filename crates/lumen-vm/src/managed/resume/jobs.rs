//! An owner-thread FIFO of counted promise jobs. Enqueuing never runs
//! guest code. The host drains to a checkpoint, optionally over several
//! calls if its work allowance is exhausted.
use super::*;
use alloc::collections::VecDeque;

pub(super) struct Job {
    frame: Gc<Payload>,
    action: u32,
    value: f64,
}

/// A bounded FIFO of jobs of any type. The dynamic tier keeps its own jobs in
/// the same structure.
pub struct Jobs<J> {
    ready: RefCell<VecDeque<J>>,
    limit: Cell<u32>,
    draining: Cell<bool>,
}

impl<J> Default for Jobs<J> {
    fn default() -> Self {
        Self { ready: RefCell::new(VecDeque::new()), limit: Cell::new(0), draining: Cell::new(false) }
    }
}

impl<J> Jobs<J> {
    pub fn idle(&self) -> bool {
        !self.draining.get() && self.ready.borrow().is_empty()
    }
    pub fn is_empty(&self) -> bool { self.ready.borrow().is_empty() }
    pub fn set_limit(&self, limit: u32) { self.limit.set(limit); }
    /// Replace the queue by an empty one with room for exactly `count` jobs.
    pub fn reserve_exact(&self, count: usize) -> bool {
        let mut queue = VecDeque::new();
        if queue.try_reserve_exact(count).is_err() { return false; }
        self.ready.replace(queue);
        true
    }
    /// Append unless the limit is reached or growing fails.
    pub fn push(&self, job: J) -> bool {
        let mut queue = self.ready.borrow_mut();
        if queue.len() >= self.limit.get() as usize || queue.try_reserve(1).is_err() { return false; }
        queue.push_back(job);
        true
    }
    pub fn pop(&self) -> Option<J> { self.ready.borrow_mut().pop_front() }
    pub fn retain(&self, keep: impl FnMut(&J) -> bool) { self.ready.borrow_mut().retain(keep); }
    /// Mark draining and return the previous mark.
    pub fn set_draining(&self, on: bool) -> bool { self.draining.replace(on) }
}

pub(super) type Queue = Jobs<Job>;

/// # Safety
/// Follows the module contract. Configure an empty queue before publishing
/// promises. Reservation is fallible. Polling and enqueue need no allocation.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_job_limit(raw: *mut Context, count: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let jobs = &ctx.frames.jobs;
    if !jobs.idle() || count > ctx.limits.0 { return INVALID; }
    if !jobs.reserve_exact(count as usize) { return ctx.fail(RESOURCE, JOB_LIMIT); }
    jobs.set_limit(count);
    OK
}

pub(super) unsafe fn enqueue(ctx: &Context, h: Handle, action: u32, value: f64) -> u32 {
    let jobs = &ctx.frames.jobs;
    if !matches!(action, NEXT | THROW) || edit(h, |f| {
        f.mode == PROMISE && !f.attached() && !f.queued && f.state.started()
            && !f.state.running() && !f.state.done()
    }) != Some(true) { return INVALID; }
    if !jobs.push(Job { frame: counted(h), action, value }) { return ctx.fail(RESOURCE, JOB_LIMIT); }
    edit(h, |f| f.queued = true);
    OK
}

pub(super) unsafe fn remove(ctx: &Context, h: Handle) {
    ctx.frames.jobs.retain(|job| Gc::as_ptr(&job.frame) != h);
    edit(h, |f| f.queued = false);
}

/// # Safety
/// The supplied completion is a scalar. A second attempt to resolve the
/// same pause is rejected without touching the existing job.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_enqueue(
    raw: *mut Context, h: Handle, action: u32, value: f64,
) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    if ctx.pending.get() != 0 || !ctx.owns(h) { return INVALID; }
    enqueue(ctx, h, action, value)
}

/// # Safety
/// The result receives the number of entries actually invoked. A SUSPENDED
/// outcome means the checkpoint still has work. The host must finish it
/// before dispatching its next JS event. Polling is non-reentrant.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_poll_jobs(raw: *mut Context, allowance: u32, out: *mut u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let jobs = &ctx.frames.jobs;
    if out.is_null() || ctx.pending.get() != 0 || jobs.set_draining(true) { return INVALID; }
    let mut ran = 0;
    let mut status = OK;
    while ran < allowance {
        let Some(job) = jobs.pop() else { break };
        let h = Gc::as_ptr(&job.frame);
        edit(h, |f| f.queued = false);
        ran += 1;
        let result = drive(raw, h, job.action, job.value, &mut 0.0);
        last_owner(raw, h);
        drop(job);
        if !matches!(result, OK | SUSPENDED) { status = result; break; }
        if ctx.pending.get() != 0 { status = EXCEPTION; break; }
    }
    jobs.set_draining(false);
    out.write_unaligned(ran);
    if status == OK && !jobs.idle() { SUSPENDED } else { status }
}

#[cfg(test)]
mod queue_tests {
    use super::*;

    #[test]
    fn jobs_keep_order_and_respect_the_limit() {
        let jobs = Jobs::<u32>::default();
        assert!(!jobs.push(1));
        jobs.set_limit(2);
        assert!(jobs.push(1) && jobs.push(2) && !jobs.push(3));
        assert!(!jobs.idle());
        jobs.retain(|j| *j != 1);
        assert_eq!(jobs.pop(), Some(2));
        assert!(jobs.idle() && jobs.pop().is_none());
        assert!(!jobs.set_draining(true) && !jobs.idle() && jobs.set_draining(false));
    }
}
