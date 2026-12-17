//! Runtime async (P1-5): `MethodImplOptions.Async` and `AsyncHelpers.Await*` on `lumen_vm`
//! coroutines; classic Roslyn state machines are plain IL and need nothing here. Extension-op
//! range: `224..=239` (shared with `delegates`).
//!
//! # Model
//!
//! An async method `M` has two callable values:
//!
//! - its *entry* (`Runtime::method_value`), what sync code, delegates and virtual calls reach: a
//!   tiny prototype whose one op, [`extops::ASYNC_START`], starts `M`'s body as a coroutine
//!   (`lumen_vm::bytecode::coroutine`, one `Thread` of its own), runs it until it first has to
//!   wait, and returns the `Task` tied to it: already completed when the body finished without
//!   waiting, otherwise a pending task that the coroutine's end completes;
//! - its *body* ([`Runtime::body_value`]), the IL translated as is, returning the unwrapped `T`
//!   (nothing for `Task`). An async caller that calls `M` and immediately awaits the result
//!   (`call M; call AsyncHelpers.Await`, optionally through `ConfigureAwait`: the sequence the
//!   codegen document tells a JIT to recognise) calls the body directly: its frames sit on the
//!   caller's coroutine thread, no `Task` is made, and a suspension anywhere below parks the whole
//!   frame stack at once.
//!
//! [`extops::AWAIT`] is `AsyncHelpers.Await*` / `AwaitAwaiter` / `UnsafeAwaitAwaiter` (the
//! translator emits it for those calls, which have no usable IL body here). On a completed task it
//! is the fast path: the state flags are read, the result copied, no call and no suspension (pure
//! register and field work, so a JIT can keep it native). On an incomplete one the coroutine
//! suspends ([`ExtFlow::Suspend`]); the driver parked a continuation on the awaited task, and when
//! that task completes the coroutine resumes with its result (`Resume::Next`) or its exception
//! (`Resume::Throw`, raised at the suspension point). Run on a thread that cannot suspend, an
//! incomplete await runs the scheduler until the task is done.
//!
//! By-ref, ref-struct and pinned locals are cleared at every suspension point (spec: they are not
//! hoisted; reading one after the await yields null / the default value): the translator emits
//! the clearing after each await of an async body (`Translator::clear_unhoisted`).
//!
//! # Tasks
//!
//! Everything that touches a `Task` goes through [`Tasks`]: the real one ([`CoreTasks`]) drives
//! CoreLib's `Task` objects by field and method name (state flags, `m_result`,
//! `SetContinuationForAwait`, `TrySetResult`), the tests use a mock. A continuation is an `Action`
//! delegate over an `ObjData::Op` closure.
//!
//! # Scheduler and threads: the single-threaded decision
//!
//! CoreCLR's `ThreadPool` is the managed `PortableThreadPool`, which wants real threads and
//! blocking primitives. Lumen runs one thread of IL (wasm has no threads, and the shared heap is
//! single-threaded), so:
//!
//! - There is one run queue ([`Runtime::enqueue`]) of work items. Anything CoreLib hands to the
//!   thread pool (`ThreadPoolWorkQueue.Enqueue`, `Task.Run`, `Task.Yield`, timers, continuations
//!   that must not run inline) becomes an item, executed on the same OS thread, in order, when the
//!   running code reaches a wait: `Runtime::run_until` (task wait, `Thread.Join`, `Thread.Sleep`,
//!   `Monitor.Wait`, `WaitHandle.WaitOne`, the end of `Main`). The queue is what Lumen's event loop
//!   drives on hosts that have one; `run_until` is the same loop for the CLI.
//! - `Thread.StartInternal` creates a coroutine ([`Runtime::spawn`]) instead of an OS thread: the
//!   thread's start routine runs from the queue on a thread of its own (`lumen_vm` `Thread`), so
//!   a blocking call inside it parks that coroutine and lets the queue run on. Blocking natives
//!   yield through `NativeRet::Yield`; code that cannot park (a native frame between) runs the
//!   queue in place instead.
//! - Nothing runs in parallel, so `Interlocked`, `Volatile` and `Monitor` are plain reads and
//!   writes, and a deadlock (a wait with an empty queue) is detected and reported rather than
//!   hung.
//!
//! An unhandled exception in a work item is the process's unhandled exception, as on CoreCLR.

