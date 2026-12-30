//! test262 conformance runner for the `lumen` engine.
//!
//! Walks a tc39/test262 checkout, parses each test's YAML frontmatter, assembles the harness +
//! test source, runs it through lumen, and checks the outcome against the test's `negative`
//! expectation. Prints a per-category score + a top-failure histogram and writes
//! `test262-report/summary.json`.
//!
//! ## Crash resilience
//! A tree-walking interpreter can stack-overflow on adversarial input, and a stack overflow aborts
//! the whole OS process — `catch_unwind` cannot stop it. So the runner does **process isolation**:
//! the parent re-execs itself as short-lived `--worker` child processes over chunks of the test
//! list. If a child dies (overflow / OOM / abort), the parent records the one test it died on as a
//! crash-fail and respawns a worker for the rest of that chunk. One bad test costs one result, not
//! the whole run. (Per-test `catch_unwind` still handles ordinary panics inside a worker.)
//!
//! Usage:
//!   test262-runner [PATH ...]        # PATH is relative to <root>/test, e.g. language/expressions
//!   TEST262=/path/to/test262 test262-runner built-ins/Array
//!
//! With no PATH it runs `language/expressions` + `language/statements` (a fast, meaningful slice).
//!
//! With `T262_SAVED=1` and the feature `saved`, the harness runs in one engine and the test in another one that
//! loaded the state of the first. With `T262_SAVED=2` the state after each script test is saved, loaded and saved
//! again as well, async tests go on in another engine before each of their jobs, and a state that is refused or changes
//! counts as a failure. An array may become more compact, and what only weak references know may go.

mod frontmatter;
mod report;

use frontmatter::{Frontmatter, Phase};
use lumen_js::{Completion, Engine};
use std::collections::VecDeque;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Default, Clone, Copy)]
struct Tally {
    pass: u32,
    fail: u32,
    skip: u32,
}

/// One test outcome.
enum Outcome {
    Pass,
    Fail(String),
    Skip(String),
}

/// Tests per worker child process. Recycle the worker periodically even when it stays
/// below both soft limits. Native stacks of suspended coroutines can outlive an engine.
const CHUNK: usize = 40;

/// Max concurrent worker processes. lumen's per-op allocation caps keep each worker bounded (tens
/// of MB in practice), so this can track core count; we still cap it so a huge box doesn't spawn an
/// absurd number of children.
const MAX_WORKERS: usize = 16;

/// Hard per-process heap ceiling. macOS does not enforce `ulimit -v` (RLIMIT_AS), so the shell
/// guard below is a no-op there — this counting allocator is the real backstop. Exceeding it
/// returns null from `alloc`, which aborts the process (`handle_alloc_error`); the parent records
/// the worker crash and respawns for the rest of the chunk.
/// Sized from measurement: the heaviest legitimate tests peak ~1 GiB (RegExp Unicode sweeps) to
/// ~2.4 GiB (regress-610026's two-million-block parse) in a fresh worker.
const MEM_CAP: usize = 2560 * 1024 * 1024;

/// Soft ceiling: after finishing (and recording) a test, a worker whose heap counter is still
/// above this retires with exit 0 — the parent re-enqueues the rest of its chunk on a fresh
/// process, no test blamed. Tests leak by design between recycles; this bounds the accumulation.
const MEM_SOFT_CAP: usize = 256 * 1024 * 1024;

#[global_allocator]
static ALLOC: lumen_common::limits::CappedAlloc = lumen_common::limits::CappedAlloc::new(MEM_CAP);

/// Per-worker address-space ceiling (passed to `ulimit -v`, in KiB) so a runaway allocation makes
/// `malloc` fail (the worker aborts and is recorded as a crash) instead of eating all RAM. Enforced
/// on Linux; macOS may not honor RLIMIT_AS, so lumen's in-engine caps are the primary defense.
const WORKER_AS_LIMIT_KIB: u64 = 2 * 1024 * 1024; // 2 GiB

/// Wall-clock budget for one worker (a whole chunk). A normal chunk finishes in well under a
/// second; this only fires for a genuinely pathological test (e.g. an O(n²) `s += x` loop run a
/// million times, or an infinite `while (true) {}`). On timeout the parent kills the worker, marks
/// the test it was stuck on as a timeout-fail, and re-enqueues the rest — same path as a crash.
// Sized for the heaviest legitimate tests (the dst-offset-caching and large-sort perf tests run
// tens of seconds of pure interpreter loops); only genuinely-stuck tests wait this long to die.
const CHUNK_TIMEOUT_DEFAULT_SECS: u64 = 60;

