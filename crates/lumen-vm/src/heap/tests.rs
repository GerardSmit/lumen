//! Heap tests, and the small payload type the collector tests share.

use super::*;
use alloc::boxed::Box;
use std::rc::Rc;
#[cfg(feature = "hosted")]
use std::sync::Arc;

/// One edge of a test node.
pub(crate) enum E {
    Strong(Gc<Node>),
    /// Counted, never keeps the target alive.
    Weak(Gc<Node>),
    /// Counted reference to the target, alive while the guard (an uncounted pointer) is.
    Guarded(Gc<Node>, *const GcBox<Node>),
    /// Uncounted, keeps the target reachable.
    Reach(*const GcBox<Node>),
}

/// The test payload: a list of edges, a drop counter, and a tag.
pub(crate) struct Node {
    scratch: GcScratch,
    pub(crate) edges: Vec<E>,
    pub(crate) tag: u32,
    drops: Option<Rc<Cell<usize>>>,
}

impl Node {
    pub(crate) fn new(tag: u32) -> Node {
        Node {
            scratch: GcScratch::new(),
            edges: Vec::new(),
            tag,
            drops: None,
        }
    }
    pub(crate) fn counted(tag: u32, drops: &Rc<Cell<usize>>) -> Node {
        Node {
            scratch: GcScratch::new(),
            edges: Vec::new(),
            tag,
            drops: Some(drops.clone()),
        }
    }
}

impl Drop for Node {
    fn drop(&mut self) {
        if let Some(d) = &self.drops {
            d.set(d.get() + 1);
        }
    }
}

thread_local! {
    static LAST_BUT_ONE_CALLS: Cell<usize> = const { Cell::new(0) };
}

unsafe impl GcPayload for Node {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Node, scratch);
    const SLOT_SIZES: &'static [usize] = &[
        std::mem::size_of::<GcBox<Node>>(),
        std::mem::size_of::<GcBox<Node>>() + 64,
    ];
    const LAST_BUT_ONE: bool = true;

    fn trace<V: Visitor<Self>>(&self, from: usize, limit: usize, v: &mut V) -> Option<usize> {
        let end = self.edges.len().min(from.saturating_add(limit));
        for e in &self.edges[from.min(end)..end] {
            match e {
                E::Strong(t) => v.strong(t),
                E::Weak(t) => v.weak(t),
                E::Guarded(t, g) => v.guarded(t, unsafe { &**g }),
                E::Reach(t) => v.reach(unsafe { &**t }),
            }
        }
        (end < self.edges.len()).then_some(end)
    }

    fn clear(&mut self) {
        self.edges.clear();
    }

    fn sweep_weak(&mut self, mut is_garbage: impl FnMut(&GcBox<Self>) -> bool) {
        self.edges.retain(|e| match e {
            E::Weak(t) => !is_garbage(t),
            E::Guarded(_, g) => !is_garbage(unsafe { &**g }),
            _ => true,
        });
    }

    unsafe fn last_but_one(this: *mut GcBox<Self>) {
        LAST_BUT_ONE_CALLS.with(|c| c.set(c.get() + 1));
        (*this).clear_flag();
    }
}

pub(crate) fn new_heap() -> Box<Heap<Node>> {
    // SAFETY: boxed before the first allocation.
    Box::new(unsafe { Heap::new() })
}

#[test]
fn header_layout_is_the_jit_contract() {
    assert_eq!(GcBox::<Node>::STRONG_OFFSET, 0);
    assert_eq!(GcBox::<Node>::WEAK_OFFSET, 4);
    assert_eq!(GcBox::<Node>::BORROW_OFFSET, 6);
    assert_eq!(GcBox::<Node>::VALUE_OFFSET, 8);
    assert_eq!(
        std::mem::size_of::<GcBox<Node>>(),
        8 + std::mem::size_of::<Node>()
    );
    assert_eq!(
        std::mem::size_of::<Gc<Node>>(),
        std::mem::size_of::<usize>()
    );
    assert_eq!(
        std::mem::size_of::<Option<Gc<Node>>>(),
        std::mem::size_of::<usize>()
    );
}