use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::time::Instant;

use lumen_vm::bytecode::{Builder, ExtCtx, ExtFlow, Lang, Op, Proto};
use lumen_vm::exec::{Coroutine, Resume, Suspend};

use crate::heap::{alloc, payload, MethodFn, ObjData, NO_TYPE};
use crate::metadata::{AsmId, SigType};
use crate::runtime::{RtExc, Runtime, VmThread};
use crate::translate::CilProto;
use crate::types::{MethodId, MethodImpl, TypeId};
use crate::value::Value;
use crate::extops;

type R<T> = Result<T, Value>;

/// `MethodImplOptions.Async`.
pub const IMPL_ASYNC: u16 = 0x2000;

/// What an `AWAIT` waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum AwaitKind {
    Task,
    TaskOfT,
    ValueTask,
    ValueTaskOfT,
    ConfiguredTask,
    ConfiguredTaskOfT,
    ConfiguredValueTask,
    ConfiguredValueTaskOfT,
    /// `AwaitAwaiter` / `UnsafeAwaitAwaiter`: any awaiter, driven through `IsCompleted`,
    /// `UnsafeOnCompleted` and `GetResult`.
    Awaiter,
}

impl AwaitKind {
    pub fn from_u32(n: u32) -> Option<AwaitKind> {
        use AwaitKind::*;
        [Task, TaskOfT, ValueTask, ValueTaskOfT, ConfiguredTask, ConfiguredTaskOfT, ConfiguredValueTask, ConfiguredValueTaskOfT, Awaiter].get(n as usize).copied()
    }

    /// The kind of `AsyncHelpers` method `name` whose parameter is the type named `param`.
    pub fn of_helper(name: &str, param: &str) -> Option<AwaitKind> {
        use AwaitKind::*;
        if name == "AwaitAwaiter" || name == "UnsafeAwaitAwaiter" {
            return Some(Awaiter);
        }
        if name != "Await" {
            return None;
        }
        Some(match param {
            "System.Threading.Tasks.Task" => Task,
            "System.Threading.Tasks.Task`1" => TaskOfT,
            "System.Threading.Tasks.ValueTask" => ValueTask,
            "System.Threading.Tasks.ValueTask`1" => ValueTaskOfT,
            "System.Runtime.CompilerServices.ConfiguredTaskAwaitable" => ConfiguredTask,
            "System.Runtime.CompilerServices.ConfiguredTaskAwaitable`1" => ConfiguredTaskOfT,
            "System.Runtime.CompilerServices.ConfiguredValueTaskAwaitable" => ConfiguredValueTask,
            "System.Runtime.CompilerServices.ConfiguredValueTaskAwaitable`1" => ConfiguredValueTaskOfT,
            _ => return None,
        })
    }

    pub fn has_result(self) -> bool {
        matches!(self, AwaitKind::TaskOfT | AwaitKind::ValueTaskOfT | AwaitKind::ConfiguredTaskOfT | AwaitKind::ConfiguredValueTaskOfT)
    }
}

/// The task type an async method returns.
#[derive(Clone, Debug)]
pub struct Shape {
    pub asm: AsmId,
    pub ret: SigType,
    /// `Task<T>` / `ValueTask<T>` (the body returns a `T`) rather than `Task` / `ValueTask`.
    pub has_result: bool,
}

/// Everything the driver needs from `Task`s, so it can be tested without CoreLib running.
pub trait Tasks {
    /// The awaited value as the driver tracks it: a `ValueTask` becomes the `Task` behind it, so
    /// the source of a value task is consumed once. `Task`s and awaiters stay as they are.
    fn normalize(&self, _rt: &mut Runtime, awaited: Value, kind: Await) -> R<(Value, Await)> {
        Ok((awaited, kind))
    }
    fn is_completed(&self, rt: &mut Runtime, awaited: &Value, kind: Await) -> R<bool>;
    /// The result of a completed awaitable (`Null` for the non-generic kinds), or its exception.
    fn outcome(&self, rt: &mut Runtime, awaited: &Value, kind: Await) -> R<Value>;
    /// Call `k` (once) when `awaited` completes: inline from the completing code, or later from
    /// the run queue.
    fn on_completed(&self, rt: &mut Runtime, awaited: &Value, kind: Await, k: Rc<dyn Fn(&mut Runtime)>) -> R<()>;
    fn completed(&self, rt: &mut Runtime, shape: &Shape, v: Value) -> R<Value>;
    fn faulted(&self, rt: &mut Runtime, shape: &Shape, e: Value) -> R<Value>;
    fn pending(&self, rt: &mut Runtime, shape: &Shape) -> R<Value>;
    fn set_result(&self, rt: &mut Runtime, task: &Value, shape: &Shape, v: Value) -> R<()>;
    fn set_exception(&self, rt: &mut Runtime, task: &Value, shape: &Shape, e: Value) -> R<()>;
}

