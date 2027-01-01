//! lumen-runtime — the event loop that turns the lumen engine into a runtime.
//!
//! One [`Runtime`] = one engine (one realm) + the installed extensions (timers, console,
//! process) + a threadpool for blocking work. The engine is `!Send`, so the thread that
//! creates the runtime owns it; everything asynchronous funnels back to that thread as
//! either a queued JS callback or an mpsc [`TaskCompletion`].
//!
//! A loop turn, in order (see [`Runtime::run_to_completion`]):
//! 1. drain **microtasks** (promise reactions),
//! 2. run queued **callbacks** (`process.nextTick`, `setImmediate`),
//! 3. fire due **timers**,
//! 4. dispatch ready **completions** from the threadpool,
//! then block until the next timer deadline (or indefinitely if only completions remain). The
//! loop exits when nothing is pending anywhere.
//!
//! Blocking happens in the loop's own `lumen_os::reactor::Poller` (a hand-rolled readiness
//! reactor on raw syscalls: epoll, kqueue, poll, I/O completion ports; no crate, no mio). Every completion sender wakes
//! it through a coalesced waker, so a burst of completions costs the loop one wake-up, and sources
//! registered through [`Runtime::reactor`] run their wakes on the loop thread inside the same
//! turn. The poller is created when the loop first blocks or a source is first registered;
//! nothing is armed while the loop is idle. Where there is no reactor backend (wasm32) the loop
//! blocks on the completion channel instead.

#[cfg(feature = "dom")]
use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use lumen_host::time::Instant;

use lumen_host::loop_reactor::LoopReactor;
use lumen_host::sysfs;
use lumen_os::access::{Access, Files};
use lumen_host::{
    install, owner_loop, CallbackQueue, CompletionSender, CompletionTx, Engine, Extension, HostRealmInstaller,
    TaskCompletion, TaskDecoder, TaskId, TaskRegistry, ThreadPool, Value,
};

// Source and snapshot builds register identical extensions. Parsing at startup avoids
// pulling the precompiler into the build graph for hosts that don't request snapshots.
#[cfg(feature = "compiler")]
macro_rules! runtime_glue {
    ($script:literal) => {
        lumen_host::Extension {
            #[cfg(feature = "precompile")]
            js_init_snapshot: Some(include_bytes!(concat!(env!("OUT_DIR"), "/", $script, ".aot"))),
            #[cfg(not(feature = "precompile"))]
            js_init: Some(include_str!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/js/", $script, ".js"))),
            ..lumen_host::Extension::new($script)
        }
    };
}

#[cfg(feature = "node")]
mod child_realm;
mod console;
mod esm;
#[cfg(all(feature = "dom", feature = "fetch", not(target_arch = "wasm32")))]
mod stylesheet_loading;
#[cfg(all(feature = "dom", feature = "fetch", not(target_arch = "wasm32")))]
mod object_loading;
#[cfg(all(feature = "parallel", feature = "compiler", not(target_os = "none")))]
mod parallel;
#[cfg(feature = "node")]
mod process;
#[cfg(feature = "node")]
mod process_env;
pub mod tsconfig;
#[cfg(all(feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
mod worker;
#[cfg(all(
    feature = "text",
    any(feature = "fetch", all(feature = "web", feature = "compiler")),
    not(target_arch = "wasm32")
))]
mod worker_fonts;
#[cfg(all(feature = "text", feature = "fetch", not(target_arch = "wasm32")))]
pub use worker_fonts::FontResourceRequests;
#[cfg(all(feature = "web", feature = "compiler", target_arch = "wasm32"))]
#[path = "worker_browser.rs"]
mod worker;

#[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
pub use esm::fetch_network_module_resource;
#[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
pub use esm::{BrowserModuleClient, BrowserModuleFetch, fetch_browser_module_resource, prepare_browser_module_graph, BrowserModuleGraph, BrowserModuleGraphRequest, BrowserModuleGraphResource, fetch_browser_module_graph_resource};
#[cfg(feature = "fetch")]
pub use esm::{
    resolve_network_module_request, resolve_browser_module_request, PrefetchedModuleResource, PrefetchedModuleResources,
};

fn install_queue_microtask(ctx: &mut Ctx) {
    let Value::Obj(global) = ctx.global_object() else {
        return;
    };
    ctx.def_method(
        &global,
        "queueMicrotask",
        1,
        |interp, _this, args| match args.first() {
            Some(callback) if callback.is_callable() => {
                interp.queue_microtask(callback.clone());
                Ok(Value::Undefined)
            }
            _ => Err(interp.make_error("TypeError", "queueMicrotask expects a function")),
        },
    );
}

#[cfg(feature = "timers")]
fn install_browser_timers(ctx: &mut Ctx) -> Result<(), Value> {
    lumen_timers::install_browser(ctx, lumen_timers::BrowserHooks {
        capture: |ctx, _, _| Ok(ctx.current_classic_script_context().unwrap_or_else(|| ctx.default_classic_script_context())),
        eligible: |_| true,
        script: |ctx, source, context| ctx.run_classic_script(source, context).map(|_| ()).map_err(lumen_js::embed::abrupt_value),
        #[cfg(feature = "dom")]
        report: |ctx, error| lumen_html_js::DomRealm::report_browser_exception(ctx, error).is_some(),
        #[cfg(not(feature = "dom"))]
        report: |_, _| false,
    }).map_err(|error| error.to_value(ctx))
}

pub use console::{describe_error, render_value, ConsoleOut};
pub use esm::is_module_entry;
pub use lumen_host::{Completion, Ctx, RealmProcess, Spawner};

/// The package's own module type, excluding identically named nested metadata fields.
pub fn package_type_from_json(source: &str) -> Option<String> {
    match tsconfig::parse_jsonc(source).ok()?.get("type")? {
        tsconfig::Json::Str(value) => Some(value.clone()),
        _ => None,
    }
}

/// A realm that runs inside a host process instead of owning one (an editor running extensions on
/// a thread). Everything a Node program treats as process-wide comes from here, so the program
/// cannot reach the host's: `process.exit` ends the realm, `process.chdir` moves the realm's cwd,
/// `process.env` starts as `env`, stdio are the embedder's streams, and subprocesses start through
/// `spawner`. The engine polls `interrupt` at every call and loop turn (see
/// [`Engine::set_interrupt`](lumen_host::Engine::set_interrupt)).
pub struct Embedding {
    /// `process.argv`: `[argv0, script, ...args]`. `argv0` is also `execPath`.
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub cwd: PathBuf,
    pub stdin: Box<dyn Read + Send>,
    pub stdout: SharedWriter,
    pub stderr: SharedWriter,
    pub interrupt: Arc<AtomicBool>,
    /// Lower live-object ceiling for this realm; crossing it ends the realm with
    /// [`RealmExit::HeapLimit`].
    pub live_object_limit: Option<i64>,
    pub spawner: Option<Arc<dyn Spawner>>,
    /// What the program, its workers and its child realms may reach. `cwd` and the entry file
    /// must be in its files.
    pub access: Access,
}

/// A writer several realms (a realm and its workers) can share: `console` and `process.stdout`
/// write whole chunks under the lock.
#[derive(Clone)]
pub struct SharedWriter(pub(crate) Arc<Mutex<Box<dyn Write + Send>>>);

impl SharedWriter {
    pub fn new(inner: impl Write + Send + 'static) -> SharedWriter {
        SharedWriter(Arc::new(Mutex::new(Box::new(inner))))
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Box<dyn Write + Send>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl Write for SharedWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.lock().write(buf)
    }
    fn write_all(&mut self, buf: &[u8]) -> std::io::Result<()> {
        self.lock().write_all(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.lock().flush()
    }
}

/// How an embedded realm ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RealmExit {
    /// The program finished or called `process.exit(code)`; an uncaught error is `Exited(1)`.
    Exited(i32),
    /// The embedder set the interrupt.
    Terminated,
    /// The realm crossed its live-object ceiling.
    HeapLimit,
}

/// Stops a realm from any thread: sets its interrupt, which running JS and the native waits
/// that poll it (`Atomics.wait`, `spawnSync`, a synchronous stdin read) notice, and wakes the
/// event loop if it is blocked waiting for I/O, a timer or a worker. The loop then unwinds with
/// the same termination an interrupt raised inside JS gives, stops the realm's workers and
/// closes its sockets and listeners. Interrupting is permanent for the realm.
pub use lumen_js::limits::InterruptHandle;
use lumen_js::limits::InterruptSubscription;

/// The wake-up that carries a signal for the realm's own `process.on` listeners: its payload is
/// the signal number.
#[cfg(feature = "node")]
const SIGNAL_TASK: TaskId = TaskId::MAX - 1;

/// A completion that carries nothing: it only ends a blocking wait so the embedder re-checks
/// its own channels.
const WAKE_TASK: TaskId = TaskId::MAX - 2;

/// Wakes a runtime blocked in [`Runtime::wait_for_completion`] from any thread, for work whose
/// result travels over a channel the embedder owns.
#[derive(Clone)]
pub struct RuntimeWaker {
    wake: CompletionTx,
}

impl RuntimeWaker {
    pub fn wake(&self) {
        let _ = self.wake.send(TaskCompletion {
            task: WAKE_TASK,
            result: Box::new(()),
        });
    }
}

/// An embedded realm's stop request (its [`InterruptHandle`]), which can also deliver a signal
/// to the realm's own `process.on` listeners.
#[derive(Clone)]
pub struct Terminator {
    handle: InterruptHandle,
    #[cfg(feature = "node")]
    wake: CompletionTx,
}

impl Terminator {
    /// Queue `signal` for the realm's loop, which emits it to the program's listeners.
    #[cfg(feature = "node")]
    pub(crate) fn deliver(&self, signal: i32) {
        let _ = self.wake.send(TaskCompletion {
            task: SIGNAL_TASK,
            result: Box::new(signal),
        });
    }

    pub fn terminate(&self) {
        self.handle.interrupt();
    }

    pub fn is_interrupted(&self) -> bool {
        self.handle.is_interrupted()
    }

    pub fn handle(&self) -> &InterruptHandle {
        &self.handle
    }
}

/// What a worker inherits from an embedded parent realm.
#[derive(Clone)]
#[cfg(all(feature = "web", feature = "compiler"))]
pub(crate) struct WorkerEmbedding {
    exec_path: String,
    pub(crate) cwd: PathBuf,
    env: Vec<(String, String)>,
    stdout: SharedWriter,
    stderr: SharedWriter,
    interrupt: InterruptHandle,
    spawner: Option<Arc<dyn Spawner>>,
    owned_fds: Vec<i32>,
    #[cfg(feature = "node")]
    tree: Arc<child_realm::RealmTree>,
}

/// Bring source text read from disk into the engine's string encoding. The engine stores a lone
/// surrogate as a plane-16 private-use scalar (U+10F800..=U+10FFFF) and a *real* character in that
/// range as the corresponding smuggled surrogate pair; text decoded from UTF-8 can hold such a real
/// character (e.g. a literal U+10FFFF in a string), which the parser would otherwise read as a
/// lone surrogate. Everything else passes through untouched.
pub fn import_source_text(s: String) -> String {
    lumen_common::smuggle::utf16_text_owned(s)
}