#[test]
fn alloc_free_and_trim() {
    let heap = new_heap();
    let objs: Vec<Gc<Node>> = (0..20_000).map(|i| heap.alloc_box(Node::new(i))).collect();
    assert_eq!(heap.live_objects(), 20_000);
    let chunks = heap.chunk_count();
    assert!(chunks > 1);
    assert_eq!(heap.stats().slab_bytes(), (chunks * CHUNK_BYTES) as u64);
    let mut seen = 0;
    heap.for_each_live(|_| seen += 1);
    assert_eq!(seen, 20_000);
    // Freed slots are reused before new chunks are mapped (most recently freed first).
    let last = Gc::as_ptr(&objs[19_999]);
    drop(objs);
    assert_eq!(heap.live_objects(), 0);
    let again = heap.alloc_box(Node::new(7));
    assert_eq!(Gc::as_ptr(&again), last);
    assert_eq!(heap.chunk_count(), chunks);
    // The chunk in use and one spare stay.
    heap.trim(1);
    assert_eq!(heap.chunk_count(), 2);
    assert_eq!(again.borrow().tag, 7);
    drop(again);
    heap.trim(1);
    assert_eq!(heap.chunk_count(), 1);
    assert_eq!(heap.release_unused(), CHUNK_BYTES);
    assert_eq!(heap.chunk_count(), 0);
}

#[test]
#[cfg(not(feature = "hosted"))]
fn native_handles_release_detached_chunks_after_heap_teardown() {
    let heap = new_heap();
    let stats = heap.stats();
    let slots = (CHUNK_BYTES - SLOTS_OFF) / Node::SLOT_SIZES[0];
    let first = heap.alloc_box(Node::new(1));
    let weak = Gc::downgrade(&first);
    let mut chain = first;
    for i in 1..=slots {
        let parent = heap.alloc_box(Node::new(i as u32));
        parent.borrow_mut().edges.push(E::Strong(chain));
        chain = parent;
    }
    // Leave one empty and two occupied chunks at teardown.
    let temporary: Vec<_> = (0..slots).map(|_| heap.alloc_box(Node::new(0))).collect();
    drop(temporary);
    assert_eq!(heap.chunk_count(), 3);
    drop(heap);
    assert_eq!(stats.slab_bytes(), 2 * CHUNK_BYTES as u64);
    assert_eq!(weak.upgrade().unwrap().borrow().tag, 1);
    drop(chain);
    assert_eq!(stats.live_objects(), 0);
    assert_eq!(stats.slab_bytes(), CHUNK_BYTES as u64);
    assert!(weak.upgrade().is_none());
    drop(weak);
    assert_eq!(stats.slab_bytes(), 0);
}

#[test]
fn small_payload_links_allow_four_byte_slot_alignment() {
    struct Tiny {
        scratch: GcScratch,
        data: [u32; 2],
    }
    // SAFETY: the default slot holds a complete Tiny and its scratch.
    unsafe impl GcPayload for Tiny {
        type HandleAlign = ();
        const SCRATCH_OFFSET: usize = core::mem::offset_of!(Tiny, scratch);
        fn trace<V: Visitor<Self>>(&self, _: usize, _: usize, _: &mut V) -> Option<usize> {
            None
        }
        fn clear(&mut self) {}
    }
    let heap = Box::new(unsafe { Heap::new() });
    let make = |n| {
        heap.alloc_box(Tiny {
            scratch: GcScratch::new(),
            data: [n; 2],
        })
    };
    let a = make(1);
    let b = make(2);
    let second = Gc::as_ptr(&b);
    drop(b);
    heap.trim(0);
    let c = make(3);
    assert_eq!(second, Gc::as_ptr(&c));
    assert_eq!(a.borrow().data, [1; 2]);
    assert_eq!(c.borrow().data, [3; 2]);
}

