use super::*;
use crate::collect::{collect, NoHost};
use crate::heap::{GcScratch, WeakGc};
use alloc::boxed::Box;
use std::cell::Cell;

#[derive(Default)]
struct Link<const ONE_HEAP: bool = true> {
    scratch: GcScratch,
    // A boolean marks a counted weak edge.
    edges: Vec<(bool, Gc<Self>)>,
    entries: Vec<(Gc<Self>, Gc<Self>)>,
    traces: Cell<usize>,
}

// SAFETY: a bare box with the declared scratch and only counted edges.
unsafe impl<const ONE_HEAP: bool> GcPayload for Link<ONE_HEAP> {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Self, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        self.traces.set(self.traces.get() + 1);
        let bound = self.trace_bound();
        let end = bound.min(from.saturating_add(limit));
        let split = self.edges.len();
        for (weak, target) in &self.edges[from.min(end).min(split)..end.min(split)] {
            if *weak {
                v.weak(target);
            } else {
                v.strong(target);
            }
        }
        for (key, value) in &self.entries[from.min(end).saturating_sub(split)..end.saturating_sub(split)] {
            v.weak(key);
            v.guarded(value, key);
        }
        (end < bound).then_some(end)
    }

    fn clear(&mut self) {
        self.edges.clear();
        self.entries.clear();
    }

    fn sweep_weak(&mut self, mut dead: impl FnMut(&GcBox<Self>) -> bool) {
        self.edges.retain(|(weak, target)| !weak || !dead(target));
        self.entries.retain(|(key, _)| !dead(key));
    }
}

// SAFETY: every edge above owns a Gc. No external graph or host state.
unsafe impl<const ONE_HEAP: bool> Counted for Link<ONE_HEAP> {
    const ONE_HEAP: bool = ONE_HEAP;

    fn trace_bound(&self) -> usize {
        self.edges.len() + self.entries.len()
    }
}

fn heap() -> Box<Heap<Link>> { heap_of() }

fn heap_of<const ONE_HEAP: bool>() -> Box<Heap<Link<ONE_HEAP>>> {
    // SAFETY: pinned by the Box before allocating.
    Box::new(unsafe { Heap::new() })
}

fn cycle<const ONE_HEAP: bool>(h: &Heap<Link<ONE_HEAP>>) -> Gc<Link<ONE_HEAP>> {
    let a = h.alloc_box(Link::default());
    a.borrow_mut().edges.push((false, a.clone()));
    a
}

fn assert_clean<const ONE_HEAP: bool>(h: &Heap<Link<ONE_HEAP>>) {
    h.for_each_live_gc(|g| {
        assert!(!g.gc_marked() && !g.gc_in_set());
        assert_eq!(g.gc_refs(), 0);
    });
}

#[test]
fn bulk_release_reuses_swept_slots_without_reusing_a_weak_handle() {
    use crate::heap::{CHUNK_BYTES, SLOTS_OFF};
    let h = heap();
    let per_chunk = (CHUNK_BYTES - SLOTS_OFF) / <Link>::SLOT_SIZES[0];
    let chunks = 512usize.div_ceil(per_chunk);
    let count = chunks * per_chunk;
    let limit = chunks * CHUNK_BYTES;
    let mut gc = Workspace::fixed(count * size_of::<Gc<Link>>()).unwrap();
    let mut short = Workspace::fixed((count - 1) * size_of::<Gc<Link>>()).unwrap();
    let make = || {
        let link = h.try_alloc_box(Link::default(), limit).unwrap();
        link.borrow_mut().edges.push((false, link.clone()));
        link
    };
    for _ in 0..2 {
        let first = make();
        let weak = Gc::downgrade(&first);
        drop(first);
        for _ in 1..count { drop(make()); }
        assert!(h.try_alloc_box(Link::default(), limit).is_err());
        assert_eq!(short.collect(&h).err(), Some(WorkspaceError::Full));
        assert!(weak.upgrade().is_some());
        assert_eq!(gc.collect(&h).unwrap().garbage, count);
        assert!(weak.upgrade().is_none());
        let mut live: Vec<_> = (1..count).map(|_| h.try_alloc_box(Link::default(), limit).unwrap()).collect();
        assert!(h.try_alloc_box(Link::default(), limit).is_err());
        drop(weak);
        live.push(h.try_alloc_box(Link::default(), limit).unwrap());
        assert_eq!(gc.collect(&h).unwrap().marked, count);
        drop(live);
        assert_eq!(h.live_objects(), 0);
    }
}

