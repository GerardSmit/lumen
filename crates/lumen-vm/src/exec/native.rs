//! Turning `lumen-codegen` IR into code that runs on this host, for every language's JIT front
//! end: the target's pointer types, the per-target backend (machine code in executable memory on
//! x86-64, AArch64 and 32-bit ARM Linux; a WebAssembly module instantiated by the embedder on
//! wasm32; nothing elsewhere), loading with eviction retries when executable memory runs out, and
//! the background compile thread.
//!
//! [`generate`] is the pure half of a compile (it touches no engine state and may run on the
//! [`worker`]); [`load`] places the result and must run on the engine thread.

use lumen_codegen::{MemKind, Type};

/// The IR type of a pointer on this target: I64 on 64-bit hosts, I32 on wasm32.
#[cfg(target_pointer_width = "64")]
pub const PTR: Type = Type::I64;
#[cfg(target_pointer_width = "32")]
pub const PTR: Type = Type::I32;
/// A handle payload loaded zero-extended to I64 (on 32-bit hosts bytes 12..16 of a handle
/// value are padding; see `value`).
#[cfg(target_pointer_width = "64")]
pub const HANDLE_AS_I64: MemKind = MemKind::I64;
#[cfg(target_pointer_width = "32")]
pub const HANDLE_AS_I64: MemKind = MemKind::I64U32;
/// The memory access loading or storing a pointer.
#[cfg(target_pointer_width = "64")]
pub const PTR_MEM: MemKind = MemKind::I64;
#[cfg(target_pointer_width = "32")]
pub const PTR_MEM: MemKind = MemKind::I32;
/// A `u32` field loaded zero-extended to a pointer-sized ([`PTR`]) integer, to compare with a
/// `usize`.
#[cfg(target_pointer_width = "64")]
pub const U32_AS_PTR: MemKind = MemKind::I64U32;
#[cfg(target_pointer_width = "32")]
pub const U32_AS_PTR: MemKind = MemKind::I32;

/// Instantiates a WebAssembly module of one function over the engine's memory and table and
/// returns the function's table index (wasm32 only; see [`config`]).
pub type WasmHost = fn(&[u8]) -> Option<u32>;

/// Code loaded by [`load`]: `keep` owns the memory (dropping it frees the code), `entry` is the
/// address of the first function (on wasm32 its table index).
pub struct Loaded {
    pub keep: Box<dyn std::any::Any>,
    pub entry: usize,
    /// Bytes of machine code (0 on wasm32).
    pub len: usize,
    /// The start of the machine code (null on wasm32).
    pub start: *const u8,
    /// Where the code that rarely runs is, and its bytes, if it is not with the rest.
    pub rare: (*const u8, usize),
}

/// The function a generated entry is called through: `fn(frame) -> exit word` of the convention of
/// [`Signature::own`](lumen_codegen::ir::Signature::own).
#[cfg(target_arch = "x86_64")]
pub type Entry<F> = unsafe extern "sysv64" fn(*mut F) -> u64;
#[cfg(not(target_arch = "x86_64"))]
pub type Entry<F> = unsafe extern "C" fn(*mut F) -> u64;

pub use backend::{code_bytes, config, generate, load, stack_bytes, Config, Payload};

/// x86-64, AArch64 and 32-bit ARM Linux: machine code in executable memory. iOS forbids runtime
/// code generation, so it keeps the interpreter.
#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", not(target_os = "ios")),
    all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
))]
mod backend {
    use super::*;
    use crate::exec::tier::EVICT_ROUNDS;
    #[cfg(target_arch = "aarch64")]
    use lumen_codegen::aarch64 as native;
    #[cfg(target_arch = "arm")]
    use lumen_codegen::arm32 as native;
    #[cfg(target_arch = "x86_64")]
    use lumen_codegen::x64 as native;

    pub struct Config {
        native: native::Config,
        alignment: usize,
    }

    pub type Payload = native::Compiled;