/// Per-test watchdog: a worker is killed when no test completes within this window. A few
/// conformance tests are legitimate interpreter stress loops (e.g. the decodeURI RFC 3629
/// sweeps) that need far longer than the default; override with T262_TIMEOUT_SECS.
fn chunk_timeout() -> Duration {
    let secs = std::env::var("T262_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(CHUNK_TIMEOUT_DEFAULT_SECS);
    Duration::from_secs(secs)
}

struct Harness {
    /// `assert.js` + `sta.js`, prepended to every non-raw test.
    base: String,
    /// Lazily-read `harness/<name>` include files.
    cache: Mutex<std::collections::HashMap<String, String>>,
    dir: PathBuf,
}

impl Harness {
    fn build(root: &Path) -> Harness {
        let h = root.join("harness");
        let assert = std::fs::read_to_string(h.join("assert.js")).unwrap_or_default();
        let sta = std::fs::read_to_string(h.join("sta.js")).unwrap_or_default();
        // Host timer: without a real global setTimeout, atomicsHelper.js installs a shim that
        // busy-spins the microtask queue, which starves the engine's cooperative event loop.
        let host_prelude = "(function(g) {\n\
            if (typeof g.setTimeout === 'undefined' && typeof g.$262 !== 'undefined' && g.$262.agent) {\n\
                g.setTimeout = g.$262.agent.setTimeout;\n\
            }\n\
        })(globalThis);\n";
        Harness {
            base: format!("{host_prelude}{assert}\n{sta}\n"),
            cache: Mutex::new(std::collections::HashMap::new()),
            dir: h,
        }
    }
    fn include(&self, name: &str) -> String {
        if let Some(s) = self.cache.lock().unwrap().get(name) {
            return s.clone();
        }
        let text = std::fs::read_to_string(self.dir.join(name)).unwrap_or_default();
        self.cache
            .lock()
            .unwrap()
            .insert(name.to_string(), text.clone());
        text
    }
}

fn main() {
    // Worker mode: `--worker <root> <paths_file> <out_file> <lo> <hi>`. Runs tests [lo,hi) from
    // paths_file, writing one `idx\tKIND\treason` line per finished test (flushed immediately, so a
    // crash leaves every completed result on disk).
    let argv: Vec<String> = std::env::args().collect();
    if argv.get(1).map(|s| s == "--worker").unwrap_or(false) {
        run_worker(&argv);
        return;
    }

    std::panic::set_hook(Box::new(|_| {}));

    // Single-instance lock: a second orchestrator (each spawns up to MAX_WORKERS processes)
    // refuses to start while one is alive — overlapping runs have exhausted machine RAM before.
    let _lock = match acquire_instance_lock() {
        Ok(l) => l,
        Err(pid) => {
            eprintln!(
                "error: another test262-runner (pid {pid}) is already running.\n\
                 Wait for it to finish — concurrent runs spawn 10+ workers each and exhaust RAM."
            );
            std::process::exit(3);
        }
    };

    let root = match find_root() {
        Some(r) => r,
        None => {
            eprintln!(
                "error: test262 checkout not found.\n\
                 Run scripts/test262-clone.sh, or set TEST262=/path/to/test262."
            );
            std::process::exit(2);
        }
    };

    let args: Vec<String> = std::env::args().skip(1).collect();
    let targets: Vec<String> = if args.is_empty() {
        vec!["language/expressions".into(), "language/statements".into()]
    } else {
        args.iter()
            .map(|a| a.trim_start_matches("test/").to_string())
            .collect()
    };

    let mut files = Vec::new();
    for t in &targets {
        collect(&root.join("test").join(t), &mut files);
    }
    files.sort();
    println!(
        "test262: {} files under {}",
        files.len(),
        targets.join(", ")
    );

    let results = run_isolated(&root, &files);
    report_results(&results, &targets);
}

// ---------------------------------------------------------------------------------------------
// Parent: process-isolated execution
// ---------------------------------------------------------------------------------------------

/// Removes the lock file when the orchestrator exits (any normal path; a SIGKILL leaves a stale
/// file, which the next start detects via the recorded pid and replaces).
struct InstanceLock(PathBuf);

impl Drop for InstanceLock {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// Take the single-instance lock, or return the pid of the live holder.
fn acquire_instance_lock() -> Result<InstanceLock, u32> {
    let path = std::env::temp_dir().join("test262-runner.lock");
    loop {
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut f) => {
                use std::io::Write as _;
                let _ = write!(f, "{}", std::process::id());
                return Ok(InstanceLock(path));
            }
            Err(_) => {
                let pid: Option<u32> = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| t.trim().parse().ok());
                match pid {
                    Some(pid) if pid_alive(pid) => return Err(pid),
                    // Stale (holder died without cleanup, or unreadable): claim it and retry.
                    _ => {
                        let _ = std::fs::remove_file(&path);
                        continue;
                    }
                }
            }
        }
    }
}

/// Whether `pid` is a live process (via `tasklist`, which needs no winapi binding).
#[cfg(windows)]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("tasklist")
        .args(["/NH", "/FI", &format!("PID eq {pid}")])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains(&format!(" {pid} ")))
        .unwrap_or(false)
}

/// Whether `pid` is a live process (via `kill -0`, which needs no libc binding).
#[cfg(not(windows))]
fn pid_alive(pid: u32) -> bool {
    std::process::Command::new("kill")
        .arg("-0")
        .arg(pid.to_string())
        .stderr(std::process::Stdio::null())
        .status()
        .map(|st| st.success())
        .unwrap_or(false)
}

