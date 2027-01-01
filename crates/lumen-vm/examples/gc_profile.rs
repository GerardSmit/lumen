//! Compare a full general pass, a reusable full pass and stepped verification.
//! Run as a single-threaded host process. See docs/console-gc.md.
use lumen_vm::{
    collect::{
        self,
        compact::{Counted, Workspace},
        NoHost,
    },
    heap::{Gc, GcBox, GcPayload, GcScratch, Heap, Visitor, CHUNK_BYTES},
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::Instant;

struct Count;
static BYTES: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);
static REQUESTS: AtomicUsize = AtomicUsize::new(0);

fn add(bytes: usize) {
    PEAK.fetch_max(BYTES.fetch_add(bytes, Relaxed) + bytes, Relaxed);
    REQUESTS.fetch_add(1, Relaxed);
}

// SAFETY: all requests are forwarded to System with their original layouts.
// Accounting tracks requested sizes. It excludes allocator bookkeeping,
// fragmentation and storage temporarily held by System during realloc.
unsafe impl GlobalAlloc for Count {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let ptr = System.alloc(layout);
        if !ptr.is_null() {
            add(layout.size());
        }
        ptr
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        BYTES.fetch_sub(layout.size(), Relaxed);
        System.dealloc(ptr, layout);
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        let new = System.realloc(ptr, layout, size);
        if !new.is_null() {
            BYTES.fetch_sub(layout.size(), Relaxed);
            add(size);
        }
        new
    }
}

#[global_allocator]
static COUNT: Count = Count;

#[derive(Default)]
struct Link {
    scratch: GcScratch,
    next: Option<Gc<Link>>,
}

// SAFETY: the one bare class uses the declared scratch offset.
unsafe impl GcPayload for Link {
    type HandleAlign = ();
    const SCRATCH_OFFSET: usize = std::mem::offset_of!(Link, scratch);

    fn trace<V: Visitor<Self>>(&self, from: usize, _: usize, visit: &mut V) -> Option<usize> {
        if from == 0 {
            if let Some(next) = &self.next {
                visit.strong(next);
            }
        }
        None
    }

    fn clear(&mut self) {
        self.next = None;
    }
}

// SAFETY: all internal edges own exactly one count and trace visits each once.
unsafe impl Counted for Link {}

#[derive(Debug, Clone, Copy)]
enum Graph {
    Forward,
    Reverse,
    Roots,
}

#[derive(Debug, Clone, Copy)]
enum Mode {
    General,
    Full,
    Step,
}

fn trial(live: usize, graph: Graph, mode: Mode) {
    const WORK: usize = 128;
    const WARMUP: usize = 6;
    const SAMPLES: usize = 150;
    let dead = (live / 2).min(512);
    // SAFETY: the heap remains boxed until all handles are released.
    let heap = Box::new(unsafe { Heap::<Link>::new() });
    let mut roots: Vec<_> = (0..live).map(|_| heap.alloc_box(Link::default())).collect();
    let stride = if matches!(graph, Graph::Reverse) {
        live - 1
    } else {
        1
    };
    for i in 0..live {
        roots[i].borrow_mut().next = Some(roots[(i + stride) % live].clone());
    }
    if !matches!(graph, Graph::Roots) {
        roots.truncate(1);
    }
    let mut workspace = Workspace::default();
    let mut pass = Vec::with_capacity(SAMPLES);
    let mut pauses = Vec::with_capacity(SAMPLES);
    let mut peak = 0;
    let mut polls = 0;
    let mut requests = 0;
    for round in 0..WARMUP + SAMPLES {
        for _ in 0..dead {
            let item = heap.alloc_box(Link::default());
            item.borrow_mut().next = Some(item.clone());
        }
        // Each node here has one edge. Allow eight whole slab walks per
        // pass, including holes, to catch a step that stops making progress.
        let slots = heap.slab_bytes() / size_of::<GcBox<Link>>();
        let max_polls = 1 + (8 * slots).div_ceil(WORK);
        let capacity = workspace.capacity_bytes();
        let base = BYTES.load(Relaxed);
        PEAK.store(base, Relaxed);
        REQUESTS.store(0, Relaxed);
        let mut worst = 0;
        let mut calls = 0;
        let mut cost = 0;
        let stats = loop {
            let start = Instant::now();
            let progress = match mode {
                Mode::General => Some(collect::collect(&heap, &mut NoHost)),
                Mode::Full => Some(workspace.collect(&heap).unwrap()),
                Mode::Step => workspace.step(&heap, WORK).unwrap(),
            };
            let elapsed = start.elapsed().as_nanos();
            calls += 1;
            cost += elapsed;
            assert!(calls <= max_polls, "{mode:?} took too many polls on {graph:?} ({live} live)");
            worst = worst.max(elapsed);
            if let Some(stats) = progress {
                break stats;
            }
        };
        if round == 0 {
            peak = PEAK.load(Relaxed) - base;
        }
        if round >= WARMUP {
            let allocated = REQUESTS.load(Relaxed);
            if !matches!(mode, Mode::General) {
                // Check every pass. Integer averages hide a single allocation
                // among many warm samples. Never gate on wall-clock timing.
                assert_eq!(allocated, 0, "{mode:?} allocated on {graph:?}, round {round}");
                assert_eq!(workspace.capacity_bytes(), capacity);
                assert!(capacity <= (live + dead).next_power_of_two() * size_of::<Gc<Link>>());
            }
            requests += allocated;
            polls += calls;
            pass.push(cost);
            pauses.push(worst);
        }
        assert_eq!((stats.marked, stats.garbage), (live, dead));
        assert_eq!(heap.live_objects() as usize, live);
    }
    pass.sort_unstable();
    pauses.sort_unstable();
    println!(
        "{live},{dead},{graph:?},{mode:?},{},{},{peak},{},{},{},{}",
        polls / SAMPLES,
        requests / SAMPLES,
        workspace.capacity_bytes(),
        pass[SAMPLES / 2],
        pauses[SAMPLES / 2],
        pauses[SAMPLES * 95 / 100]
    );
    drop(roots);
    assert_eq!(workspace.collect(&heap).unwrap().garbage, live);
    assert_eq!(heap.live_objects(), 0);
}

fn main() {
    eprintln!(
        "slab_bytes={CHUNK_BYTES},slot_bytes={},handle_bytes={}",
        size_of::<GcBox<Link>>(),
        size_of::<Gc<Link>>()
    );
    println!("live,dead,graph,mode,polls,requests,cold_peak_bytes,retained_bytes,pass_p50_ns,longest_poll_p50_ns,longest_poll_p95_ns");
    for live in [96, 1536, 6144] {
        for graph in [Graph::Forward, Graph::Reverse, Graph::Roots] {
            for mode in [Mode::General, Mode::Full, Mode::Step] {
                trial(live, graph, mode);
            }
        }
    }
}
