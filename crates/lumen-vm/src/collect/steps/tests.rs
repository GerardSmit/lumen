use super::*;
use crate::collect::{collect, plain::Plain, NoHost};
use crate::heap::{GcBox, GcScratch, Visitor, WeakGc};
use alloc::rc::Rc;
use core::cell::{Cell, RefCell};

/// A node that knows whether it was emptied, and counts how often nodes are looked at.
struct Node {
    scratch: GcScratch,
    id: usize,
    edges: Vec<Gc<Node>>,
    /// Entries of a weak table: the value lives while the key does.
    entries: Vec<(Gc<Node>, Gc<Node>)>,
    seen: Rc<Cell<usize>>,
    emptied: Rc<RefCell<Vec<bool>>>,
}

unsafe impl GcPayload for Node {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = core::mem::offset_of!(Node, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        if from == 0 {
            self.seen.set(self.seen.get() + 1);
            for (key, value) in &self.entries {
                v.weak(key);
                v.guarded(value, key);
            }
        }
        crate::collect::trace_slice(self.edges.iter(), from, limit, |e| v.strong(e))
    }

    fn clear(&mut self) {
        self.emptied.borrow_mut()[self.id] = true;
        self.edges.clear();
        self.entries.clear();
    }

    fn sweep_weak(&mut self, mut is_garbage: impl FnMut(&GcBox<Self>) -> bool) {
        self.entries.retain(|(key, _)| !is_garbage(key));
    }
}

struct World {
    heap: Box<Heap<Node>>,
    seen: Rc<Cell<usize>>,
    emptied: Rc<RefCell<Vec<bool>>>,
}

impl World {
    fn new() -> World {
        let w = World::unpolled();
        w.heap.poll_at(0);
        w
    }

    fn unpolled() -> World {
        World { heap: Box::new(unsafe { Heap::new() }), seen: Rc::default(), emptied: Rc::default() }
    }

    fn node(&self) -> Gc<Node> {
        let id = self.emptied.borrow().len();
        self.emptied.borrow_mut().push(false);
        self.heap.alloc_box(Node {
            scratch: GcScratch::new(),
            id,
            edges: Vec::new(),
            entries: Vec::new(),
            seen: self.seen.clone(),
            emptied: self.emptied.clone(),
        })
    }

    fn ring(&self, n: usize) -> Vec<Gc<Node>> {
        let ring: Vec<_> = (0..n).map(|_| self.node()).collect();
        for i in 0..n {
            link(&ring[i], &ring[(i + 1) % n]);
        }
        ring
    }

    fn keep_up(&self) {
        if self.heap.step_due() {
            self.heap.keep_up(&mut NoHost);
        }
    }

    fn all(&self) {
        while !self.heap.collect_until(&mut NoHost, Instant::now() + core::time::Duration::from_millis(5)).0 {}
    }
}

fn link(a: &Gc<Node>, b: &Gc<Node>) {
    a.borrow_mut().edges.push(b.clone());
}

fn random(state: &mut u64) -> usize {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    (*state >> 20) as usize
}

/// Everything `roots` reach, by a walk that uses none of the collector.
fn reachable(roots: &[Gc<Node>]) -> Vec<Gc<Node>> {
    let mut found = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    let mut todo: Vec<_> = roots.to_vec();
    while let Some(n) = todo.pop() {
        if found.insert(n.borrow().id) {
            todo.extend(n.borrow().edges.iter().cloned());
            out.push(n);
        }
    }
    out
}

#[test]
fn a_heap_that_nobody_polls_is_collected_when_it_is_asked_to() {
    let w = World::unpolled();
    let kept = w.ring(500);
    drop(w.ring(20_000));
    let time = core::time::Duration::from_millis(5);
    let all = || while !w.heap.collect_for(&mut NoHost, time) {};
    all();
    assert_eq!(w.heap.live_objects(), 500);
    for _ in 0..50 {
        drop(w.ring(2_000));
        assert!(!w.heap.step_due());
    }
    all();
    assert!(w.heap.live_objects() < 500 + GRAIN, "{} left", w.heap.live_objects());
    assert!(!w.emptied.borrow()[..kept.len()].contains(&true));
}