fn run_isolated(root: &Path, files: &[PathBuf]) -> Vec<(String, Outcome)> {
    if files.is_empty() {
        return Vec::new();
    }
    // Write the absolute path list once; workers read their slice by index.
    let paths_file = unique_tmp("paths");
    {
        let mut f = std::fs::File::create(&paths_file).expect("create paths file");
        for p in files {
            writeln!(f, "{}", p.display()).unwrap();
        }
    }

    // Shared work queue of [lo, hi) ranges and a slot per test for its result.
    let queue: Arc<Mutex<VecDeque<(usize, usize)>>> = Arc::new(Mutex::new(
        (0..files.len())
            .step_by(CHUNK)
            .map(|lo| (lo, (lo + CHUNK).min(files.len())))
            .collect(),
    ));
    let slots: Arc<Vec<Mutex<Option<Outcome>>>> =
        Arc::new((0..files.len()).map(|_| Mutex::new(None)).collect());
    let self_exe = std::env::current_exe().expect("current exe");
    let root_s = root.to_string_lossy().to_string();
    let paths_s = paths_file.to_string_lossy().to_string();

    let total = files.len();
    let done = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let nproc = std::env::var("T262_WORKERS")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .filter(|&n| n >= 1)
        .unwrap_or_else(|| {
            // Half the cores: workers can individually spike near MEM_CAP on the heavy Unicode
            // tests, and those cluster together in sorted order — full-width parallelism has
            // aligned several multi-GB spikes at once and exhausted machine RAM.
            (std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(4)
                / 2)
            .max(1)
        })
        .min(MAX_WORKERS);
    eprintln!("running {total} tests across {nproc} worker processes...");
    let handles: Vec<_> = (0..nproc)
        .map(|_| {
            let queue = Arc::clone(&queue);
            let slots = Arc::clone(&slots);
            let done = Arc::clone(&done);
            let self_exe = self_exe.clone();
            let root_s = root_s.clone();
            let paths_s = paths_s.clone();
            std::thread::spawn(move || {
                worker_loop(
                    &queue, &slots, &self_exe, &root_s, &paths_s, &done, total, started,
                );
            })
        })
        .collect();
    for h in handles {
        let _ = h.join();
    }
    let _ = std::fs::remove_file(&paths_file);

    // Drain the slots into (rel, outcome). Anything still empty never got scheduled (shouldn't
    // happen) — count it as a crash so totals stay honest.
    files
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let rel = rel_path(root, p);
            let outcome = slots[i]
                .lock()
                .unwrap()
                .take()
                .unwrap_or_else(|| Outcome::Fail("not executed".into()));
            (rel, outcome)
        })
        .collect()
}

/// One parent thread: pull a chunk, run it in a child process, record results, and on a child
/// crash re-enqueue the remainder past the offending test.
#[allow(clippy::too_many_arguments)]
fn worker_loop(
    queue: &Mutex<VecDeque<(usize, usize)>>,
    slots: &[Mutex<Option<Outcome>>],
    self_exe: &Path,
    root: &str,
    paths_file: &str,
    done: &AtomicUsize,
    total: usize,
    started: Instant,
) {
    loop {
        let (lo, hi) = match queue.lock().unwrap().pop_front() {
            Some(c) => c,
            None => return,
        };
        let out_file = unique_tmp("out");
        // Spawn the worker and wait with a deadline; kill it if it blows the time budget.
        let mut timed_out = false;
        let status = match worker_command(self_exe, root, paths_file, &out_file, lo, hi).spawn() {
            Ok(mut child) => {
                // The deadline is per-*test*, not per-chunk: it resets whenever the worker writes a
                // new result (the out file grows). So a chunk of merely-slow tests keeps running as
                // long as each finishes within CHUNK_TIMEOUT; only a genuinely stuck (e.g. infinite-
                // loop) test, which makes no progress for the whole window, is killed.
                let mut deadline = Instant::now() + chunk_timeout();
                let mut last_len = 0u64;
                let waited =
                    lumen_os::child::wait_or_kill(&mut child, Duration::from_millis(20), || {
                        let len = std::fs::metadata(&out_file).map(|m| m.len()).unwrap_or(0);
                        if len > last_len {
                            last_len = len;
                            deadline = Instant::now() + chunk_timeout();
                        }
                        Instant::now() >= deadline
                    });
                match waited {
                    Ok(Some(st)) => Ok(st),
                    Ok(None) => {
                        timed_out = true;
                        Err(std::io::Error::other("timed out"))
                    }
                    Err(e) => Err(e),
                }
            }
            Err(e) => Err(e),
        };

        let mut recorded = std::collections::HashSet::new();
        if let Ok(text) = std::fs::read_to_string(&out_file) {
            for line in text.lines() {
                if let Some((idx, outcome)) = decode_line(line) {
                    if idx < slots.len() {
                        *slots[idx].lock().unwrap() = Some(outcome);
                        recorded.insert(idx);
                    }
                }
            }
        }
        let _ = std::fs::remove_file(&out_file);

        // First index in the chunk with no recorded result = the test the child died on — unless
        // the worker exited cleanly (voluntary memory retirement): then nothing is blamed and the
        // remainder just re-queues on a fresh process.
        let mut finalized = recorded.len();
        if let Some(crashed) = (lo..hi).find(|i| !recorded.contains(i)) {
            if !timed_out && matches!(&status, Ok(st) if st.success()) {
                queue.lock().unwrap().push_back((crashed, hi));
                let prev = done.fetch_add(finalized, Ordering::Relaxed);
                let _ = prev;
                continue;
            }
            let why = if timed_out {
                "timed out (no progress — pathologically slow / infinite test)".to_string()
            } else {
                match status {
                    Ok(s) => format!("worker died ({s}) — likely stack overflow"),
                    Err(e) => format!("worker spawn failed: {e}"),
                }
            };
            *slots[crashed].lock().unwrap() = Some(Outcome::Fail(why));
            finalized += 1;
            if crashed + 1 < hi {
                queue.lock().unwrap().push_back((crashed + 1, hi));
            }
        }

        // Live progress to stderr (~every 2%), so a redirected run still shows it is advancing.
        let prev = done.fetch_add(finalized, Ordering::Relaxed);
        let now = prev + finalized;
        let step = (total / 50).max(1);
        if now / step != prev / step || now == total {
            let pct = 100.0 * now as f64 / total as f64;
            let secs = started.elapsed().as_secs_f64();
            let rate = if secs > 0.0 { now as f64 / secs } else { 0.0 };
            let eta = if rate > 0.0 {
                (total - now) as f64 / rate
            } else {
                0.0
            };
            eprintln!("  progress: {now}/{total} ({pct:.0}%)  {rate:.0} tests/s  eta {eta:.0}s",);
        }
    }
}