#[test]
fn guarded_values_reach_a_fixpoint_without_rooting_their_own_keys() {
    for mode in 0..3 {
        let h = heap();
        let holder = h.alloc_box(Link::default());
        let root = cycle(&h);
        let key = cycle(&h);
        let bridge = cycle(&h);
        let value = cycle(&h);
        bridge.borrow_mut().edges.push((false, key.clone()));
        value.borrow_mut().edges.push((false, root.clone()));
        // The second entry reaches the first key through a strong edge.
        holder.borrow_mut().entries.extend([(key, value), (root.clone(), bridge)]);
        let mut gc = Workspace::fixed(5 * std::mem::size_of::<Gc<Link>>()).unwrap();
        let mut pass = || match mode {
            0 => collect(&h, &mut NoHost),
            1 => gc.collect(&h).unwrap(),
            _ => loop {
                if let Some(stats) = gc.step(&h, 1).unwrap() { break stats; }
            },
        };
        let live = pass();
        assert_eq!((live.marked, live.garbage), (5, 0));
        assert_eq!(holder.borrow().entries.len(), 2);
        drop(root);
        let dead = pass();
        assert_eq!((dead.marked, dead.garbage), (1, 4));
        assert!(holder.borrow().entries.is_empty());
        assert_clean(&h);
    }
}

#[test]
fn ordinary_and_pending_weak_holders_are_both_swept_after_marking() {
    let h = heap();
    let root = cycle(&h);
    let key = cycle(&h);
    let bridge = cycle(&h);
    let value = cycle(&h);
    let dead_key = cycle(&h);
    let dead_value = cycle(&h);
    let holders = [cycle(&h), cycle(&h), cycle(&h), cycle(&h)];
    // The bridge unlocks a guard in another holder. One holder never
    // resolves and another has only weak edges alongside its self-edge.
    bridge.borrow_mut().edges.push((false, key.clone()));
    holders[0].borrow_mut().entries.push((root.clone(), bridge));
    holders[1].borrow_mut().entries.push((key, value.clone()));
    holders[2].borrow_mut().entries.push((dead_key.clone(), dead_value));
    holders[3].borrow_mut().edges.push((true, value));
    for holder in &holders { holder.borrow_mut().edges.push((true, dead_key.clone())); }
    drop(dead_key);
    let mut gc = Workspace::fixed(10 * size_of::<Gc<Link>>()).unwrap();
    let mut pass = || gc.collect_reserved(&h, false, |_| false, |_, _| false).unwrap().unwrap();
    let live = pass();
    assert_eq!((live.marked, live.garbage), (8, 2));
    assert_eq!(holders.each_ref().map(|g| g.borrow().entries.len()), [1, 1, 0, 0]);
    assert_eq!(holders.each_ref().map(|g| g.borrow().edges.len()), [1, 1, 1, 2]);
    assert_clean(&h);
    drop(root);
    let dead = pass();
    assert_eq!((dead.marked, dead.garbage), (4, 4));
    assert!(holders.iter().all(|g| g.borrow().entries.is_empty() && g.borrow().edges.len() == 1));
    assert_clean(&h);
    drop(holders);
    assert_eq!(pass().garbage, 4);
}

#[test]
fn a_dead_guard_is_swept_even_when_its_value_has_an_external_owner() {
    let h = heap();
    let holder = h.alloc_box(Link::default());
    let value = cycle(&h);
    holder.borrow_mut().entries.push((cycle(&h), value.clone()));
    let mut gc = Workspace::default();
    assert_eq!(gc.collect(&h).unwrap().garbage, 1);
    assert!(holder.borrow().entries.is_empty());
    drop(value);
    assert_eq!(gc.collect(&h).unwrap().garbage, 1);
    assert_clean(&h);
}

#[test]
fn weak_self_edge_survives_sweeping_other_targets() {
    let h = heap();
    let holder = h.alloc_box(Link::default());
    let mut gc = Workspace::default();
    holder.borrow_mut().edges.push((true, holder.clone()));
    for compact in [false, true] {
        holder.borrow_mut().edges.push((true, cycle(&h)));
        let stats = if compact {
            gc.collect(&h).unwrap()
        } else {
            collect(&h, &mut NoHost)
        };
        assert_eq!((stats.marked, stats.garbage), (1, 1));
        let value = holder.borrow();
        assert_eq!(value.edges.len(), 1);
        assert!(Gc::ptr_eq(&value.edges[0].1, &holder));
    }
    drop(holder);
    assert_eq!(gc.collect(&h).unwrap().garbage, 1);
}

