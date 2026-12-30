//! Differential fuzzer for lumen's engines.
//!
//! `--lang js` (the default) compares the JavaScript execution tiers, described below.
//! `--lang luau` and `--lang lua52` generate Luau and Lua 5.2 programs; see `luau.rs` and README.md.
//!
//! # JavaScript
//!
//! Every generated program runs twice — in the `interp` tier (the tree-walking reference oracle)
//! and in the `bytecode` tier with the compile threshold at 0 — and the two runs must agree on:
//!   (a) the completion value, via an in-program canonical serializer that distinguishes type,
//!       -0 from 0, and NaN;
//!   (b) whether the program threw, plus the error's constructor name and message;
//!   (c) the observable side-effect trace: generated programs funnel every property get/set/
//!       has/delete and every valueOf/toString coercion on instrumented objects (Proxy-wrapped)
//!       into a trace array printed at the end, so reordered or elided effects diverge loudly;
//!   (d) the final observable global state (own global property names + a value sample).
//!
//! Determinism: programs never touch Math.random, Date, or GC-observable machinery; every run
//! of a given seed generates byte-identical source.
//!
//! On divergence the program is delta-minimized (statement-granular) while preserving the
//! divergence, written to the regression corpus, and the process halts with a nonzero exit.
//! On startup the whole corpus is replayed first — regressions stay fixed forever.
//!
//! The engine's Rc heap frees realms only via the in-interpreter cycle collector, so a dropped
//! Engine leaks its realm (one big cycle). Like the test262 runner, the fuzzer therefore runs
//! programs in short-lived child processes (batches), keeping the parent's memory flat.
//!
//! Usage:
//!   lumen-difftest [--seed N] [--count N] [--corpus DIR]
//!   lumen-difftest --lang (luau | lua52) [options, see README.md]
//!
//! Each candidate program runs in a short-lived child (`--check`) that the parent caps on memory
//! and wall-clock: the Rc heap frees realms only via the cycle collector (a dropped Engine leaks
//! its realm), and generated programs can be non-terminating or allocate without bound, so
//! isolation + budget is what keeps the parent flat and turns pathological programs into skipped
//! "inconclusive" results rather than false divergences or an OOM.

use lumen_common::fastalloc::ClassAlloc;
use lumen_common::limits::CappedAlloc;

mod common;
mod js;
mod luau;

/// Uncapped in the parent; a child engages the cap, so a runaway program dies the instant it asks
/// for too much instead of spiking RSS between polls. The allocator under it is the one that the
/// command line programs use, so that `--speed` measures what they do.
#[global_allocator]
static ALLOC: CappedAlloc<ClassAlloc> = CappedAlloc::over(ClassAlloc, usize::MAX);

fn main() {
    // The tree-walker needs a deep native stack to reach its own recursion ceiling (a clean
    // RangeError at MAX_EVAL_DEPTH) instead of overflowing — same reason the test262 runner
    // gives its workers large stacks.
    std::thread::Builder::new()
        .stack_size(
            std::env::var("DIFFTEST_STACK_MB")
                .ok()
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(32)
                << 20,
        )
        .spawn(dispatch)
        .unwrap()
        .join()
        .unwrap();
}

fn dispatch() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut lang = String::from("js");
    if let Some(i) = args.iter().position(|a| a == "--lang") {
        lang = args.get(i + 1).cloned().unwrap_or_default();
        args.drain(i..(i + 2).min(args.len()));
    }
    match lang.as_str() {
        "js" => js::dispatch(args),
        other => match luau::Flavor::parse(other) {
            Some(flavor) => luau::dispatch(flavor, args),
            None => {
                eprintln!("unknown language {other}");
                std::process::exit(2);
            }
        },
    }
}