fn read_entry(files: &Files, path: &str) -> Result<String, String> {
    sysfs::with_files(files, || sysfs::read_to_string(path))
        .map(import_source_text)
        .map_err(|error| format!("cannot read {path}: {error}"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RootProviders {
    Standard,
    Browser,
}

fn browser_extensions() -> Vec<Extension> {
    vec![
        #[cfg(feature = "timers")]
        lumen_timers::extension(),
        console::extension(),
        #[cfg(feature = "web")]
        lumen_web::extension(),
        #[cfg(feature = "streams")]
        lumen_webstreams::extension(),
        #[cfg(feature = "web")]
        lumen_host::clone_transfer::extension(),
        #[cfg(feature = "web")]
        lumen_host::ports::extension(),
    ]
}

pub struct Runtime {
    engine: Engine,
    root_providers: RootProviders,
    pool: ThreadPool,
    completions: mpsc::Receiver<TaskCompletion>,
    /// Completions taken from the channel for this turn and not dispatched yet.
    arrived: VecDeque<TaskCompletion>,
    /// The error-reporting shims (see `Runtime::new`): `(error) -> suppressed` for the global
    /// `onerror` convention and `(promise, reason) -> suppressed` for `onunhandledrejection`.
    #[cfg(feature = "compiler")]
    fire_error: Value,
    #[cfg(feature = "compiler")]
    fire_rejection: Value,
    #[cfg(feature = "compiler")]
    fire_handled: Value,
    /// Browser embedders collect these and dispatch real Window tasks. Node keeps its fatal
    /// rejection policy unless this is explicitly enabled.
    #[cfg(feature = "dom")]
    browser_rejections: lumen_html_js::BrowserRejectionPolicy,
    #[cfg(feature = "dom")]
    browser_stylesheet_documents: Rc<RefCell<Vec<std::rc::Weak<lumen_html_js::DomRealm>>>>,
    /// Worker globals admit rejection notifications as tasks of their own loop.
    #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
    worker_rejection_tasks: Rc<RefCell<VecDeque<lumen_html_js::BrowserRejectionTask>>>,
    /// A web worker's flag, raised while its loop waits for a message with nothing else to do.
    parked_flag: Option<Arc<AtomicBool>>,
    /// Set once an exception or rejection went unhandled: Node's fatal path. The loop stops,
    /// `finish_process` emits `'exit'` with this code (no `'beforeExit'`) and returns it.
    fatal_exit: Option<i32>,
    /// The first error that made the process fatal, as `(name, message)`; `eval` returns it.
    fatal_error: Option<(String, String)>,
    /// When the loop last collected because it was about to block, and the heap-object count it
    /// saw then (see `idle_collect`).
    idle_gc: (Instant, i64),
    idle_gc_followup: bool,
    /// Embedded realms only: the stop request (see [`Terminator`]).
    interrupt: Option<InterruptHandle>,
    /// Wakes this loop when `interrupt` is raised through its handle.
    interrupt_wake: Option<InterruptSubscription>,
    /// Blocking waits the worker loop returned from; tests assert an idle worker has none.
    #[cfg(test)]
    pub(crate) loop_wakeups: Arc<AtomicU64>,
    /// Embedded realms only: the child realms this one started (see `child_realm`).
    #[cfg(feature = "node")]
    child_realms: Option<Arc<child_realm::ChildRealms>>,
    /// A signal's default action stopped the realm (see `deliver_signal`).
    #[cfg(feature = "node")]
    signal_exit: Option<i32>,
    /// A tick threw and its error was handled: the queue behind it drains before the next callback.
    #[cfg(feature = "node")]
    tick_recovery: bool,
    /// Wakes the loop when it is blocked on completions.
    wake: CompletionTx,
    /// The loop's readiness reactor, created on first use.
    reactor: LoopReactor,
    /// The first block has drained the completions sent before the poller's waker existed.
    poller_primed: bool,
    /// Blocking waits entered (a poller turn or a channel wait).
    #[cfg(test)]
    pub(crate) loop_turns: Arc<AtomicU64>,
    #[cfg(not(target_arch = "wasm32"))]
    deadline: Option<lumen_os::sched::Deadline>,
}

/// Where the loop stands after [`Runtime::run_until_idle`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoopStatus {
    /// Milliseconds until the earliest pending timer is due (0 when already due).
    pub next_timer_ms: Option<f64>,
    /// A registered task is still waiting for its completion.
    pub pending_tasks: bool,
    /// Nothing is pending anywhere: the program has finished.
    pub idle: bool,
    /// `process.exit` or a termination request ended the realm.
    pub halted: bool,
}

#[cfg(feature = "dom")]
pub use lumen_html_js::{BrowserRejectionBatch, BrowserRejectionDelivery, BrowserRejectionEvent};

/// Why the entry script did not start cleanly.
enum StartError {
    /// The entry could not be loaded or parsed.
    NotInstalled(String),
    /// The script threw; the value is the thrown error.
    Thrown(Value),
}

impl Drop for Runtime {
    fn drop(&mut self) {
        #[cfg(not(target_arch = "wasm32"))]
        self.deadline.take();
        // Nothing reads a child's output once its launcher is going away: wake any child blocked
        // on a full pipe before waiting for it.
        #[cfg(feature = "node")]
        lumen_node::close_child_pipes(self.engine.ctx());
        #[cfg(feature = "node")]
        if let Some(children) = &self.child_realms {
            children.shutdown();
        }
        #[cfg(feature = "napi")]
        lumen_node::shutdown_native_addons(self.engine.ctx());
        self.release_blocked_io();
        self.engine.ctx().set_native_rejection_handled_hook(None);
        // Engine is the first field and performs the last collection when it
        // drops. Release our independent JS roots first: leaving them alive
        // during that collection can preserve cycles after their later drop.
        #[cfg(feature = "compiler")]
        {
            self.fire_error = Value::Undefined;
            self.fire_rejection = Value::Undefined;
            self.fire_handled = Value::Undefined;
        }
        // Release payloads outside the RefCell borrows; native owners captured
        // by host sinks can themselves run teardown while being destroyed.
        #[cfg(feature = "dom")]
        self.browser_rejections.release(&mut self.engine);
        #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
        {
            let tasks = std::mem::take(&mut *self.worker_rejection_tasks.borrow_mut());
            drop(tasks);
        }
    }
}

impl Runtime {
    /// Install one standalone app's read-only filesystem assets at `/lumen-assets`.
    pub fn install_embedded_assets(&mut self, blob: &[u8]) -> Result<(), String> {
        lumen_os::vfs::install_assets(blob).map_err(String::from)
    }
    /// End the process with `code` without tearing the realm down (freeing every object and
    /// collecting its cycles is wasted work when the OS reclaims the address space). A clean
    /// exit still runs what the drop would: addon cleanup hooks and closing SQLite databases.
    /// Standard output and error are flushed by `process::exit`.
    pub fn exit(&mut self, code: i32) -> ! {
        #[cfg(feature = "node")]
        if code == 0 {
            lumen_node::shutdown_native_resources(self.engine.ctx());
        }
        self.engine.write_cpu_profile();
        #[cfg(not(target_arch = "wasm32"))]
        lumen_common::fastalloc::abandon();
        std::process::exit(code)
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new()
    }
}

/// A wake for a loop blocked on completions, which no task id matches, so the loop finds nothing
/// to settle and sees the interrupt flag.
fn loop_wake(tx: &CompletionTx) -> Arc<dyn Fn() + Send + Sync> {
    let tx = tx.clone();
    Arc::new(move || {
        let _ = tx.send(TaskCompletion {
            task: TaskId::MAX,
            result: Box::new(()),
        });
    })
}

impl Runtime {
    /// Console, queueMicrotask and the host providers selected at compile time.
    pub fn new() -> Runtime {
        Self::with_access(Access::full())
    }

    /// [`Runtime::new`] for a program that may only reach what `access` allows; so do the workers
    /// it starts. The entry file must be in its files. The program still owns the process
    /// (`process.exit`, signal handlers); inside a host process use [`Runtime::new_embedded`].
    pub fn with_access(access: Access) -> Runtime {
        Self::new_root(RootProviders::Standard, access)
    }

    fn new_root(providers: RootProviders, access: Access) -> Runtime {
        let runtime = Self::build(
            None,
            #[cfg(feature = "node")]
            None,
            providers,
            access,
        );
        #[cfg(feature = "node")]
        let runtime = {
            let mut runtime = runtime;
            process_env::own_time_zone(runtime.engine().ctx());
            runtime
        };
        runtime
    }

    /// Browser globals with the same native async services as child browser realms.
    /// Node/process providers are excluded. Window rejection task admission remains
    /// configured by the browser embedder through its existing document sink API.
    pub fn new_browser() -> Runtime {
        Self::new_root(RootProviders::Browser, Access::full())
    }

    /// A runtime for a realm inside a host process (see [`Embedding`]). Runs on the calling
    /// thread, which must have a large stack (the CLI uses 256 MiB; the engine recurses natively).
    pub fn new_embedded(embedding: Embedding) -> Runtime {
        let access = embedding.access.clone();
        Self::build(
            Some(embedding),
            #[cfg(feature = "node")]
            None,
            RootProviders::Standard,
            access,
        )
    }

    /// A child realm's runtime: embedded, and counted in its launcher's realm tree.
    #[cfg(feature = "node")]
    pub(crate) fn new_child(embedding: Embedding, tree: Arc<child_realm::RealmTree>) -> Runtime {
        let access = embedding.access.clone();
        Self::build(Some(embedding), Some(tree), RootProviders::Standard, access)
    }

    /// A worker's runtime: embedded like its parent when the parent is, else process-backed. It
    /// may reach what its parent may.
    #[cfg(all(feature = "web", feature = "compiler"))]
    pub(crate) fn new_worker(parent: Option<WorkerEmbedding>, access: Access) -> Runtime {
        Self::new_worker_with_providers(parent, RootProviders::Standard, access)
    }

    /// A web worker's provider profile; the worker launcher selects this only
    /// for a genuine web worker, retaining Node workers' existing construction.
    #[cfg(all(feature = "web", feature = "compiler"))]
    pub(crate) fn new_browser_worker(parent: Option<WorkerEmbedding>, access: Access) -> Runtime {
        Self::new_worker_with_providers(parent, RootProviders::Browser, access)
    }

    #[cfg(all(feature = "web", feature = "compiler"))]
    fn new_worker_with_providers(
        parent: Option<WorkerEmbedding>, providers: RootProviders, access: Access,
    ) -> Runtime {
        let owned_fds = parent
            .as_ref()
            .map(|p| p.owned_fds.clone())
            .unwrap_or_default();
        #[cfg(feature = "node")]
        let tree = parent.as_ref().map(|p| Arc::clone(&p.tree));
        let parent_interrupt = parent.as_ref().map(|p| p.interrupt.clone());
        let mut runtime = Self::build(
            parent.map(|p| Embedding {
                argv: vec![p.exec_path],
                env: p.env,
                cwd: p.cwd,
                stdin: Box::new(std::io::empty()),
                stdout: p.stdout,
                stderr: p.stderr,
                interrupt: Arc::clone(p.interrupt.flag()),
                live_object_limit: None,
                spawner: p.spawner,
                access: access.clone(),
            }),
            #[cfg(feature = "node")]
            tree,
            providers,
            access,
        );
        if let Some(handle) = parent_interrupt {
            runtime.share_interrupt(handle);
        }
        // A worker shares its realm's descriptors: closing one there must not close the host's.
        if let Some(realm) = runtime.engine.ctx().host_mut::<RealmProcess>() {
            realm.owned_fds = owned_fds;
        }
        runtime
    }

    fn build(
        embedding: Option<Embedding>,
        #[cfg(feature = "node")]
        tree: Option<Arc<child_realm::RealmTree>>,
        providers: RootProviders,
        access: Access,
    ) -> Runtime {
        let boot = lumen_host::startup_timing().then(Instant::now);
        lumen_host::perf::start_clock();
        lumen_host::perf::mark(lumen_host::perf::Milestone::NodeStart);
        let (tx, rx) = mpsc::channel();
        let tx = CompletionTx::new(tx);
        let pool = ThreadPool::new(tx.clone());
        lumen_js::set_tail_calls(false);
        let mut engine = Engine::new();
        let files = access.files().clone();
        engine.set_jsx_options_loader(move |filename, defaults| {
            sysfs::with_files(&files, || tsconfig::load_jsx_for(std::path::Path::new(filename), defaults))
        });
        engine.ctx().set_access(access.clone());
        lumen_host::perf::mark(lumen_host::perf::Milestone::V8Start);
        // Substrate first: fs's js_init runs during install and its ops need these.
        engine.ctx().op_state().put(pool.handle());
        // Dedicated-thread completions for unbounded-blocking work (child stdio) that must not
        // occupy a shared pool worker.
        engine
            .ctx()
            .op_state()
            .put(CompletionSender::new(tx.clone()));
        engine.ctx().op_state().put(TaskRegistry::default());
        let reactor = LoopReactor::new(tx.clone());
        engine.ctx().op_state().put(reactor.clone());
        // `#[op(async)]` / `Ctx::spawn_blocking` / `Ctx::completer` settle through the loop.
        engine.ctx().set_async_host(lumen_host::LoopAsyncHost {
            spawn: pool.handle(),
            completions: CompletionSender::new(tx.clone()),
        });
        // Before install: the extensions' js_init already asks for the cwd.
        let mut embedded_io = None;
        let mut interrupt = None;
        #[cfg(feature = "node")]
        let mut child_realms = None;
        if let Some(mut e) = embedding {
            // `process.cwd()` never carries Windows' verbatim `\\?\` prefix; JS path code does
            // not expect it.
            e.cwd = lumen_host::strip_verbatim(e.cwd);
            if let Some(limit) = e.live_object_limit {
                engine.set_live_object_limit(limit);
            }
            let exec_path = e
                .argv
                .first()
                .cloned()
                .unwrap_or_else(|| "lumen".to_string());
            #[cfg(feature = "node")]
            let tree = tree.unwrap_or_default();
            #[cfg(feature = "node")]
            let launcher = {
                let launcher = Arc::new(child_realm::ChildRealms::new(
                    e.spawner.clone(),
                    e.live_object_limit,
                    Arc::clone(&tree),
                    access,
                ));
                child_realms = Some(Arc::clone(&launcher));
                launcher
            };
            engine.ctx().op_state().put(RealmProcess {
                exec_path: exec_path.clone(),
                #[cfg(feature = "node")]
                launcher: Some(launcher),
                #[cfg(not(feature = "node"))]
                launcher: None,
                owned_fds: Vec::new(),
                signal_handlers: Arc::new(AtomicU64::new(0)),
                cwd: e.cwd.clone(),
                exit_code: None,
                interrupt: Arc::clone(&e.interrupt),
                stdin: Arc::new(Mutex::new(e.stdin)),
                stdout: Arc::clone(&e.stdout.0),
                stderr: Arc::clone(&e.stderr.0),
                spawner: e.spawner.clone(),
            });
            let handle = InterruptHandle::from_flag(Arc::clone(&e.interrupt));
            #[cfg(all(feature = "web", feature = "compiler"))]
            engine.ctx().op_state().put(WorkerEmbedding {
                exec_path,
                cwd: e.cwd,
                env: e.env.clone(),
                stdout: e.stdout.clone(),
                stderr: e.stderr.clone(),
                interrupt: handle.clone(),
                spawner: e.spawner,
                owned_fds: Vec::new(),
                #[cfg(feature = "node")]
                tree,
            });
            interrupt = Some(handle);
            embedded_io = Some((e.argv, e.env, e.stdout, e.stderr));
        }
        // queueMicrotask, on the engine's job queue. A thrown callback error becomes an
        // unhandled rejection, not a reported exception.
        install_queue_microtask(engine.ctx());
        if providers == RootProviders::Standard {
            install(
                &mut engine,
                &[
                    #[cfg(feature = "timers")]
                    lumen_timers::extension(),
                    console::extension(),
                    #[cfg(feature = "node")]
                    process::extension(),
                    #[cfg(feature = "node")]
                    process_env::extension(),
                    #[cfg(feature = "web")]
                    lumen_web::extension(),
                    #[cfg(all(feature = "streams", not(feature = "node")))]
                    lumen_webstreams::extension(),
                    // Last: Buffer uses TextEncoder (web), and require() calls process.cwd().
                    #[cfg(feature = "node")]
                    lumen_node::extension(),
                    #[cfg(feature = "web")]
                    lumen_host::clone_transfer::extension(),
                    #[cfg(feature = "web")]
                    lumen_host::ports::extension(),
                    #[cfg(all(feature = "web", feature = "compiler"))]
                    worker::extension(),
                ],
            );
        } else {
            install(&mut engine, &browser_extensions());
            #[cfg(feature = "timers")]
            install_browser_timers(engine.ctx()).unwrap_or_else(|_| panic!("browser timer globals install"));
            // Preserve the existing genuine root Worker/SharedWorker service.
            #[cfg(all(feature = "web", feature = "compiler"))]
            install(&mut engine, &[worker::extension()]);
        }
        let browser_extensions: Rc<[Extension]> = browser_extensions().into();
        let browser_installer: HostRealmInstaller = Rc::new(move |ctx, realm| {
            lumen_host::install_realm_in_ctx(ctx, realm, &browser_extensions)?;
            ctx.with_host_realm(realm, |ctx| {
                install_queue_microtask(ctx);
                #[cfg(feature = "timers")]
                install_browser_timers(ctx).map_err(|_| "browser timer globals installation failed".to_owned())?;
                Ok(())
            }).map_err(|error| error.to_string())?
        });
        lumen_host::register_host_realm_installer(engine.ctx(), browser_installer);
        lumen_host::perf::mark(lumen_host::perf::Milestone::Environment);
        #[cfg(feature = "node")]
        let data = embedded_io
            .as_ref()
            .map(|(argv, env, _, _)| (argv.as_slice(), env.as_slice()));
        #[cfg(feature = "node")]
        if providers == RootProviders::Standard {
            process::install_data_props(&mut engine, data);
        }
        if let Some((_, _, stdout, stderr)) = embedded_io {
            engine.ctx().op_state().put(ConsoleOut {
                out: Box::new(stdout),
                err: Box::new(stderr),
            });
        }
        // The HTML error-reporting globals (WinterTC Minimum Common API §5.2): `onerror` /
        // `onunhandledrejection` global event-handler properties and `reportError`. The fire
        // helpers return whether the default report is suppressed (`onerror` returning `true`;
        // `unhandledrejection`'s `event.preventDefault()`); the loop's uncaught/rejection
        // reporting consults them through handles grabbed (and then unglobaled) below. A throw
        // inside a handler never re-enters it — the original error still default-reports.
        #[cfg(feature = "compiler")]
        let (fire_error, fire_handled, fire_rejection) = {
            #[cfg(feature = "node")]
            if providers == RootProviders::Standard {
                install(&mut engine, &[runtime_glue!("node_error_policy")]);
            }
            install(&mut engine, &[runtime_glue!("error_shim")]);
            let global = engine.global_this();
            let fire_error = engine
                .ctx()
                .get_member(&global, "__lumen_fire_error")
                .unwrap_or_else(|_| panic!("error-reporting shim installed"));
            let fire_handled = engine
                .ctx()
                .get_member(&global, "__lumen_fire_handled")
                .unwrap_or(Value::Undefined);
            let fire_rejection = engine
                .ctx()
                .get_member(&global, "__lumen_fire_rejection")
                .unwrap_or_else(|_| panic!("error-reporting shim installed"));
            let reflect = engine
                .ctx()
                .get_member(&global, "Reflect")
                .unwrap_or_else(|_| panic!("Reflect installed"));
            let delete = engine
                .ctx()
                .get_member(&reflect, "deleteProperty")
                .unwrap_or_else(|_| panic!("Reflect.deleteProperty installed"));
            for name in [
                "__lumen_fire_error",
                "__lumen_fire_rejection",
                "__lumen_fire_handled",
            ] {
                engine
                    .call_function(
                        &delete,
                        reflect.clone(),
                        &[global.clone(), Value::str(name)],
                    )
                    .unwrap_or_else(|_| panic!("error shim globals configurable"));
            }
            (fire_error, fire_handled, fire_rejection)
        };
        #[cfg(feature = "compiler")]
        if fire_handled.is_callable() {
            engine.track_late_handled_rejections();
        }
        engine.report_task_errors();
        if let Some(t0) = boot {
            eprintln!("[startup] runtime built    {:?}", t0.elapsed());
        }
        lumen_js::memstats::phase("runtime built");
        lumen_host::perf::mark(lumen_host::perf::Milestone::BootstrapComplete);
        #[cfg(all(feature = "parallel", feature = "compiler", not(target_os = "none")))]
        parallel::install(&mut engine);
        let interrupt_wake = interrupt
            .as_ref()
            .map(|handle| handle.subscribe(loop_wake(&tx)));
        // Only now: an interrupt must not cut off the extensions' own startup code. One that came
        // meanwhile stops the first script.
        if let Some(handle) = &interrupt {
            engine.set_interrupt(Arc::clone(handle.flag()));
        }
        #[cfg(feature = "dom")]
        let browser_stylesheet_documents=Rc::new(RefCell::new(Vec::new()));
        #[cfg(all(feature = "dom", feature = "fetch", not(target_arch = "wasm32")))]
        {
            let stylesheet_pool=pool.handle();
            let stylesheet_wake=RuntimeWaker{wake:tx.clone()};
            engine.ctx().op_state().put(lumen_html_js::stylesheet_loading::StylesheetEnvironment::new(move |ctx| {
                let config=ctx.op_state().get::<lumen_web::FetchConfig>().cloned().unwrap_or_default();
                Rc::new(stylesheet_loading::Provider::new(stylesheet_pool.clone(),stylesheet_wake.clone(),config))
            },browser_stylesheet_documents.clone()));
            let object_pool = pool.handle();
            let object_wake = RuntimeWaker { wake: tx.clone() };
            let object_bytes = lumen_common::limits::ByteBudget::new(32 * 1024 * 1024);
            engine.ctx().op_state().put(lumen_html_js::object_loading::ObjectEnvironment::new(move |ctx| {
                let config = ctx.op_state().get::<lumen_web::FetchConfig>().cloned().unwrap_or_default();
                Rc::new(object_loading::Provider::new(object_pool.clone(), object_wake.clone(), config, object_bytes.clone()))
            }, browser_stylesheet_documents.clone()));

        }
        Runtime {
            engine,
            root_providers: providers,
            pool,
            interrupt,
            interrupt_wake,
            #[cfg(test)]
            loop_wakeups: Arc::default(),
            #[cfg(feature = "node")]
            child_realms,
            #[cfg(feature = "node")]
            signal_exit: None,
            #[cfg(feature = "node")]
            tick_recovery: false,
            wake: tx,
            reactor,
            poller_primed: false,
            #[cfg(test)]
            loop_turns: Arc::default(),
            completions: rx,
            arrived: VecDeque::new(),
            #[cfg(feature = "compiler")]
            fire_error,
            #[cfg(feature = "compiler")]
            fire_rejection,
            #[cfg(feature = "compiler")]
            fire_handled,
            #[cfg(feature = "dom")]
            browser_rejections: lumen_html_js::BrowserRejectionPolicy::default(),
            #[cfg(feature = "dom")]
            browser_stylesheet_documents,
            #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
            worker_rejection_tasks: Rc::new(RefCell::new(VecDeque::new())),
            parked_flag: None,
            fatal_exit: None,
            fatal_error: None,
            idle_gc: (Instant::now(), 0),
            idle_gc_followup: false,
            #[cfg(not(target_arch = "wasm32"))]
            deadline: None,
        }
    }

    /// The engine, for embedder access beyond script evaluation (defining globals, etc.).
    pub fn engine(&mut self) -> &mut Engine {
        &mut self.engine
    }

    /// Install this runtime's browser-side host providers in another realm owned by its engine.
    /// Native extension state and queues remain shared, while each realm gets its own globals,
    /// namespaces, and wrapper functions. Node and process providers are intentionally excluded.
    pub fn install_browser_realm(
        &mut self,
        realm: &lumen_js::embed::RealmHandle,
    ) -> Result<(), String> {
        lumen_host::install_registered_host_realm(self.engine.ctx(), realm)
    }

    /// Commit a browser's top-level realm between owner-loop turns.
    pub fn replace_browser_root_realm(&mut self, realm: &lumen_js::embed::RealmHandle) -> Result<(), String> {
        if self.root_providers != RootProviders::Browser { return Err("root realm replacement requires browser providers".into()); }
        self.engine.ctx().replace_root_host_realm(realm).map(|_| ()).map_err(|error| error.to_string())
    }

    /// Cancel timers owned by a browser realm that is being navigated or discarded.
    ///
    /// The timer heap remains shared by the runtime; this removes only entries created while
    /// `realm` was the active timer-global realm and drops their callback values immediately.
    /// It deliberately does not cancel other async tasks or retained JavaScript callbacks.
    #[cfg(feature = "timers")]
    pub fn cancel_timers_for_realm(&mut self, realm: &lumen_js::embed::RealmHandle) -> usize {
        self.engine
            .ctx()
            .host_mut::<lumen_timers::Timers>()
            .map(|timers| timers.cancel_realm(realm))
            .unwrap_or(0)
    }

    /// Cancel pending async settlements admitted by a browser realm being navigated or
    /// discarded. This releases their JavaScript callbacks immediately; underlying native I/O
    /// may still finish, but its completion will be ignored by the shared task registry.
    pub fn cancel_tasks_for_realm(&mut self, realm: &lumen_js::embed::RealmHandle) -> usize {
        self.engine
            .ctx()
            .host_mut::<TaskRegistry>()
            .map(|tasks| tasks.cancel_realm(realm))
            .unwrap_or(0)
    }

    /// Collect browser-style rejection notifications instead of applying Node's fatal rejection
    /// policy. Notifications are returned by [`Self::take_browser_rejection_events`] after a
    /// normal checkpoint so the embedder can enqueue actual `unhandledrejection` and
    /// `rejectionhandled` events on its user-agent task queue.
    #[cfg(feature = "dom")]
    pub fn enable_browser_rejection_events(&mut self) {
        self.browser_rejections.enable(&mut self.engine);
    }

    /// Register native user-agent task admission for one live browser document.
    /// The sink should retain its document weakly; no Runtime/Engine is captured.
    #[cfg(feature = "dom")]
    pub fn set_browser_rejection_sink(
        &mut self, owner: &lumen_js::embed::RealmHandle,
        sink: impl Fn(&mut Ctx, Vec<BrowserRejectionEvent>, BrowserRejectionDelivery) -> Vec<Value> + 'static,
    ) {
        self.browser_rejections.set_sink(&mut self.engine, owner, Rc::new(sink));
    }

    /// Register a Window document as the admission target of its creating realm.
    #[cfg(feature = "dom")]
    pub fn register_browser_rejection_document(
        &mut self, realm: &Rc<lumen_html_js::DomRealm>,
    ) -> Result<(), String> {
        #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
        if !realm.has_stylesheet_resource_loader() {
            let config=self.engine.ctx().op_state().get::<lumen_web::FetchConfig>().cloned().unwrap_or_default();
            realm.set_stylesheet_resource_loader(Rc::new(stylesheet_loading::Provider::new(self.pool.handle(),self.waker(),config)));
        }
        self.browser_stylesheet_documents.borrow_mut().retain(|entry|entry.strong_count()!=0);
        if !self.browser_stylesheet_documents.borrow().iter().any(|entry|entry.upgrade().is_some_and(|entry|Rc::ptr_eq(&entry,realm))) {
            self.browser_stylesheet_documents.borrow_mut().push(Rc::downgrade(realm));
        }
        lumen_html_js::register_document_rejection_sink(&mut self.browser_rejections, &mut self.engine, realm)
    }

    /// Admit the document realm's pending rejection notifications as Window tasks.
    #[cfg(feature = "dom")]
    pub fn queue_browser_rejection_document_events(
        &mut self, realm: &Rc<lumen_html_js::DomRealm>,
    ) -> Result<(), String> {
        lumen_html_js::queue_document_rejection_events(&mut self.browser_rejections, &mut self.engine, realm)
    }

    /// Deliver rejection events to a dedicated or shared worker global as tasks of its own loop.
    #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
    pub(crate) fn enable_worker_rejection_events(&mut self) {
        let owner = self.engine.ctx().current_host_realm();
        let tasks = self.worker_rejection_tasks.clone();
        self.set_browser_rejection_sink(&owner, move |_, events, _| {
            tasks.borrow_mut().extend(lumen_html_js::group_rejection_tasks(events));
            Vec::new()
        });
    }

    #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
    fn take_worker_rejection_tasks(&mut self) -> Vec<lumen_html_js::BrowserRejectionTask> {
        std::mem::take(&mut *self.worker_rejection_tasks.borrow_mut()).into()
    }

    #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
    fn run_worker_rejection_task(&mut self, task: lumen_html_js::BrowserRejectionTask) {
        let delivery = self.browser_rejections.delivery();
        let result: Result<(), lumen_js::embed::OpError> = lumen_html_js::run_rejection_task(self.engine.ctx(), &delivery, task, |ctx, kind, promise, reason| {
            lumen_host::workers::dispatch_rejection(ctx, kind, promise, reason)
        });
        if let Err(error) = result {
            let error = error.to_value(self.engine.ctx());
            self.report_uncaught(&error);
        }
        self.checkpoint();
        self.report_unhandled_rejections();
    }

    /// Clone the shared delivery handle for tasks that execute after this runtime borrow ends.
    #[cfg(feature = "dom")]
    pub fn browser_rejection_delivery(&self) -> BrowserRejectionDelivery {
        self.browser_rejections.delivery()
    }

    /// Take browser rejection notifications accumulated at the latest checkpoints.
    #[cfg(feature = "dom")]
    pub fn take_browser_rejection_events(&mut self) -> Vec<BrowserRejectionEvent> {
        self.browser_rejections.take_events()
    }

    /// Take only notifications belonging to one document realm, leaving other realms' events
    /// queued for their own host task pumps.
    #[cfg(feature = "dom")]
    pub fn take_browser_rejection_events_for_realm(
        &mut self,
        realm: &lumen_js::embed::RealmHandle,
    ) -> Vec<BrowserRejectionEvent> {
        self.browser_rejections.take_events_for_realm(&mut self.engine, realm)
    }

    /// Cancel pending rejection notifications and tracking for a document realm being retired.
    /// A weak global marker also suppresses promises that reject after this call.
    #[cfg(feature = "dom")]
    pub fn cancel_browser_rejection_events_for_realm(
        &mut self,
        realm: &lumen_js::embed::RealmHandle,
    ) -> usize {
        self.browser_rejections.cancel_for_realm(&mut self.engine, realm)
    }

    /// Evaluate a module using this runtime's configured loader while leaving pending top-level
    /// await work on the normal event loop. The returned handle is polled through
    /// `Engine::module_evaluation_status`.
    pub fn eval_module_pending(
        &mut self,
        source: &str,
        record_key: &str,
        module_url: &str,
    ) -> Result<lumen_js::ModuleEvaluationHandle, lumen_js::ParseError> {
        let (loader, cache) = self.make_cached_module_loader();
        let result = self
            .engine
            .eval_module_attrs_pending(source, record_key, module_url, loader);
        // The static graph is synchronously registered before the evaluation handle is returned.
        cache.forget_sources();
        result
    }

    /// Evaluate a browser-prepared module graph. The graph cache is consulted by the ordinary ESM
    /// resolver, which still applies redirects, same-origin, MIME, and import-attribute rules.
    /// Entries absent from the snapshot use this runtime's normal configured native loader.
    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn eval_module_pending_with_prefetched_resources(
        &mut self,
        source: &str,
        record_key: &str,
        module_url: &str,
        prefetched: PrefetchedModuleResources,
    ) -> Result<lumen_js::ModuleEvaluationHandle, lumen_js::ParseError> {
        self.eval_module_pending_with_prefetched_resources_and_base(
            source, record_key, module_url, module_url, prefetched,
        )
    }

    /// Variant of [`Self::eval_module_pending_with_prefetched_resources`] for inline HTML modules
    /// whose import-resolution base differs from their observable module URL.
    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn eval_module_pending_with_prefetched_resources_and_base(
        &mut self,
        source: &str,
        record_key: &str,
        module_url: &str,
        resolution_url: &str,
        prefetched: PrefetchedModuleResources,
    ) -> Result<lumen_js::ModuleEvaluationHandle, lumen_js::ParseError> {
        self.eval_module_pending_with_prefetched_resources_and_context(source, record_key, module_url, resolution_url, prefetched, None)
    }

    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn eval_module_pending_with_prefetched_resources_and_context(
        &mut self,
        source: &str,
        record_key: &str,
        module_url: &str,
        resolution_url: &str,
        prefetched: PrefetchedModuleResources,
        context: Option<std::rc::Rc<lumen_js::ClassicScriptContext>>,
    ) -> Result<lumen_js::ModuleEvaluationHandle, lumen_js::ParseError> {
        let builtins = self.builtin_modules();
        let fetch_config = self
            .engine
            .ctx()
            .op_state()
            .get::<lumen_web::FetchConfig>()
            .cloned()
            .unwrap_or_default();
        let (loader, cache) = esm::make_cached_loader_with_fetch_config_and_prefetched(
            builtins,
            fetch_config,
            prefetched,
        );
        let loader = esm::within(self.engine.ctx().access().clone(), loader);
        let evaluate = |engine: &mut lumen_js::Engine| engine.eval_module_attrs_pending_with_base(
            source, record_key, module_url, resolution_url, loader,
        );
        let result = match context {
            Some(context) => self.engine.with_classic_script_context(context, evaluate),
            None => evaluate(&mut self.engine),
        };
        cache.forget_sources();
        result
    }

    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn install_browser_module_loader(
        &mut self, client: BrowserModuleClient, prefetched: PrefetchedModuleResources,
        violations: std::sync::Arc<std::sync::Mutex<Vec<lumen_common::csp::Violation>>>,
    ) {
        let loader = self.prepare_browser_module_loader(client, prefetched, violations);
        self.engine.set_module_fetch_loader(move |request|loader(request));
    }
    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn prepare_browser_module_loader(&mut self, client: BrowserModuleClient, prefetched: PrefetchedModuleResources,
        violations: std::sync::Arc<std::sync::Mutex<Vec<lumen_common::csp::Violation>>>)
        -> std::rc::Rc<dyn Fn(lumen_js::ModuleFetchRequest) -> Option<lumen_js::ModuleFetchResult>> {
        self.prepare_browser_module_loader_with_client(move ||Some(client.clone()), prefetched, violations)
    }
    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn prepare_browser_module_loader_with_client(&mut self, client: impl Fn() -> Option<BrowserModuleClient> + 'static,
        prefetched: PrefetchedModuleResources, violations: std::sync::Arc<std::sync::Mutex<Vec<lumen_common::csp::Violation>>>)
        -> std::rc::Rc<dyn Fn(lumen_js::ModuleFetchRequest) -> Option<lumen_js::ModuleFetchResult>> {
        let config = self.engine.ctx().op_state().get::<lumen_web::FetchConfig>().cloned().unwrap_or_default();
        let captured_map=self.engine.ctx().import_map_for_host();
        std::rc::Rc::new(esm::make_browser_module_loader(move|| {
            let mut client=client()?;
            if client.import_map.is_none() {client.import_map=captured_map.clone();}
            Some(client)
        }, config, prefetched, violations))
    }

    /// Dispatch only resource I/O and ECMAScript request parsing. Deliver the plain completion
    /// through the embedder's existing task transport, then call BrowserModuleGraph::complete
    /// on its settings thread before dispatching children. Workers never wait on engine tasks.
    #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
    pub fn dispatch_browser_module_graph_resource(&self,request:BrowserModuleGraphRequest,
        config:lumen_web::FetchConfig,resources:PrefetchedModuleResources,
        complete:impl FnOnce(BrowserModuleGraphResource,Vec<lumen_common::csp::Violation>)+Send+'static) {
        self.spawn_blocking_detached(move|| {
            let (resource,reports)=esm::fetch_browser_module_graph_resource(request,&config,&resources);
            complete(resource,reports);
        });
    }

    /// Schedule blocking resource work on the process scheduler's shared blocking pool. The job
    /// must return its result through a channel owned by the embedder; it never touches the
    /// runtime's JavaScript engine from the worker thread.
    pub fn spawn_blocking_detached(&self, job: impl FnOnce() + Send + 'static) {
        self.pool.handle().spawn_detached(Box::new(job));
    }

    /// Node's `--trace-atomics-wait`: every `Atomics.wait` of this realm and of the workers it
    /// spawns reports its progress on stderr.
    #[cfg(feature = "node")]
    pub fn trace_atomics_wait(&mut self) {
        TRACE_ATOMICS_WAIT.store(true, std::sync::atomic::Ordering::SeqCst);
        install_atomics_wait_trace(&mut self.engine, 0);
    }

    /// V8's `--no-harmony-atomics` and `--no-harmony-sharedarraybuffer`: this realm and the
    /// workers it spawns have no such global.
    #[cfg(feature = "node")]
    pub fn disable_shared_memory(&mut self, atomics: bool, shared_array_buffer: bool) {
        for (off, name) in [(atomics, "Atomics"), (shared_array_buffer, "SharedArrayBuffer")] {
            if off {
                DISABLED_GLOBALS.lock().unwrap_or_else(|e| e.into_inner()).push(name);
            }
        }
        delete_disabled_globals(&mut self.engine);
    }

    /// Run a file using the host's entry policy. A plain JS host reads it once
    /// and resolves ambiguous .js and .ts files before executing any statements.
    /// Node also supports package entry points and extensionless require targets.
    pub fn run_file(&mut self, path: &str) -> Result<(), String> {
        let file = std::path::Path::new(path);
        let files = self.files();
        #[cfg(feature = "node")]
        {
            use lumen_host::sysfs::PathExt as _;
            if sysfs::with_files(&files, || file.fs_is_file() && esm::file_is_esm(file)) {
                self.run_module(path)
            } else {
                self.run_main(path)
            }
        }
        #[cfg(not(feature = "node"))]
        {
            let _mem = lumen_js::memstats::enter(lumen_js::memstats::Cat::Runtime);
            let source = read_entry(&files, path)?;
            if sysfs::with_files(&files, || is_module_entry(file, Some(&source))) {
                return self.run_module_file(path, &source);
            }
            #[cfg(feature = "compiler")]
            let source = if lumen_js::typescript::is_ts_path(path) {
                lumen_js::typescript::strip_types(&source).map_err(|error| error.to_string())?
            } else {
                source
            };
            self.run_main_from(path, Some(&source))
        }
    }

    fn files(&mut self) -> Files {
        self.engine.ctx().access().files().clone()
    }

    /// Run a file to quiescence. Node hosts use the CommonJS entry environment.
    /// Other hosts evaluate a plain script with dynamic imports relative to the file.
    /// Use [`Self::run_module`] for an ES module entry point.
    pub fn run_main(&mut self, path: &str) -> Result<(), String> {
        let _mem = lumen_js::memstats::enter(lumen_js::memstats::Cat::Runtime);
        self.run_main_from(path, None)
    }

    /// [`Self::run_main`] with `source` as the main module's text instead of `path`'s contents.
    /// `path` is still its `__filename`: relative `require`s and `__dirname` resolve against it,
    /// whether or not anything exists there.
    fn run_main_from(&mut self, path: &str, source: Option<&str>) -> Result<(), String> {
        match self.start_main_raw(path, source) {
            Ok(()) => {}
            Err(StartError::NotInstalled(message)) => return Err(message),
            // A throw out of the entry script is an uncaught exception like any other: a
            // `process.on('uncaughtException')` listener may own it, otherwise it is fatal.
            Err(StartError::Thrown(error)) => self.report_uncaught(&error),
        }
        self.run_entry_loop();
        Ok(())
    }

    /// Give the engine the ESM loader (so dynamic `import()` works) and resolve bare relative
    /// specifiers against `path`.
    pub fn install_module_loader(&mut self, path: &str, has_source: bool) {
        self.install_module_loader_with(path, has_source, |_| None);
    }

    fn make_cached_module_loader(
        &mut self,
    ) -> (
        impl Fn(&str, &str, Option<&str>) -> Option<(String, String)>,
        std::rc::Rc<esm::LoaderCache>,
    ) {
        let builtins = self.builtin_modules();
        #[cfg(all(feature = "fetch", not(target_arch = "wasm32")))]
        {
            let fetch_config = self
                .engine
                .ctx()
                .op_state()
                .get::<lumen_web::FetchConfig>()
                .cloned()
                .unwrap_or_default();
            let (loader, cache) = esm::make_cached_loader_with_fetch_config(builtins, fetch_config);
            (esm::within(self.engine.ctx().access().clone(), loader), cache)
        }
        #[cfg(any(not(feature = "fetch"), target_arch = "wasm32"))]
        {
            let (loader, cache) = esm::make_cached_loader(builtins);
            (esm::within(self.engine.ctx().access().clone(), loader), cache)
        }
    }

    fn make_module_loader(
        &mut self,
    ) -> impl Fn(&str, &str, Option<&str>) -> Option<(String, String)> {
        self.make_cached_module_loader().0
    }

    /// Extend the runtime's module graph with host-provided source modules.
    pub fn install_module_loader_with(
        &mut self,
        path: &str,
        has_source: bool,
        source: impl Fn(&str) -> Option<&'static str> + 'static,
    ) {
        let loader = self.make_module_loader();
        self.engine
            .set_module_loader_attrs(move |specifier, referrer, attributes| {
                source(specifier)
                    .filter(|_| attributes.is_none())
                    .map(|text| (format!("host:{specifier}"), text.to_owned()))
                    .or_else(|| loader(specifier, referrer, attributes))
            });
        let files = self.files();
        match sysfs::with_files(&files, || lumen_host::canonicalize(path)) {
            Ok(abs) => self.engine.set_import_base(&abs.to_string_lossy()),
            Err(_) if has_source => self.engine.set_import_base(path),
            Err(_) => {}
        }
    }

    #[cfg(feature = "node")]
    fn start_main_raw(&mut self, path: &str, source: Option<&str>) -> Result<(), StartError> {
        self.install_module_loader(path, source.is_some());
        let global = self.engine.global_this();
        let entry = if source.is_some() {
            "__runMainSource"
        } else {
            "__runMain"
        };
        let run_main = self
            .engine
            .ctx()
            .get_member(&global, entry)
            .map_err(|_| StartError::NotInstalled("node runtime not installed".to_string()))?;
        let mut args = vec![Value::from_string(path.to_string())];
        if let Some(source) = source {
            args.push(Value::from_string(source.to_string()));
        }
        let result = self
            .engine
            .call_function(&run_main, Value::Undefined, &args);
        self.checkpoint();
        result.map(|_| ()).map_err(StartError::Thrown)
    }

    #[cfg(not(feature = "node"))]
    fn start_main_raw(&mut self, path: &str, source: Option<&str>) -> Result<(), StartError> {
        self.install_module_loader(path, source.is_some());
        let file;
        let source = if let Some(source) = source {
            source
        } else {
            file = read_entry(&self.files(), path).map_err(StartError::NotInstalled)?;
            &file
        };
        let result = self.engine.eval_value(source)
            .map_err(|error| StartError::NotInstalled(format!("SyntaxError: {}", error.message)))?;
        self.checkpoint();
        result.map(|_| ()).map_err(StartError::Thrown)
    }

    /// Run `path` as an ES module: its `import` graph resolves against disk + `node_modules`
    /// (and the `node:` builtins), then the loop runs to quiescence so top-level `await`,
    /// timers, and I/O settle. `Err` is the rendered uncaught error.
    pub fn run_module(&mut self, path: &str) -> Result<(), String> {
        let _mem = lumen_js::memstats::enter(lumen_js::memstats::Cat::Runtime);
        let source = read_entry(&self.files(), path)?;
        self.run_module_file(path, &source)
    }

    fn run_module_file(&mut self, path: &str, source: &str) -> Result<(), String> {
        let files = self.files();
        let key = sysfs::with_files(&files, || lumen_host::canonicalize(path))
            .unwrap_or_else(|_| std::path::PathBuf::from(path))
            .to_string_lossy()
            .into_owned();
        self.run_module_text(source, &key)
    }

    /// Run `source` as an ES module identified by `key` (relative imports resolve against it),
    /// then the loop to quiescence. `--input-type=module` eval and piped stdin use this.
    pub fn run_module_source(&mut self, source: &str, key: &str) -> Result<(), String> {
        let _mem = lumen_js::memstats::enter(lumen_js::memstats::Cat::Runtime);
        self.run_module_text(&import_source_text(source.to_string()), key)
    }

    fn run_module_text(&mut self, source: &str, key: &str) -> Result<(), String> {
        let (loader, cache) = self.make_cached_module_loader();
        let t_eval = lumen_host::startup_timing().then(Instant::now);
        let result = self.engine.eval_module_attrs(source, key, loader);
        // The static graph has loaded: its sources live in the engine now.
        cache.forget_sources();
        if let Some(t0) = t_eval {
            report_load_stats("entry module evaluated", t0);
        }
        lumen_js::memstats::phase("entry module evaluated");
        match result {
            Ok(Completion::Value(_)) => {
                self.run_entry_loop();
                Ok(())
            }
            // The module evaluation reports a rendered throw, not the value, so process-level
            // listeners cannot own it; it is fatal outright, as in Node: the loop does not run,
            // and the caller prints the error.
            Ok(Completion::Throw { name, message }) => {
                self.fatal_exit = Some(1);
                Err(if name.is_empty() {
                    message
                } else {
                    format!("{name}: {message}")
                })
            }
            Err(e) => Err(format!("SyntaxError: {} (line {})", e.message, e.line)),
        }
    }

    /// Run an ahead-of-time compiled program (a `lumen_aot::include_js!` blob): its scripts,
    /// then its entry module, then the loop to quiescence — [`Self::run_module`] with no JS
    /// source on disk. Imports between the blob's units (and bare packages it bundled with
    /// `node_modules = true`) resolve inside the blob; `require` loads its CommonJS units from
    /// it; `node:*` builtins come from the runtime, and anything else falls back to the usual
    /// disk resolution (bare packages from the current directory's `node_modules`). `Err` is the
    /// rendered uncaught error.
    #[cfg(feature = "compiler")]
    pub fn run_precompiled(&mut self, blob: &lumen_js::Precompiled) -> Result<(), String> {
        self.run_image(|engine| engine.load_precompiled(blob))
    }

    #[cfg(feature = "streaming")]
    pub fn run_streamed(&mut self, image: &lumen_js::precompiled::Streamed) -> Result<(), String> {
        self.run_image(|engine| engine.load_streamed(image))
    }

    #[cfg(feature = "compiler")]
    fn run_image(
        &mut self,
        load: impl FnOnce(&mut lumen_js::Engine) -> Result<Completion, lumen_js::ParseError>,
    ) -> Result<(), String> {
        let _mem = lumen_js::memstats::enter(lumen_js::memstats::Cat::Runtime);
        let loader = self.make_module_loader();
        self.engine.set_module_loader_attrs(loader);
        let t_load = lumen_host::startup_timing().then(Instant::now);
        let loaded = load(&mut self.engine);
        if let Some(t0) = t_load {
            report_load_stats("precompiled program evaluated", t0);
        }
        match loaded {
            Ok(Completion::Value(_)) => {
                self.run_entry_loop();
                Ok(())
            }
            Ok(Completion::Throw { name, message }) => {
                self.fatal_exit = Some(1);
                Err(if name.is_empty() {
                    message
                } else {
                    format!("{name}: {message}")
                })
            }
            Err(e) => Err(e.message),
        }
    }

    #[cfg(not(feature = "compiler"))]
    pub fn run_precompiled(&mut self, _: &lumen_js::Precompiled) -> Result<(), String> {
        Err("precompiled programs require the compiler feature".into())
    }

    #[cfg(feature = "compiler")]
    pub fn run_precompiled_owned(&mut self, bytes: std::sync::Arc<[u8]>) -> Result<(), String> {
        self.run_precompiled(&lumen_js::Precompiled::from_bytes(bytes))
    }

    #[cfg(not(feature = "compiler"))]
    pub fn run_precompiled_owned(&mut self, _: std::sync::Arc<[u8]>) -> Result<(), String> {
        Err("precompiled programs require the compiler feature".into())
    }

    /// Evaluate a Worker entry `source` (a module when `is_module`, else a classic script) WITHOUT
    /// running the loop — the caller arms the message inbox first, then pumps the loop itself so
    /// the worker stays alive for messages. `base` seeds relative-import resolution. `Err` is the
    /// rendered load/parse/top-level error.
    pub fn eval_worker_entry(
        &mut self,
        source: &str,
        base: &str,
        is_module: bool,
    ) -> Result<(), String> {
        let loader = self.make_module_loader();
        self.engine.set_module_loader_attrs(loader);
        self.engine.set_import_base(base);
        let result = if is_module {
            let loader = self.make_module_loader();
            let context = Rc::new(lumen_js::ClassicScriptContext { base_url: base.to_owned(),
                credentials_mode: "same-origin".into(), ..Default::default() });
            self.engine.with_classic_script_context(context, |engine| engine.eval_module_attrs(source, base, loader))
        } else {
            let context = Rc::new(lumen_js::ClassicScriptContext { base_url: base.to_owned(),
                credentials_mode: "same-origin".into(), ..Default::default() });
            let result = self.engine.ctx().run_classic_script(source, context);
            Ok(match result {
                Ok(_) => Completion::Value(String::new()),
                Err(error) => self.engine.describe_throw(lumen_js::embed::abrupt_value(error)),
            })
        };
        // Drain the checkpoint from top-level code, but not the macrotask loop.
        self.checkpoint();
        match result {
            Ok(Completion::Value(_)) => Ok(()),
            Ok(Completion::Throw { name, message }) => Err(if name.is_empty() {
                message
            } else {
                format!("{name}: {message}")
            }),
            Err(e) => Err(format!("SyntaxError: {} (line {})", e.message, e.line)),
        }
    }

    /// Like [`run_to_completion`](Runtime::run_to_completion), but for a Worker: it does NOT exit
    /// when idle (the armed message inbox keeps it alive), and it returns promptly when `stop` is
    /// set — a cooperative terminate that also drops any still-pending timers. The loop blocks
    /// with no timeout when nothing is armed, so whoever sets `stop` (or raises the realm
    /// interrupt) must also wake it, through [`Runtime::waker`] or the interrupt handle.
    pub fn run_worker_loop(&mut self, stop: &std::sync::atomic::AtomicBool) {
        self.worker_loop(stop);
        lumen_host::perf::mark_loop_exit();
        if self.interrupted() {
            self.release_blocked_io();
        }
    }

    fn worker_loop(&mut self, stop: &std::sync::atomic::AtomicBool) {
        loop {
            if stop.load(Ordering::SeqCst) || self.halted() {
                return;
            }
            self.checkpoint();
            self.report_unhandled_rejections();
            loop {
                let mut progressed = false;
                for (cb, args) in self.take_queued_callbacks() {
                    progressed = true;
                    self.fire(&cb, &args);
                }
                #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
                for task in self.take_worker_rejection_tasks() {
                    progressed = true;
                    self.run_worker_rejection_task(task);
                }
                #[cfg(feature = "timers")]
                {
                    progressed |= self.fire_due_timers();
                }
                self.arrived.extend(self.completions.try_iter());
                for _ in 0..self.arrived.len() {
                    let Some(done) = self.arrived.pop_front() else {
                        break;
                    };
                    progressed = true;
                    self.dispatch(done);
                }
                #[cfg(feature = "dom")]
                {
                    progressed |= self.drain_browser_tasks();
                }
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                if !progressed {
                    break;
                }
            }
            if stop.load(Ordering::SeqCst) || self.idle() {
                return;
            }
            if self.ticks_pending() {
                continue;
            }
            let timeout = match self.wait_deadline() {
                Some(deadline) => {
                    let now = Instant::now();
                    if deadline <= now {
                        continue;
                    }
                    Some(deadline - now)
                }
                None => None,
            };
            let parked = self.parked_flag.clone().filter(|_| self.parkable());
            if let Some(flag) = &parked {
                flag.store(true, Ordering::SeqCst);
            }
            let woke = self.block(timeout);
            if let Some(flag) = &parked {
                flag.store(false, Ordering::SeqCst);
            }
            if woke.is_none() {
                return;
            }
            #[cfg(test)]
            self.loop_wakeups.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Each `node:` builtin's list of named exports, from the table lumen-node generates out of
    /// `esm_exports.js` (the loader can't enumerate a builtin's exports from Rust, and reading
    /// them from the engine would load the builtins). The loader builds a builtin's ESM source
    /// from its list on first import.
    #[cfg(feature = "node")]
    fn builtin_modules(&mut self) -> esm::BuiltinModules {
        if self.root_providers == RootProviders::Browser {
            return esm::BuiltinModules::default();
        }
        let global = self.engine.global_this();
        let ctx = self.engine.ctx();
        let mut map = std::collections::HashMap::new();
        let names = ctx
            .get_member(&global, "__builtinNames")
            .ok()
            .and_then(|v| ctx.coerce_string(&v).ok())
            .map(|s| s.to_string())
            .unwrap_or_default();
        for name in names.split(',').filter(|s| !s.is_empty()) {
            let exports = lumen_node::ESM_EXPORTS
                .iter()
                .find_map(|(n, list)| (*n == name).then_some(*list))
                .unwrap_or("");
            map.insert(format!("node:{name}"), exports);
        }
        esm::BuiltinModules { names: map }
    }

    #[cfg(not(feature = "node"))]
    fn builtin_modules(&mut self) -> esm::BuiltinModules {
        esm::BuiltinModules::default()
    }

    /// Evaluate a script, then run the event loop until quiescent — timers fired, spawned
    /// work completed, promise queue empty.
    pub fn eval(&mut self, src: &str) -> Result<Completion, lumen_host::ParseError> {
        let _mem = lumen_js::memstats::enter(lumen_js::memstats::Cat::Runtime);
        let result = self.engine.eval(src, false);
        self.run_to_completion();
        match (result, self.fatal_error.take()) {
            (Ok(Completion::Value(_)), Some((name, message))) => {
                Ok(Completion::Throw { name, message })
            }
            (result, _) => result,
        }
    }

    /// Spawn blocking work on the pool; when it finishes, `decode` turns its payload into
    /// arguments and `callback` runs on the loop thread. This is the pattern async fs ops
    /// will use from inside native fns (via the `SpawnHandle`/`TaskRegistry` in `OpState`).
    pub fn spawn_blocking(
        &mut self,
        work: impl FnOnce() -> Box<dyn std::any::Any + Send> + Send + 'static,
        callback: Value,
        decode: TaskDecoder,
    ) {
        let id = lumen_host::register_task(self.engine.ctx(), callback, None, decode);
        self.pool.spawn_blocking(id, work);
    }

    /// A sender that pushes a completion into this runtime's loop from outside it. An embedder
    /// with no threads (the browser) settles tasks it registered with
    /// [`lumen_host::register_task`] this way, then calls [`Self::run_until_idle`].
    pub fn completion_sender(&self) -> CompletionSender {
        CompletionSender::new(self.wake.clone())
    }

    /// Unpark `notify` whenever a completion, a wake or an interrupt arrives, for a host that
    /// parks this loop's thread itself between [`Self::run_until_idle`] turns instead of blocking
    /// in [`Self::wait_for_completion`].
    pub fn set_completion_notify(&self, notify: Arc<dyn lumen_os::sched::Unpark>) {
        self.wake.set_notify(notify);
    }

    /// A handle that ends [`Self::wait_for_completion`] when an embedder-owned channel has
    /// something to read.
    pub fn waker(&self) -> RuntimeWaker {
        RuntimeWaker {
            wake: self.wake.clone(),
        }
    }

    /// Block until a completion or wake arrives, or `timeout` passes. The completion is
    /// dispatched (its JS callback is queued for the next [`Self::run_until_idle`]); returns
    /// whether one arrived.
    pub fn wait_for_completion(&mut self, timeout: Duration) -> bool {
        if cfg!(target_arch = "wasm32") || self.halted() || timeout.is_zero() {
            return false;
        }
        let end = Instant::now().checked_add(timeout);
        loop {
            let left = match end {
                Some(end) => end.saturating_duration_since(Instant::now()),
                None => timeout,
            };
            if left.is_zero() || self.halted() {
                return false;
            }
            match self.block(Some(left)) {
                Some(0) => {}
                Some(_) => return true,
                None => return false,
            }
        }
    }

    /// Apply native document focus fixup at an embedder-supplied rendering
    /// opportunity, before animation callbacks observe the rendered state.
    #[cfg(feature = "dom")]
    pub fn update_html_rendering(
        &mut self,
        document: &Rc<lumen_html_js::DomRealm>,
    ) -> Result<(), String> {
        if document.rendering_blocked() {return Ok(())}
        let result = match document.child_realm_handle().map_err(|error| format!("{error:?}"))? {
            Some(owner) => self.engine.ctx().with_host_realm(&owner, |ctx| document.update_rendered_focus(ctx))
                .map_err(|error| format!("rendering realm failed: {error}"))?,
            None => document.update_rendered_focus(self.engine.ctx()),
        };
        result.map_err(|error| format!("rendered focus update failed: {error:?}"))
    }

    /// Run every turn that is ready now (microtasks, queued callbacks, due timers, delivered
    /// completions) and return without blocking, so a host that owns the thread (a browser tab)
    /// can hand control back and resume when [`LoopStatus::next_timer_ms`] elapses or a
    /// completion is pushed.
    pub fn run_until_idle(&mut self) -> LoopStatus {
        loop {
            self.checkpoint();
            self.report_unhandled_rejections();
            let mut progressed = false;
            for (cb, args) in self.take_queued_callbacks() {
                if self.halted() {
                    break;
                }
                progressed = true;
                self.fire(&cb, &args);
            }
            #[cfg(feature = "timers")]
            {
                progressed |= self.fire_due_timers();
            }
            self.reactor.poll();
            progressed |= self.drain_completions() > 0;
            #[cfg(feature = "dom")]
            {
                progressed |= self.drain_browser_tasks();
            }
            if self.halted() || !(progressed || self.ticks_pending()) {
                break;
            }
        }
        let now = Instant::now();
        let next_timer_ms = self
            .next_timer_deadline()
            .map(|d| d.saturating_duration_since(now).as_secs_f64() * 1000.0);
        let pending_tasks = self
            .engine
            .ctx()
            .op_state()
            .get::<TaskRegistry>()
            .is_some_and(|r| r.has_ref_pending());
        LoopStatus {
            next_timer_ms,
            pending_tasks,
            idle: self.idle(),
            halted: self.halted(),
        }
    }

    /// Run the loop until nothing is pending: no microtasks, no queued callbacks, no live
    /// timers, no in-flight tasks.
    pub fn run_to_completion(&mut self) {
        self.run_loop();
        if self.interrupted() {
            self.release_blocked_io();
        }
    }

    /// [`Self::run_to_completion`] for the program's own loop: the point `nodeTiming` reports as
    /// the loop's start and exit.
    fn run_entry_loop(&mut self) {
        lumen_host::perf::mark(lumen_host::perf::Milestone::LoopStart);
        self.run_to_completion();
        lumen_host::perf::mark_loop_exit();
    }

    /// Stop the realm's workers and close its sockets and listeners, so the threads blocked on
    /// them end instead of waiting for a peer that may never act.
    fn release_blocked_io(&mut self) {
        #[cfg(all(feature = "web", feature = "compiler"))]
        worker::terminate_all(self.engine.ctx());
        #[cfg(feature = "node")]
        lumen_node::close_native_io(self.engine.ctx());
        #[cfg(feature = "fetch")]
        lumen_web::close_servers(self.engine.ctx());
    }

    fn run_loop(&mut self) {
        loop {
            // Run everything already runnable. Each JS entry is followed by a microtask
            // checkpoint, matching the "after every macrotask" model.
            self.checkpoint();
            self.report_unhandled_rejections();
            loop {
                let mut progressed = false;
                for (cb, args) in self.take_queued_callbacks() {
                    if self.halted() {
                        return;
                    }
                    progressed = true;
                    self.fire(&cb, &args);
                }
                #[cfg(feature = "node")]
                if self.tick_recovery && !self.halted() {
                    self.tick_recovery = false;
                    progressed = true;
                    self.checkpoint();
                    self.report_unhandled_rejections();
                }
                #[cfg(feature = "timers")]
                {
                    progressed |= self.fire_due_timers();
                }
                progressed |= self.drain_completions() > 0;
                #[cfg(feature = "dom")]
                {
                    progressed |= self.drain_browser_tasks();
                }
                if !progressed || self.halted() {
                    break;
                }
            }

            if self.halted() || self.idle() {
                return;
            }
            // Ticks left behind by a throwing tick run at the next checkpoint, not after a wait.
            if self.ticks_pending() {
                continue;
            }

            // With no thread to block, the embedder resumes the loop when a completion arrives
            // or the next timer is due (see `run_until_idle`).
            #[cfg(target_arch = "wasm32")]
            return;
            #[cfg(not(target_arch = "wasm32"))]
            let maintenance = self.idle_collect();
            // A pending idle pass must not wait forever behind an otherwise silent task.
            #[cfg(not(target_arch = "wasm32"))]
            {
                let timeout = match self.wait_deadline_with(maintenance) {
                    Some(deadline) => {
                        let now = Instant::now();
                        if deadline <= now {
                            continue;
                        }
                        Some(deadline - now)
                    }
                    None => None,
                };
                // The pool is gone (unreachable while `self.pool` lives); nothing can ever
                // complete, so pending tasks are abandoned rather than spun on.
                if self.block(timeout).is_none() {
                    return;
                }
            }
        }
    }

    /// Dispatch every completion that is queued now; returns how many. What arrives meanwhile waits
    /// for the next turn, so a chain of quick I/O cannot run ahead of a `setImmediate`.
    fn drain_completions(&mut self) -> usize {
        self.arrived.extend(self.completions.try_iter());
        let mut dispatched = 0;
        for _ in 0..self.arrived.len() {
            if self.halted() {
                break;
            }
            let Some(done) = self.arrived.pop_front() else {
                break;
            };
            dispatched += 1;
            self.dispatch(done);
        }
        dispatched
    }

    /// Block until a completion arrives, a registered source is ready or `timeout` passes (`None`
    /// waits without a limit), then dispatch the completions that are queued. Returns how many
    /// were dispatched, or `None` when the channel is gone and nothing can ever arrive. Returns
    /// early now and then without having dispatched anything.
    fn block(&mut self, timeout: Option<Duration>) -> Option<usize> {
        let blocked = Instant::now();
        let dispatched = self.block_inner(timeout);
        lumen_host::perf::add_idle(blocked.elapsed());
        dispatched
    }

    fn block_inner(&mut self, timeout: Option<Duration>) -> Option<usize> {
        let Some(poller) = self.reactor.poller().cloned() else {
            return self.block_on_channel(timeout);
        };
        // A halted realm drains nothing, so a stop request that arrived while the poller was
        // being created (in the channel, never announced to it) would leave this wait unwoken.
        if self.halted() {
            return Some(0);
        }
        if !self.poller_primed {
            // Completions sent before the poller's waker was installed were not announced to it.
            self.poller_primed = true;
            let dispatched = self.drain_completions();
            if dispatched > 0 {
                return Some(dispatched);
            }
        }
        #[cfg(test)]
        self.loop_turns.fetch_add(1, Ordering::Relaxed);
        if poller.turn(timeout).is_err() {
            return self.block_on_channel(timeout);
        }
        Some(self.drain_completions())
    }

    fn block_on_channel(&mut self, timeout: Option<Duration>) -> Option<usize> {
        #[cfg(test)]
        self.loop_turns.fetch_add(1, Ordering::Relaxed);
        let received = match timeout {
            Some(timeout) => self.completions.recv_timeout(timeout),
            None => self
                .completions
                .recv()
                .map_err(|_| mpsc::RecvTimeoutError::Disconnected),
        };
        match received {
            Ok(done) => {
                self.dispatch(done);
                Some(1 + self.drain_completions())
            }
            Err(mpsc::RecvTimeoutError::Timeout) => Some(0),
            Err(mpsc::RecvTimeoutError::Disconnected) => None,
        }
    }

    /// The loop's readiness reactor: registrations made on it run their wakes on this runtime's
    /// loop thread, inside the loop's own turn. `None` on a platform without a reactor backend.
    pub fn reactor(&self) -> Option<Arc<dyn lumen_os::reactor::Reactor>> {
        self.reactor.reactor()
    }

    /// The same reactor as a handle that native ops also find in their realm's `OpState`.
    pub fn loop_reactor(&self) -> &LoopReactor {
        &self.reactor
    }

    /// When a blocking wait must end by itself: the next timer or the idle maintenance pass,
    /// whichever is first. `None` blocks until something is delivered.
    fn wait_deadline(&mut self) -> Option<Instant> {
        let maintenance = self.idle_collect();
        self.wait_deadline_with(maintenance)
    }

    fn wait_deadline_with(&mut self, maintenance: Option<Instant>) -> Option<Instant> {
        match (self.next_timer_deadline(), maintenance) {
            (Some(timer), Some(gc)) => Some(timer.min(gc)),
            (timer, gc) => timer.or(gc),
        }
    }

    /// Collect while the loop is about to block. The engine's own trigger fires on allocation
    /// volume, so a program that loads a lot and then waits (a server, an editor host) never
    /// collects again and keeps every function body it ran once; the collector releases those
    /// bodies only across two collections it actually runs. Throttled so a loop that blocks
    /// between every request does not collect on every request.
    /// Returns the next maintenance deadline, if an initial or follow-up pass is pending.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn idle_collect(&mut self) -> Option<Instant> {
        const MIN_INTERVAL: Duration = Duration::from_secs(1);
        const MIN_NEW_OBJECTS: i64 = 10_000;
        let (last, live_then) = self.idle_gc;
        let ctx = self.engine.ctx();
        let live = ctx.live_object_count();
        // A collection releases the bodies that were cold across the *previous* one, so the
        // collection after a busy stretch is followed by one more even when nothing allocated.
        let busy = (live - live_then).abs() >= MIN_NEW_OBJECTS;
        if !busy && !self.idle_gc_followup {
            self.idle_gc.0 = Instant::now();
            return None;
        }
        if last.elapsed() < MIN_INTERVAL {
            return Some(last + MIN_INTERVAL);
        }
        ctx.collect_garbage_for_host();
        ctx.release_unused_memory_for_host();
        self.idle_gc_followup = busy;
        self.idle_gc = (Instant::now(), ctx.live_object_count());
        self.idle_gc_followup
            .then_some(self.idle_gc.0 + MIN_INTERVAL)
    }

    /// Set `process.argv` to `[argv0, ...script_argv]` and `process.execArgv` to the runtime
    /// flags, the way Node splits its command line. The runtime's default is the raw process
    /// arguments, which is right for an embedder but not for a CLI that takes flags.
    #[cfg(feature = "node")]
    pub fn set_process_args(&mut self, argv0: &str, exec_argv: &[String], script_argv: &[String]) {
        let global = self.engine.global_this();
        let ctx = self.engine.ctx();
        let Ok(process) = ctx.get_member(&global, "process") else {
            return;
        };
        // Node reports argv[0] as the resolved execPath (argv0 keeps what was typed).
        let exec_path = match ctx.get_member(&process, "execPath") {
            Ok(Value::Str(s)) if !s.to_string().is_empty() => s.to_string(),
            _ => argv0.to_string(),
        };
        let argv: Vec<Value> = std::iter::once(exec_path)
            .chain(script_argv.iter().cloned())
            .map(Value::from_string)
            .collect();
        let argv = ctx.make_array(argv);
        let _ = ctx.set_member(&process, "argv", argv);
        let exec: Vec<Value> = exec_argv.iter().cloned().map(Value::from_string).collect();
        let exec = ctx.make_array(exec);
        let _ = ctx.set_member(&process, "execArgv", exec);
    }

    /// Hand the parsed command-line options (a JSON object keyed by canonical option name) to the
    /// JS side, which answers `getOptionValue` from them.
    #[cfg(feature = "node")]
    pub fn set_cli_options(&mut self, json: &str) {
        let global = self.engine.global_this();
        if let Ok(function) = self
            .engine
            .ctx()
            .get_member(&global, "__lumenSetCliOptions")
        {
            let _ = self.engine.call_function(
                &function,
                Value::Undefined,
                &[Value::from_string(json.into())],
            );
        }
    }

    /// Node's `--expose-gc`: define `globalThis.gc`, which runs lumen's cycle collector.
    pub fn expose_gc(&mut self) {
        self.engine.define_global("gc", 0, |ctx, _, _| {
            ctx.collect_garbage_for_host();
            Ok(Value::Undefined)
        });
    }

    /// V8's `--expose-externalize-string`: `externalizeString` (a no-op here, as lumen strings
    /// have no external representation) and `isOneByteString` (every code unit fits Latin-1).
    pub fn expose_externalize_string(&mut self) {
        self.engine
            .define_global("externalizeString", 1, |ctx, _, args| {
                if !matches!(args.first(), Some(Value::Str(_))) {
                    return Err(ctx.make_error("TypeError", "First parameter is not a string"));
                }
                Ok(Value::Undefined)
            });
        self.engine
            .define_global("isOneByteString", 1, |ctx, _, args| {
                let Some(Value::Str(value)) = args.first() else {
                    return Err(ctx.make_error("TypeError", "First parameter is not a string"));
                };
                Ok(Value::Bool(
                    value.chars().all(|character| character as u32 <= 0xff),
                ))
            });
    }

    /// A host without process hooks exits with its uncaught error status.
    #[cfg(not(feature = "node"))]
    pub fn finish_process(&mut self) -> i32 {
        self.fatal_exit.unwrap_or(0)
    }
    /// Node's end-of-program protocol, for a CLI that has run the loop to quiescence: emit
    /// `process` `'beforeExit'` (and keep running while a listener schedules more work), then
    /// `'exit'`, and return the code the process should exit with — `process.exitCode`, or 0.
    #[cfg(feature = "node")]
    pub fn finish_process(&mut self) -> i32 {
        let global = self.engine.global_this();
        let Ok(process) = self.engine.ctx().get_member(&global, "process") else {
            return 0;
        };
        let Ok(emit) = self.engine.ctx().get_member(&process, "emit") else {
            return 0;
        };
        let exit_code = |rt: &mut Runtime| -> Option<i32> {
            match rt.engine.ctx().get_member(&process, "exitCode") {
                Ok(Value::Num(n)) => Some(n as i32),
                Ok(Value::Str(s)) => s.to_string().trim().parse().ok(),
                _ => None,
            }
        };
        let code = |rt: &mut Runtime| exit_code(rt).unwrap_or(0);
        let exiting = |rt: &mut Runtime| {
            matches!(
                rt.engine.ctx().get_member(&process, "_exiting"),
                Ok(Value::Bool(true))
            )
        };
        let emit_exit = |rt: &mut Runtime, c: i32| {
            let _ = rt
                .engine
                .ctx()
                .set_member(&process, "_exiting", Value::Bool(true));
            if let Err(e) = rt.engine.call_function(
                &emit,
                process.clone(),
                &[Value::from_string("exit".to_string()), Value::Num(c as f64)],
            ) {
                rt.report_uncaught(&e);
            }
            rt.checkpoint();
        };
        // A 'beforeExit' listener may schedule more work; Node re-enters the loop until one
        // round adds nothing.
        let mut rounds = 0;
        loop {
            // An uncaught exception ends the process without (further) 'beforeExit'. A generic
            // one (code 1) runs 'exit' (unless the fatal-exception handler already did) and
            // exits with `process.exitCode`, which those listeners may change; Node's other
            // fatal codes exit as they are.
            if let Some(fatal) = self.fatal_exit {
                if fatal != 1 {
                    return fatal;
                }
                if !exiting(self) {
                    let _ = self
                        .engine
                        .ctx()
                        .set_member(&process, "exitCode", Value::Num(1.0));
                    emit_exit(self, 1);
                }
                return exit_code(self).unwrap_or(1);
            }
            if rounds == 1000 {
                break;
            }
            rounds += 1;
            let c = code(self);
            if let Err(e) = self.engine.call_function(
                &emit,
                process.clone(),
                &[
                    Value::from_string("beforeExit".to_string()),
                    Value::Num(c as f64),
                ],
            ) {
                self.report_uncaught(&e);
            }
            self.checkpoint();
            if self.fatal_exit.is_some() {
                continue;
            }
            if self.idle() {
                break;
            }
            self.run_entry_loop();
        }
        if !exiting(self) {
            let c = code(self);
            emit_exit(self, c);
        }
        if self.fatal_exit.is_some() {
            return exit_code(self).unwrap_or(1);
        }
        code(self)
    }

    #[cfg(feature = "dom")]
    fn drain_browser_tasks(&mut self) -> bool {
        let resources_progressed=self.drain_browser_stylesheets();
        if self.root_providers != RootProviders::Browser
            || !lumen_html_js::scheduling::task_pending(self.engine.ctx())
        {
            return resources_progressed;
        }
        for navigation_only in [true,false] {
            for failure in lumen_html_js::scheduling::run_tasks_with_reporting(&mut self.engine,64,navigation_only) {
                if !failure.reported {self.report_uncaught(&failure.value);}
            }
        }
        true
    }

    #[cfg(feature = "dom")]
    fn drain_browser_stylesheets(&mut self)->bool {
        self.browser_stylesheet_documents.borrow_mut().retain(|entry|entry.strong_count()!=0);
        let mut progressed=false;
        let document_count=self.browser_stylesheet_documents.borrow().len();
        for index in 0..document_count {
            let Some(document)=self.browser_stylesheet_documents.borrow()[index].upgrade() else {continue};
            if document.is_document_destroyed() {continue}
            let Ok(owner)=document.child_realm_handle() else {continue};
            let work=|ctx:&mut lumen_js::embed::Ctx| {
                let count = document.queue_stylesheet_tasks(ctx).map_err(|error|error.to_value(ctx))?;
                let objects = document.queue_object_tasks(ctx).map_err(|error|error.to_value(ctx))?;
                Ok::<_,Value>(count + objects)
            };
            let result=match &owner {
                Some(owner)=>self.engine.ctx().with_host_realm(owner,work),
                None=>Ok(work(self.engine.ctx())),
            };
            match result {
                Ok(Ok(count))=>progressed|=count!=0,
                Ok(Err(error))=>{
                    let owner=owner.unwrap_or_else(||self.engine.ctx().current_host_realm());
                    self.report_uncaught_in_realm(&error,&owner)
                }
                Err(_)=>{},
            }
        }
        progressed
    }

    #[cfg(feature = "node")]
    fn ticks_pending(&mut self) -> bool {
        self.engine
            .ctx()
            .op_state()
            .get::<process::TickQueue>()
            .is_some_and(|q| !q.queue.is_empty())
    }

    #[cfg(not(feature = "node"))]
    fn ticks_pending(&mut self) -> bool {
        false
    }
    fn idle(&mut self) -> bool {
        self.idle_with(false)
    }

    /// Nothing but a due-later timer can make progress: no queued work, loads, workers or live
    /// connections. Sources that cannot be inspected count as busy.
    pub fn quiescent(&mut self) -> bool {
        self.idle_except_mailboxes(true)
    }

    /// The worker loop is about to wait for a message and nothing it owns can make progress
    /// without one.
    fn parkable(&mut self) -> bool {
        self.idle_except_mailboxes(false)
    }

    fn idle_except_mailboxes(&mut self, ignore_timers: bool) -> bool {
        if !self.idle_inner(ignore_timers, true) {
            return false;
        }
        #[cfg(all(feature = "web", feature = "compiler"))]
        if !worker::all_parked(self.engine.ctx()) {
            return false;
        }
        #[cfg(feature = "fetch")]
        if lumen_web::connections_live(self.engine.ctx()) {
            return false;
        }
        true
    }

    #[cfg(all(feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
    pub(crate) fn set_parked_flag(&mut self, flag: Arc<AtomicBool>) {
        self.parked_flag = Some(flag);
    }

    fn idle_with(&mut self, ignore_timers: bool) -> bool {
        self.idle_inner(ignore_timers, false)
    }

    /// `mailbox_waits` ignores the listeners of worker mailboxes, which stay registered for the
    /// life of a worker but only wake when another agent sends a message.
    fn idle_inner(&mut self, ignore_timers: bool, mailbox_waits: bool) -> bool {
        // Stylesheet and object completions finish as HTML tasks, which only a browser loop runs.
        #[cfg(feature = "dom")]
        if self.root_providers == RootProviders::Browser
            && self.browser_stylesheet_documents.borrow().iter().any(|entry|entry.upgrade().is_some_and(|document|!document.is_document_destroyed() && (document.stylesheet_resources_pending() || document.object_resources_pending()))) {return false}
        #[cfg(feature = "dom")]
        if self.root_providers == RootProviders::Browser
            && lumen_html_js::scheduling::task_pending(self.engine.ctx())
        {
            return false;
        }
        #[cfg(all(feature = "dom", feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
        if !self.worker_rejection_tasks.borrow().is_empty() {
            return false;
        }
        if self.engine.has_pending_jobs() || self.ticks_pending() {
            return false;
        }
        let state = self.engine.ctx().op_state();
        let callbacks_queued = state
            .get::<CallbackQueue>()
            .is_some_and(|q| !q.queue.is_empty());
        #[cfg(feature = "timers")]
        let timers_pending = state
            .get::<lumen_timers::Timers>()
            .is_some_and(|t| t.has_pending());
        #[cfg(not(feature = "timers"))]
        let timers_pending = false;
        let tasks_pending = state.get::<TaskRegistry>().is_some_and(|r| {
            if mailbox_waits {
                r.has_oneshot_ref_pending()
            } else {
                r.has_ref_pending()
            }
        });
        !callbacks_queued
            && (ignore_timers || !timers_pending)
            && !tasks_pending
    }

    fn take_queued_callbacks(&mut self) -> VecDeque<(Value, Vec<Value>)> {
        match self.engine.ctx().host_mut::<CallbackQueue>() {
            Some(q) if !q.queue.is_empty() => std::mem::take(&mut q.queue),
            _ => VecDeque::new(),
        }
    }

    #[cfg(feature = "timers")]
    fn fire_due_timers(&mut self) -> bool {
        let now = Instant::now();
        let mut progressed = false;
        while !self.halted() {
            let Some(firing) = self.take_next_due_timer(now) else {
                break;
            };
            progressed = true;
            self.fire_timer_ticket(firing);
        }
        progressed
    }
    /// One due timer at a time (see `Timers::take_next_due`): each callback runs before the next
    /// is taken, so it can clear or refresh a timer due in the same turn. `now` is fixed for the
    /// turn, so an interval cannot keep itself due forever.
    #[cfg(feature = "timers")]
    fn take_next_due_timer(
        &mut self,
        now: Instant,
    ) -> Option<lumen_timers::TimerFiring> {
        self.engine
            .ctx()
            .host_mut::<lumen_timers::Timers>()?
            .take_next_firing(now)
    }

    #[cfg(feature = "timers")]
    fn next_timer_deadline(&mut self) -> Option<Instant> {
        self.engine
            .ctx()
            .host_mut::<lumen_timers::Timers>()?
            .next_deadline()
    }

    #[cfg(not(feature = "timers"))]
    fn next_timer_deadline(&mut self) -> Option<Instant> {
        None
    }

    /// Settle one completed task: decode the payload, then run the success callback — or the
    /// failure one (a promise's reject) when the decoder says the work failed.
    fn dispatch(&mut self, done: TaskCompletion) {
        #[cfg(feature = "node")]
        if done.task == SIGNAL_TASK {
            if let Ok(signal) = done.result.downcast::<i32>() {
                self.deliver_signal(*signal);
            }
            return;
        }
        if done.task == WAKE_TASK {
            return;
        }
        // Native resources retain their admitting scope even for raw callbacks (sockets,
        // subprocesses, workers). Promise reactions additionally keep their own scope.
        let Some(settled) = owner_loop::settle(self.engine.ctx(), done) else {
            return; // cancelled while in flight
        };
        match &settled.outcome {
            owner_loop::Outcome::Complete => {},
            owner_loop::Outcome::Call { callback, args } => self.fire(callback, args),
            owner_loop::Outcome::Uncaught(error) => match settled.owner.as_ref() {
                Some(owner)=>self.report_uncaught_in_realm(error,owner),
                None=>self.report_uncaught(error),
            },
        }
        settled.finish(self.engine.ctx());
        self.checkpoint();
        self.report_unhandled_rejections();
    }

    /// Emit `signal` to the program's `process.on` listeners; with none (the program dropped
    /// them since the sender looked), the signal takes its default action.
    #[cfg(feature = "node")]
    fn deliver_signal(&mut self, signal: i32) {
        let global = self.engine.global_this();
        let deliver = self
            .engine
            .ctx()
            .get_member(&global, "__lumen_deliver_signal")
            .unwrap_or(Value::Undefined);
        let handled = match self.engine.call_function(
            &deliver,
            Value::Undefined,
            &[Value::Num(signal as f64)],
        ) {
            Ok(Value::Bool(handled)) => handled,
            Ok(_) => false,
            Err(error) => {
                self.report_uncaught(&error);
                true
            }
        };
        if !handled && child_realm::terminates_by_default(signal) {
            self.signal_exit.get_or_insert(signal);
            if let Some(handle) = &self.interrupt {
                handle.flag().store(true, Ordering::SeqCst);
            }
        }
        self.checkpoint();
        self.report_unhandled_rejections();
    }

    /// The signal that stopped this realm by its default action, if one did.
    #[cfg(feature = "node")]
    pub(crate) fn signal_exit(&self) -> Option<i32> {
        self.signal_exit
    }

    /// The live signal-listener mask (see [`RealmProcess::signal_handlers`]).
    #[cfg(feature = "node")]
    pub(crate) fn signal_handlers(&mut self) -> Option<Arc<AtomicU64>> {
        self.engine
            .ctx()
            .op_state()
            .get::<RealmProcess>()
            .map(|realm| Arc::clone(&realm.signal_handlers))
    }

    /// Node's tick checkpoint (`processTicksAndRejections`): run the nextTick queue (including
    /// ticks queued by ticks), then the promise microtasks, and repeat until both are empty.
    fn checkpoint(&mut self) {
        loop {
            if self.halted() {
                return;
            }
            #[cfg(feature = "node")]
            loop {
                if self.halted() {
                    return;
                }
                let next = self
                    .engine
                    .ctx()
                    .host_mut::<process::TickQueue>()
                    .and_then(|q| q.queue.pop_front());
                let Some((callback, args)) = next else {
                    break;
                };
                if let Err(e) = self
                    .engine
                    .call_function(&callback, Value::Undefined, &args)
                {
                    // As in Node, a throwing tick unwinds the drain: once the error is handled,
                    // the rest of the queue and the pending microtasks wait for the next
                    // checkpoint, so a tick that keeps rescheduling a throw cannot starve the
                    // loop, and queued ticks still run before the promise jobs.
                    self.report_uncaught(&e);
                    self.tick_recovery = true;
                    return;
                }
            }
            self.run_microtasks();
            if !self.ticks_pending() {
                #[cfg(feature = "dom")]
                lumen_host::indexed_db::end_task(self.engine.ctx());
                return;
            }
        }
    }

    /// Drain the microtask queue; a throwing `queueMicrotask` callback is an uncaught exception,
    /// and the queue carries on once a listener handled it.
    fn run_microtasks(&mut self) {
        loop {
            self.engine.run_microtasks();
            let errors = self.engine.take_task_errors_with_globals();
            if errors.is_empty() {
                return;
            }
            for (e,global) in errors {
                if self.halted() {
                    return;
                }
                let owner=self.engine.ctx().host_realm_for_global(&global);
                match owner {
                    Some(owner)=>self.report_uncaught_in_realm(&e,&owner),
                    None=>self.report_uncaught(&e),
                }
            }
        }
    }

    /// One JS callback entry: call, report an uncaught throw, then the microtask checkpoint.
    fn fire(&mut self, callback: &Value, args: &[Value]) {
        self.fire_with_this(callback, Value::Undefined, args);
    }

    /// Fire a timer with the registering realm's global-this value. The callback's lexical
    /// realm is still selected by the engine from the callback object itself.
    #[cfg(feature = "timers")]
    fn fire_timer(&mut self, callback: &Value, args: &[Value], owner: &lumen_js::embed::RealmHandle) {
        let this = self
            .engine
            .ctx()
            .with_host_realm(owner, |ctx| ctx.global_this())
            .expect("live timer owner realm remains registered until cancellation");
        self.fire_with_this(callback, this, args);
    }

    #[cfg(feature = "timers")]
    fn fire_timer_ticket(&mut self, firing: lumen_timers::TimerFiring) {
        if !firing.is_browser() {
            self.fire_timer(&firing.callback, &firing.args, &firing.owner);
            return;
        }
        if let Some((error, owner)) = lumen_timers::run_browser_firing(self.engine.ctx(), firing) {
            self.report_uncaught_in_realm(&error, &owner);
        }
        self.checkpoint();
        self.report_unhandled_rejections();
    }

    fn fire_with_this(&mut self, callback: &Value, this: Value, args: &[Value]) {
        #[cfg(feature = "node")]
        if std::mem::take(&mut self.tick_recovery) {
            self.checkpoint();
        }
        let owner=if self.root_providers==RootProviders::Browser {
            lumen_js::embed::JsFunction::from_value(callback.clone())
                .and_then(|function|self.engine.ctx().function_host_realm(&function).ok())
                .or_else(||Some(self.engine.ctx().current_host_realm()))
        } else {None};
        if let Err(e) = self.engine.call_function(callback, this, args) {
            match owner {
                Some(owner)=>self.report_uncaught_in_realm(&e,&owner),
                None=>self.report_uncaught(&e),
            }
        }
        self.checkpoint();
        self.report_unhandled_rejections();
    }

    /// An exception escaped a loop-fired callback. Native HTML globals report
    /// through ErrorEvent and continue after default console reporting. Other
    /// globals preserve the existing process/worker fatal-error policy.
    fn report_uncaught(&mut self, error: &Value) {
        #[cfg(feature = "dom")]
        if self.root_providers==RootProviders::Browser
            && lumen_html_js::DomRealm::report_browser_exception(self.engine.ctx(),error.clone()).is_some() {
            return;
        }
        self.report_fatal(error, "Uncaught", "uncaughtException");
    }

    fn report_uncaught_in_realm(&mut self,error:&Value,owner:&lumen_js::embed::RealmHandle) {
        #[cfg(not(feature = "dom"))]
        let _ = owner;
        #[cfg(feature = "dom")]
        if self.root_providers==RootProviders::Browser {
            let reported=self.engine.ctx().with_host_realm(owner,|ctx|
                lumen_html_js::DomRealm::report_browser_exception(ctx,error.clone()));
            if matches!(reported,Ok(Some(_))) {return;}
        }
        self.report_fatal(error,"Uncaught","uncaughtException");
    }

    fn report_fatal(&mut self, error: &Value, prefix: &str, origin: &str) {
        // A terminating realm's unwinding error is the termination, not a program failure.
        if self.interrupted() {
            return;
        }
        #[cfg(feature = "compiler")]
        let fire = self.fire_error.clone();
        // The hook answers `true` (handled), `false` (fatal), or the exit code of a fatal error
        // it could not hand to the process (Node's 6: `process._fatalException` is not a
        // function). A throw out of the handlers is itself fatal with Node's code 7, and that
        // error is the one reported.
        #[cfg(feature = "compiler")]
        let (code, thrown) = match self.engine.call_function(
            &fire,
            Value::Undefined,
            &[error.clone(), Value::str(origin)],
        ) {
            Ok(Value::Bool(true)) => return,
            Ok(Value::Num(n)) => (n as i32, None),
            Ok(_) => (1, None),
            Err(e) => (7, Some(e)),
        };
        #[cfg(not(feature = "compiler"))]
        let (code, thrown) = {
            let _ = origin;
            (1, None::<Value>)
        };
        if self.interrupted() {
            return;
        }
        let error = thrown.as_ref().unwrap_or(error);
        self.print_fatal(error, prefix);
        if self.fatal_exit.is_none() {
            self.fatal_error = Some(self.error_parts(error));
        }
        self.fatal_exit.get_or_insert(code);
    }

    fn error_parts(&mut self, error: &Value) -> (String, String) {
        let ctx = self.engine.ctx();
        if error.as_obj().is_some() {
            let mut member = |key: &str| match ctx.get_member(error, key) {
                Ok(Value::Undefined) | Err(_) => None,
                Ok(v) => Some(console::render_value(ctx, &v)),
            };
            if let Some(name) = member("name") {
                return (name, member("message").unwrap_or_default());
            }
        }
        (String::new(), console::render_value(ctx, error))
    }

    fn print_fatal(&mut self, error: &Value, prefix: &str) {
        // A rejected TypeScript source prints as Node prints it (its `stack` and `code`).
        let ctx = self.engine.ctx();
        let member = |ctx: &mut lumen_host::Ctx, key: &str| match ctx.get_member(error, key) {
            Ok(Value::Str(s)) => Some(s.to_string()),
            _ => None,
        };
        let ts_text = member(ctx, "code")
            .filter(|c| c.ends_with("_TYPESCRIPT_SYNTAX"))
            .and_then(|code| {
                member(ctx, "stack").map(|s| lumen_js::typescript::node_uncaught_text(&s, &code))
            });
        let line = match ts_text {
            Some(t) => t,
            None => {
                let global = self.engine.global_this();
                // A Node runtime reports a fatal error as Node does (its own text, no prefix).
                #[cfg(feature = "node")]
                if let Ok(report) = self.engine.ctx().get_member(&global, "__lumenFatalReport") {
                    if report.as_obj().is_some() {
                        if let Ok(Value::Str(s)) =
                            self.engine
                                .call_function(&report, Value::Undefined, std::slice::from_ref(error))
                        {
                            console::write_err_line(self.engine.ctx(), s.to_string());
                            return;
                        }
                    }
                }
                let describe = self
                    .engine
                    .ctx()
                    .get_member(&global, "__lumenDescribeError");
                let detailed = match describe {
                    Ok(f) if f.as_obj().is_some() => {
                        match self
                            .engine
                            .call_function(&f, Value::Undefined, std::slice::from_ref(error))
                        {
                            Ok(Value::Str(s)) => Some(s.to_string()),
                            _ => None,
                        }
                    }
                    _ => None,
                };
                match detailed {
                    Some(text) => format!("{prefix} {text}"),
                    None => format!(
                        "{prefix} {}",
                        console::describe_error(self.engine.ctx(), error)
                    ),
                }
            }
        };
        console::write_err_line(self.engine.ctx(), line);
    }

    /// Report promises rejected without a handler. Called after each microtask checkpoint; a
    /// rejection handled in the same checkpoint won't appear. Node's default
    /// (`--unhandled-rejections=throw`): a `process.on('unhandledRejection')` listener owns it,
    /// otherwise it is raised as an uncaught exception — which an `'uncaughtException'` listener
    /// may still catch, and which is fatal if nothing does.
    fn report_unhandled_rejections(&mut self) {
        #[cfg(feature = "dom")]
        if self.browser_rejections.is_enabled() {
            for error in self.browser_rejections.checkpoint(&mut self.engine) {
                self.report_uncaught(&error);
            }
            return;
        }
        // Rejections reported earlier that have a handler now (Node's 'rejectionHandled').
        #[cfg(feature = "compiler")]
        let handled = self.engine.take_late_handled_rejections();
        #[cfg(feature = "compiler")]
        if self.fire_handled.is_callable() && !handled.is_empty() {
            let fire = self.fire_handled.clone();
            for promise in handled {
                if self.halted() {
                    return;
                }
                if let Err(e) = self
                    .engine
                    .call_function(&fire, Value::Undefined, &[promise])
                {
                    self.report_uncaught(&e);
                }
            }
        }
        for (promise, reason) in self.engine.take_unhandled_rejections_full() {
            if self.halted() {
                return;
            }
            #[cfg(feature = "compiler")]
            let fire = self.fire_rejection.clone();
            // The policy returns true when it dealt with the rejection, or `[error]` to raise
            // `error` (the reason, or Node's UnhandledPromiseRejection for a non-error).
            #[cfg(feature = "compiler")]
            let raised =
                match self
                    .engine
                    .call_function(&fire, Value::Undefined, &[promise, reason.clone()])
                {
                    Ok(Value::Bool(true)) => continue,
                    Ok(list @ Value::Obj(_)) => {
                        self.engine.ctx().get_member(&list, "0").unwrap_or(reason)
                    }
                    // A throwing 'unhandledRejection' listener is an uncaught exception itself.
                    Err(e) => {
                        self.report_uncaught(&e);
                        continue;
                    }
                    _ => reason,
                };
            #[cfg(not(feature = "compiler"))]
            let raised = {
                let _ = promise;
                reason
            };
            self.report_fatal(&raised, "Uncaught (in promise)", "unhandledRejection");
        }
    }

    /// The exit code an unhandled exception or rejection decided, if one did.
    pub fn fatal_exit_code(&self) -> Option<i32> {
        self.fatal_exit
    }

    fn interrupted(&self) -> bool {
        self.interrupt
            .as_ref()
            .is_some_and(|handle| handle.flag().load(Ordering::SeqCst))
    }

    /// The loop stops: a fatal error, or the embedder / `process.exit` asked the realm to end.
    fn halted(&self) -> bool {
        self.fatal_exit.is_some() || self.interrupted() || self.engine.is_terminated()
    }

    /// A worker realm's `terminate()` flag: the engine polls it at every call and loop turn, and
    /// the loop treats it like an embedder's interrupt (a terminated realm reports nothing).
    #[cfg(all(feature = "web", feature = "compiler", not(target_arch = "wasm32")))]
    pub(crate) fn set_worker_interrupt(&mut self, flag: Arc<AtomicBool>) {
        self.engine.set_interrupt(Arc::clone(&flag));
        self.share_interrupt(InterruptHandle::from_flag(flag));
    }

    /// Stop on `handle` (an embedded parent's, shared with its other workers) and wake this loop
    /// when it is raised.
    fn share_interrupt(&mut self, handle: InterruptHandle) {
        self.interrupt_wake = Some(handle.subscribe(loop_wake(&self.wake)));
        self.interrupt = Some(handle);
    }

    /// A handle that stops this runtime from any thread, however it is blocked (see
    /// [`InterruptHandle`]). The first call installs the engine interrupt, after which crossing
    /// the live-object ceiling or the heap limit also terminates the realm instead of throwing a
    /// catchable `RangeError`.
    pub fn interrupt_handle(&mut self) -> InterruptHandle {
        if self.interrupt.is_none() {
            let handle = InterruptHandle::new();
            self.engine.set_interrupt(Arc::clone(handle.flag()));
            self.share_interrupt(handle);
        }
        self.interrupt.clone().expect("interrupt installed")
    }

    /// Interrupt this runtime once `limit` has passed, as [`InterruptHandle::interrupt`] would.
    /// A later call replaces the earlier deadline; dropping the runtime cancels it.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn set_deadline(&mut self, limit: Duration) {
        let handle = self.interrupt_handle();
        self.deadline = Some(lumen_os::sched::Deadline::start(
            "lumen-deadline",
            limit,
            move || handle.interrupt(),
        ));
    }

    /// Run `f` so that SIGINT stops the JS it runs (as `vm`'s `breakOnSigint` does) instead of
    /// killing the process; the flag says whether it was the signal that stopped it. The realm
    /// stays usable afterwards.
    #[cfg(feature = "node")]
    pub fn with_sigint_break<R>(&mut self, f: impl FnOnce(&mut Runtime) -> R) -> (R, bool) {
        let raised = self.engine.ctx().script_timeout_flag();
        let guard = lumen_node::SigintBreak::new(Arc::clone(&raised));
        let result = f(self);
        let fired = guard.fired();
        drop(guard);
        if fired {
            raised.store(false, Ordering::SeqCst);
        }
        (result, fired)
    }

    /// Whether the realm has been interrupted.
    pub fn is_interrupted(&self) -> bool {
        self.interrupted()
    }

    /// A handle that stops this realm from another thread. `None` unless embedded.
    pub fn terminator(&self) -> Option<Terminator> {
        Some(Terminator {
            handle: self.interrupt.clone()?,
            #[cfg(feature = "node")]
            wake: self.wake.clone(),
        })
    }

    /// Run the embedded entry with the same file policy as the CLI.
    pub fn run_embedded_main(&mut self, path: &str) -> RealmExit {
        #[cfg(feature = "node")]
        self.prepare_main();
        let result = self.run_file(path);
        self.finish_embedded(result)
    }

    /// [`Self::run_embedded_main`] for a CommonJS program the embedder holds in memory (a bundle
    /// compiled into its binary, say). `path` is the program's `__filename`; nothing is read
    /// from it, and it need not exist.
    pub fn run_embedded_source(&mut self, path: &str, source: &str) -> RealmExit {
        #[cfg(feature = "node")]
        self.prepare_main();
        let result = self.run_main_from(path, Some(source));
        self.finish_embedded(result)
    }

    /// Node's prepareMainThreadExecution, as the CLI runs it: opens the IPC channel a parent
    /// passed in `NODE_CHANNEL_FD` and sets up a cluster worker.
    #[cfg(feature = "node")]
    fn prepare_main(&mut self) {
        let global = self.engine.global_this();
        if let Ok(function) = self.engine.ctx().get_member(&global, "__lumenPrepareMain") {
            if function.is_callable() {
                let _ = self.engine.call_function(&function, Value::Undefined, &[]);
            }
        }
    }

    fn finish_embedded(&mut self, result: Result<(), String>) -> RealmExit {
        if let Err(message) = result {
            if !self.interrupted() {
                console::write_err_line(self.engine.ctx(), format!("Uncaught {message}"));
                self.fatal_exit.get_or_insert(1);
            }
        }
        self.realm_exit()
    }

    fn realm_exit(&mut self) -> RealmExit {
        if self.engine.heap_limit_hit() {
            return RealmExit::HeapLimit;
        }
        let requested = self
            .engine
            .ctx()
            .op_state()
            .get::<RealmProcess>()
            .and_then(|realm| realm.exit_code);
        if let Some(code) = requested {
            return RealmExit::Exited(code);
        }
        if self.interrupted() {
            return RealmExit::Terminated;
        }
        RealmExit::Exited(self.finish_process())
    }
}

#[cfg(all(test, feature = "node", feature = "crypto-rustcrypto"))]
mod crypto_asym_tests;
#[cfg(all(test, feature = "full-host", feature = "bun", feature = "typed"))]
mod tests;

/// `LUMEN_STARTUP_TIMING` report: wall time since `t0`, plus the module-load counters.
fn report_load_stats(what: &str, t0: Instant) {
    let (pms, pn, pb) = lumen_js::load_stats::get(&lumen_js::load_stats::PARSE);
    let (fms, fn_, _) = lumen_js::load_stats::get(&lumen_js::load_stats::FETCH);
    eprintln!(
        "[startup] {what} {:?} (parse/decode {pms:.1} ms, {pn} modules, {pb} bytes; fetch {fms:.1} ms, {fn_} loads)",
        t0.elapsed()
    );
}

#[cfg(feature = "node")]
static DISABLED_GLOBALS: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());

#[cfg(feature = "node")]
pub(crate) fn delete_disabled_globals(engine: &mut Engine) {
    let ctx = engine.ctx();
    let global = ctx.global_this();
    for name in DISABLED_GLOBALS.lock().unwrap_or_else(|e| e.into_inner()).iter() {
        let _ = ctx.delete_member(&global, name);
    }
}

#[cfg(feature = "node")]
static TRACE_ATOMICS_WAIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Print each `Atomics.wait` step of `engine` the way Node's `--trace-atomics-wait` does; the
/// thread id is Node's (0 for the main thread, a worker's `threadId` otherwise).
#[cfg(feature = "node")]
pub(crate) fn install_atomics_wait_trace(engine: &mut Engine, thread_id: u64) {
    use lumen_js::AtomicsWaitPhase::*;
    engine.set_atomics_wait_hook(Some(Box::new(move |event| {
        let call = format!(
            "[Thread {thread_id}] Atomics.wait({:#x} + {:x}, {}, {})",
            event.buffer,
            event.byte_index,
            event.value,
            if event.timeout_ms.is_infinite() {
                "inf".to_string()
            } else {
                format!("{}", event.timeout_ms)
            }
        );
        let outcome = match event.phase {
            Started => "started",
            NotEqual => "did not wait because the values mismatched",
            Woken => "was woken up by another thread",
            TimedOut => "timed out",
        };
        eprintln!("(node:{}) {call} {outcome}", std::process::id());
    })));
}

#[cfg(all(feature = "node", not(target_arch = "wasm32")))]
pub(crate) fn atomics_wait_trace_enabled() -> bool {
    TRACE_ATOMICS_WAIT.load(std::sync::atomic::Ordering::SeqCst)
}