fn run_worker(argv: &[String]) {
    // One file can suspend 25 generators in each of two execution modes.
    // 50 x 16 MiB fits the remaining address space even just below the
    // worker's retirement threshold. Leave the driver's own stack intact.
    #[cfg(target_os = "linux")]
    {
        use lumen_os::sched::{install, OsScheduler};
        static SCHEDULER: OsScheduler = OsScheduler::with_engine_stack_limit(16 << 20);
        install(&SCHEDULER).expect("install worker stack limit");
    }
    // Die with the parent: an interrupted orchestrator (Ctrl-C, kill, tool timeout) must not
    // leave workers running — orphans from successive runs stack up and exhaust RAM. When the
    // parent disappears we get reparented (parent id changes), which this watchdog polls for.
    // Unix-only: Windows does not reparent orphans, so there is no parent-id change to observe.
    #[cfg(unix)]
    {
        let parent = std::os::unix::process::parent_id();
        std::thread::spawn(move || loop {
            if std::os::unix::process::parent_id() != parent {
                std::process::exit(0);
            }
            std::thread::sleep(Duration::from_millis(300));
        });
    }
    // Run on a thread with a large stack: a tree-walker (and especially generators/async, which
    // add frames) needs headroom for legitimately deep — but depth-bounded — recursion. The child's
    // 8 MiB main-thread stack is not enough.
    let argv: Vec<String> = argv.to_vec();
    std::thread::Builder::new()
        .stack_size(512 * 1024 * 1024)
        .spawn(move || run_worker_inner(&argv))
        .expect("spawn worker thread")
        .join()
        .expect("worker thread");
}

/// The heap counter excludes stacks reserved by suspended generators and allocator
/// arenas. Linux charges both against the worker's address-space ceiling. Retire
/// between tests while several more threads can still start within a single test.
/// When procfs is unavailable the heap and hard process limits still apply.
#[cfg(target_os = "linux")]
fn address_space_pressure(status: &str) -> bool {
    status.lines().any(|line| {
        line.strip_prefix("VmSize:")
            .and_then(|tail| tail.split_whitespace().next())
            .and_then(|kib| kib.parse::<u64>().ok())
            .is_some_and(|kib| kib >= WORKER_AS_LIMIT_KIB / 2)
    })
}

fn retire_worker() -> bool {
    if ALLOC.live() > MEM_SOFT_CAP {
        return true;
    }
    #[cfg(target_os = "linux")]
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        return address_space_pressure(&status);
    }
    false
}

#[cfg(all(test, target_os = "linux"))]
#[test]
fn retire_for_reserved_address_space_even_when_rss_is_small() {
    let threshold = WORKER_AS_LIMIT_KIB / 2;
    assert!(address_space_pressure(&format!(
        "VmRSS:\t2000 kB\nVmSize:\t{threshold} kB\n"
    )));
    assert!(!address_space_pressure(&format!(
        "VmPeak: {threshold} kB\nVmSize: {} kB\n",
        threshold - 1
    )));
    assert!(!address_space_pressure("VmSize: unknown"));
}

fn run_worker_inner(argv: &[String]) {
    std::panic::set_hook(Box::new(|_| {}));
    let root = PathBuf::from(&argv[2]);
    let paths_file = &argv[3];
    let out_file = &argv[4];
    let lo: usize = argv[5].parse().unwrap_or(0);
    let hi: usize = argv[6].parse().unwrap_or(0);

    let harness = Harness::build(&root);
    let paths: Vec<String> = std::fs::read_to_string(paths_file)
        .unwrap_or_default()
        .lines()
        .map(String::from)
        .collect();
    let mut out = std::fs::File::create(out_file).expect("create worker out");

    for idx in lo..hi {
        let Some(path) = paths.get(idx) else { break };
        let outcome = run_one(Path::new(path), &harness);
        let (kind, reason) = match outcome {
            Outcome::Pass => ('P', String::new()),
            Outcome::Fail(r) => ('F', r),
            Outcome::Skip(r) => ('S', r),
        };
        let reason = reason.replace(['\t', '\n', '\r'], " ");
        // Flush per line so a stack overflow on the NEXT test still leaves this result on disk.
        let _ = writeln!(out, "{idx}\t{kind}\t{reason}");
        let _ = out.flush();
        // The parent requeues only the unrecorded suffix on a fresh process.
        if idx + 1 < hi && retire_worker() {
            std::process::exit(0);
        }
    }
}

fn decode_line(line: &str) -> Option<(usize, Outcome)> {
    let mut parts = line.splitn(3, '\t');
    let idx: usize = parts.next()?.parse().ok()?;
    let kind = parts.next()?;
    let reason = parts.next().unwrap_or("").to_string();
    let outcome = match kind {
        "P" => Outcome::Pass,
        "S" => Outcome::Skip(reason),
        _ => Outcome::Fail(reason),
    };
    Some((idx, outcome))
}