    /// The host backend's configuration: entry `alignment` (16 or 64), CPU `features` bits of
    /// `lumen_common::target` (`None`: the backend's own host detection).
    pub fn config(alignment: usize, features: Option<u64>, _wasm_host: Option<WasmHost>) -> Config {
        let native = native::Config::host(None);
        #[cfg(target_arch = "aarch64")]
        let native = match features {
            Some(features) => native::Config { features, ..native },
            None => native,
        };
        #[cfg(target_arch = "x86_64")]
        let native = match features {
            Some(bits) => native::Config {
                features: native::Features::from_bits(bits),
                ..native
            },
            None => native,
        };
        #[cfg(target_arch = "x86_64")]
        let native = native::Config { short_calls: true, ..native };
        #[cfg(target_arch = "arm")]
        let _ = features;
        Config { native, alignment }
    }

    pub fn generate(func: lumen_codegen::Function, cfg: &Config) -> Result<Payload, String> {
        #[cfg(target_arch = "aarch64")]
        let loop_alignment = if cfg.alignment == 64 { 64 } else { 4 };
        #[cfg(any(target_arch = "x86_64", target_arch = "arm"))]
        let loop_alignment = if cfg.alignment == 64 { 64 } else { 1 };
        native::compile_owned_aligned(func, &cfg.native, loop_alignment)
    }

    /// The machine code of p, before relocation.
    pub fn code_bytes(p: &Payload) -> &[u8] {
        &p.code
    }

    /// The bytes of the native stack that a call of p takes.
    pub fn stack_bytes(p: &Payload) -> usize {
        p.stack as usize
    }

    /// Place `compiled` among the code of this thread, which alone runs it, resolving import `id` with
    /// `resolve(id, addrs)`
    /// (`addrs[0]` is the function's own address). When executable memory is exhausted,
    /// `evict(bytes)` may free some (returning whether it did) and the load is retried.
    pub fn load(
        compiled: Payload,
        cfg: &Config,
        resolve: &dyn Fn(u32, &[u64]) -> Option<u64>,
        evict: &mut dyn FnMut(usize) -> bool,
    ) -> Result<Loaded, String> {
        let compiled = [compiled];
        let alignment = cfg.alignment;
        let place = || native::load_at(&compiled, alignment, lumen_os::jitmem::Place::Thread, resolve);
        let mut loaded = place();
        for round in 0..EVICT_ROUNDS {
            if !matches!(&loaded, Err(e) if e == lumen_os::jitmem::EXEC_EXHAUSTED) {
                break;
            }
            if !evict(lumen_os::jitmem::last_failed_len().max(1) << round) {
                break;
            }
            loaded = place();
        }
        let (mem, addrs) = loaded?;
        Ok(Loaded {
            entry: addrs[0] as usize,
            len: mem.parts()[0].1,
            start: mem.as_ptr(),
            rare: mem.parts()[1],
            keep: Box::new(mem),
        })
    }
}

/// wasm32: a WebAssembly module over the engine's own memory and function table, instantiated
/// by the embedder's [`WasmHost`]; the entry is the table index it returns (on wasm32 a function
/// pointer *is* a table index, called with a type-checked `call_indirect`).
#[cfg(target_arch = "wasm32")]
mod backend {
    use super::*;

    pub struct Config {
        host: Option<WasmHost>,
    }

    pub type Payload = lumen_codegen::Function;

    pub fn config(_alignment: usize, _features: Option<u64>, wasm_host: Option<WasmHost>) -> Config {
        Config { host: wasm_host }
    }

    pub fn generate(func: lumen_codegen::Function, _cfg: &Config) -> Result<Payload, String> {
        Ok(func)
    }

    pub fn code_bytes(_p: &Payload) -> &[u8] {
        &[]
    }

    pub fn stack_bytes(_p: &Payload) -> usize {
        0
    }