#[test]
fn slab_budget_refuses_growth_reuses_slots_and_counts_only_successes() {
    let heap = new_heap();
    assert!(matches!(
        heap.try_alloc_box(Node::new(0), CHUNK_BYTES - 1),
        Err(SlabError::Limit)
    ));
    assert_eq!(heap.live_objects(), 0);
    assert_eq!(heap.stats().slab_bytes(), 0);
    let slots = (CHUNK_BYTES - SLOTS_OFF) / Node::SLOT_SIZES[0];
    let mut held: Vec<_> = (0..slots)
        .map(|i| {
            heap.try_alloc_box(Node::new(i as u32), CHUNK_BYTES)
                .unwrap()
        })
        .collect();
    assert!(matches!(
        heap.try_alloc_box(Node::new(0), CHUNK_BYTES),
        Err(SlabError::Limit)
    ));
    assert_eq!(heap.live_objects(), slots as i64);
    assert_eq!(heap.stats().slab_bytes(), CHUNK_BYTES as u64);
    let last = Gc::as_ptr(held.last().unwrap());
    drop(held.pop());
    let again = heap.try_alloc_box(Node::new(1), CHUNK_BYTES).unwrap();
    assert_eq!(Gc::as_ptr(&again), last);
    assert_eq!(held[0].borrow().tag, 0);
    drop((held, again));
    // At the ceiling a different slot class can reclaim the empty chunk.
    let p = heap.try_alloc(1, CHUNK_BYTES).unwrap();
    let tailed = unsafe {
        p.write(GcBox::new(Node::new(2)));
        Gc::from_raw(p)
    };
    assert_eq!(heap.census()[0].0, 0);
    assert_eq!(heap.census()[1].0, 1);
    assert_eq!(heap.live_objects(), 1);
    drop(tailed);
    heap.trim(0);
    assert_eq!(heap.stats().slab_bytes(), 0);
    assert_eq!(heap.live_objects(), 0);
}

#[test]
fn fresh_and_swept_runs_survive_partial_walks_at_the_chunk_limit() {
    let heap = new_heap();
    let slots = (CHUNK_BYTES - SLOTS_OFF) / Node::SLOT_SIZES[0];
    let mut held = Vec::new();
    for pass in 0..3 {
        while held.len() < slots {
            let n = held.len() as u32;
            held.push(heap.try_alloc_box(Node::new(n), CHUNK_BYTES).unwrap());
            if held.len() % 37 == 1 {
                let mut seen = 0;
                heap.for_each_live(|_| seen += 1);
                assert_eq!(seen, held.len());
                heap.trim(1);
            }
        }
        assert!(matches!(heap.try_alloc_box(Node::new(0), CHUNK_BYTES), Err(SlabError::Limit)));
        assert_eq!(heap.census()[0], (1, slots, slots, Node::SLOT_SIZES[0]));
        let mut places: Vec<_> = held.iter().map(Gc::as_ptr).collect();
        places.sort_unstable();
        assert!(places.windows(2).all(|p| p[1].addr() - p[0].addr() == Node::SLOT_SIZES[0]));
        // Keep one end and scattered pins, then reuse a completely empty chunk.
        held.retain(|node| pass == 0 && node.borrow().tag < slots as u32 / 3 && node.borrow().tag % 5 == 0);
        heap.trim(1);
        assert_eq!(heap.chunk_count(), 1);
    }
}