pub type Work = Box<dyn FnOnce(&mut Runtime) -> R<()>>;

/// Why a managed worker is parked. Handle arrays in IL may point into
/// temporary stack memory, so a pending wait owns its handle numbers.
#[derive(Clone, Default)]
pub(crate) enum Ready {
    #[default]
    Now,
    /// An extension retries its own instruction. A native guard has
    /// already advanced the PC and needs its result or exception instead.
    Class { ty: TypeId, call: bool },
    Sleep(Option<Instant>),
    Join { target: i64, deadline: Option<Instant> },
    Handles(Rc<HandleWait>),
}

/// Shared between the scheduler and the signal operation. The first
/// successful reservation owns the permit, even across a subsequent Reset.
pub(crate) struct HandleWait {
    pub(crate) ids: Box<[isize]>,
    pub(crate) owner: usize,
    pub(crate) thread: Option<i64>,
    pub(crate) all: bool,
    pub(crate) boolean: bool,
    pub(crate) deadline: Option<Instant>,
    pub(crate) reserved: std::cell::Cell<Option<u32>>,
}

impl Ready {
    pub(crate) fn deadline(&self) -> Option<Instant> {
        match self {
            Self::Now | Self::Class { .. } => None,
            Self::Sleep(time) | Self::Join { deadline: time, .. } => *time,
            Self::Handles(wait) => wait.deadline,
        }
    }
}

struct Queued {
    thread: Option<i64>,
    ready: Ready,
    work: Work,
}

pub struct State {
    pub tasks: Rc<dyn Tasks>,
    queue: VecDeque<Queued>,
    bodies: HashMap<MethodId, Value>,
    /// The kind of the await that is suspending (read by the driver right after the suspension).
    pending_kind: Option<Await>,
}

impl Default for State {
    fn default() -> Self {
        State { tasks: Rc::new(CoreTasks), queue: VecDeque::new(), bodies: HashMap::new(), pending_kind: None }
    }
}

/// What an `AWAIT` waits for, with the type of the awaited value (that of the awaiter for
/// [`AwaitKind::Awaiter`], of the struct for the `ValueTask` family).
#[derive(Clone, Copy, Debug)]
pub struct Await {
    pub kind: AwaitKind,
    pub ty: TypeId,
}

impl Await {
    const KIND_BITS: u32 = 4;

    pub fn encode(self) -> u32 {
        self.kind as u32 | (self.ty.0 << Self::KIND_BITS)
    }

    pub fn decode(aux: u32) -> Option<Await> {
        let kind = AwaitKind::from_u32(aux & ((1 << Self::KIND_BITS) - 1))?;
        Some(Await { kind, ty: TypeId(aux >> Self::KIND_BITS) })
    }

    fn of(kind: AwaitKind) -> Await {
        Await { kind, ty: TypeId(0) }
    }
}

pub fn is_async(rt: &Runtime, m: MethodId) -> bool {
    let md = rt.ts.method(m);
    md.impl_flags & IMPL_ASYNC != 0 && md.imp == MethodImpl::Il
}

/// The result kind of an async method's body from its declared return type: `Task<T>` returns a
/// `T`, the non-generic types nothing.
pub fn body_result(ret: &SigType) -> Option<&SigType> {
    match ret {
        SigType::GenericInst { args, .. } => args.first(),
        _ => None,
    }
}

impl Runtime {
    /// The body of async method `m` as a callable (see the module docs).
    pub fn body_value(&mut self, m: MethodId) -> Value {
        if let Some(v) = self.asy.bodies.get(&m) {
            return v.clone();
        }
        let v = Value::Func(alloc(NO_TYPE, ObjData::Method(MethodFn::new(m, true))));
        self.asy.bodies.insert(m, v.clone());
        v
    }