    pub fn load(
        func: Payload,
        cfg: &Config,
        resolve: &dyn Fn(u32, &[u64]) -> Option<u64>,
        _evict: &mut dyn FnMut(usize) -> bool,
    ) -> Result<Loaded, String> {
        let wcfg = lumen_codegen::wasm::Config { ptr32: true };
        let host = cfg.host.ok_or("no wasm JIT host")?;
        // Only the built-in host knows how to bind stable helpers as
        // function imports. A custom host still receives a table-only module.
        #[cfg(feature = "wasm-host")]
        let linked = std::ptr::fn_addr_eq(host, crate::wasm_host::jit_instantiate as WasmHost)
            .then_some(crate::wasm_host::instantiate_linked as fn(&[u8], &[u32]) -> Option<u32>);
        #[cfg(not(feature = "wasm-host"))]
        let linked: Option<fn(&[u8], &[u32]) -> Option<u32>> = None;
        let (bytes, slots) = lumen_codegen::wasm::compile_jit(
            func, &wcfg, |id| resolve(id, &[]).map(|a| a as u32), linked.is_some(),
        )?;
        let index = match linked {
            Some(bind) => bind(&bytes, &slots),
            None => host(&bytes),
        }.ok_or("the wasm JIT host did not instantiate the module")?;
        Ok(Loaded {
            keep: Box::new(()),
            entry: index as usize,
            len: 0,
            start: std::ptr::null(),
            rare: (std::ptr::null(), 0),
        })
    }
}

#[cfg(not(any(
    target_arch = "x86_64",
    target_arch = "wasm32",
    all(target_arch = "aarch64", not(target_os = "ios")),
    all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
)))]
mod backend {
    use super::*;

    pub struct Config;

    pub type Payload = lumen_codegen::Function;

    pub fn config(_alignment: usize, _features: Option<u64>, _wasm_host: Option<WasmHost>) -> Config {
        Config
    }

    pub fn generate(func: lumen_codegen::Function, _cfg: &Config) -> Result<Payload, String> {
        Ok(func)
    }

    pub fn code_bytes(_p: &Payload) -> &[u8] {
        &[]
    }

    pub fn stack_bytes(_p: &Payload) -> usize {
        0
    }

    pub fn load(
        _func: Payload,
        _cfg: &Config,
        _resolve: &dyn Fn(u32, &[u64]) -> Option<u64>,
        _evict: &mut dyn FnMut(usize) -> bool,
    ) -> Result<Loaded, String> {
        Err("no JIT backend for this target".into())
    }
}

/// Whether this target has a backend that produces runnable code in process (on wasm32 only
/// once the embedder installed a [`WasmHost`]; see [`has_backend`]).
pub const HAS_BACKEND: bool = cfg!(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", not(target_os = "ios")),
    all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
));

static WASM_HOST: std::sync::OnceLock<WasmHost> = std::sync::OnceLock::new();

/// Install the process's WebAssembly JIT host (first call wins; meaningful on wasm32 only).
/// Every JIT front end on wasm32 compiles to small modules that import the engine's own
/// `env.memory` and `env.table` (the indirect-function table, which must be growable: link with
/// `--growable-table`). `f` instantiates a module's bytes with those imports, appends its export
/// `f0` to the table and returns that index, or `None` (the code then stays interpreted).
pub fn set_wasm_host(f: WasmHost) {
    let _ = WASM_HOST.set(f);
}

/// The installed WebAssembly JIT host.
pub fn wasm_host() -> Option<WasmHost> {
    WASM_HOST.get().copied()
}

/// Whether code can be generated and run in process now: a native backend, or wasm32 with a
/// [`WasmHost`] installed.
#[inline]
pub fn has_backend() -> bool {
    HAS_BACKEND || (cfg!(target_arch = "wasm32") && WASM_HOST.get().is_some())
}

/// The background compile threads (a few per process, started on first use), where the pure
/// half of compiles runs. Only on targets with native backends.
pub mod worker {
    /// A compile job.
    pub type Job = Box<dyn FnOnce() + Send>;

    /// Whether the thread exists (or can be started).
    pub fn available() -> bool {
        imp::available()
    }

    /// Whether a thread waits for a job now.
    pub fn idle() -> bool {
        imp::idle()
    }

    /// Queue `job`, one that something waits for, of about `work` code words: shorter ones go first, but
    /// none waits for all that come after it. Handed back when there is no thread.
    pub fn send(job: Job, work: usize) -> Result<(), Job> {
        imp::send(job, Turn::First, work)
    }