#[test]
fn a_busy_candidate_is_not_traced_and_releases_the_prefix() {
    let h = heap();
    for _ in 0..3 { drop(cycle(&h)); }
    let mut order = Vec::new();
    h.for_each_live_gc(|node| order.push(node.clone()));
    let mut gc = Workspace::default();
    let edit = order[1].borrow_mut();
    assert!(gc.collect_untrimmed(&h, |node| Gc::ptr_eq(node, &order[1]), |_, _| false).is_none());
    drop(edit);
    for node in &order {
        assert_eq!(Gc::strong_count(node), 2);
    }
    assert_eq!(order[1].borrow().traces.get(), 0);
    drop(order);
    assert_eq!(gc.step(&h, usize::MAX).unwrap().unwrap().garbage, 3);
    assert_clean(&h);
}

#[test]
fn reserved_trials_defer_edits_and_reclaim_cycles_without_growing() {
    let h = heap();
    let root = cycle(&h);
    drop(cycle(&h));
    let bytes = 2 * size_of::<Gc<Link>>();
    let mut gc = Workspace::fixed(bytes).unwrap();
    let capacity = gc.capacity_bytes();
    let edit = root.borrow_mut();
    for recent in [false, true] {
        assert!(gc.collect_reserved(&h, recent, |n| Gc::ptr_eq(n, &root), |_, _| false).is_none());
    }
    drop(edit);
    let pass = |gc: &mut Workspace<Link>, recent| gc.collect_reserved(&h, recent, |_| false, |_, _| false).unwrap();
    let stats = pass(&mut gc, true).unwrap();
    assert_eq!((stats.marked, stats.garbage), (1, 1));
    let before = root.borrow().traces.get();
    drop(cycle(&h));
    assert_eq!(pass(&mut gc, true).unwrap().garbage, 1);
    assert_eq!(root.borrow().traces.get(), before);
    drop(cycle(&h));
    drop(cycle(&h));
    assert_eq!(pass(&mut gc, false), Err(WorkspaceError::Full));
    assert_clean(&h);
    assert_eq!(gc.capacity_bytes(), capacity);
    drop(root);
    assert_eq!(Workspace::default().collect(&h).unwrap().garbage, 3);
    assert_clean(&h);
}

#[test]
fn recent_trials_skip_old_edges_but_count_new_stores_as_roots() {
    let h = heap();
    let old = cycle(&h);
    let mut gc = Workspace::fixed(3 * size_of::<Gc<Link>>()).unwrap();
    assert_eq!(gc.collect(&h).unwrap().marked, 1);
    let traces = old.borrow().traces.get();
    let new = cycle(&h);
    let weak = Gc::downgrade(&new);
    old.borrow_mut().edges.push((false, new));
    drop(cycle(&h));

    let mut small = Workspace::fixed(size_of::<Gc<Link>>()).unwrap();
    assert_eq!(small.collect_since(&h, true, |_| false, |_, _| false), Some(Err(WorkspaceError::Full)));
    assert_clean(&h);
    let trial = |gc: &mut Workspace<Link>| gc.collect_since(&h, true, |_| false, |_, _| false).unwrap().unwrap();
    assert_eq!(trial(&mut gc).garbage, 1);
    assert_eq!(old.borrow().traces.get(), traces);
    assert!(weak.upgrade().is_some());
    drop(old.borrow_mut().edges.pop());
    assert_eq!(trial(&mut gc).garbage, 1);
    assert!(weak.upgrade().is_none());
    assert_eq!(old.borrow().traces.get(), traces);
    // Even an omitted holder must pass the borrow check.
    let edit = old.borrow_mut();
    assert!(gc.collect_since(&h, true, |node| Gc::ptr_eq(node, &old), |_, _| false).is_none());
    drop(edit);
    drop(old);
    assert_eq!(gc.collect(&h).unwrap().garbage, 1);
}