#[test]
#[cfg(feature = "hosted")]
fn young_walks_publish_partial_runs_refills_and_returns_once() {
    let heap = new_heap();
    let slots = (CHUNK_BYTES - SLOTS_OFF) / Node::SLOT_SIZES[0];
    let check = |held: &[Gc<Node>]| {
        let mut seen = Vec::new();
        heap.slab.take_young(|p| seen.push(p.cast_const()));
        seen.sort_unstable();
        let mut expected = held.iter().map(Gc::as_ptr).collect::<Vec<_>>();
        expected.sort_unstable();
        assert_eq!(seen, expected);
        heap.slab.take_young(|_| panic!("reported twice"));
    };
    for pass in 0..2 {
        let mut held = Vec::new();
        for n in 0..slots {
            held.push(heap.try_alloc_box(Node::new(n as u32), CHUNK_BYTES).unwrap());
            if n < 8 {
                check(&held[n..]);
            } else if n == slots / 2 {
                // A census drains the run before the young walk sees its prefix.
                heap.census();
            }
        }
        assert!(matches!(heap.try_alloc(0, CHUNK_BYTES), Err(SlabError::Limit)));
        check(&held[8..]);
        let last = held.len() - 1;
        drop(held.swap_remove(pass));
        held.push(heap.try_alloc_box(Node::new(0), CHUNK_BYTES).unwrap());
        check(&held[last..]);
        drop(held);
        heap.trim(1);
    }
}

#[test]
fn checking_the_spare_limit_preserves_returns_and_weak_pins() {
    let heap = new_heap();
    let a = heap.try_alloc_box(Node::new(1), CHUNK_BYTES).unwrap();
    let weak = Gc::downgrade(&a);
    let first = Gc::as_ptr(&a);
    drop(a);
    let b = heap.try_alloc_box(Node::new(2), CHUNK_BYTES).unwrap();
    let second = Gc::as_ptr(&b);
    assert_ne!(first, second);
    drop(b);
    // The chunk holds only the weak pin and can neither be released nor
    // handed to another class, even under pressure.
    heap.trim_spares(0);
    assert_eq!(heap.chunk_count(), 1);
    assert!(matches!(heap.try_alloc(1, CHUNK_BYTES), Err(SlabError::Limit)));
    heap.trim_spares(1);
    let c = heap.try_alloc_box(Node::new(3), CHUNK_BYTES).unwrap();
    assert_ne!(Gc::as_ptr(&c), first);
    if PROFILE != Profile::Standard || !cfg!(feature = "hosted") {
        assert_eq!(Gc::as_ptr(&c), second);
    }
    drop(c);
    drop(weak);
    heap.trim_spares(1);
    assert_eq!(heap.chunk_count(), 1);
    heap.trim_spares(0);
    assert_eq!(heap.chunk_count(), 0);
}

#[test]
fn automatic_trimming_obeys_the_profile_across_classes() {
    let heap = new_heap();
    let a = heap.alloc_box(Node::new(1));
    let p = heap.alloc(1);
    let b = unsafe {
        p.write(GcBox::new(Node::new(2)));
        Gc::from_raw(p)
    };
    drop((a, b));
    heap.trim_after_collection();
    let expected = match PROFILE {
        Profile::Standard => 2,
        Profile::Embedded => 1,
        Profile::Minimal => 0,
    };
    assert_eq!(heap.chunk_count(), expected);
    assert_eq!(heap.stats().slab_bytes(), (expected * CHUNK_BYTES) as u64);
    assert!(!heap.trim_if_emptied(SPARE_CHUNKS));
}

#[test]
fn a_prior_spare_counts_when_another_class_empties() {
    if PROFILE == Profile::Standard {
        return;
    }
    let heap = new_heap();
    drop(heap.alloc_box(Node::new(0)));
    heap.trim_after_collection();
    let p = heap.alloc(1);
    unsafe {
        p.write(GcBox::new(Node::new(1)));
        drop(Gc::from_raw(p));
    }
    assert!(heap.trim_if_emptied(SPARE_CHUNKS));
    assert_eq!(heap.chunk_count(), SPARE_CHUNKS);
}

#[test]
fn slot_classes_get_their_own_chunks() {
    let heap = new_heap();
    let plain = heap.alloc_box(Node::new(0));
    let p = heap.alloc(1);
    let tailed = unsafe {
        p.write(GcBox::new(Node::new(1)));
        Gc::from_raw(p)
    };
    assert_eq!(heap.chunk_count(), 2);
    let census = heap.census();
    assert_eq!(census[0].1, 1);
    assert_eq!(census[1].1, 1);
    assert_eq!(census[1].3, Node::SLOT_SIZES[1]);
    assert_eq!((p as usize) % CHUNK_BYTES, SLOTS_OFF);
    assert_ne!(
        Gc::as_ptr(&plain) as usize / CHUNK_BYTES,
        p as usize / CHUNK_BYTES
    );
    drop((plain, tailed));
    assert_eq!(heap.live_objects(), 0);
}

