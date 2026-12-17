use super::*;

const WORD: u32 = (6 << 21) | (2 << 16) | 2;

unsafe fn bank(ctx: *mut Context) -> Handle {
    let mut slot = ptr::null();
    assert_eq!(lumen_v1_record_new(ctx, WORD, &mut slot), OK);
    slot
}

unsafe fn task(ctx: *mut Context, bank: Handle, mode: u32, step: ResumeEntry) -> Handle {
    let mut frame = ptr::null();
    assert_eq!(lumen_v1_frame_new(ctx, bank, mode, Some(step), &mut frame), OK);
    frame
}

unsafe fn value(ctx: *mut Context, bank: Handle) -> f64 {
    let mut result = 0.0;
    assert_eq!(lumen_v1_record_get_f64(ctx, bank, WORD, 0, &mut result), OK);
    result
}

unsafe extern "C" fn leaf(
    raw: *mut Context, h: Handle, bank: Handle, pc: u32, action: u32, input: f64, out: *mut f64,
) -> u32 {
    if lumen_v1_resume(raw, h, NEXT, 0.0, out) != INVALID || lumen_v1_poll(raw) != OK { return INVALID; }
    if action == THROW { return lumen_v1_throw_f64(raw, input); }
    if action == CLOSE { return lumen_v1_record_set_f64(raw, bank, WORD, 0, 99.0); }
    if pc == 0 {
        if lumen_v1_record_set_f64(raw, bank, WORD, 0, 7.0) != OK { return INVALID; }
        return lumen_v1_suspend(raw, h, YIELDED, 1, 3.0);
    }
    if pc == 1 { return lumen_v1_suspend(raw, h, YIELDED, 2, input + 1.0); }
    out.write(input * 2.0);
    OK
}

#[cfg(feature = "aot-delegate")]
unsafe extern "C" fn parent(
    raw: *mut Context, h: Handle, bank: Handle, pc: u32, action: u32, input: f64, out: *mut f64,
) -> u32 {
    if pc == 0 {
        let mut child = ptr::null();
        let s = lumen_v1_record_get_ref(raw, bank, WORD, 1, &mut child);
        if s != OK { return s; }
        let status = lumen_v1_delegate(raw, h, child, 1, out);
        lumen_v1_release(raw, child);
        return status;
    }
    if action == THROW { return lumen_v1_throw_f64(raw, input - 1.0); }
    if action == CLOSE { return lumen_v1_record_set_f64(raw, bank, WORD, 0, 100.0); }
    out.write(input + 10.0);
    OK
}

unsafe extern "C" fn wait(
    raw: *mut Context, h: Handle, bank: Handle, pc: u32, action: u32, input: f64, out: *mut f64,
) -> u32 {
    if action == THROW { return lumen_v1_throw_f64(raw, input); }
    if action == CLOSE { return lumen_v1_record_set_f64(raw, bank, WORD, 0, 77.0); }
    if pc == 0 {
        let status = lumen_v1_record_set_f64(raw, bank, WORD, 0, 12.0);
        if status != OK { return status; }
        return lumen_v1_suspend(raw, h, WAITING, 1, 5.0);
    }
    if lumen_v1_poll(raw) != OK { return INVALID; }
    out.write(input + 2.0);
    OK
}