#[test]
fn every_claim_can_be_followed_by_a_refused_and_a_full_collection() {
    let h = heap();
    let anchor = h.alloc_box(Link::default());
    let mut small = Workspace::fixed(size_of::<Gc<Link>>()).unwrap();
    let mut full = Workspace::fixed(3 * size_of::<Gc<Link>>()).unwrap();
    for _ in 0..64 {
        let a = cycle(&h);
        let weak = Gc::downgrade(&a);
        drop(a);
        assert!(matches!(small.collect(&h), Err(WorkspaceError::Full)));
        assert!(weak.upgrade().is_some());
        assert_eq!(full.collect(&h).unwrap().garbage, 1);
        assert!(weak.upgrade().is_none());
        drop(weak);
        assert_eq!(h.live_objects(), 1);
        assert_clean(&h);
    }
    assert_eq!(Gc::strong_count(&anchor), 1);
}

#[test]
fn insufficient_workspace_never_clears_a_partial_graph() {
    let h = heap();
    let holder = cycle(&h);
    holder.borrow_mut().edges.push((true, cycle(&h)));
    let mut tiny = Workspace::fixed(std::mem::size_of::<Gc<Link>>()).unwrap();
    let before = Gc::strong_count(&holder);
    assert_eq!(tiny.collect(&h), Err(WorkspaceError::Full));
    assert_clean(&h);
    assert_eq!(Gc::strong_count(&holder), before);
    assert_eq!(holder.borrow().edges.len(), 2);
    assert_eq!(h.live_objects(), 2);
    assert_eq!(tiny.step(&h, usize::MAX), Err(WorkspaceError::Full));
    assert_clean(&h);
    assert_eq!(holder.borrow().edges.len(), 2);
    let mut room = Workspace::fixed(2 * std::mem::size_of::<Gc<Link>>()).unwrap();
    let capacity = room.capacity_bytes();
    let stats = room.collect(&h).unwrap();
    assert_eq!((stats.marked, stats.garbage), (1, 1));
    assert_eq!(holder.borrow().edges.len(), 1);
    drop(holder);
    assert_eq!(room.collect(&h).unwrap().garbage, 1);
    assert_eq!(room.capacity_bytes(), capacity);
    assert_eq!(h.live_objects(), 0);
}

#[test]
fn work_really_slices_wide_traces_and_does_not_pin_slots() {
    let h = heap();
    let holder = h.alloc_box(Link::default());
    let leaf = h.alloc_box(Link::default());
    let weak = Gc::downgrade(&leaf);
    holder.borrow_mut().edges = vec![(false, leaf); TRACE_BATCH * 3];
    let mut w = Workspace::default();
    assert!(w.step(&h, 0).unwrap().is_none());
    assert_eq!(holder.borrow().traces.get(), 0);
    for calls in 1..=2 {
        assert!(w.step(&h, 1).unwrap().is_none());
        assert_eq!(holder.borrow().traces.get(), calls);
    }
    holder.borrow_mut().edges.clear();
    assert!(weak.upgrade().is_none());
    drop((weak, holder));
    h.release_unused();
    assert_eq!(h.chunk_count(), 0);
    let replacement = cycle(&h);
    let stats = w.step(&h, usize::MAX).unwrap().unwrap();
    assert_eq!((stats.marked, stats.garbage), (1, 0));
    assert_eq!(replacement.borrow().edges.len(), 1);
    assert_clean(&h);
    drop(replacement);
    assert_eq!(w.collect(&h).unwrap().garbage, 1);
}

#[test]
fn continuously_growing_holder_cannot_stall_a_pass() {
    let h = heap();
    let holder = h.alloc_box(Link::default());
    let live = cycle(&h);
    let mut workspace = Workspace::default();
    let mut complete = false;
    for _ in 0..64 {
        holder
            .borrow_mut()
            .edges
            .extend((0..TRACE_BATCH + 1).map(|_| (false, live.clone())));
        if let Some(stats) = workspace.step(&h, 1).unwrap() {
            assert_eq!(stats.marked, 2);
            assert_eq!(stats.garbage, 0);
            complete = true;
            break;
        }
    }
    assert!(complete);
    drop((holder, live));
    assert_eq!(workspace.collect(&h).unwrap().garbage, 1);
}