    pub fn enqueue(&mut self, w: Work) {
        self.asy.queue.push_back(Queued { thread: None, ready: Ready::Now, work: w });
    }

    pub(crate) fn enqueue_thread(&mut self, id: i64, ready: Ready, work: Work) {
        self.asy.queue.push_back(Queued { thread: Some(id), ready, work });
    }

    pub(crate) fn wake_thread(&mut self, id: i64) {
        // Class initialization is not an interruptible managed wait.
        // Leave the interrupt pending for the next Sleep/Join/Wait.
        if let Some(item) = self.asy.queue.iter_mut().find(|q| q.thread == Some(id) && !matches!(q.ready, Ready::Class { .. })) {
            item.ready = Ready::Now;
        }
    }

    pub(crate) fn next_wakeup(&self) -> Option<Instant> {
        self.asy.queue.iter().filter_map(|q| q.ready.deadline()).min()
    }

    /// Keep a single FIFO. A sleeping thread never blocks a subsequent
    /// ready thread or a continuation.
    fn pop_ready(&mut self, threads_only: bool) -> Option<Work> {
        let i = self.asy.queue.iter().position(|q| {
            (!threads_only || q.thread.is_some()) && q.ready.can_resume(self)
        })?;
        self.asy.queue.remove(i).map(|q| q.work)
    }

    /// An explicit collection is a cooperative scheduling point. Dispatch
    /// one ready Thread.Start after the collector releases its borrows. Do
    /// not implicitly drain finalizers, timers or arbitrary continuations.
    pub(crate) fn yield_after_collection(&mut self) -> R<()> {
        // The collection itself has completed. Keep unfinished static
        // fields private to the activating thread until it publishes them.
        if self.in_class_initializer() {
            return self.poll_interrupt();
        }
        if self.park_managed_thread(Ready::Now) {
            return Ok(());
        }
        let Some(work) = self.pop_ready(true) else { return Ok(()) };
        work(self)?;
        self.poll_interrupt()
    }

    pub fn queued(&self) -> usize {
        self.asy.queue.len()
    }

    /// Run a ready timer or the next queued item without sleeping.
    /// `None` when no work is ready. An interrupt the item could not
    /// throw (a continuation has no caller) is thrown here.
    pub fn run_queue_item(&mut self) -> Option<R<()>> {
        let result = match self.run_due_timer() {
            Some(r) => r,
            None => (self.pop_ready(false)?)(self),
        };
        Some(result.and_then(|()| self.poll_interrupt()))
    }

    /// Run queued items until `done` holds. An empty queue with no outstanding timer is a deadlock
    /// (nothing can ever make progress on one thread): `Ok(false)`.
    pub fn run_until(&mut self, mut done: impl FnMut(&mut Runtime) -> bool) -> R<bool> {
        loop {
            if done(self) {
                return Ok(true);
            }
            match self.run_queue_item() {
                Some(r) => r?,
                None if self.wait_for_timer(None)? => continue,
                None => return Ok(false),
            }
        }
    }

    /// Run `f(args)` as a coroutine from the queue: a thread of managed code (`Thread.Start`).
    pub fn spawn(&mut self, f: Value, args: Vec<Value>) {
        self.enqueue(Box::new(move |rt| {
            let co = coroutine(rt, f, &args)?;
            let op = Rc::new(AsyncOp { co: RefCell::new(co), task: RefCell::new(None), shape: None });
            match drive(rt, &op, Resume::Next(Value::Null)) {
                Suspend::Throw(e) => Err(e),
                Suspend::Await(t) => park(rt, &op, t),
                _ => Ok(()),
            }
        }));
    }
}

struct AsyncOp {
    co: RefCell<Coroutine<VmThread>>,
    task: RefCell<Option<Value>>,
    shape: Option<Shape>,
}

/// Run the coroutine of `op` to its next suspension or its end on its own thread.
fn drive(rt: &mut Runtime, op: &Rc<AsyncOp>, signal: Resume<Value>) -> Suspend<Value> {
    drive_coroutine(rt, &mut op.co.borrow_mut(), signal)
}