#[test]
fn a_look_at_young_boxes_leaves_the_old_ones_alone() {
    let w = World::new();
    let old = w.ring(20_000);
    collect(&w.heap, &mut NoHost);
    for _ in 0..10 {
        drop(w.ring(300));
        w.keep_up();
    }
    w.seen.set(0);
    for _ in 0..40 {
        drop(w.ring(300));
        w.keep_up();
    }
    // Twice each for the count and the marks, and nothing for the 20,000.
    assert!(w.seen.get() < 40 * 300 * 2 + YOUNG as usize, "looked at {}", w.seen.get());
    assert!(w.heap.live_objects() < 20_000 + 3 * YOUNG);
    drop(old);
}

#[test]
fn garbage_that_became_old_goes_in_a_round() {
    let w = World::new();
    let keep = w.ring(30_000);
    // Rings that live long enough to become old.
    let mut recent = std::collections::VecDeque::new();
    let mut most = 0;
    for _ in 0..12_000 {
        recent.push_back(w.ring(20));
        if recent.len() > 400 {
            recent.pop_front();
        }
        w.keep_up();
        most = most.max(w.heap.live_objects());
    }
    // 38,000 are in use at any time, of the 270,000. All that is made becomes old garbage here.
    assert!(most < 130_000, "{most} live");
    assert!(reachable(&keep).iter().all(|n| !w.emptied.borrow()[n.borrow().id]));
    drop((keep, recent));
}

#[test]
fn a_program_that_changes_the_graph_between_the_slices_loses_nothing() {
    for seed in 1..=6u64 {
        let w = World::new();
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        let mut roots: Vec<Gc<Node>> = (0..200).map(|_| w.node()).collect();
        for turn in 0..60_000 {
            let (i, j) = (random(&mut state) % roots.len(), random(&mut state) % roots.len());
            match random(&mut state) % 12 {
                0..=4 => {
                    // A new cycle that hangs off a root, or off nothing.
                    let (a, b) = (w.node(), w.node());
                    link(&a, &b);
                    link(&b, &a);
                    if random(&mut state) % 3 == 0 {
                        link(&roots[i], &a);
                    } else if random(&mut state) % 2 == 0 {
                        link(&b, &roots[i]);
                    }
                }
                5 | 6 => link(&roots[i], &roots[j]),
                7 => {
                    // Move something deep below one root to another, so that an estimate misses it.
                    let deep = roots[i].borrow().edges.last().and_then(|n| n.borrow().edges.first().cloned());
                    if let Some(deep) = deep {
                        link(&roots[j], &deep);
                        roots[i].borrow_mut().edges.pop();
                    }
                }
                8 => {
                    roots[i].borrow_mut().edges.clear();
                }
                9 => roots[i] = w.node(),
                _ => {
                    let next = roots[i].borrow().edges.last().cloned();
                    if let Some(next) = next {
                        roots[j] = next;
                    }
                }
            }
            w.keep_up();
            match turn % 9_000 {
                4_000 => drop(w.heap.collect_until(&mut NoHost, Instant::now() + core::time::Duration::from_micros(200))),
                6_500 => w.heap.settle(),
                8_000 => drop(collect(&w.heap, &mut NoHost)),
                8_500 => w.heap.trim(1),
                _ => {}
            }
            if turn % 2_000 == 0 {
                let emptied = w.emptied.borrow();
                assert!(reachable(&roots).iter().all(|n| !emptied[n.borrow().id]), "seed {seed} turn {turn}");
            }
        }
        let live = reachable(&roots).len();
        assert!(reachable(&roots).iter().all(|n| !w.emptied.borrow()[n.borrow().id]));
        collect(&w.heap, &mut NoHost);
        assert_eq!(w.heap.live_objects() as usize, live, "seed {seed}");
        drop(roots);
        collect(&w.heap, &mut NoHost);
        assert_eq!(w.heap.live_objects(), 0);
    }
}

