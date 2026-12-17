//! An owner-thread FIFO of counted promise jobs. Enqueuing never runs
//! guest code. The host drains to a checkpoint, optionally over several
//! calls if its work allowance is exhausted.
use super::*;
use alloc::collections::VecDeque;

struct Job {
    frame: Gc<Payload>,
    action: u32,
    value: f64,
}

#[derive(Default)]
pub(super) struct Queue {
    ready: RefCell<VecDeque<Job>>,
    limit: Cell<u32>,
    draining: Cell<bool>,
}

impl Queue {
    pub(super) fn idle(&self) -> bool {
        !self.draining.get() && self.ready.borrow().is_empty()
    }
}

/// # Safety
/// Follows the module contract. Configure an empty queue before publishing
/// promises. Reservation is fallible. Polling and enqueue need no allocation.
#[no_mangle]
pub unsafe extern "C" fn lumen_v1_job_limit(raw: *mut Context, count: u32) -> u32 {
    let Some(ctx) = raw.as_ref() else { return INVALID };
    let jobs = &ctx.frames.jobs;
    if !jobs.idle() || count > ctx.limits.0 { return INVALID; }
    let mut queue = VecDeque::new();
    if queue.try_reserve_exact(count as usize).is_err() { return ctx.fail(RESOURCE, JOB_LIMIT); }
    jobs.ready.replace(queue);
    jobs.limit.set(count);
    OK
}

pub(super) unsafe fn enqueue(ctx: &Context, h: Handle, action: u32, value: f64) -> u32 {
    let jobs = &ctx.frames.jobs;
    if !matches!(action, NEXT | THROW) || edit(h, |f| {
        f.mode == PROMISE && !f.attached() && !f.queued && f.state.started()
            && !f.state.running() && !f.state.done()
    }) != Some(true) { return INVALID; }
    let mut queue = jobs.ready.borrow_mut();
    if queue.len() >= jobs.limit.get() as usize { return ctx.fail(RESOURCE, JOB_LIMIT); }
    edit(h, |f| f.queued = true);
    queue.push_back(Job { frame: counted(h), action, value });
    OK
}

pub(super) unsafe fn remove(ctx: &Context, h: Handle) {
    let mut queue = ctx.frames.jobs.ready.borrow_mut();
    queue.retain(|job| Gc::as_ptr(&job.frame) != h);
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
    if out.is_null() || ctx.pending.get() != 0 || jobs.draining.replace(true) { return INVALID; }
    let mut ran = 0;
    let mut status = OK;
    while ran < allowance {
        let Some(job) = jobs.ready.borrow_mut().pop_front() else { break };
        let h = Gc::as_ptr(&job.frame);
        edit(h, |f| f.queued = false);
        ran += 1;
        let result = drive(raw, h, job.action, job.value, &mut 0.0);
        last_owner(raw, h);
        drop(job);
        if !matches!(result, OK | SUSPENDED) { status = result; break; }
        if ctx.pending.get() != 0 { status = EXCEPTION; break; }
    }
    jobs.draining.set(false);
    out.write_unaligned(ran);
    if status == OK && !jobs.idle() { SUSPENDED } else { status }
}