/// The thread address identifies its live value-type blocks. The caller
/// keeps the coroutine in a stable allocation while it can be resumed.
pub(crate) fn drive_coroutine(rt: &mut Runtime, co: &mut Coroutine<VmThread>, signal: Resume<Value>) -> Suspend<Value> {
    let saved = rt.th;
    if let Some(t) = co.frame_mut() {
        rt.th = t as *mut VmThread;
    }
    let s = co.resume(rt, signal);
    rt.th = saved;
    s
}

fn park(rt: &mut Runtime, op: &Rc<AsyncOp>, awaited: Value) -> R<()> {
    let kind = rt.asy.pending_kind.take().unwrap_or(Await::of(AwaitKind::Task));
    let tasks = rt.asy.tasks.clone();
    let (op2, awaited2) = (op.clone(), awaited.clone());
    let k: Rc<dyn Fn(&mut Runtime)> = Rc::new(move |rt| {
        let signal = match rt.asy.tasks.clone().outcome(rt, &awaited2, kind) {
            Ok(v) => Resume::Next(v),
            Err(e) => Resume::Throw(e),
        };
        if let Err(e) = resume(rt, &op2, signal) {
            rt.unhandled(e);
        }
    });
    tasks.on_completed(rt, &awaited, kind, k)
}

/// Resume a parked coroutine and handle how it stops.
fn resume(rt: &mut Runtime, op: &Rc<AsyncOp>, signal: Resume<Value>) -> R<()> {
    let tasks = rt.asy.tasks.clone();
    let task = op.task.borrow().clone();
    match drive(rt, op, signal) {
        Suspend::Done(v) => match (&task, &op.shape) {
            (Some(t), Some(shape)) => tasks.set_result(rt, t, shape, v),
            _ => Ok(()),
        },
        Suspend::Throw(e) => match (&task, &op.shape) {
            (Some(t), Some(shape)) => tasks.set_exception(rt, t, shape, e),
            _ => Err(e),
        },
        Suspend::Await(t) => park(rt, op, t),
        Suspend::Yield(_) => Err(rt.exc(RtExc::InvalidProgram("yield in an async method".into()))),
    }
}

/// Translate a method value that has not run yet: a coroutine starts on a built closure.
fn ensure_built(rt: &mut Runtime, f: Value) -> R<Value> {
    if let Value::Func(g) = &f {
        if let ObjData::Method(m) = unsafe { payload(g).data() } {
            if m.closure().is_none() {
                let th = rt.th;
                // SAFETY: `th` is the thread the caller runs on; the translation nests on it.
                let c = rt.build_closure(unsafe { &mut *th }, m.method, m.body)?;
                if rt.method_initializer(m.method).is_some() {
                    return Ok(rt.new_closure(c));
                }
                m.set_closure(c);
            }
        }
    }
    Ok(f)
}

pub(crate) fn coroutine(rt: &mut Runtime, f: Value, args: &[Value]) -> R<Coroutine<VmThread>> {
    let f = ensure_built(rt, f)?;
    lumen_vm::bytecode::coroutine(rt, f, args)
}

/// Start `body(args)` as an async method returning a `shape` task (the work of a call from sync
/// code into an async method): run it inline up to its first wait.
pub fn start(rt: &mut Runtime, body: Value, args: &[Value], shape: Shape) -> R<Value> {
    let co = coroutine(rt, body, args)?;
    let op = Rc::new(AsyncOp { co: RefCell::new(co), task: RefCell::new(None), shape: Some(shape.clone()) });
    let tasks = rt.asy.tasks.clone();
    match drive(rt, &op, Resume::Next(Value::Null)) {
        Suspend::Done(v) => tasks.completed(rt, &shape, v),
        Suspend::Throw(e) => tasks.faulted(rt, &shape, e),
        Suspend::Await(t) => {
            let task = tasks.pending(rt, &shape)?;
            *op.task.borrow_mut() = Some(task.clone());
            park(rt, &op, t)?;
            Ok(task)
        }
        Suspend::Yield(_) => Err(rt.exc(RtExc::InvalidProgram("yield in an async method".into()))),
    }
}

impl Runtime {
    /// The process's unhandled exception, raised from where no caller can catch it. While the
    /// run is interrupted it is dropped instead: [`Runtime::run_queue_item`] throws the interrupt.
    pub(crate) fn unhandled(&mut self, e: Value) {
        if self.interrupted() {
            return;
        }
        self.flush();
        let text = self.unhandled_text(&e);
        (self.err_output)(&format!("{text}\n"));
        std::process::exit(134);
    }
}