#[test]
fn weak_handles_upgrade_while_alive_and_free_the_slot_last() {
    let heap = new_heap();
    let a = heap.alloc_box(Node::new(1));
    let w = Gc::downgrade(&a);
    let w2 = w.clone();
    assert_eq!(w.strong_count(), 1);
    let up = w.upgrade().expect("alive");
    assert!(Gc::ptr_eq(&up, &a));
    drop(up);
    let slot = Gc::as_ptr(&a);
    drop(a);
    assert_eq!(heap.live_objects(), 0);
    assert!(w.upgrade().is_none());
    assert_eq!(w.strong_count(), 0);
    // The slot stays taken while weak handles remain.
    let b = heap.alloc_box(Node::new(2));
    assert_ne!(Gc::as_ptr(&b), slot);
    drop((w, w2));
    drop(b);
    let c = heap.alloc_box(Node::new(3));
    let d = heap.alloc_box(Node::new(4));
    assert!(Gc::as_ptr(&c) == slot || Gc::as_ptr(&d) == slot);
    assert!(WeakGc::<Node>::new().upgrade().is_none());
}

#[test]
fn borrow_flags_live_in_the_header() {
    let heap = new_heap();
    let a = heap.alloc_box(Node::new(1));
    {
        let r1 = a.borrow();
        let r2 = a.try_borrow().expect("shared borrows stack");
        assert_eq!(r1.tag + r2.tag, 2);
        assert!(a.try_borrow_mut().is_err());
    }
    {
        let mut m = a.borrow_mut();
        m.tag = 5;
        assert!(a.try_borrow().is_err());
        assert!(a.try_borrow_mut().is_err());
        assert!(unsafe { a.try_borrow_unguarded() }.is_err());
    }
    assert_eq!(a.borrow().tag, 5);
    assert!(a.try_borrow_mut().is_ok());
}

#[test]
fn counts_saturate_instead_of_wrapping() {
    let heap = new_heap();
    let a = heap.alloc_box(Node::new(1));
    a.strong.set(STRONG_STICKY - 1);
    let b = a.clone();
    assert_eq!(Gc::strong_count(&a), STRONG_STICKY as usize);
    let c = b.clone();
    drop((b, c));
    assert_eq!(Gc::strong_count(&a), STRONG_STICKY as usize);
    a.weak.set(WEAK_MASK - 1);
    let w = Gc::downgrade(&a);
    let w2 = w.clone();
    drop((w, w2));
    assert_eq!(a.weak.get() & WEAK_MASK, WEAK_MASK);
    // The saturated counts keep the box alive even after the last drop.
    drop(a);
    assert_eq!(heap.live_objects(), 1);
    // Undo the synthetic counts so leak checking covers this test too.
    let remaining = heap.snapshot();
    assert_eq!(remaining.len(), 1);
    remaining[0].strong.set(1);
    remaining[0].weak.set(1);
    drop(remaining);
    assert_eq!(heap.live_objects(), 0);
}

#[test]
#[cfg(not(feature = "hosted"))]
fn pending_siblings_drop_even_after_heap_teardown() {
    let heap = new_heap();
    let stats = heap.stats();
    let drops = Rc::new(Cell::new(0));
    let mut root = Node::counted(0, &drops);
    for i in 1..=16 {
        let mut branch = Node::counted(i, &drops);
        for j in 0..4 {
            let leaf = heap.alloc_box(Node::counted(i * 4 + j, &drops));
            branch.edges.push(E::Strong(leaf));
        }
        root.edges.push(E::Strong(heap.alloc_box(branch)));
    }
    let root = heap.alloc_box(root);
    drop(heap);
    assert_eq!(stats.live_objects(), 81);
    drop(root);
    assert_eq!(drops.get(), 81);
    assert_eq!(stats.live_objects(), 0);
    assert_eq!(stats.slab_bytes(), 0);
}