#[test]
fn creation_is_lazy_and_drop_runs_the_parked_close_path_once() {
    unsafe {
        let ctx = lumen_v1_context_new(8, 2);
        let b = bank(ctx);
        let mut result = -1.0;
        let unstarted = task(ctx, b, GENERATOR, leaf);
        assert_eq!(value(ctx, b), 0.0);
        lumen_v1_release(ctx, unstarted);
        assert_eq!(value(ctx, b), 0.0);
        let f = task(ctx, b, GENERATOR, leaf);
        let mut second = ptr::null();
        assert_eq!(lumen_v1_retain(ctx, f, &mut second), OK);
        assert_eq!(lumen_v1_suspend(ctx, f, YIELDED, 1, 0.0), INVALID);
        assert_eq!(lumen_v1_resume(ctx, f, NEXT, 5.0, &mut result), SUSPENDED);
        assert_eq!(result, 3.0);
        lumen_v1_release(ctx, f);
        assert_eq!(value(ctx, b), 7.0);
        assert_eq!(lumen_v1_throw_f64(ctx, -8.0), EXCEPTION);
        lumen_v1_release(ctx, second);
        assert_eq!(lumen_v1_catch_f64(ctx, &mut result), OK);
        assert_eq!(result, -8.0);
        assert_eq!(value(ctx, b), 99.0);
        lumen_v1_release(ctx, b);
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}

#[cfg(feature = "aot-delegate")]
#[test]
fn a_linked_chain_resumes_innermost_first_and_propagates_throw_and_close() {
    for action in [NEXT, THROW, CLOSE] {
        unsafe {
            let ctx = lumen_v1_context_new(10, 2);
            let a = bank(ctx);
            let b = bank(ctx);
            let c = bank(ctx);
            let inner = task(ctx, c, COROUTINE, leaf);
            let middle = task(ctx, b, COROUTINE, parent);
            let outer = task(ctx, a, COROUTINE, parent);
            assert_eq!(lumen_v1_record_set_ref(ctx, a, WORD, 1, middle), OK);
            assert_eq!(lumen_v1_record_set_ref(ctx, b, WORD, 1, inner), OK);
            let mut result = -1.0;
            assert_eq!(lumen_v1_resume(ctx, outer, NEXT, 0.0, &mut result), SUSPENDED);
            assert_eq!(result, 3.0);
            assert_eq!(lumen_v1_resume(ctx, inner, NEXT, 0.0, &mut result), INVALID);
            assert_eq!(lumen_v1_resume(ctx, middle, THROW, 0.0, &mut result), INVALID);
            // After clearing both user fields, only the suspended chain
            // keeps the two inner frames alive.
            for (record, child) in [(a, middle), (b, inner)] {
                assert_eq!(lumen_v1_record_set_ref(ctx, record, WORD, 1, ptr::null()), OK);
                lumen_v1_release(ctx, child);
            }
            assert_eq!(lumen_v1_poll(ctx), OK);
            assert_eq!(lumen_v1_resume(ctx, outer, NEXT, 4.0, &mut result), SUSPENDED);
            assert_eq!(result, 5.0);
            assert_eq!(lumen_v1_poll(ctx), OK);
            let status = lumen_v1_resume(ctx, outer, action, 6.0, &mut result);
            if action == THROW {
                assert_eq!(status, EXCEPTION);
                assert_eq!(result, 5.0);
                assert_eq!(lumen_v1_catch_f64(ctx, &mut result), OK);
                assert_eq!(result, 4.0);
            } else if action == CLOSE {
                assert_eq!(status, OK);
                assert_eq!((value(ctx, a), value(ctx, b), value(ctx, c)), (100.0, 100.0, 99.0));
            } else {
                assert_eq!(status, OK);
                assert_eq!(result, 32.0);
            }
            assert_eq!(lumen_v1_resume(ctx, outer, NEXT, 9.0, &mut result), INVALID);
            for h in [outer, a, b, c] { lumen_v1_release(ctx, h); }
            assert_eq!(lumen_v1_context_close(ctx), OK);
        }
    }
}

#[test]
fn tasks_start_eagerly_and_retain_rejections_until_observed() {
    unsafe {
        let ctx = lumen_v1_context_new(5, 2);
        let b = bank(ctx);
        let f = task(ctx, b, TASK, wait);
        assert_eq!(value(ctx, b), 12.0);
        let mut result = -83.0;
        assert_eq!(lumen_v1_task_result(ctx, f, &mut result), SUSPENDED);
        assert_eq!(result, -83.0);
        assert_eq!(lumen_v1_resume(ctx, f, THROW, 42.0, &mut result), OK);
        for _ in 0..2 {
            assert_eq!(lumen_v1_poll(ctx), OK);
            assert_eq!(lumen_v1_task_result(ctx, f, &mut result), EXCEPTION);
            assert_eq!(lumen_v1_catch_f64(ctx, &mut result), OK);
            assert_eq!(result, 42.0);
        }
        lumen_v1_release(ctx, f);
        assert_eq!(lumen_v1_take_error(ctx), 0);
        let unobserved = task(ctx, b, TASK, wait);
        assert_eq!(lumen_v1_resume(ctx, unobserved, THROW, 35.0, &mut result), OK);
        lumen_v1_release(ctx, unobserved);
        assert_eq!(lumen_v1_take_error(ctx), UNHANDLED);
        lumen_v1_release(ctx, b);
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}

#[test]
fn a_cyclic_saved_root_consumes_quota_until_collection() {
    unsafe {
        let ctx = lumen_v1_context_new(5, 2);
        assert_eq!(lumen_v1_frame_limit(ctx, 1), OK);
        let b = bank(ctx);
        let f = task(ctx, b, COROUTINE, leaf);
        assert_eq!(lumen_v1_record_set_ref(ctx, b, WORD, 1, f), OK);
        assert_eq!(lumen_v1_resume(ctx, f, NEXT, 0.0, &mut 0.0), SUSPENDED);
        assert_eq!(lumen_v1_frame_limit(ctx, 0), INVALID);
        lumen_v1_release(ctx, f);
        lumen_v1_release(ctx, b);
        let second = bank(ctx);
        let mut h = ptr::null();
        assert_eq!(lumen_v1_frame_new(ctx, second, GENERATOR, Some(leaf), &mut h), RESOURCE);
        assert!(h.is_null());
        assert_eq!(lumen_v1_take_error(ctx), FRAME_LIMIT);
        assert_eq!(lumen_v1_poll(ctx), OK);
        assert_eq!(lumen_v1_frame_new(ctx, second, GENERATOR, Some(leaf), &mut h), OK);
        lumen_v1_release(ctx, h);
        lumen_v1_release(ctx, second);
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}

#[cfg(feature = "aot-jobs")]
#[test]
fn promise_resolvers_never_run_jobs_inline_and_the_queue_is_bounded() {
    unsafe {
        let ctx = lumen_v1_context_new(10, 2);
        assert_eq!(lumen_v1_job_limit(ctx, 1), OK);
        let b = bank(ctx);
        let first = task(ctx, b, PROMISE, wait);
        let second = task(ctx, b, PROMISE, wait);
        let mut out = -1.0;
        let mut count = 0;
        assert_eq!(lumen_v1_resume(ctx, first, NEXT, 7.0, &mut out), INVALID);
        assert_eq!(lumen_v1_enqueue(ctx, first, NEXT, 7.0), OK);
        assert_eq!(lumen_v1_enqueue(ctx, first, NEXT, 8.0), INVALID);
        assert_eq!(lumen_v1_enqueue(ctx, second, NEXT, 9.0), RESOURCE);
        assert_eq!(lumen_v1_take_error(ctx), JOB_LIMIT);
        assert_eq!(lumen_v1_task_result(ctx, first, &mut out), SUSPENDED);
        assert_eq!(lumen_v1_poll_jobs(ctx, 0, &mut count), SUSPENDED);
        assert_eq!(count, 0);
        assert_eq!(lumen_v1_poll(ctx), OK);
        assert_eq!(lumen_v1_poll_jobs(ctx, 1, &mut count), OK);
        assert_eq!(count, 1);
        assert_eq!(lumen_v1_task_result(ctx, first, &mut out), OK);
        assert_eq!(out, 9.0);
        assert_eq!(lumen_v1_enqueue(ctx, second, NEXT, 9.0), OK);
        assert_eq!(lumen_v1_resume(ctx, second, CLOSE, 0.0, &mut out), OK);
        assert_eq!(lumen_v1_poll_jobs(ctx, 1, &mut count), OK);
        assert_eq!(count, 0);
        assert_eq!(value(ctx, b), 77.0);
        for h in [first, second, b] { lumen_v1_release(ctx, h); }
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}

#[test]
fn reading_the_parked_reason_does_not_drive_or_keep_a_borrow() {
    unsafe {
        let ctx = lumen_v1_context_new(4, 2);
        let b = bank(ctx);
        let f = task(ctx, b, COROUTINE, wait);
        let (mut reason, mut value) = (0, -1.0);
        assert_eq!(lumen_v1_paused(ctx, f, &mut reason, &mut value), INVALID);
        assert_eq!((reason, value), (0, -1.0));
        assert_eq!(lumen_v1_resume(ctx, f, NEXT, 0.0, &mut value), SUSPENDED);
        assert_eq!(lumen_v1_paused(ctx, f, &mut reason, &mut value), OK);
        assert_eq!((reason, value), (WAITING, 5.0));
        assert_eq!(lumen_v1_poll(ctx), OK);
        assert_eq!(lumen_v1_resume(ctx, f, NEXT, 7.0, &mut value), OK);
        assert_eq!(lumen_v1_paused(ctx, f, &mut reason, &mut value), INVALID);
        assert_eq!((reason, value), (WAITING, 9.0));
        lumen_v1_release(ctx, b);
        lumen_v1_release(ctx, f);
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}

#[test]
fn refused_frame_allocation_never_publishes_or_counts_a_frame() {
    unsafe {
        // The small record and larger suspended frame occupy different
        // heap classes. The only chunk is already committed to the record.
        let ctx = lumen_v1_context_new(4, 1);
        let b = bank(ctx);
        let mut h = ptr::null();
        assert_eq!(lumen_v1_frame_new(ctx, b, TASK, Some(wait), &mut h), RESOURCE);
        assert!(h.is_null());
        assert_eq!(lumen_v1_take_error(ctx), ALLOCATION);
        assert_eq!(value(ctx, b), 0.0);
        assert_eq!(lumen_v1_frame_limit(ctx, 0), OK);
        assert!((*ctx).frames.cleanup.get().is_none());
        lumen_v1_release(ctx, b);
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}

#[test]
fn short_and_full_banks_and_their_frames_fit_one_slab() {
    unsafe {
        let ctx = lumen_v1_context_new(4, 1);
        let mut a = ptr::null();
        let mut b = ptr::null();
        let large = Shape::new(1, Shape::MAX_FIELDS as u32, 1 << (Shape::MAX_FIELDS - 1)).unwrap().word();
        assert_eq!(lumen_v1_frame_bank(ctx, WORD, &mut a), OK);
        assert_eq!(lumen_v1_frame_bank(ctx, large, &mut b), OK);
        let child = task(ctx, a, COROUTINE, wait);
        let holder = task(ctx, b, COROUTINE, wait);
        assert_eq!(lumen_v1_record_set_ref(ctx, b, large, 15, child), OK);
        lumen_v1_release(ctx, child);
        lumen_v1_release(ctx, b);
        lumen_v1_release(ctx, a);
        assert_eq!(lumen_v1_poll(ctx), OK);
        assert_eq!((*ctx).heap.live_objects(), 4);
        assert_eq!((*ctx).heap.chunk_count(), 1);
        lumen_v1_release(ctx, holder);
        assert_eq!(lumen_v1_context_close(ctx), OK);
    }
}