/// The child-process command for one worker chunk. On Unix it runs under `ulimit -v` so a runaway
/// allocation hits the address-space limit (malloc fails → worker aborts → recorded as a crash)
/// rather than exhausting system RAM. Elsewhere there is no shell limit; `MEM_CAP` still applies.
fn worker_command(
    self_exe: &Path,
    root: &str,
    paths_file: &str,
    out_file: &Path,
    lo: usize,
    hi: usize,
) -> std::process::Command {
    if cfg!(unix) {
        let worker_cmd = format!(
            "ulimit -v {limit} 2>/dev/null; exec {exe} --worker {root} {paths} {out} {lo} {hi}",
            limit = WORKER_AS_LIMIT_KIB,
            exe = shell_quote(&self_exe.to_string_lossy()),
            root = shell_quote(root),
            paths = shell_quote(paths_file),
            out = shell_quote(&out_file.to_string_lossy()),
        );
        let mut cmd = std::process::Command::new("/bin/sh");
        cmd.arg("-c").arg(worker_cmd);
        // Keep glibc's per-thread arenas from exhausting the child's virtual
        // address space in a single test with many simultaneous coroutines.
        #[cfg(all(target_os = "linux", target_env = "gnu"))]
        if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
            cmd.env("MALLOC_ARENA_MAX", "2");
        }
        cmd
    } else {
        let mut cmd = std::process::Command::new(self_exe);
        cmd.arg("--worker")
            .arg(root)
            .arg(paths_file)
            .arg(out_file)
            .arg(lo.to_string())
            .arg(hi.to_string());
        cmd
    }
}

/// POSIX single-quote a string so it survives `/bin/sh -c` as one argument.
fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn unique_tmp(tag: &str) -> PathBuf {
    static N: AtomicU32 = AtomicU32::new(0);
    let n = N.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("t262_{}_{tag}_{n}", std::process::id()))
}

// ---------------------------------------------------------------------------------------------
// Reporting
// ---------------------------------------------------------------------------------------------

fn report_results(results: &[(String, Outcome)], targets: &[String]) {
    let mut by_cat: std::collections::BTreeMap<String, Tally> = std::collections::BTreeMap::new();
    let mut skip_reasons: std::collections::BTreeMap<String, u32> = Default::default();
    let mut fail_buckets: std::collections::HashMap<String, u32> = Default::default();
    let mut total = Tally::default();
    for (rel, outcome) in results {
        let t = by_cat.entry(category(rel)).or_default();
        match outcome {
            Outcome::Pass => {
                t.pass += 1;
                total.pass += 1;
            }
            Outcome::Fail(why) => {
                t.fail += 1;
                total.fail += 1;
                *fail_buckets.entry(bucket(why)).or_default() += 1;
            }
            Outcome::Skip(reason) => {
                t.skip += 1;
                total.skip += 1;
                *skip_reasons.entry(reason.clone()).or_default() += 1;
            }
        }
    }

    println!(
        "\n{:<48} {:>7} {:>7} {:>7}",
        "category", "pass", "fail", "skip"
    );
    println!("{}", "-".repeat(72));
    for (cat, t) in &by_cat {
        println!("{cat:<48} {:>7} {:>7} {:>7}", t.pass, t.fail, t.skip);
    }
    println!("{}", "-".repeat(72));
    println!(
        "{:<48} {:>7} {:>7} {:>7}",
        "TOTAL", total.pass, total.fail, total.skip
    );
    let ran = total.pass + total.fail;
    let pct = if ran > 0 {
        100.0 * total.pass as f64 / ran as f64
    } else {
        0.0
    };
    println!(
        "\npass rate (excl. skipped): {pct:.1}%  ({}/{})",
        total.pass, ran
    );
    if !skip_reasons.is_empty() {
        let parts: Vec<String> = skip_reasons
            .iter()
            .map(|(r, n)| format!("{r}={n}"))
            .collect();
        println!("skips: {}", parts.join(", "));
    }

    let mut buckets: Vec<(String, u32)> = fail_buckets.into_iter().collect();
    buckets.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    if !buckets.is_empty() {
        println!("\ntop failure reasons:");
        for (reason, n) in buckets.iter().take(25) {
            println!("  {n:>5}  {reason}");
        }
    }

    if std::env::var("T262_SAMPLES").is_ok() {
        let grep = std::env::var("T262_GREP").ok();
        let cap: usize = std::env::var("T262_CAP")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(40);
        println!("\nsample failures:");
        for (rel, outcome) in results
            .iter()
            .filter(|(_, o)| matches!(o, Outcome::Fail(_)))
            .filter(|(_, o)| match (&grep, o) {
                (Some(g), Outcome::Fail(why)) => why.contains(g.as_str()),
                _ => true,
            })
            .take(cap)
        {
            if let Outcome::Fail(why) = outcome {
                println!("  {rel}\n      {why}");
            }
        }
    }

    if let Err(e) = report::write(&by_cat, total, targets) {
        eprintln!("warning: could not write report: {e}");
    }
}

/// Normalise a failure message into a coarse bucket (strip quoted/identifier specifics) so the
/// histogram groups like causes together.
fn bucket(why: &str) -> String {
    let mut out = String::new();
    let mut chars = why.chars().peekable();
    let mut words = 0;
    while let Some(c) = chars.next() {
        if c == '\'' || c == '"' || c == '«' {
            out.push('X');
            for d in chars.by_ref() {
                if d == '\'' || d == '"' || d == '»' {
                    break;
                }
            }
            continue;
        }
        if c == ' ' {
            words += 1;
            if words >= 7 {
                break;
            }
        }
        if c.is_ascii_digit() {
            continue;
        }
        out.push(c);
    }
    out.trim().to_string()
}

fn category(rel: &str) -> String {
    let parts: Vec<&str> = rel.split('/').collect();
    match parts.len() {
        0 => "?".into(),
        1 => parts[0].into(),
        _ => format!("{}/{}", parts[0], parts[1]),
    }
}