#[test]
fn deep_chains_drop_in_bounded_stack() {
    let heap = new_heap();
    let drops = Rc::new(Cell::new(0));
    let mut head = heap.alloc_box(Node::counted(0, &drops));
    for i in 1..200_000 {
        let mut n = Node::counted(i, &drops);
        n.edges.push(E::Strong(head));
        head = heap.alloc_box(n);
    }
    assert_eq!(heap.live_objects(), 200_000);
    // A recursive teardown this deep would overflow the test thread's stack.
    drop(head);
    assert_eq!(heap.live_objects(), 0);
    assert_eq!(drops.get(), 200_000);
}

#[test]
fn flagged_box_dropping_to_one_calls_the_hook() {
    let heap = new_heap();
    let a = heap.alloc_box(Node::new(1));
    let b = a.clone();
    let c = a.clone();
    a.set_flag();
    assert!(a.flagged());
    let before = LAST_BUT_ONE_CALLS.with(Cell::get);
    drop(c);
    assert_eq!(LAST_BUT_ONE_CALLS.with(Cell::get), before);
    drop(b);
    assert_eq!(LAST_BUT_ONE_CALLS.with(Cell::get), before + 1);
    assert!(!a.flagged());
    drop(a);
    assert_eq!(heap.live_objects(), 0);
}

#[test]
fn a_partial_run_with_released_pages_can_be_walked_and_transferred() {
    let source = new_heap();
    let dest = new_heap();
    let slots = (CHUNK_BYTES - SLOTS_OFF) / Node::SLOT_SIZES[0];
    let mut held: Vec<_> = (0..slots * 3 / 4).map(|i| source.alloc_box(Node::new(i as u32))).collect();
    held.truncate(3);
    source.release_unused();
    for i in 0..7 { held.push(source.alloc_box(Node::new(i))); }
    let check = |heap: &Heap<Node>| {
        let mut count = 0;
        heap.for_each_live(|_| count += 1);
        assert_eq!(count, held.len());
        assert_eq!(heap.census()[0].1, held.len());
        assert!(held.iter().all(|n| heap.owns(n)));
    };
    check(&source);
    dest.absorb(&source);
    assert_eq!(source.live_objects(), 0);
    check(&dest);
    drop(held);
    dest.release_unused();
    assert_eq!(dest.live_objects(), 0);
}

#[test]
fn absorb_moves_chunks_and_counts() {
    let a = new_heap();
    let b = new_heap();
    let objs: Vec<Gc<Node>> = (0..100).map(|i| b.alloc_box(Node::new(i))).collect();
    assert!(b.owns(&objs[0]));
    assert!(!a.owns(&objs[0]));
    a.absorb(&b);
    assert!(a.owns(&objs[0]));
    assert!(!b.owns(&objs[0]));
    assert_eq!(b.chunk_count(), 0);
    assert_eq!(b.live_objects(), 0);
    assert_eq!(a.live_objects(), 100);
    drop(objs);
    assert_eq!(a.live_objects(), 0);
    a.trim(1);
    assert_eq!(a.chunk_count(), 1);
}

#[cfg(feature = "hosted")]
struct TestState {
    heap: Heap<Node>,
    id: u32,
}

#[cfg(feature = "hosted")]
fn test_state(id: u32) -> Arc<TestState> {
    // SAFETY: the heap is placed in its `Arc` before it allocates.
    Arc::new(TestState {
        heap: unsafe { Heap::new() },
        id,
    })
}

#[cfg(feature = "hosted")]
crate::thread_state! {
    struct TestTls: TestState = test_state(0);
}