    /// Queue the long `job` behind all that [`send`] queues and behind such jobs of less `work`. Some
    /// threads never take one.
    pub fn send_soon(job: Job, work: usize) -> Result<(), Job> {
        imp::send(job, Turn::Soon, work)
    }

    /// [`send_soon`] behind all that queues.
    pub fn send_later(job: Job, work: usize) -> Result<(), Job> {
        imp::send(job, Turn::Later, work)
    }

    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Turn {
        First,
        Soon,
        Later,
    }

    #[cfg(all(
        any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", not(target_os = "ios")),
            all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
        ),
        not(target_os = "none")
    ))]
    mod imp {
        use super::{Job, Turn};
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Mutex, OnceLock, PoisonError};
        use std::thread::Thread;

        /// How long there is no job before memory kept for the next ones is freed.
        const QUIET: std::time::Duration = std::time::Duration::from_secs(2);

        /// How many threads take jobs from the queue, on `cores`: a long compile does not hold up
        /// the rest, which run interpreted until theirs is done.
        fn threads(cores: usize) -> usize {
            (cores / 3).clamp(3, 8).min(cores.saturating_sub(1)).max(1)
        }

        /// The work by which a job goes before one that was sent right before it.
        const HEAD_START: u64 = 64;

        /// [`Jobs::idle`]'s length, to be read without the lock.
        static IDLE: AtomicUsize = AtomicUsize::new(0);

        struct Jobs {
            /// The one with the least number is next.
            first: Vec<(u64, Job)>,
            /// How many were ever put there.
            sent: u64,
            /// Those to do when none of `first` is left, by their turn and work. They are long: some threads
            /// never take them, for the others.
            later: Vec<((Turn, usize), Job)>,
            doing_later: usize,
            most_later: usize,
            /// The threads without a job. The last one here gets the next: its caches still hold the
            /// compiler.
            idle: Vec<Thread>,
        }

        impl Jobs {
            const fn new() -> Jobs {
                Jobs { first: Vec::new(), sent: 0, later: Vec::new(), doing_later: 0, most_later: 1, idle: Vec::new() }
            }

            fn put(&mut self, job: Job, turn: Turn, work: usize) {
                if turn == Turn::First {
                    self.first.push((self.sent * HEAD_START + work as u64, job));
                    self.sent += 1;
                } else {
                    self.later.push(((turn, work), job));
                }
            }

            fn next_first(&mut self) -> Option<Job> {
                let least = (0..self.first.len()).min_by_key(|&k| self.first[k].0)?;
                Some(self.first.swap_remove(least).1)
            }

            /// The next of the long ones, which counts as being done from now on.
            fn next_later(&mut self) -> Option<Job> {
                if self.doing_later >= self.most_later {
                    return None;
                }
                let least = (0..self.later.len()).min_by_key(|&k| self.later[k].0)?;
                self.doing_later += 1;
                Some(self.later.remove(least).1)
            }
        }

        struct Queue {
            jobs: Mutex<Jobs>,
        }

        impl Queue {
            fn lock(&self) -> std::sync::MutexGuard<'_, Jobs> {
                self.jobs.lock().unwrap_or_else(PoisonError::into_inner)
            }

            /// Do the next job.
            fn work(&self) {
                let mut released = false;
                let mut jobs = self.lock();
                loop {
                    if let Some(job) = jobs.next_first() {
                        drop(jobs);
                        return job();
                    }
                    if let Some(job) = jobs.next_later() {
                        drop(jobs);
                        job();
                        self.lock().doing_later -= 1;
                        return;
                    }
                    let me = std::thread::current();
                    jobs.idle.push(me.clone());
                    IDLE.store(jobs.idle.len(), Ordering::Relaxed);
                    drop(jobs);
                    if released { std::thread::park() } else { std::thread::park_timeout(QUIET) }
                    jobs = self.lock();
                    let waiting = jobs.idle.len();
                    jobs.idle.retain(|t| t.id() != me.id());
                    IDLE.store(jobs.idle.len(), Ordering::Relaxed);
                    // Whoever has a job for this thread takes it off the list.
                    if !released && jobs.idle.len() != waiting && jobs.first.is_empty() {
                        drop(jobs);
                        lumen_codegen::Function::release_spares();
                        lumen_common::fastalloc::hand_over();
                        released = true;
                        jobs = self.lock();
                    }
                }
            }
        }

        fn queue() -> Option<&'static Queue> {
            static QUEUE: Queue = Queue { jobs: Mutex::new(Jobs::new()) };
            static STARTED: OnceLock<bool> = OnceLock::new();
            STARTED
                .get_or_init(|| {
                    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
                    let n = threads(cores);
                    QUEUE.lock().most_later = n - n / 3;
                    let start = |_: &usize| {
                        let thread = std::thread::Builder::new().name("lumen-jit".into()).stack_size(16 << 20);
                        // What a job frees was allocated by the thread that asked for it.
                        thread.spawn(|| loop {
                            QUEUE.work();
                            lumen_common::fastalloc::hand_over();
                        }).is_ok()
                    };
                    (0..n).filter(start).count() != 0
                })
                .then_some(&QUEUE)
        }

        pub(super) fn available() -> bool {
            queue().is_some()
        }

        pub(super) fn idle() -> bool {
            IDLE.load(Ordering::Relaxed) != 0
        }

        pub(super) fn send(job: Job, turn: Turn, work: usize) -> Result<(), Job> {
            let Some(queue) = queue() else { return Err(job) };
            let mut jobs = queue.lock();
            jobs.put(job, turn, work);
            let idle = jobs.idle.pop();
            IDLE.store(jobs.idle.len(), Ordering::Relaxed);
            drop(jobs);
            if let Some(thread) = idle {
                thread.unpark();
            }
            Ok(())
        }

        #[cfg(test)]
        mod tests {
            use super::*;
            use std::sync::Arc;

            /// The order in which `jobs` gives up what `next` takes.
            fn order(jobs: &mut Jobs, done: &Arc<Mutex<Vec<u32>>>, next: fn(&mut Jobs) -> Option<Job>) -> Vec<u32> {
                while let Some(job) = next(jobs) {
                    job();
                }
                std::mem::take(&mut *done.lock().unwrap())
            }

            fn job(done: &Arc<Mutex<Vec<u32>>>, k: u32) -> Job {
                let done = done.clone();
                Box::new(move || done.lock().unwrap().push(k))
            }

            #[test]
            fn short_jobs_go_first_but_not_for_ever() {
                let (mut jobs, done) = (Jobs::new(), Arc::default());
                jobs.put(job(&done, 0), Turn::First, 3 * HEAD_START as usize);
                for k in 1..6 {
                    jobs.put(job(&done, k), Turn::First, 1);
                }
                assert_eq!(order(&mut jobs, &done, Jobs::next_first), [1, 2, 0, 3, 4, 5]);
            }

            #[test]
            fn long_jobs_leave_threads_for_the_others() {
                let (mut jobs, done) = (Jobs::new(), Arc::default());
                jobs.most_later = 3;
                jobs.put(job(&done, 0), Turn::Later, 1);
                jobs.put(job(&done, 1), Turn::Soon, 900);
                jobs.put(job(&done, 2), Turn::Soon, 20);
                jobs.put(job(&done, 3), Turn::Later, 2);
                assert!(jobs.next_first().is_none());
                assert_eq!(order(&mut jobs, &done, Jobs::next_later), [2, 1, 0]);
                assert_eq!((jobs.doing_later, jobs.later.len()), (3, 1));
                jobs.doing_later -= 1;
                assert_eq!(order(&mut jobs, &done, Jobs::next_later), [3]);
            }
        }
    }

    #[cfg(not(all(
        any(
            target_arch = "x86_64",
            all(target_arch = "aarch64", not(target_os = "ios")),
            all(target_arch = "arm", any(target_os = "linux", target_os = "android"))
        ),
        not(target_os = "none")
    )))]
    mod imp {
        use super::{Job, Turn};

        pub(super) fn available() -> bool {
            false
        }

        pub(super) fn idle() -> bool {
            false
        }

        pub(super) fn send(job: Job, _: Turn, _: usize) -> Result<(), Job> {
            Err(job)
        }
    }
}