fn rel_path(root: &Path, p: &Path) -> String {
    p.strip_prefix(root.join("test"))
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

// ---------------------------------------------------------------------------------------------
// Running a single test (used inside a worker process)
// ---------------------------------------------------------------------------------------------

/// Isolate ordinary panics inside lumen as a `Fail`. (A stack overflow still aborts the worker —
/// the parent handles that as a crash.)
fn run_one(path: &Path, harness: &Harness) -> Outcome {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_one_inner(path, harness)
    }))
    .unwrap_or_else(|_| Outcome::Fail("panicked".into()))
}

fn run_one_inner(path: &Path, harness: &Harness) -> Outcome {
    let src = match std::fs::read_to_string(path) {
        Ok(s) => s,
        Err(_) => return Outcome::Skip("unreadable".into()),
    };
    // Stale upstream test: it quotes the old FunctionDeclarationInstantiation step that appended
    // "arguments" to parameterNames, which blocked Annex B promotion of `{ function arguments(){} }`.
    // The current spec only adds "arguments" to paramBindings, so the block function IS promoted
    // (reusing the arguments binding) - as V8 and SpiderMonkey do, and as
    // staging/sm/lexical-environment/block-scoped-functions-annex-b-arguments.js and
    // staging/sm/regress/regress-602621.js require. lumen follows the current spec.
    if path.ends_with("annexB/language/function-code/block-decl-func-skip-arguments.js") {
        return Outcome::Skip(
            "upstream: stale, contradicts current FunctionDeclarationInstantiation".into(),
        );
    }
    let fm = Frontmatter::parse(&src);

    if fm.has_flag("module") {
        return run_module(path, &src, harness, &fm);
    }
    let is_async = fm.has_flag("async");

    if fm.has_flag("raw") {
        return if is_async {
            check_async("", &src, false, &fm, path)
        } else {
            check("", &src, false, &fm, path)
        };
    }

    let mut preamble = harness.base.clone();
    // Async tests report completion via `$DONE`, defined in the implicitly-included doneprintHandle.
    if is_async && !fm.includes.iter().any(|i| i == "doneprintHandle.js") {
        preamble.push_str(&harness.include("doneprintHandle.js"));
        preamble.push('\n');
    }
    for inc in &fm.includes {
        preamble.push_str(&harness.include(inc));
        preamble.push('\n');
    }
    let judge = |test_src: &str, strict: bool| {
        if is_async {
            check_async(&preamble, test_src, strict, &fm, path)
        } else {
            check(&preamble, test_src, strict, &fm, path)
        }
    };

    let mut ran = false;
    if !fm.has_flag("onlyStrict") {
        ran = true;
        if let r @ (Outcome::Fail(_) | Outcome::Skip(_)) = judge(&src, false) {
            return r;
        }
    }
    if !fm.has_flag("noStrict") {
        ran = true;
        let strict = format!("\"use strict\";\n{src}");
        if let r @ (Outcome::Fail(_) | Outcome::Skip(_)) = judge(&strict, true) {
            return r;
        }
    }
    if ran {
        Outcome::Pass
    } else {
        Outcome::Skip("no-variant".into())
    }
}

/// A fresh engine wired with a filesystem module loader (for dynamic `import()`), resolving
/// specifiers relative to the importing file (defaulting to `path` for top-level script imports).
fn engine_for(path: &Path) -> Engine {
    let mut engine = Engine::new();
    engine.set_module_loader(|spec: &str, referrer: &str| {
        // A dynamic import's referrer is `import.meta.url`, a `file://` URL; the rest are path
        // keys. Reduce to a path either way.
        let referrer = referrer.strip_prefix("file://").unwrap_or(referrer);
        let base = Path::new(referrer).parent()?;
        let resolved = normalize_path(&base.join(spec));
        // Read raw bytes and decode latin-1 style (byte == char), so binary modules imported
        // with `type: "bytes"` round-trip losslessly.
        let bytes = std::fs::read(&resolved).ok()?;
        let text: String = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => e.into_bytes().iter().map(|&b| b as char).collect(),
        };
        Some((resolved.to_string_lossy().into_owned(), text))
    });
    engine.set_import_base(&normalize_path(path).to_string_lossy());
    engine
}

/// An engine that ran the harness. Per INTERPRETING.md, harness files are separate scripts and never receive the
/// "use strict" prefix — only the test source does.
fn engine_with(preamble: &str, fm: &Frontmatter, path: &Path) -> Result<Engine, Outcome> {
    let mut engine = engine_for(path);
    match engine.eval(preamble, false) {
        Ok(Completion::Value(_)) => {}
        Ok(Completion::Throw { name, message }) => return Err(Outcome::Fail(format!("harness threw {name}: {message}"))),
        Err(e) => return Err(Outcome::Fail(format!("harness SyntaxError: {}", e.message))),
    }
    #[cfg(feature = "saved")]
    if saved_mode() != 0 {
        let state = engine.save_state(&[]).map_err(|e| Outcome::Fail(format!("save harness: {e}")))?;
        engine = engine_for(path);
        engine.restore_state(&state).map_err(|e| Outcome::Fail(format!("load harness: {e}")))?;
    }
    engine.set_can_block(!fm.has_flag("CanBlockIsFalse"));
    Ok(engine)
}

#[cfg(feature = "saved")]
fn saved_mode() -> u32 {
    std::env::var("T262_SAVED").ok().and_then(|mode| mode.parse().ok()).unwrap_or(0)
}

