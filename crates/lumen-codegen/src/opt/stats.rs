//! Opt-in per-function diagnostics. A sequence number joins the optimizer and
//! emitter records even when background compilation interleaves functions.
use super::{Function, OptLevel};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;
use std::time::Instant;

/// Correlates a completed optimization with its eventual native code size.
/// No timing, counting, formatting or allocation when diagnostics are off.
pub struct OptStats(Option<u32>);

impl OptStats {
    pub fn code_bytes(&self, bytes: usize) {
        if let Some(id) = self.0 {
            eprintln!("lumen-opt id={id} code_bytes={bytes}");
        }
    }
}

struct Trace {
    id: u32,
    start: Instant,
    insts: usize,
    blocks: usize,
    elapsed: u128,
}

pub(super) struct Stats(Option<Trace>);

fn instructions(f: &Function) -> usize {
    f.layout
        .iter()
        .map(|b| f.blocks[b.index()].insts.len())
        .sum()
}

impl Stats {
    pub(super) fn new(f: &Function, level: OptLevel) -> Self {
        static ENABLED: OnceLock<bool> = OnceLock::new();
        static NEXT: AtomicU32 = AtomicU32::new(1);
        // std's Instant is unavailable on wasm32-unknown-unknown.
        if cfg!(target_family = "wasm")
            || !*ENABLED.get_or_init(|| std::env::var("LUMEN_OPT_STATS").as_deref() == Ok("1"))
        {
            return Self(None);
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let insts = instructions(f);
        let blocks = f.layout.len();
        eprintln!(
            "lumen-opt id={id} level={level:?} insts={insts} blocks={blocks} name={:?}",
            f.name
        );
        Self(Some(Trace {
            id,
            insts,
            blocks,
            elapsed: 0,
            start: Instant::now(),
        }))
    }

    #[inline]
    pub(super) fn pass(&mut self, f: &Function, pass: &str) {
        if let Some(trace) = &mut self.0 {
            trace.record(f, pass);
        }
    }

    pub(super) fn finish(self) -> OptStats {
        OptStats(self.0.map(|t| {
            eprintln!(
                "lumen-opt id={} total_ns={} insts={} blocks={}",
                t.id, t.elapsed, t.insts, t.blocks
            );
            t.id
        }))
    }
}

impl Trace {
    #[cold]
    fn record(&mut self, f: &Function, pass: &str) {
        let ns = self.start.elapsed().as_nanos();
        self.elapsed += ns;
        let insts = instructions(f);
        let blocks = f.layout.len();
        eprintln!(
            "lumen-opt id={} pass={pass} ns={ns} insts={}->{} blocks={}->{}",
            self.id, self.insts, insts, self.blocks, blocks
        );
        self.insts = insts;
        self.blocks = blocks;
        self.start = Instant::now();
    }
}