/// The prototype of async method `m`'s entry: `AsyncStart` over the arguments.
pub fn thunk(rt: &mut Runtime, m: MethodId) -> Result<Proto<Runtime>, String> {
    let md = rt.ts.method(m);
    let (nargs, name) = (md.sig().arg_count(), rt.ts.method_name(m));
    let mut b = Builder::<Runtime>::new(&name, nargs as u8, false);
    b.ext(extops::ASYNC_START, 0, nargs as u8, 0);
    b.aux(m.0);
    b.abc(Op::Return, 0, 2, 0);
    b.reserve((nargs + 2).min(255) as u8);
    b.finish(CilProto { method: m, lookups: Vec::new(), eh: Default::default() }).map_err(|e| format!("{name}: {e}"))
}

/// The `ext` handler of the async ops.
pub fn ext(rt: &mut Runtime, th: &mut VmThread, cx: ExtCtx<'_, Runtime>) -> R<ExtFlow<Value>> {
    let i = cx.insn;
    let base = cx.base;
    match i.opcode() {
        extops::ASYNC_START => {
            let m = MethodId(i.aux);
            let nargs = i.b();
            let args: Vec<Value> = (0..nargs).map(|k| th.slot(base + k).clone()).collect();
            let md = rt.ts.method(m);
            let (asm, ret) = (md.asm, md.sig().ret.clone());
            let shape = Shape { asm, has_result: body_result(&ret).is_some(), ret };
            let body = rt.body_value(m);
            let task = start(rt, body, &args, shape)?;
            th.set_slot(base + i.a(), task);
            Ok(ExtFlow::Next)
        }
        extops::AWAIT => {
            let kind = Await::decode(i.aux).ok_or_else(|| rt.exc(RtExc::InvalidProgram("unknown await kind".into())))?;
            let awaited = th.slot(base + i.b()).clone();
            if awaited.is_null() {
                return Err(rt.exc(RtExc::NullReference));
            }
            let tasks = rt.asy.tasks.clone();
            let (awaited, kind) = tasks.normalize(rt, awaited, kind)?;
            if tasks.is_completed(rt, &awaited, kind)? {
                let v = tasks.outcome(rt, &awaited, kind)?;
                th.set_slot(base + i.a(), v);
                return Ok(ExtFlow::Next);
            }
            if th.yieldable() && th.nest() == 1 {
                rt.asy.pending_kind = Some(kind);
                return Ok(ExtFlow::Suspend { s: Suspend::Await(awaited), dst: i.a() as u8, want: 1 });
            }
            let probe = awaited.clone();
            let done = rt.run_until(|rt| tasks.is_completed(rt, &probe, kind).unwrap_or(true))?;
            if !done {
                return Err(rt.exc(RtExc::Internal("deadlock: awaiting a task that nothing can complete".into())));
            }
            let v = tasks.outcome(rt, &awaited, kind)?;
            th.set_slot(base + i.a(), v);
            Ok(ExtFlow::Next)
        }
        op => Err(rt.exc(RtExc::InvalidProgram(format!("unknown async opcode {op}")))),
    }
}

// ---- CoreLib tasks ----------------------------------------------------------------------------

const TASK_COMPLETED_MASK: i32 = 0x0160_0000;
const TASK_RAN_TO_COMPLETION: i32 = 0x0100_0000;

/// `System.Threading.Tasks.Task` driven through CoreLib's own fields and methods.
pub struct CoreTasks;

fn type_of(rt: &mut Runtime, v: &Value) -> R<TypeId> {
    match v {
        Value::Obj(g) => Ok(unsafe { payload(g).type_id() }),
        _ => Err(rt.exc(RtExc::NullReference)),
    }
}

fn field(rt: &mut Runtime, v: &Value, name: &str) -> R<Value> {
    let ty = type_of(rt, v)?;
    let names = rt.ts.instance_field_auxes(ty).map_err(|e| rt.exc(RtExc::InvalidProgram(e)))?;
    let i = *names.get(name).ok_or_else(|| rt.exc(RtExc::InvalidProgram(format!("{} has no field {name}", rt.ts.ty(ty).name))))?;
    let Value::Obj(g) = v else { return Ok(Value::Null) };
    Ok(crate::objects::read_field(g, i))
}