#[test]
#[cfg(feature = "hosted")]
fn thread_state_take_put_and_swap() {
    assert!(TestTls::alive());
    let first = TestTls::with(|s| s.id);
    assert_eq!(first, 0);
    let obj = TestTls::with(|s| s.heap.alloc_box(Node::new(1)));
    let mine = TestTls::take().expect("initialized");
    // A fresh state is created on next use.
    assert_eq!(TestTls::with(|s| s.heap.live_objects()), 0);
    assert!(TestTls::put(mine.clone()).is_some());
    assert_eq!(TestTls::with(|s| s.heap.live_objects()), 1);
    let prev = TestTls::swap(test_state(9));
    assert!(Arc::ptr_eq(&prev, &mine));
    assert_eq!(TestTls::with(|s| s.id), 9);
    TestTls::swap(prev);
    assert!(Arc::ptr_eq(&TestTls::handle(), &mine));
    drop(obj);
    assert_eq!(TestTls::with(|s| s.heap.live_objects()), 0);
}

/// Two values that facts are about.
#[cfg(feature = "jit")]
struct Pair {
    scratch: GcScratch,
    values: [u64; 2],
}

#[cfg(feature = "jit")]
impl Pair {
    fn new(values: [u64; 2]) -> Pair {
        Pair { scratch: GcScratch::new(), values }
    }
}

#[cfg(feature = "jit")]
// SAFETY: it refers to no other box.
unsafe impl GcPayload for Pair {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = core::mem::offset_of!(Pair, scratch);
    fn trace<V: Visitor<Self>>(&self, _: usize, _: usize, _: &mut V) -> Option<usize> {
        None
    }
    fn clear(&mut self) {}
    fn holds(&self, fact: &Fact) -> bool {
        self.values[fact.place as usize] == fact.word
    }
}

#[cfg(feature = "jit")]
fn pair(place: u32, word: u64, open: bool) -> Fact {
    Fact { kind: 0, place, name: "".into(), word, open }
}

#[test]
#[cfg(feature = "jit")]
fn a_fact_ends_with_what_it_is_about() {
    // SAFETY: the heap stays where it is.
    let heap: Box<Heap<Pair>> = Box::new(unsafe { Heap::new() });
    let b = heap.alloc_box(Pair::new([1, 2]));
    let on = |f: &Flag| f.holds();
    let (first, second) = (Signal::flag(), Signal::flag());
    // The counts go by address, which was perhaps that of another box.
    let before = (b.ended(0), b.ended(1));
    let ended = || (b.ended(0) - before.0, b.ended(1) - before.1);
    assert!(!b.rely(pair(0, 5, false), &first), "it is not so");
    assert!(b.rely(pair(0, 1, false), &first) && b.rely(pair(1, 2, false), &second));
    b.borrow_mut().values[0] = 1;
    assert!(on(&first) && on(&second), "it is so still");
    let mut w = b.borrow_mut();
    w.values[0] = 3;
    w.wrote(0);
    assert!(!on(&first) && on(&second));
    assert_eq!(ended(), (1, 0));
    b.borrow_mut().values[1] = 3;
    assert!(!on(&second));
    // Of code that is gone nothing ended.
    let third = Signal::flag();
    assert!(b.rely(pair(0, 3, false), &third));
    drop(third);
    b.borrow_mut().values[0] = 4;
    assert_eq!(ended().0, 1);
}

#[test]
#[cfg(feature = "jit")]
fn a_flag_ends_with_the_one_it_rests_on() {
    // SAFETY: the heap stays where it is.
    let heap: Box<Heap<Pair>> = Box::new(unsafe { Heap::new() });
    let b = heap.alloc_box(Pair::new([1, 2]));
    let [first, second, both, late] = [(); 4].map(|()| Signal::flag());
    assert!(b.rely(pair(0, 1, false), &first) && b.rely(pair(1, 2, false), &second));
    first.carry(&both);
    second.carry(&both);
    both.carry(&late);
    drop(second);
    b.borrow_mut().values[1] = 3;
    assert!(both.holds() && late.holds(), "nobody relies on that any more");
    b.borrow_mut().values[0] = 3;
    assert!(!first.holds() && !both.holds() && !late.holds());
    let new = Signal::flag();
    first.carry(&new);
    assert!(!new.holds(), "it is over already");
}