/// Run `src` and its jobs, the first of them each in an engine of its own. What was printed before is in `console`.
#[cfg(feature = "saved")]
fn eval_moving(engine: &mut Engine, src: &str, path: &Path, console: &mut Vec<String>) -> Result<Completion, lumen_js::ParseError> {
    const MOST_MOVES: usize = 25;
    let thrown = |name: &str, message: String| Ok(Completion::Throw { name: name.into(), message });
    if let Err(error) = engine.eval_value(src)? {
        return Ok(engine.describe_throw(error));
    }
    for _ in 0..MOST_MOVES {
        if !engine.has_pending_jobs() {
            break;
        }
        let state = match engine.save_state(&[]) {
            Ok(state) => state,
            Err(e) => return thrown("save", e.to_string().rsplit(": ").next().unwrap_or_default().into()),
        };
        console.extend(engine.take_console());
        *engine = engine_for(path);
        if let Err(e) = engine.restore_state(&state) {
            return thrown("load", e.to_string());
        }
        engine.run_one_job();
    }
    engine.eval("0", false)
}

/// Whether the state of `engine` is the same in an engine that loads it.
#[cfg(feature = "saved")]
fn saved_again(engine: &mut Engine) -> Result<(), String> {
    let state = engine.save_state(&[]).map_err(|e| {
        let e = e.to_string();
        // The part before it says where the object is, which is different for each test.
        format!("save: {}", e.rsplit(": ").next().unwrap_or(&e))
    })?;
    let mut second = Engine::new();
    second.restore_state(&state).map_err(|e| format!("load: {e}"))?;
    let again = second.save_state(&[]).map_err(|e| format!("save again: {e}"))?;
    if again == state {
        return Ok(());
    }
    let body = |state| lumen_common::image::saved::Saved::parse(state).map(|saved| saved.body);
    let (Ok(a), Ok(b)) = (body(&state), body(&again)) else { return Err("a state is damaged".into()) };
    let differ = |from| a.iter().zip(b).skip(from).position(|(a, b)| a != b).map(|at| from + at);
    // The first difference may be that of the whole size.
    let at = differ(12).or(differ(0)).unwrap_or(a.len().min(b.len()));
    let near = |bytes: &[u8]| bytes[at.saturating_sub(40)..bytes.len().min(at + 24)].escape_ascii().to_string();
    Err(format!("a state changes ({}, {} bytes, at {at}: {} != {})", a.len(), b.len(), near(a), near(b)))
}

/// Run an `async`-flagged test, judging by the `$DONE` completion message printed to the console.
fn check_async(preamble: &str, src: &str, strict: bool, fm: &Frontmatter, path: &Path) -> Outcome {
    let mut engine = match engine_with(preamble, fm, path) {
        Ok(engine) => engine,
        Err(outcome) => return outcome,
    };
    let mut console = Vec::new();
    #[cfg(feature = "saved")]
    let result = if saved_mode() == 2 { eval_moving(&mut engine, src, path, &mut console) } else { engine.eval(src, strict) };
    #[cfg(not(feature = "saved"))]
    let result = engine.eval(src, strict);
    match result {
        Err(e) => return Outcome::Fail(format!("unexpected SyntaxError: {}", e.message)),
        Ok(Completion::Throw { name, message }) => {
            return Outcome::Fail(format!("unexpected throw {name}: {message}"));
        }
        Ok(Completion::Value(_)) => {}
    }
    console.extend(engine.take_console());
    if console.iter().any(|l| l == "Test262:AsyncTestComplete") {
        Outcome::Pass
    } else if let Some(fail) = console
        .iter()
        .find(|l| l.starts_with("Test262:AsyncTestFailure:"))
    {
        Outcome::Fail(format!(
            "async: {}",
            &fail["Test262:AsyncTestFailure:".len()..]
        ))
    } else {
        Outcome::Fail("async test did not signal completion".into())
    }
}

/// Normalize a path, collapsing `.`/`..` segments (without touching the filesystem).
fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in p.components() {
        match comp {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            c => out.push(c.as_os_str()),
        }
    }
    out
}

/// Run a `module`-flagged test: evaluate the harness as a script (for the global helpers), then
/// load the test as an ES module with a filesystem loader resolving relative specifiers.
fn run_module(path: &Path, src: &str, harness: &Harness, fm: &Frontmatter) -> Outcome {
    let is_async = fm.has_flag("async");
    let mut preamble = harness.base.clone();
    // Async tests report completion via `$DONE`, defined in the implicitly-included
    // doneprintHandle (routed through `print` to the engine console).
    if is_async && !fm.includes.iter().any(|i| i == "doneprintHandle.js") {
        preamble.push_str(&harness.include("doneprintHandle.js"));
        preamble.push('\n');
    }
    for inc in &fm.includes {
        preamble.push_str(&harness.include(inc));
        preamble.push('\n');
    }
    let mut engine = match engine_with(&preamble, fm, path) {
        Ok(engine) => engine,
        Err(outcome) => return outcome,
    };
    // Normalized so a self-import by a fixture resolves to this same registration ("./x/../a.js"
    // and "a.js" must be one module, not two evaluations).
    let key = normalize_path(path).to_string_lossy().into_owned();
    let loader = |spec: &str, referrer: &str| -> Option<(String, String)> {
        // A dynamic import's referrer is the `file://` `import.meta.url`; static keys are paths.
        let referrer = referrer.strip_prefix("file://").unwrap_or(referrer);
        let base = Path::new(referrer).parent()?;
        let resolved = normalize_path(&base.join(spec));
        // Raw bytes, decoded latin-1 style when not UTF-8 (binary `type: "bytes"` modules).
        let bytes = std::fs::read(&resolved).ok()?;
        let text: String = match String::from_utf8(bytes) {
            Ok(t) => t,
            Err(e) => e.into_bytes().iter().map(|&b| b as char).collect(),
        };
        Some((resolved.to_string_lossy().into_owned(), text))
    };
    let result = engine.eval_module(src, &key, loader);
    if is_async {
        // A negative async module still judges by its parse/link/runtime error.
        if fm.negative.is_some() {
            return judge_module(result, fm);
        }
        match result {
            Err(e) => return Outcome::Fail(format!("unexpected SyntaxError: {}", e.message)),
            Ok(Completion::Throw { name, message }) => {
                return Outcome::Fail(format!("unexpected throw {name}: {message}"));
            }
            Ok(Completion::Value(_)) => {}
        }
        let console = engine.take_console();
        if console.iter().any(|l| l == "Test262:AsyncTestComplete") {
            return Outcome::Pass;
        }
        if let Some(fail) = console
            .iter()
            .find(|l| l.starts_with("Test262:AsyncTestFailure:"))
        {
            return Outcome::Fail(format!(
                "async: {}",
                &fail["Test262:AsyncTestFailure:".len()..]
            ));
        }
        return Outcome::Fail("async test did not signal completion".into());
    }
    judge_module(result, fm)
}