fn call_named(rt: &mut Runtime, ty: TypeId, name: &str, params: usize, args: &[Value]) -> R<Value> {
    let m = rt.ts.method_named(ty, name, params).ok_or_else(|| rt.exc(RtExc::InvalidProgram(format!("{}::{name} not found", rt.ts.ty(ty).name))))?;
    let f = rt.method_value(m);
    let th = rt.th;
    // SAFETY: `th` is the thread the caller runs on; the call nests on it.
    lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f, args)
}

fn core_type(rt: &mut Runtime, ns: &str, name: &str) -> R<TypeId> {
    rt.ts.type_named(ns, name).ok_or_else(|| rt.exc(RtExc::InvalidProgram(format!("{ns}.{name} not found in the core library"))))
}

impl CoreTasks {
    fn plain_task(rt: &mut Runtime, kind: Await, v: &Value) -> R<Value> {
        match kind.kind {
            AwaitKind::Task | AwaitKind::TaskOfT => Ok(v.clone()),
            k => Err(rt.exc(RtExc::InvalidProgram(format!("awaiting a {k:?} that was not normalized")))),
        }
    }

    fn method_of(rt: &mut Runtime, ty: TypeId, name: &str, params: usize) -> R<MethodId> {
        rt.ts.method_named(ty, name, params).ok_or_else(|| rt.exc(RtExc::InvalidProgram(format!("{}::{name} not found", rt.ts.ty(ty).name))))
    }

    fn call_method(rt: &mut Runtime, m: MethodId, args: &[Value]) -> R<Value> {
        let f = rt.method_value(m);
        let th = rt.th;
        // SAFETY: `th` is the thread the caller runs on; the call nests on it.
        lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f, args)
    }

    fn task_type(rt: &mut Runtime, shape: &Shape) -> R<TypeId> {
        let value_task = matches!(&shape.ret, SigType::ValueType(_)) || matches!(&shape.ret, SigType::GenericInst { value_type: true, .. });
        if value_task {
            return Err(rt.exc(RtExc::InvalidProgram("an async method returning a ValueTask needs value types (P1-2)".into())));
        }
        if shape.has_result {
            return rt
                .ts
                .type_of_sig_in(shape.asm, &shape.ret, &crate::generics::GenericArgs::default())
                .map_err(|e| rt.exc(RtExc::InvalidProgram(format!("creating the {:?} an async method returns: {e}", shape.ret))));
        }
        core_type(rt, "System.Threading.Tasks", "Task")
    }
    fn new_task(rt: &mut Runtime, shape: &Shape) -> R<Value> {
        let ty = Self::task_type(rt, shape)?;
        let t = rt.new_object(ty)?;
        call_named(rt, ty, ".ctor", 0, std::slice::from_ref(&t))?;
        Ok(t)
    }
}

impl Tasks for CoreTasks {
    fn normalize(&self, rt: &mut Runtime, awaited: Value, kind: Await) -> R<(Value, Await)> {
        let (task, of_t) = match kind.kind {
            AwaitKind::ValueTask | AwaitKind::ValueTaskOfT => {
                let m = Self::method_of(rt, kind.ty, "AsTask", 0)?;
                (Self::call_method(rt, m, &[awaited])?, kind.kind.has_result())
            }
            AwaitKind::ConfiguredTask | AwaitKind::ConfiguredTaskOfT => {
                let Value::Ptr(p) = awaited else { return Err(rt.exc(RtExc::NullReference)) };
                // SAFETY: `p` points at a `ConfiguredTaskAwaitable`, whose first field is the task.
                (unsafe { crate::objects::load(p as *const u8, crate::types::Store::Ref) }, kind.kind.has_result())
            }
            AwaitKind::ConfiguredValueTask => {
                let ty = core_type(rt, "System.Threading.Tasks", "ValueTask")?;
                let m = Self::method_of(rt, ty, "AsTask", 0)?;
                (Self::call_method(rt, m, &[awaited])?, false)
            }
            AwaitKind::ConfiguredValueTaskOfT => {
                return Err(rt.exc(RtExc::InvalidProgram("awaiting a ConfiguredValueTaskAwaitable<T> is not supported".into())));
            }
            AwaitKind::Task | AwaitKind::TaskOfT | AwaitKind::Awaiter => return Ok((awaited, kind)),
        };
        let kind = Await::of(if of_t { AwaitKind::TaskOfT } else { AwaitKind::Task });
        Ok((task, kind))
    }