#[test]
fn what_is_condemned_is_dead_to_weak_handles_before_it_is_emptied() {
    let w = World::new();
    let ring = w.ring(5_000);
    let weak: Vec<WeakGc<Node>> = ring.iter().map(Gc::downgrade).collect();
    w.all();
    drop(ring);
    // It is old, so it takes a round to find it. The other boxes are what makes one due.
    let mut kept = Vec::new();
    while w.heap.condemned() == 0 {
        kept.push(w.ring(100));
        w.keep_up();
        assert!(kept.len() < 1_000);
    }
    assert!(w.emptied.borrow()[..5_000].contains(&false));
    assert!(weak.iter().all(|w| w.upgrade().is_none() && w.strong_count() == 0));
    w.heap.settle();
    assert!(!w.emptied.borrow()[..5_000].contains(&false));
    assert_eq!((w.heap.condemned(), w.heap.live_objects() as usize), (0, 100 * kept.len()));
}

#[test]
fn what_the_program_drops_during_a_round_dies_at_once() {
    for stop in 0..5 {
        let w = World::new();
        let (mut kept, mut weak, mut rings) = (Vec::new(), Vec::new(), Vec::new());
        let at = || match w.heap.steps.borrow().phase {
            Phase::Count => 0,
            Phase::Mark => 1,
            Phase::Gather => 2,
            Phase::Join(_) => 3,
            Phase::Check(_) => 4,
            Phase::Idle | Phase::Reset => 5,
        };
        while at() != stop {
            let wide = w.node();
            (0..1_000).for_each(|_| link(&wide, &w.node()));
            weak.extend(wide.borrow().edges.iter().chain([&wide]).map(Gc::downgrade));
            kept.push(wide);
            // Garbage that is old by then, for the round to have something to check.
            rings.push(w.ring(300));
            if rings.len() == 20 {
                rings.clear();
            }
            w.keep_up();
            assert!(kept.len() < 2_000, "no round came to {stop}");
        }
        assert!(weak.iter().all(|node| node.strong_count() == 1));
        drop(kept);
        assert!(weak.iter().all(|node| node.strong_count() == 0), "at {stop}");
        drop((weak, rings));
        w.heap.settle();
        collect(&w.heap, &mut NoHost);
        assert_eq!(w.heap.live_objects(), 0);
    }
}

#[test]
fn a_heap_of_steady_size_has_no_rounds() {
    let w = World::new();
    let mut kept: std::collections::VecDeque<_> = (0..400).map(|_| w.node()).collect();
    let mut rounds = 0;
    for _ in 0..200 {
        // Many outlive a look, but what drops them empties them too.
        for _ in 0..5_000 {
            kept.push_back(w.node());
            if w.heap.step_due() {
                rounds += w.heap.keep_up(&mut NoHost).is_some() as usize;
            }
        }
        kept.drain(..5_000);
    }
    assert!(rounds <= 1, "{rounds} rounds");
}

#[test]
fn time_to_spare_finds_old_garbage_too() {
    let w = World::new();
    let old: Vec<_> = (0..30).map(|_| w.ring(500)).collect();
    w.all();
    assert_eq!(w.heap.live_objects(), 15_000);
    drop(old);
    // Nothing new was made: what is old now waits until enough became old to make a round worthwhile.
    drop(w.ring(5_000));
    let kept = w.ring(3_000);
    w.all();
    assert_eq!(w.heap.live_objects(), 3_000);
    drop(kept);
}

#[test]
fn weak_entries_go_with_their_keys() {
    let w = World::new();
    let table = w.node();
    let held = w.ring(3);
    for i in 0..3_000 {
        let (key, value) = (w.node(), w.node());
        // The value refers to its key, as private data does.
        link(&value, &key);
        table.borrow_mut().entries.push((key.clone(), value));
        if i == 7 {
            link(&held[0], &key);
        }
    }
    w.all();
    drop(w.ring(4_000));
    let more = w.ring(3_000);
    w.all();
    assert_eq!(table.borrow().entries.len(), 1);
    assert_eq!(w.heap.live_objects(), 1 + 3 + 2 + 3_000);
    drop(more);
}