fn judge_module(result: Result<Completion, lumen_js::ParseError>, fm: &Frontmatter) -> Outcome {
    match (&fm.negative, result) {
        (None, Ok(Completion::Value(_))) => Outcome::Pass,
        (None, Ok(Completion::Throw { name, message })) => {
            Outcome::Fail(format!("unexpected throw {name}: {message}"))
        }
        (None, Err(e)) => Outcome::Fail(format!("unexpected SyntaxError: {}", e.message)),
        // A parse/early/resolution error surfaces as a SyntaxError (thrown or at parse time).
        (Some(neg), Err(_))
            if matches!(neg.phase, Phase::Parse | Phase::Early | Phase::Resolution) =>
        {
            if neg.error_type == "SyntaxError" {
                Outcome::Pass
            } else {
                Outcome::Fail(format!("parse error but expected {}", neg.error_type))
            }
        }
        (Some(neg), Ok(Completion::Throw { name, .. })) => {
            if name == neg.error_type {
                Outcome::Pass
            } else {
                Outcome::Fail(format!("expected {}, threw {name}", neg.error_type))
            }
        }
        (Some(neg), Ok(Completion::Value(_))) => Outcome::Fail(format!(
            "expected {} but completed normally",
            neg.error_type
        )),
        (Some(neg), Err(e)) => Outcome::Fail(format!(
            "expected runtime {} but parse failed: {}",
            neg.error_type, e.message
        )),
    }
}

/// Run one assembled program and judge it against the negative expectation.
fn check(preamble: &str, src: &str, strict: bool, fm: &Frontmatter, path: &Path) -> Outcome {
    let mut engine = match engine_with(preamble, fm, path) {
        Ok(engine) => engine,
        Err(outcome) => return outcome,
    };
    let result = engine.eval(src, strict);
    #[cfg(feature = "saved")]
    if saved_mode() == 2 && fm.negative.is_none() && matches!(result, Ok(Completion::Value(_))) {
        if let Err(why) = saved_again(&mut engine) {
            return Outcome::Fail(why);
        }
    }
    match (&fm.negative, result) {
        (None, Ok(Completion::Value(_))) => Outcome::Pass,
        (None, Ok(Completion::Throw { name, message })) => {
            Outcome::Fail(format!("unexpected throw {name}: {message}"))
        }
        (None, Err(e)) => Outcome::Fail(format!("unexpected SyntaxError: {}", e.message)),

        (Some(neg), Err(_))
            if matches!(neg.phase, Phase::Parse | Phase::Early | Phase::Resolution) =>
        {
            if neg.error_type == "SyntaxError" {
                Outcome::Pass
            } else {
                Outcome::Fail(format!("parse error but expected {}", neg.error_type))
            }
        }
        (Some(neg), Ok(Completion::Throw { name, .. }))
            if matches!(neg.phase, Phase::Parse | Phase::Early | Phase::Resolution) =>
        {
            if name == neg.error_type {
                Outcome::Pass
            } else {
                Outcome::Fail(format!(
                    "expected {} at {:?}, threw {name}",
                    neg.error_type, neg.phase
                ))
            }
        }

        (Some(neg), Ok(Completion::Throw { name, .. })) => {
            if name == neg.error_type {
                Outcome::Pass
            } else {
                Outcome::Fail(format!("expected {}, threw {name}", neg.error_type))
            }
        }
        (Some(neg), Ok(Completion::Value(_))) => Outcome::Fail(format!(
            "expected {} but completed normally",
            neg.error_type
        )),
        (Some(neg), Err(e)) => Outcome::Fail(format!(
            "expected runtime {} but parse failed: {}",
            neg.error_type, e.message
        )),
    }
}

// ---------------------------------------------------------------------------------------------
// Test discovery
// ---------------------------------------------------------------------------------------------

fn collect(dir: &Path, out: &mut Vec<PathBuf>) {
    if dir.is_file() {
        if is_test_file(dir) {
            out.push(dir.to_path_buf());
        }
        return;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, out);
        } else if is_test_file(&path) {
            out.push(path);
        }
    }
}

fn is_test_file(path: &Path) -> bool {
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
    name.ends_with(".js") && !name.ends_with("_FIXTURE.js")
}

fn find_root() -> Option<PathBuf> {
    if let Ok(p) = std::env::var("TEST262") {
        let p = PathBuf::from(p);
        if p.join("test").is_dir() {
            return Some(p);
        }
    }
    let mut dir = std::env::current_dir().ok()?;
    loop {
        let candidate = dir.join("test262");
        if candidate.join("test").is_dir() && candidate.join("harness").is_dir() {
            return Some(candidate);
        }
        if !dir.pop() {
            return None;
        }
    }
}
