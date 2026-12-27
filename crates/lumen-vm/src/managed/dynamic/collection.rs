//! Allocation pressure in a running module, without explicit polls in the loop.
use super::*;
use crate::heap::CHUNK_BYTES;
use image::tests::with_budget;

// Even if every slot were the smallest one, the slab would fill before the object limit.
fn slab_capacity() -> u32 {
    (slab_budget(CHUNK_BYTES) / TABLE_SLOTS[0]) as u32
}

fn exercise_cycles(make: impl Fn(&Context) -> Value) {
    let slots = slab_capacity();
    with_budget(slots + 1, 1, |ctx| {
        let base = ctx.heap.live_objects();
        drop(make(ctx));
        assert!(ctx.heap.live_objects() > base, "the loop must leave cycles behind");
        for _ in 0..slots { drop(make(ctx)); }
        assert_eq!(ctx.pending.get(), 0);
        assert_eq!(ctx.poll(), OK);
        assert_eq!(ctx.heap.live_objects(), base);
    });
}

#[test]
fn slab_pressure_collects_cyclic_tables() {
    exercise_cycles(|ctx| {
        let table = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
        ctx.raw_set(&table, Value::int(0), table.clone()).unwrap();
        table
    });
}

#[test]
fn slab_pressure_collects_cyclic_lists() {
    exercise_cycles(|ctx| {
        let list = ctx.new_list(abi::LIST, vec![Value::NIL]).unwrap();
        ctx.raw_set(&list, Value::int(0), list.clone()).unwrap();
        list
    });
}

#[test]
fn slab_pressure_collects_closures_that_capture_their_own_cell() {
    exercise_cycles(|ctx| {
        let f = ctx.new_function(0, 1, ExtrasBox::default()).unwrap();
        let cell = ctx.object(Object::Cell(f.clone())).unwrap();
        f.change_function(|g| g.upvalues[0] = cell).unwrap();
        f
    });
}

#[test]
fn a_full_slab_refuses_live_cycles_then_retries_after_one_loses_its_root() {
    let slots = slab_capacity();
    with_budget(slots + 1, 1, |ctx| {
        let new = || ctx.new_table(Table::new(abi::OBJECT));
        let mut roots = Vec::new();
        let key = Value::int(0);
        let status = loop {
            let table = match new() {
                Ok(table) => table,
                Err(status) => break status,
            };
            assert!(roots.len() < slots as usize);
            ctx.raw_set(&table, key.clone(), table.clone()).unwrap();
            roots.push(table);
        };
        assert_eq!(status, RESOURCE);
        assert_eq!(ctx.pending.take(), ALLOCATION);
        let live = ctx.heap.live_objects();
        assert!(live <= i64::from(slots));
        drop(roots.pop().unwrap());
        assert_eq!(ctx.heap.live_objects(), live);
        let replacement = new().unwrap();
        assert_eq!(ctx.pending.get(), 0);
        assert_eq!(ctx.heap.live_objects(), live);
        assert!(ctx.raw_get(&replacement, &key).unwrap().is_none());
        for root in &roots { assert!(ctx.raw_get(root, &key).unwrap().unwrap().same(root)); }
    });
}

#[test]
fn pressure_during_a_payload_edit_waits_for_the_next_reservation() {
    with_budget(32, 2, |ctx| {
        let holder = ctx.object(Object::Cell(Value::NIL)).unwrap();
        let base = ctx.heap.live_objects();
        let cycle = ctx.object(Object::Cell(Value::NIL)).unwrap();
        ctx.write_cell(&cycle, cycle.clone()).unwrap();
        drop(cycle);

        let edit = holder.payload().unwrap().borrow_mut();
        ctx.pace(ctx.limits.1);
        assert_eq!(ctx.heap.live_objects(), base + 1);
        drop(edit);
        let another = ctx.new_table(Table::new(abi::OBJECT)).unwrap();
        assert_eq!(ctx.heap.live_objects(), base + 1);
        assert_eq!(ctx.pending.get(), 0);
        drop(another);
    });
}

#[test]
fn a_shared_payload_borrow_defers_a_due_collection_without_losing_the_slot() {
    with_budget(32, 2, |ctx| {
        let held = ctx.object(Object::Cell(Value::NIL)).unwrap();
        let base = ctx.heap.live_objects();
        let cycle = ctx.object(Object::Cell(Value::NIL)).unwrap();
        ctx.write_cell(&cycle, cycle.clone()).unwrap();
        drop(cycle);

        ctx.heap.set_due(0);
        let read = held.payload().unwrap().borrow();
        let more = ctx.object(Object::Cell(Value::NIL)).unwrap();
        assert_eq!(ctx.heap.live_objects(), base + 2);
        assert!(ctx.heap.counters().left() <= 0);
        drop(read);
        drop(more);
        drop(ctx.object(Object::Cell(Value::NIL)).unwrap());
        assert_eq!(ctx.heap.live_objects(), base);
        assert_eq!(ctx.pending.get(), 0);
    });
}