#[test]
#[cfg(feature = "jit")]
fn a_place_that_code_writes_has_no_value() {
    // SAFETY: the heap stays where it is.
    let heap: Box<Heap<Pair>> = Box::new(unsafe { Heap::new() });
    let b = heap.alloc_box(Pair::new([1, 2]));
    let on = |f: &Flag| f.holds();
    let (reads, writes) = (Signal::flag(), Signal::flag());
    assert!(b.rely(pair(0, 1, false), &reads) && b.rely(pair(1, 2, false), &reads));
    assert!(b.rely(pair(1, 2, true), &writes));
    assert!(!on(&reads) && on(&writes));
    let again = Signal::flag();
    assert!(!b.rely(pair(1, 2, false), &again) && b.rely(pair(0, 1, false), &again));
    drop(writes);
    assert!(b.rely(pair(1, 2, false), &again), "nothing writes there any more");
}

#[test]
#[cfg(feature = "jit")]
fn a_box_in_the_place_of_another_starts_without_facts() {
    // SAFETY: the heap stays where it is.
    let heap: Box<Heap<Pair>> = Box::new(unsafe { Heap::new() });
    let b = heap.alloc_box(Pair::new([1, 2]));
    let at = Gc::as_ptr(&b);
    let (old, new) = (Signal::flag(), Signal::flag());
    assert!(b.rely(pair(0, 1, false), &old));
    drop(b);
    let b = heap.alloc_box(Pair::new([7, 8]));
    if Gc::as_ptr(&b) == at {
        assert!(b.rely(pair(0, 7, false), &new));
        assert!(!old.holds() && new.holds());
    }
}

#[test]
#[cfg(feature = "jit")]
fn what_is_no_box_is_told_of_by_its_owner() {
    let on = |f: &Flag| f.holds();
    let thing = Box::new(0u8);
    let at = std::ptr::from_ref(&*thing) as usize;
    let mut turns = 0;
    loop {
        let flag = Signal::flag();
        if !rely_at(at, &flag) {
            break;
        }
        assert!(on(&flag));
        changed_at(at);
        assert!(!on(&flag));
        changed_at(at);
        turns += 1;
    }
    assert!((2..100).contains(&turns), "one that changes all the time is not relied on");
    over_at(at);
}

#[test]
#[cfg(feature = "jit")]
fn what_nobody_relies_on_any_more_is_forgotten() {
    // SAFETY: the heap stays where it is.
    let heap: Box<Heap<Pair>> = Box::new(unsafe { Heap::new() });
    let (kept, flag) = (heap.alloc_box(Pair::new([1, 2])), Signal::flag());
    assert!(kept.rely(pair(0, 1, false), &flag) && rely_at(8, &flag));
    let watched = kept.watch().unwrap();
    let boxes: Vec<_> = (0..20_000).map(|k| heap.alloc_box(Pair::new([k, 0]))).collect();
    for (k, b) in boxes.iter().enumerate() {
        let gone = Signal::flag();
        assert!(b.rely(pair(0, k as u64, false), &gone) && rely_at(16 * (k + 1), &gone));
    }
    // Other tests use the tables as well.
    assert!(watch::known().iter().all(|&n| n < 6_000), "{:?}", watch::known());
    assert!(boxes[0].watch().is_some(), "forgotten is as good as new");
    kept.borrow_mut().values[0] = 3;
    assert!(!flag.holds() && !watched.holds());
    let next = Signal::flag();
    assert!(rely_at(8, &next));
    changed_at(8);
    assert!(!next.holds());
}

#[test]
#[cfg(feature = "jit")]
fn what_is_over_starts_anew() {
    let thing = Box::new(0u8);
    let at = std::ptr::from_ref(&*thing) as usize;
    for _ in 0..100 {
        let (first, second) = (Signal::flag(), Signal::flag());
        assert!(rely_at(at, &first) && rely_at(at, &second));
        over_at(at);
        assert!(!first.holds() && !second.holds());
    }
}