#[test]
fn panic_does_not_consume_a_fixed_workspace_or_leave_a_hold() {
    let h = heap();
    let root = cycle(&h);
    let bytes = std::mem::size_of::<Gc<Link>>();
    let mut w = Workspace::fixed(bytes).unwrap();
    let guard = root.borrow_mut();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.collect(&h)));
    assert!(result.is_err());
    drop(guard);
    assert_eq!(w.capacity_bytes(), bytes);
    assert_eq!(Gc::strong_count(&root), 2);
    assert_eq!(w.step(&h, usize::MAX).unwrap().unwrap().marked, 1);
    assert_clean(&h);
    drop(root);
    assert_eq!(w.collect(&h).unwrap().garbage, 1);
}

#[test]
fn stale_estimate_cannot_clear_a_new_native_root_or_a_new_store() {
    for native in [true, false] {
        let h = heap();
        let root = h.alloc_box(Link::default());
        let target = cycle(&h);
        let watch = Gc::downgrade(&target);
        drop(target);
        let mut w = Workspace::default();
        // Wait until the root has been traced and will be excluded.
        while !root.gc_in_set() {
            assert!(w.step(&h, 1).unwrap().is_none());
        }
        let mut kept = watch.upgrade();
        if !native {
            root.borrow_mut().edges.push((false, kept.take().unwrap()));
        }
        let stats = w.step(&h, usize::MAX).unwrap().unwrap();
        assert_eq!((stats.marked, stats.garbage), (2, 0));
        assert_eq!(watch.upgrade().unwrap().borrow().edges.len(), 1);
        assert_clean(&h);
        drop((root, kept));
        assert_eq!(w.collect(&h).unwrap().garbage, 1);
        assert!(watch.upgrade().is_none());
    }
}

#[test]
fn a_full_collection_or_transfer_invalidates_partial_counts() {
    let a = heap();
    let b = heap();
    let kept = cycle(&a);
    let mut w = Workspace::default();
    assert_eq!(w.step(&a, 1).unwrap(), None);
    assert_eq!(kept.gc_refs(), 1);
    assert_eq!(collect(&a, &mut NoHost).marked, 1);
    assert_clean(&a);
    assert_eq!(w.step(&a, 1).unwrap(), None);
    drop(cycle(&b));
    assert_eq!(w.step(&b, 1).unwrap(), None);
    a.absorb(&b);
    assert_clean(&a);
    assert_eq!(w.step(&a, usize::MAX).unwrap().unwrap().garbage, 1);
    drop(kept);
    assert_eq!(w.collect(&a).unwrap().garbage, 1);
}

#[test]
fn a_step_can_collect_with_storage_for_just_the_suspects() {
    let h = heap();
    let roots: Vec<_> = (0..100).map(|_| h.alloc_box(Link::default())).collect();
    drop(cycle(&h));
    let mut w = Workspace::fixed(std::mem::size_of::<Gc<Link>>()).unwrap();
    let stats = w.step(&h, usize::MAX).unwrap().unwrap();
    assert_eq!((stats.marked, stats.garbage), (100, 1));
    assert_clean(&h);
    drop(roots);
    assert_eq!(h.live_objects(), 0);
}

#[test]
fn reverse_chain_only_needs_workspace_for_unreachable_boxes() {
    // Following edges in allocation order alone would mark at most one
    // extra link per pass. Include a dead cycle and just one spare handle.
    let h = heap();
    let slots =
        (crate::heap::CHUNK_BYTES - crate::heap::SLOTS_OFF) / std::mem::size_of::<GcBox<Link>>();
    let live = slots + 16;
    let mut tail = h.alloc_box(Link::default());
    for _ in 1..live {
        let next = h.alloc_box(Link::default());
        next.borrow_mut().edges.push((false, tail));
        tail = next;
    }
    // A trim must not move the partial last chunk before the full one.
    h.trim(0);
    drop(cycle(&h));
    let mut w = Workspace::fixed(std::mem::size_of::<Gc<Link>>()).unwrap();
    let stats = loop {
        if let Some(stats) = w.step(&h, 7).unwrap() {
            break stats;
        }
    };
    assert_eq!((stats.marked, stats.garbage), (live, 1));
    assert_clean(&h);
    drop(tail);
    assert_eq!(h.live_objects(), 0);
}