    fn is_completed(&self, rt: &mut Runtime, awaited: &Value, kind: Await) -> R<bool> {
        if kind.kind == AwaitKind::Awaiter {
            let m = Self::method_of(rt, kind.ty, "get_IsCompleted", 0)?;
            return Ok(Self::call_method(rt, m, std::slice::from_ref(awaited))?.as_i4().unwrap_or(0) != 0);
        }
        let t = Self::plain_task(rt, kind, awaited)?;
        Ok(field(rt, &t, "m_stateFlags")?.as_i4().unwrap_or(0) & TASK_COMPLETED_MASK != 0)
    }

    fn outcome(&self, rt: &mut Runtime, awaited: &Value, kind: Await) -> R<Value> {
        if kind.kind == AwaitKind::Awaiter {
            let m = Self::method_of(rt, kind.ty, "GetResult", 0)?;
            Self::call_method(rt, m, std::slice::from_ref(awaited))?;
            return Ok(Value::Null);
        }
        let t = Self::plain_task(rt, kind, awaited)?;
        if field(rt, &t, "m_stateFlags")?.as_i4().unwrap_or(0) & TASK_RAN_TO_COMPLETION == 0 {
            let aw = core_type(rt, "System.Runtime.CompilerServices", "TaskAwaiter")?;
            call_named(rt, aw, "ValidateEnd", 2, &[t.clone(), Value::i4(0)])?;
        }
        if kind.kind.has_result() {
            field(rt, &t, "m_result")
        } else {
            Ok(Value::Null)
        }
    }

    fn on_completed(&self, rt: &mut Runtime, awaited: &Value, kind: Await, k: Rc<dyn Fn(&mut Runtime)>) -> R<()> {
        if kind.kind == AwaitKind::Awaiter {
            let action = continuation_action(rt, k)?;
            let m = match rt.ts.method_named(kind.ty, "UnsafeOnCompleted", 1) {
                Some(m) => m,
                None => Self::method_of(rt, kind.ty, "OnCompleted", 1)?,
            };
            Self::call_method(rt, m, &[awaited.clone(), action])?;
            return Ok(());
        }
        let t = Self::plain_task(rt, kind, awaited)?;
        let action = continuation_action(rt, k)?;
        let tt = core_type(rt, "System.Threading.Tasks", "Task")?;
        call_named(rt, tt, "SetContinuationForAwait", 3, &[t, action, Value::bool(false), Value::bool(false)])?;
        Ok(())
    }

    fn completed(&self, rt: &mut Runtime, shape: &Shape, v: Value) -> R<Value> {
        let t = Self::new_task(rt, shape)?;
        self.set_result(rt, &t, shape, v)?;
        Ok(t)
    }

    fn faulted(&self, rt: &mut Runtime, shape: &Shape, e: Value) -> R<Value> {
        let t = Self::new_task(rt, shape)?;
        self.set_exception(rt, &t, shape, e)?;
        Ok(t)
    }

    fn pending(&self, rt: &mut Runtime, shape: &Shape) -> R<Value> {
        Self::new_task(rt, shape)
    }

    fn set_result(&self, rt: &mut Runtime, task: &Value, shape: &Shape, v: Value) -> R<()> {
        let ty = type_of(rt, task)?;
        if shape.has_result {
            call_named(rt, ty, "TrySetResult", 1, &[task.clone(), v])?;
        } else {
            call_named(rt, ty, "TrySetResult", 0, std::slice::from_ref(task))?;
        }
        Ok(())
    }

    fn set_exception(&self, rt: &mut Runtime, task: &Value, _shape: &Shape, e: Value) -> R<()> {
        let ty = type_of(rt, task)?;
        call_named(rt, ty, "TrySetException", 1, &[task.clone(), e])?;
        Ok(())
    }
}

/// An `Action` delegate that runs `k` when invoked.
pub fn continuation_action(rt: &mut Runtime, k: Rc<dyn Fn(&mut Runtime)>) -> R<Value> {
    let action = core_type(rt, "System", "Action")?;
    crate::delegates::op_delegate(
        rt,
        action,
        Rc::new(move |rt, _| {
            k(rt);
            Ok(Value::Null)
        }),
    )
}

#[cfg(test)]
mod tests;