#[test]
fn a_heap_that_is_taken_over_brings_no_half_done_round() {
    let (w, other) = (World::new(), World::new());
    let mut kept = Vec::new();
    for w in [&w, &other] {
        for _ in 0..300 {
            kept.push(w.ring(50));
            w.keep_up();
        }
        kept.truncate(kept.len() - 100);
        w.keep_up();
    }
    w.heap.absorb(&other.heap);
    for _ in 0..200 {
        drop(w.ring(100));
        w.keep_up();
    }
    collect(&w.heap, &mut NoHost);
    assert_eq!(w.heap.live_objects() as usize, 50 * kept.len());
}

/// A payload whose garbage is torn down in one go.
struct Quick {
    scratch: GcScratch,
    edges: Vec<Gc<Quick>>,
    held: Vec<WeakGc<Quick>>,
    gone: Rc<Cell<usize>>,
}

unsafe impl GcPayload for Quick {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = core::mem::offset_of!(Quick, scratch);
    const DIES_IN_ANY_ORDER: bool = true;

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        crate::collect::trace_slice(self.edges.iter(), from, limit, |e| v.strong(e))
    }

    fn clear(&mut self) {
        self.edges.clear();
    }
}

impl Drop for Quick {
    fn drop(&mut self) {
        self.gone.set(self.gone.get() + 1);
    }
}

#[test]
fn garbage_torn_down_in_one_go_lets_go_of_the_rest_once() {
    let heap: Box<Heap<Quick>> = Box::new(unsafe { Heap::new() });
    heap.poll_at(0);
    let gone = Rc::new(Cell::new(0));
    let node = || heap.alloc_box(Quick { scratch: GcScratch::new(), edges: Vec::new(), held: Vec::new(), gone: gone.clone() });
    let to = |a: &Gc<Quick>, b: &Gc<Quick>| a.borrow_mut().edges.push(b.clone());
    let ring = |n: usize| {
        let ring: Vec<_> = (0..n).map(|_| node()).collect();
        (0..n).for_each(|i| [(i + 1) % n, i, (i * 7) % n].into_iter().for_each(|k| to(&ring[i], &ring[k])));
        ring
    };
    let all = || while !heap.collect_until(&mut NoHost, Instant::now() + core::time::Duration::from_millis(5)).0 {};
    let (kept, ends) = (node(), node());
    all();
    // One of the two old boxes has another holder, and both have many in the garbage.
    let (young, tail) = (node(), node());
    let dead = ring(3_000);
    dead.iter().step_by(3).for_each(|d| [&kept, &ends, &young, &tail].into_iter().for_each(|b| to(d, b)));
    to(&tail, &ends);
    let weak: Vec<_> = dead.iter().step_by(10).map(Gc::downgrade).collect();
    dead[5].borrow_mut().held.extend(weak.iter().cloned());
    let last = [Gc::downgrade(&ends), Gc::downgrade(&tail)];
    drop((ends, tail, dead));
    all();
    assert_eq!(gone.get(), 3_002);
    assert_eq!(heap.live_objects(), 2);
    assert!(weak.iter().chain(&last).all(|w| w.upgrade().is_none()));
    assert_eq!((Gc::strong_count(&kept), Gc::strong_count(&young)), (1, 1));
    // The slots go to new boxes once no weak handle has them.
    let used = heap.slab.census()[0].1;
    drop((weak, last));
    assert_eq!(heap.slab.census()[0].1, used - 302);
    let again = ring(3_000);
    drop((kept, young));
    all();
    assert_eq!((gone.get(), heap.live_objects()), (3_004, 3_000));
    drop(again);
}

/// Knows garbage only if it says so.
struct Unaware;

impl crate::collect::CollectHost<Plain> for Unaware {
    fn knows_only_sides(&self) -> bool {
        true
    }
}

#[test]
fn plain_garbage_goes_where_it_is_found() {
    crate::collect::plain::change_at_random(
        |heap| heap.poll_at(0),
        |heap| {
            if heap.step_due() {
                heap.keep_up(&mut Unaware);
            }
        },
        |heap| drop(collect(heap, &mut Unaware)),
    );
}