#[test]
fn mutating_graph_preserves_every_current_strong_path() {
    // Take a snapshot of addresses and strong edges only. Holding any extra
    // Gc across a poll could mask the very bug this test is looking for.
    fn reachable(roots: &[Gc<Link>]) -> alloc::collections::BTreeMap<usize, Vec<usize>> {
        let mut graph = alloc::collections::BTreeMap::new();
        let mut work = roots.to_vec();
        while let Some(node) = work.pop() {
            let key = Gc::as_ptr(&node) as usize;
            if graph.contains_key(&key) {
                continue;
            }
            let mut edges = Vec::new();
            for (weak, target) in &node.borrow().edges {
                if !weak {
                    edges.push(Gc::as_ptr(target) as usize);
                    work.push(target.clone());
                }
            }
            graph.insert(key, edges);
        }
        graph
    }

    let h = heap();
    let mut w = Workspace::default();
    let mut rng = 537u32;
    let mut next = || {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        (rng >> 8) as usize
    };
    let mut roots: Vec<_> = (0..20).map(|_| cycle(&h)).collect();
    let mut handles: Vec<_> = roots.iter().map(Gc::downgrade).collect();
    let mut collections = 0;
    for turn in 0..2048 {
        let i = next() % roots.len();
        match next() % 6 {
            0 => {
                let fresh = cycle(&h);
                handles.push(Gc::downgrade(&fresh));
                roots[i] = fresh;
            }
            1 => {
                if let Some(new_root) = handles[next() % handles.len()].upgrade() {
                    roots[i] = new_root;
                }
            }
            2 => roots[i].borrow_mut().edges.truncate(next() % 3),
            3 => h.trim(0),
            _ => {
                let other = roots[next() % roots.len()].clone();
                roots[i].borrow_mut().edges.push((next() % 3 == 0, other));
            }
        }
        let before = reachable(&roots);
        if w.step(&h, 1 + next() % 16).unwrap().is_some() {
            assert_clean(&h);
            collections += 1;
            handles.retain(|handle| handle.upgrade().is_some());
        }
        assert_eq!(reachable(&roots), before, "poll {turn}");
    }
    assert!(collections > 20);
    drop((roots, handles));
    w.collect(&h).unwrap();
    assert_eq!(h.live_objects(), 0);
}

#[test]
fn deterministic_graphs_match_the_general_collector() {
    // Compare strong cycles, dead weak entries and survivors on identical graphs.
    fn run<const ONE_HEAP: bool>(seed: u32, mode: u8) -> (Stats, Vec<Option<usize>>) {
        let mut rng = seed;
        let mut next = || {
            rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
            (rng >> 8) as usize
        };
        let h = heap_of::<ONE_HEAP>();
        let mut nodes: Vec<_> = (0..80).map(|_| h.alloc_box(Link::default())).collect();
        let watches: Vec<WeakGc<Link<ONE_HEAP>>> = nodes.iter().map(Gc::downgrade).collect();
        for n in &nodes {
            for _ in 0..next() % 6 {
                let edge = (next() % 4 == 0, nodes[next() % nodes.len()].clone());
                n.borrow_mut().edges.push(edge);
            }
        }
        nodes.truncate(next() % 9);
        let mut w = Workspace::default();
        let stats = match mode {
            0 => collect(&h, &mut NoHost),
            1 => w.collect(&h).unwrap(),
            _ => loop {
                if let Some(stats) = w.step(&h, 1 + next() % 7).unwrap() {
                    break stats;
                }
            },
        };
        assert_clean(&h);
        let result = watches
            .iter()
            .map(|g| g.upgrade().map(|g| g.borrow().edges.len()))
            .collect();
        drop(nodes);
        collect(&h, &mut NoHost);
        assert_eq!(h.live_objects(), 0);
        (stats, result)
    }
    for seed in 0..128 {
        let reference = run::<true>(seed, 0);
        assert_eq!(run::<true>(seed, 1), reference, "full, seed {seed}");
        assert_eq!(run::<true>(seed, 2), reference, "stepped, seed {seed}");
        assert_eq!(run::<false>(seed, 1), reference, "full, of many heaps, seed {seed}");
    }
}