#[test]
fn slab_growth_collects_cycles_before_either_limit_is_close() {
    // Both limits allow all iterations to stay live. The cells own no outside storage.
    with_budget(65_536, (16 << 20) / CHUNK_BYTES as u32, |ctx| {
        let base = ctx.heap.live_objects();
        let cycle = || {
            let cell = ctx.object(Object::Cell(Value::NIL)).unwrap();
            ctx.write_cell(&cell, cell.clone()).unwrap();
        };
        for _ in base..Context::MIN_GROWTH { cycle(); }
        let warm = ctx.heap.chunk_count();
        assert!(warm > 1);
        cycle();
        assert_eq!(ctx.heap.live_objects(), base + 1);
        assert_eq!(ctx.heap.chunk_count(), warm);
        for _ in 0..3 * Context::MIN_GROWTH { cycle(); }
        assert_eq!(ctx.heap.live_objects(), base + 1);
        assert_eq!(ctx.pending.get(), 0);
    });
}

#[test]
fn growth_does_not_raise_the_ceiling_or_leave_old_cycles_behind() {
    with_budget(16_384, (8 << 20) / CHUNK_BYTES as u32, |ctx| {
        let base = ctx.heap.live_objects();
        let cell = || ctx.object(Object::Cell(Value::NIL)).unwrap();
        let mut roots = (0..Context::MIN_GROWTH / 4).map(|_| cell()).collect::<Vec<_>>();
        let old = roots.last().unwrap();
        ctx.write_cell(old, old.clone()).unwrap();
        let fill = || {
            let left = ctx.heap.counters().left();
            for _ in 0..left {
                let cycle = cell();
                ctx.write_cell(&cycle, cycle.clone()).unwrap();
            }
            assert_eq!(ctx.heap.counters().left(), 0);
        };
        fill();
        drop(cell());
        drop(roots.pop());
        let live = base + roots.len() as i64;
        for _ in 0..3 {
            fill();
            drop(cell());
            assert_eq!(ctx.heap.live_objects(), live + 1);
            assert_eq!(ctx.heap.counters().left(), Context::MIN_GROWTH);
        }
        fill();
        drop(cell());
        assert_eq!(ctx.heap.live_objects(), live);
        // A slot refusal on the first attempt after a recent pass must still
        // reclaim a cycle made entirely from prior survivors.
        let old = roots.pop().unwrap();
        ctx.write_cell(&old, old.clone()).unwrap();
        drop(old);
        fill();
        let mut calls = 0;
        let result = ctx.reserve_slot(|| {
            calls += 1;
            if ctx.heap.live_objects() == live { Err(crate::heap::SlabError::Limit) } else { Ok(()) }
        });
        assert_eq!((calls, result), (2, Ok(())));
        assert_eq!(ctx.heap.live_objects(), live - 1);
        assert_eq!(ctx.pending.get(), 0);
    });
}

#[test]
fn recent_passes_bound_old_cycles_through_stable_and_growing_populations() {
    with_budget(32_768, (16 << 20) / CHUNK_BYTES as u32, |ctx| {
        let base = ctx.heap.live_objects();
        let cell = || ctx.object(Object::Cell(Value::NIL)).unwrap();
        let mut roots = (0..Context::MIN_GROWTH + 128).map(|_| cell()).collect::<Vec<_>>();
        assert_eq!(ctx.poll(), OK);
        let mut recent = 0;
        for growth in [0, 64] {
            for _ in 0..24 {
                let ceiling = ctx.heap.live_objects() + ctx.heap.counters().left();
                let old = roots.remove(0);
                let young = cell();
                // A plain cell store has no remembered set. The edge from a
                // survivor must still protect the new cell during a short pass.
                ctx.write_cell(&young, old.clone()).unwrap();
                ctx.write_cell(&old, young).unwrap();
                for _ in 0..=growth { roots.push(cell()); }
                for _ in 0..ctx.heap.counters().left() {
                    let garbage = cell();
                    ctx.write_cell(&garbage, garbage.clone()).unwrap();
                }
                assert_eq!(ctx.heap.live_objects(), ceiling);
                let short = ctx.recent.get() != 0;
                drop(cell());
                assert!(ctx.read_cell(&ctx.read_cell(&old).unwrap()).unwrap().same(&old));
                let live = base + roots.len() as i64 + 2;
                if short {
                    recent += 1;
                    assert_eq!(ctx.heap.live_objects() + ctx.heap.counters().left(), ceiling);
                    assert!(ctx.heap.live_objects() <= live + 6);
                } else {
                    assert_eq!(ctx.heap.live_objects(), live);
                }
                // The pair is now a cycle with no external owner.
                drop(old);
            }
        }
        assert!(recent >= 24);
        assert_eq!(ctx.poll(), OK);
        assert_eq!(ctx.heap.live_objects(), base + roots.len() as i64);
        assert_eq!(ctx.pending.get(), 0);
    });
}