#[test]
fn a_box_that_only_another_heap_refers_to_stays() {
    let (ours, theirs) = (heap_of::<false>(), heap_of::<false>());
    let mut gc = Workspace::default();
    let holder = ours.alloc_box(Link::default());
    let seen = {
        let outer = cycle(&theirs);
        let inner = theirs.alloc_box(Link::default());
        outer.borrow_mut().edges.push((false, inner.clone()));
        holder.borrow_mut().edges.push((false, outer));
        Gc::downgrade(&inner)
    };
    for turn in 0..6 {
        for heap in [&ours, &theirs] {
            let stats = if turn % 2 == 0 { gc.collect(heap).unwrap() } else {
                loop {
                    if let Some(stats) = gc.step(heap, 1).unwrap() { break stats; }
                }
            };
            assert_eq!(stats.garbage, 0, "turn {turn}");
        }
        assert!(seen.upgrade().is_some());
    }
    drop(holder);
    gc.collect(&ours).unwrap();
    gc.collect(&theirs).unwrap();
    assert_eq!((ours.live_objects(), theirs.live_objects()), (0, 0));
}

// SAFETY: nothing but the counted handles in a payload keeps its boxes alive.
unsafe impl Counted for super::super::plain::Plain {
    const ONE_HEAP: bool = true;
}

#[test]
fn survivors_and_garbage_are_settled_in_one_go() {
    let (mut n, mut full, mut recent) = (0, Workspace::default(), Workspace::default());
    super::super::plain::change_at_random(
        |_| (),
        |heap| {
            n += 1;
            if n % 1_000 == 0 {
                recent.collect_since(heap, n % 4_000 != 0, |_| false, |_, _| false).unwrap().unwrap();
            }
        },
        |heap| drop(full.collect(heap).unwrap()),
    );
}

#[test]
fn replacing_a_weak_key_during_a_probe_keeps_only_the_current_pair() {
    for late_root in [false, true] {
        for during_count in [false, true] {
            replace_weak_key(late_root, during_count);
        }
    }
}

fn replace_weak_key(late_root: bool, during_count: bool) {
    let h = heap();
    let holder = h.alloc_box(Link::default());
    let old_key = cycle(&h);
    let old_value = cycle(&h);
    let new_key = cycle(&h);
    let new_value = cycle(&h);
    let before = [Gc::downgrade(&old_key), Gc::downgrade(&old_value)];
    let after = [Gc::downgrade(&new_key), Gc::downgrade(&new_value)];
    holder.borrow_mut().entries.push((old_key, old_value));
    drop((new_key, new_value));
    let mut w = Workspace::fixed(5 * size_of::<Gc<Link>>()).unwrap();
    let capacity = w.capacity_bytes();
    // Change the graph either after counting the holder or after tracing
    // it. Nothing holds either pair alive outside the graph yet.
    let seen = || if during_count { holder.borrow().traces.get() != 0 } else { holder.gc_in_set() };
    while !seen() {
        assert_eq!(w.step(&h, 1).unwrap(), None);
    }
    holder.borrow_mut().entries[0] = (after[0].upgrade().unwrap(), after[1].upgrade().unwrap());
    let root = late_root.then(|| after[0].upgrade().unwrap());
    assert_eq!(w.step(&h, 0).unwrap(), None);
    assert_eq!(h.live_objects(), 5);
    let stats = w.step(&h, usize::MAX).unwrap().unwrap();
    assert_clean(&h);
    assert!(before.iter().all(|weak| weak.upgrade().is_none()));
    assert_eq!(stats.marked + stats.garbage, 5);
    assert_eq!(stats.marked as i64, h.live_objects());
    if late_root || !during_count {
        // Even a root acquired after tracing must protect the new value.
        assert_eq!((stats.marked, stats.garbage), if late_root { (3, 2) } else { (1, 4) });
        assert_eq!(holder.borrow().entries.len(), usize::from(late_root));
        for weak in &after {
            assert_eq!(weak.upgrade().is_some(), late_root);
        }
    }
    // A replacement made during counting can look externally owned for
    // one pass. The next unmodified stepped pass must settle it exactly.
    let next = w.step(&h, usize::MAX).unwrap().unwrap();
    assert_eq!(next.marked + next.garbage, stats.marked);
    assert_eq!(next.marked, if late_root { 3 } else { 1 });
    assert_eq!(holder.borrow().entries.len(), usize::from(late_root));
    for weak in &after {
        assert_eq!(weak.upgrade().is_some(), late_root);
    }
    assert_clean(&h);
    drop(root);
    assert_eq!(w.collect(&h).unwrap().marked, 1);
    assert!(holder.borrow().entries.is_empty());
    assert!(after.iter().all(|weak| weak.upgrade().is_none()));
    assert_eq!(w.capacity_bytes(), capacity);
    assert_clean(&h);
}