#[test]
fn backing_storage_retries_once_with_no_stale_allocation_error() {
    with_budget(32, 2, |ctx| {
        let base = ctx.heap.live_objects();
        let cycle = ctx.object(Object::Cell(Value::NIL)).unwrap();
        ctx.write_cell(&cycle, cycle.clone()).unwrap();
        drop(cycle);
        let mut calls = 0;
        let result = ctx.try_storage(|| {
            calls += 1;
            (ctx.heap.live_objects() == base).then_some(42)
        });
        assert_eq!(calls, 2);
        assert_eq!(result, Ok(42));
        assert_eq!(ctx.pending.get(), 0);

        let mut calls = 0;
        let result = ctx.try_storage(|| { calls += 1; None::<()> });
        assert_eq!(calls, 2);
        assert_eq!(result, Err(RESOURCE));
        assert_eq!(ctx.pending.take(), ALLOCATION);
    });
}

#[test]
fn vector_reservation_preserves_the_contents_across_a_failed_retry() {
    with_budget(32, 2, |ctx| {
        let held = ctx.object(Object::Cell(Value::NIL)).unwrap();
        let base = ctx.heap.live_objects();
        let cycle = ctx.object(Object::Cell(Value::NIL)).unwrap();
        ctx.write_cell(&cycle, cycle.clone()).unwrap();
        drop(cycle);

        let mut items = Vec::with_capacity(2);
        ctx.push(&mut items, held.clone()).unwrap();
        assert_eq!(ctx.heap.live_objects(), base + 1);
        assert_eq!(library::reserve(ctx, &mut items, usize::MAX), Err(RESOURCE));
        assert_eq!(ctx.pending.take(), ALLOCATION);
        assert_eq!(ctx.heap.live_objects(), base);
        assert_eq!(items.len(), 1);
        assert!(items[0].same(&held));
        ctx.push(&mut items, Value::NIL).unwrap();
        assert_eq!(items.len(), 2);
    });
}

#[test]
fn a_failed_reservation_under_a_borrow_cannot_replay_an_edit() {
    with_budget(32, 2, |ctx| {
        let holder = ctx.object(Object::Cell(Value::NIL)).unwrap();
        let base = ctx.heap.live_objects();
        let cycle = ctx.object(Object::Cell(Value::NIL)).unwrap();
        ctx.write_cell(&cycle, cycle.clone()).unwrap();
        drop(cycle);
        let edit = holder.payload().unwrap().borrow_mut();
        let mut calls = 0;
        let result = ctx.try_storage(|| { calls += 1; None::<()> });
        assert_eq!(calls, 1);
        assert_eq!(result, Err(RESOURCE));
        assert_eq!(ctx.pending.take(), ALLOCATION);
        assert_eq!(ctx.heap.live_objects(), base + 1);
        drop(edit);
        drop(ctx.object(Object::Cell(Value::NIL)).unwrap());
        assert_eq!(ctx.heap.live_objects(), base);
        assert_eq!(ctx.pending.get(), 0);
    });
}

#[test]
fn the_next_growth_interval_tracks_survivors_and_respects_the_object_limit() {
    with_budget(13_000, 256, |ctx| {
        let base = ctx.heap.live_objects();
        let roots = (0..5_000).map(|_| ctx.object(Object::Cell(Value::NIL)).unwrap()).collect::<Vec<_>>();
        assert_eq!(ctx.poll(), OK);
        let live = base + roots.len() as i64;
        assert_eq!(ctx.heap.counters().left(), live);
        let more = (0..2_000).map(|_| ctx.object(Object::Cell(Value::NIL)).unwrap()).collect::<Vec<_>>();
        assert_eq!(ctx.poll(), OK);
        assert_eq!(ctx.heap.counters().left(), 13_000 - live - more.len() as i64);
    });
}
