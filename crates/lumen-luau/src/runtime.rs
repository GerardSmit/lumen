//! The runtime state natives and the dispatch loop's slow paths run against: globals, the
//! per-type metatables, the call protocol for natives and the hook through which the loop runs
//! Luau closures. The runtime is also the dispatch loop's language (`impl Lang` in `lang`).

use crate::error::{ErrKind, LResult, LuauError};
use crate::obj::{new_table, table, table_mut, LuauHeap, Obj, ObjKind};
use crate::ops::{get_tm, type_name};
use crate::table::{Table, Tm};
use crate::value::Value;
use lumen_common::limits::{InterruptHandle, TickBudget};
use lumen_vm::heap::Gc;
use std::any::TypeId;
use std::collections::HashMap;

mod gc;

/// The dispatch loop's thread for Luau.
pub type VmThread = lumen_vm::bytecode::Thread<Runtime>;

/// Runs a Luau closure (installed by the dispatch loop): the callee, its arguments, and the
/// vector its results go to.
pub type CallHook = fn(&mut Runtime, &Value, &[Value], &mut Vec<Value>) -> LResult<()>;

/// `luaL_where(level)`: the `chunk:line: ` prefix for `error(msg, level)` (installed by the
/// dispatch loop; empty without one).
pub type WhereHook = fn(&Runtime, u32) -> String;

/// Nesting of native calls before "C stack overflow" (Luau's `LUAI_MAXCCALLS`).
pub const MAX_NATIVE_DEPTH: u32 = 200;

/// The most frames a thread holds: Luau's `LUAI_MAXCALLS` (20000) call infos, one of which is
/// the thread's base.
pub const MAX_CALLS: u32 = 19999;

/// The most slots a thread's stack holds: upstream's `MAX_STACK_SIZE` (1 GiB of values).
pub const MAX_STACK_SLOTS: usize = (1024 / 16) * 1024 * 1024;

/// What makes a call.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Within {
    /// The script, or an operator of it.
    Script,
    Native,
    /// A native that can go on after some of its calls.
    Steps,
    /// One of those calls ([`Runtime::step`]).
    Step,
}

/// The metatable of the instances of a `#[class]` type.
pub(crate) struct ClassMeta {
    /// The type in Rust.
    pub path: &'static str,
    pub meta: Gc<Obj>,
}

/// The runtime state (`lua_State` plus its global state). Natives take it as `&mut LuauCtx`.
pub struct Runtime {
    /// What scripts may reach outside the language. A new runtime allows nothing.
    pub access: lumen_os::access::Access,
    /// The global table of the running thread (`getfenv(0)`), and of chunks loaded from now on.
    pub globals: Gc<Obj>,
    /// The environment of a function may have changed since its imports were resolved.
    pub(crate) envs_moved: bool,
    /// The strings that name things in chunks and in what the host gave them.
    pub(crate) names: std::cell::RefCell<lumen_vm::table::Names<lumen_vm::string::ByteStr>>,
    pub(crate) texts: Box<crate::texts::Texts>,
    pub registry: Gc<Obj>,
    /// Metatables of the types without their own (`string` has one), by `Value` tag.
    pub type_meta: [Option<Gc<Obj>>; 13],
    pub call_hook: Option<CallHook>,
    pub where_hook: Option<WhereHook>,
    /// Where `print` writes.
    pub output: Box<dyn FnMut(&[u8])>,
    /// The native function being called (its upvalues hold per-closure state).
    pub callee: Option<Gc<Obj>>,
    /// Multiple results of bound natives in flight (see `bind`).
    pub(crate) tuples: Vec<Value>,
    /// Metatables of `#[class]` types exposed to Luau.
    pub(crate) class_meta: HashMap<TypeId, ClassMeta>,
    /// What saved states refer to by name ([`Runtime::set_permanent`]).
    pub(crate) permanent: lumen_vm::saved::Permanent<Value>,
    pub(crate) natives: crate::saved::natives::Known,
    /// The metatables that a state had for host classes which nothing used here yet, by [`ClassMeta::path`].
    pub(crate) loaded_meta: Vec<(String, Gc<Obj>)>,
    /// Typed host state for `&State<T>` parameters ([`Runtime::put_state`]).
    pub(crate) state: HashMap<TypeId, Box<dyn std::any::Any>>,
    /// [`Runtime::set_interrupt`]: polled at loop safepoints; `None` costs nothing.
    pub(crate) interrupt: Option<InterruptHandle>,
    /// `math.random`'s PCG32 state and stream.
    pub rng: (u64, u64),
    depth: u32,
    /// The thread the loop runs on now (the main thread or a resumed coroutine's).
    pub(crate) th: *mut VmThread,
    pub(crate) main_th: *mut VmThread,
    /// How the error being raised came about (see `lang::raise`).
    pub(crate) err_kind: ErrKind,
    /// The frames the last error passed, innermost first (`script:line function name`).
    pub trace: Vec<String>,
    /// The coroutines being resumed, innermost last.
    pub(crate) co_stack: Vec<Gc<Obj>>,
    /// The threads that resumed them.
    pub(crate) resumers: Vec<*mut VmThread>,
    /// The coroutine `run_main` runs the script on (`coroutine.running()` is nil there, as on
    /// upstream's main thread).
    pub(crate) main_co: Option<Gc<Obj>>,
    /// A native asked to yield its results (`coroutine.yield`).
    pub(crate) yield_req: bool,
    /// Threads of coroutines that ended, for new ones.
    pub(crate) spare: Vec<Box<VmThread>>,
    /// The values of the yield in progress.
    pub(crate) yielded: Vec<Value>,
    /// An error the next resume raises at the suspension point (`lua_resumeerror`).
    pub(crate) pending_resume_error: Option<Value>,
    /// The `xpcall` frames (by base slot) whose handler is running.
    pub(crate) xp_active: Vec<usize>,
    /// `trace` starts with the native that raised the error being thrown.
    pub(crate) trace_native: bool,
    /// A native runs that was called without what an ordinary call sets up ([`crate::obj::NativeLeaf`]).
    pub(crate) in_leaf: bool,
    /// It has to be called in the ordinary way, as it needs room that only a collection can make.
    pub(crate) postponed: bool,
    gc: gc::Schedule,
    /// `collectgarbage("stop")`.
    pub(crate) gc_stopped: bool,
    /// What goes on for the native that yields.
    pub(crate) yield_cont: Option<Continuation>,
    /// What a wrapped native asked to do after it returns ([`crate::yieldable`]).
    pub(crate) pending_next: Option<crate::yieldable::Next>,
    /// How many times each coverage instruction ran, by prototype address and pc.
    pub coverage: std::collections::HashMap<(usize, u32), u32>,
    /// [`Runtime::namecall_atom`].
    pub(crate) namecall: Option<lumen_vm::string::ByteStr>,
    /// The frames of the coroutine an uncaught error is leaving (`obj::Thread::dead_frames`).
    pub(crate) dead_frames: Vec<(Value, u32)>,
    /// `next` and the `ipairs` step, for the generic `for` fast path.
    pub(crate) next_fn: Option<Gc<Obj>>,
    pub(crate) inext_fn: Option<Gc<Obj>>,
    /// What runs: a native that another native calls has no Luau caller to blame.
    pub(crate) within: Within,
    /// What the native that is given up goes on with ([`crate::steps`]).
    pub(crate) unfinished: Option<Box<dyn crate::steps::AnySteps>>,
    /// Nested calls from Rust (natives and metamethods calling functions, coroutine resumes):
    /// upstream's `nCcalls`, counted against [`MAX_NATIVE_DEPTH`].
    pub(crate) cnest: u32,
    /// The error being raised is a "C stack overflow" (see [`Runtime::enter_ccall`]).
    pub(crate) cstack_overflow: bool,
    /// The functions made last that making them again gives, by turns, and which of them is the next to go
    /// ([`Runtime::stay`]).
    pub(crate) staying: (Vec<Value>, usize),
    /// Where text and numbers are joined.
    pub(crate) joined: (Vec<u8>, String),
    /// Argument / result vectors for native calls, reused.
    pub(crate) bufs: Vec<Vec<Value>>,
    /// Built-in functions written in bytecode (`pcall`, `xpcall`, the native trampoline).
    pub(crate) lib: Option<crate::lang::LibProtos>,
    /// Scripts read the locals of running functions, so those are kept up to date.
    pub(crate) reads_locals: bool,
    /// How `loadstring` and `require` compile.
    pub compile_opts: crate::compile::Options,
    /// The language follows Lua 5.2 where Luau's rules differ ([`Runtime::open_lua`]).
    pub(crate) lua: bool,
    /// `require` resolves relative to this directory.
    pub script_dir: Option<std::path::PathBuf>,
    /// Field reads of parameters typed as host userdata in native code
    /// ([`crate::extops::GET_UDATA_FIELD`]): `(type name, object, key)` to the value, or `None`
    /// for an ordinary read (upstream's codegen `userdataAccess` hook).
    #[cfg(feature = "jit")]
    pub userdata_access: Option<UserdataAccess>,
    /// Ask for native code of every function of the chunks loaded from now on, as upstream's
    /// `CodeGen::compile` of a whole module does.
    #[cfg(feature = "jit")]
    pub native_all: bool,
    /// The shared loop's debugger slot (breakpoints, stepping, `lua_break`).
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    /// `debuginterrupt`: a coroutine this thread resumed stopped at a breakpoint.
    pub debug_interrupt: Option<crate::debugger::InterruptHook>,
    /// `lua_break` was called from a debugger callback.
    pub(crate) break_req: bool,
    /// The yield in progress is a break (a resumed coroutine broke).
    pub(crate) break_yield: bool,
    /// The hook of an instruction runs, and may call the function of the operator last.
    pub(crate) operator: bool,
    /// That break is a pause, as the budget is spent.
    pub(crate) paused: bool,
    /// [`Runtime::set_tick_budget`].
    pub(crate) ticks: Option<TickBudget>,
    /// The runtime's objects. The last field, as what the others hold goes back to it.
    pub(crate) heap: std::sync::Arc<crate::obj::HeapState>,
}

/// [`Runtime::userdata_access`].
#[cfg(feature = "jit")]
pub type UserdataAccess = fn(&mut Runtime, &str, &Value, &[u8]) -> Option<LResult<Value>>;

/// The name natives use for the runtime (`lumen_bind` recognizes `&mut ...Ctx` parameters).
pub type LuauCtx = Runtime;

fn empty_table() -> Gc<Obj> {
    match new_table(Table::new()) {
        Value::Table(g) => g,
        _ => unreachable!(),
    }
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime::bare()
    }
}

/// Charge a script that is in a native `ticks`, and hold it to its limits.
pub(crate) fn hold(budget: Option<&TickBudget>, interrupt: Option<&InterruptHandle>, ticks: u64) -> LResult<()> {
    let stop = || interrupt.is_some_and(InterruptHandle::is_interrupted);
    let charged = budget.map_or(Ok(()), |budget| budget.charge_native(ticks, stop));
    if stop() {
        return Err(LuauError::thrown(Value::str(INTERRUPTED)));
    }
    charged.map_err(|message| LuauError::rt(message.to_string()))
}

impl Runtime {
    /// A runtime with empty globals and no libraries.
    pub fn bare() -> Runtime {
        let entered = crate::memory::Entered::fresh();
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_CALLS);
        let main = Box::into_raw(main);
        let mut names = Default::default();
        let texts = Box::new(crate::texts::Texts::new(&mut names));
        let mut rt = Runtime {
            access: Default::default(),
            globals: empty_table(),
            envs_moved: false,
            names: names.into(),
            texts,
            registry: empty_table(),
            type_meta: Default::default(),
            call_hook: Some(crate::lang::call_hook),
            where_hook: Some(crate::lang::where_hook),
            output: Box::new(|b| {
                use std::io::Write;
                let _ = std::io::stdout().write_all(b);
            }),
            callee: None,
            tuples: Vec::new(),
            class_meta: HashMap::new(),
            permanent: Default::default(),
            natives: Default::default(),
            loaded_meta: Vec::new(),
            state: HashMap::new(),
            interrupt: None,
            rng: (0, 0),
            depth: 0,
            th: main,
            main_th: main,
            err_kind: ErrKind::Runtime,
            trace: Vec::new(),
            co_stack: Vec::new(),
            resumers: Vec::new(),
            main_co: None,
            yield_req: false,
            spare: Vec::new(),
            yielded: Vec::new(),
            pending_resume_error: None,
            xp_active: Vec::new(),
            trace_native: false,
            in_leaf: false,
            postponed: false,
            gc: gc::Schedule::default(),
            gc_stopped: false,
            yield_cont: None,
            pending_next: None,
            coverage: std::collections::HashMap::new(),
            namecall: None,
            dead_frames: Vec::new(),
            next_fn: None,
            inext_fn: None,
            within: Within::Script,
            unfinished: None,
            cnest: 0,
            cstack_overflow: false,
            staying: Default::default(),
            joined: Default::default(),
            bufs: Vec::new(),
            lib: None,
            compile_opts: crate::compile::Options::default(),
            lua: false,
            #[cfg(feature = "jit")]
            userdata_access: None,
            #[cfg(feature = "jit")]
            native_all: false,
            script_dir: None,
            debug: Default::default(),
            debug_interrupt: None,
            break_req: false,
            break_yield: false,
            operator: false,
            reads_locals: false,
            paused: false,
            ticks: None,
            heap: entered.heap(),
        };
        crate::stdlib::math::seed(&mut rt, 0);
        rt.lib = Some(crate::lang::LibProtos::new());
        rt
    }

    /// A runtime with the standard library opened.
    pub fn new() -> Runtime {
        let mut rt = Runtime::bare();
        let _in = rt.enter();
        crate::stdlib::open_all(&mut rt);
        rt.share_names(&rt.globals);
        let libraries = table(&rt.globals).entries();
        for library in libraries.iter().filter_map(|(_, v)| v.as_table()) {
            rt.share_names(library);
        }
        for meta in rt.type_meta.iter().flatten() {
            rt.share_names(meta);
        }
        rt
    }

    /// Install the host state `&State<T>` / `&mut State<T>` parameters receive.
    pub fn put_state<T: 'static>(&mut self, value: T) {
        self.state.insert(TypeId::of::<T>(), Box::new(value));
    }

    /// The global a script sees under `name`, also after [`Runtime::sandbox`].
    pub fn get_global(&self, name: &str) -> Value {
        let globals = table(&self.globals);
        let shared = || match globals.meta.as_ref().map(|mt| table(mt).get_str(b"__index")) {
            Some(Value::Table(shared)) => table(&shared).get_str(name.as_bytes()),
            _ => Value::Nil,
        };
        match globals.get_str(name.as_bytes()) {
            Value::Nil => shared(),
            own => own,
        }
    }

    pub fn set_global(&mut self, name: &str, v: Value) {
        let name = self.names.get_mut().get(name.as_bytes());
        let _ = table_mut(&self.globals).set(Value::Str(name), v);
    }

    /// Give the string keys of `t`, a table that the host made, the objects that chunks use for the
    /// same names: scripts then read its fields as fast as those of their own tables. Bound modules
    /// and classes have them.
    pub fn share_names(&self, t: &Gc<Obj>) {
        table_mut(t).share_names(&mut self.names.borrow_mut());
    }

    /// `f(args...)`, results in `out` (cleared first): natives directly, Luau closures through
    /// the call hook, other values through `__call`.
    pub fn call_into(&mut self, f: &Value, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
        self.runs_script()?;
        let _in = self.enter();
        out.clear();
        if let Value::Function(g) = f {
            let native = match &g.borrow().kind {
                ObjKind::Native(n) => Some(n.f),
                _ => None,
            };
            return match native {
                Some(nf) => {
                    self.enter_ccall()?;
                    self.depth += 1;
                    let prev = self.callee.replace(g.clone());
                    let within = std::mem::replace(&mut self.within, Within::Native);
                    let r = nf(self, args, out);
                    self.within = within;
                    self.callee = prev;
                    self.depth -= 1;
                    self.cnest -= 1;
                    if std::mem::take(&mut self.yield_req) {
                        return Err(LuauError::core("attempt to yield across metamethod/C-call boundary"));
                    }
                    match r {
                        // A native called by a native: `luaL_where(1)` names no Luau line.
                        Err(e) if within != Within::Script && e.kind == ErrKind::Runtime => Err(LuauError::thrown(e.value)),
                        r => r,
                    }
                }
                None => match self.call_hook {
                    Some(h) => h(self, f, args, out),
                    None => Err(LuauError::rt(
                        "attempt to call a Luau function with no interpreter installed",
                    )),
                },
            };
        }
        let tm = get_tm(self, f, Tm::Call);
        if !matches!(tm, Value::Function(_)) {
            let e = LuauError::rt(format!("attempt to call a {} value", type_name(self, f)));
            return Err(if self.within == Within::Script { e } else { e.unpositioned() });
        }
        let mut a = Vec::with_capacity(args.len() + 1);
        a.push(f.clone());
        a.extend_from_slice(args);
        self.call_into(&tm, &a, out)
    }

    /// `f(args...)` with its results.
    pub fn call(&mut self, f: &Value, args: &[Value]) -> LResult<Vec<Value>> {
        let mut out = Vec::new();
        self.call_into(f, args, &mut out)?;
        Ok(out)
    }

    /// The first result of `f(args...)`, `nil` where there is none.
    pub fn call_first(&mut self, f: &Value, args: &[Value]) -> LResult<Value> {
        if self.call_hook.is_some() && matches!(f, Value::Function(g) if !matches!(g.borrow().kind, ObjKind::Native(_))) {
            let _in = self.enter();
            return crate::lang::call_first(self, f, args);
        }
        Ok(self.call(f, args)?.into_iter().next().unwrap_or(Value::Nil))
    }

    /// The upvalues of the native being called.
    pub fn callee_upvals(&self) -> Vec<Value> {
        match self.callee.as_ref().map(|g| g.borrow()) {
            Some(o) => match &o.kind {
                ObjKind::Native(n) => n.upvals.clone(),
                _ => Vec::new(),
            },
            None => Vec::new(),
        }
    }

    /// Upvalue `i` of the native being called.
    pub(crate) fn callee_upval(&self, i: usize) -> Option<Value> {
        match &self.callee.as_ref()?.borrow().kind {
            ObjKind::Native(n) => n.upvals.get(i).cloned(),
            _ => None,
        }
    }

    /// Replace upvalue `i` of the native being called.
    pub fn set_callee_upval(&self, i: usize, v: Value) {
        if let Some(g) = &self.callee {
            if let ObjKind::Native(n) = &mut g.borrow_mut().kind {
                if let Some(slot) = n.upvals.get_mut(i) {
                    *slot = v;
                }
            }
        }
    }

    /// `luaL_where(level)`.
    pub fn where_(&self, level: u32) -> String {
        self.where_hook.map_or(String::new(), |h| h(self, level))
    }

    /// Fail in a native that runs as a leaf: the running one may call script code from here on. It is
    /// called again as an ordinary native, so it must not have changed anything yet.
    #[inline]
    pub(crate) fn runs_script(&mut self) -> LResult<()> {
        if !self.in_leaf {
            return Ok(());
        }
        self.postponed = true;
        Err(LuauError::thrown(Value::Nil))
    }

    /// Count a call from Rust (`luaD_call`'s `++nCcalls` and `luaD_checkCstack`): reaching
    /// [`MAX_NATIVE_DEPTH`] is a "C stack overflow"; an error handler may go past it, up to
    /// upstream's hard limit of an eighth more, then it fails with "error in error handling".
    /// So is reaching the end of the stack of the host's thread, which can be a small one.
    /// The caller decrements `cnest` when the call returns.
    pub(crate) fn enter_ccall(&mut self) -> LResult<()> {
        self.runs_script()?;
        let n = self.cnest + 1;
        if n == MAX_NATIVE_DEPTH {
            self.cstack_overflow = true;
            return Err(LuauError::rt("C stack overflow"));
        }
        if lumen_common::stack::exhausted() {
            return Err(LuauError::rt("C stack overflow"));
        }
        if n >= MAX_NATIVE_DEPTH + (MAX_NATIVE_DEPTH >> 3) {
            return Err(LuauError::thrown(Value::str("error in error handling")));
        }
        self.cnest = n;
        Ok(())
    }

    /// Whether the running native was called by another native.
    pub(crate) fn in_nested_native(&self) -> bool {
        self.depth > 0
    }

    /// Ask the dispatch loop to suspend the running coroutine when the current native returns,
    /// yielding its results (`coroutine.yield`).
    pub fn request_yield(&mut self) {
        self.yield_req = true;
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        #[cfg(feature = "jit")]
        lumen_vm::bytecode::jit::forget_waiting();
        // Without a heap the thread is ending, and nothing may be collected any more.
        let ending = !LuauHeap::alive();
        #[cfg(not(target_arch = "wasm32"))]
        let ending = ending || lumen_common::fastalloc::is_ending();
        let _in = if ending { None } else { self.enter() };
        // Break the usual cycles (`_G._G`, library tables reachable from metatables) so the
        // runtime's objects die by refcount; anything else waits for a collection.
        self.type_meta = Default::default();
        self.class_meta.clear();
        self.loaded_meta.clear();
        self.permanent = Default::default();
        self.staying.0.clear();
        self.co_stack.clear();
        self.main_co = None;
        // SAFETY: the main thread was boxed by `bare` and nothing runs on it any more.
        drop(unsafe { Box::from_raw(self.main_th) });
        self.th = std::ptr::null_mut();
        table_mut(&self.registry).clear();
        let g = table(&self.globals).entries();
        table_mut(&self.globals).clear();
        for (_, v) in g {
            if let Value::Table(t) = v {
                if let Ok(mut tb) = t.try_borrow_mut() {
                    if let ObjKind::Table(tb) = &mut tb.kind {
                        tb.meta = None;
                    }
                }
            }
        }
        self.yielded.clear();
        self.tuples.clear();
        self.bufs.clear();
        (self.callee, self.next_fn, self.inext_fn, self.lib) = Default::default();
        self.state.clear();
        // Nothing else can collect what is left when the runtime is gone.
        if !ending {
            let _ = self.collect_gc();
            self.release_gc_memory();
            crate::memory::collect_kept();
        }
    }
}

/// A native's continuation after it yields (`lua_yield` from a `lua_pushcclosurek` function):
/// given the resume values, it returns the native call's results.
pub type Cont = Box<dyn FnOnce(&mut Runtime, &[Value]) -> LResult<Vec<Value>>>;

impl Runtime {
    /// From a native: yield its results, and when resumed return what `cont` makes of the
    /// resume values (instead of the resume values themselves).
    pub fn yield_with(&mut self, cont: Cont) {
        self.request_yield();
        self.yield_cont = Some(Continuation::Run(cont));
    }

    /// As [`Runtime::yield_with`], with a function that is given the resume values. Unlike a closure of Rust it is
    /// saved with [`Runtime::save_state`].
    pub fn yield_to(&mut self, function: Value) {
        self.request_yield();
        self.yield_cont = Some(Continuation::Call(function));
    }
}

/// What goes on where a native suspended its coroutine.
pub enum Continuation {
    Run(Cont),
    /// This function.
    Call(Value),
    /// The native that resumed this coroutine, which paused or stopped at a breakpoint.
    Resumed(Gc<Obj>, Resumer),
}

/// A native that resumes a coroutine.
#[derive(Clone, Copy, PartialEq)]
pub enum Resumer {
    Resume,
    Wrap,
}

impl Continuation {
    pub(crate) fn go_on(self, rt: &mut Runtime, args: &[Value]) -> LResult<Vec<Value>> {
        match self {
            Continuation::Run(cont) => cont(rt, args),
            Continuation::Call(function) => rt.call(&function, args),
            Continuation::Resumed(co, by) => crate::debugger::go_on(rt, &co, by),
        }
    }
}

/// The error a script stopped by [`Runtime::set_interrupt`] fails with.
pub const INTERRUPTED: &str = "interrupted";

impl Runtime {
    /// Stop the running script when `handle` is interrupted (from any thread): it fails with
    /// [`INTERRUPTED`] (a `pcall` catches it, but the next safepoint raises it again while the
    /// flag stays set). The flag is polled at loop backedges and bound native calls.
    pub fn set_interrupt(&mut self, handle: InterruptHandle) {
        self.interrupt = Some(handle);
    }

    pub fn interrupt_handle(&self) -> Option<InterruptHandle> {
        self.interrupt.clone()
    }

    /// Count the loop turns and calls that scripts run, and hold them to `budget`. Set it before the
    /// first script runs: what was compiled to native code before counts only some of them.
    ///
    /// Out of ticks, a [`Script`](crate::Script) pauses if the budget says so
    /// ([`WhenSpent::Pause`](lumen_common::limits::WhenSpent::Pause)).
    pub fn set_tick_budget(&mut self, budget: Option<TickBudget>) {
        self.ticks = budget;
    }

    pub fn tick_budget(&self) -> Option<TickBudget> {
        self.ticks.clone()
    }

    /// For a native whose work is up to the script: charge `ticks` for the part it does next, and see whether it
    /// may go on.
    pub fn work(&mut self, ticks: u64) -> LResult<()> {
        self.spend_ticks(ticks);
        self.poll_limits()?;
        hold(self.ticks.as_ref(), self.interrupt.as_ref(), 0)
    }

    /// Charge the script `ticks` for the work of a native.
    pub fn spend_ticks(&self, ticks: u64) {
        lumen_vm::bytecode::spend_ticks(self, ticks);
    }

    /// [`Runtime::load`] for a script, which is charged for it.
    pub(crate) fn load_for_script(&mut self, src: &[u8], chunk: &str) -> LResult<Value> {
        lumen_vm::bytecode::spend_compile(self, src.len());
        self.load(src, chunk)
    }

    /// The result `r` of something that called the function of an operator, of which `left` is still to do
    /// when that function returns ([`Lang::finish_operator`](lumen_vm::bytecode::Lang::finish_operator)).
    pub(crate) fn operator_left<T>(&mut self, left: usize, r: LResult<T>) -> LResult<T> {
        if r.is_err() {
            self.thread_mut().operator_left(left as u32);
        }
        r
    }

    /// Whether what `th` runs may suspend it: Luau does not let a metamethod yield, except that its thread
    /// stops for a break or a pause.
    pub(crate) fn may_yield(&self, th: &lumen_vm::bytecode::Thread<Self>) -> bool {
        self.lua || self.break_yield || !th.in_operator()
    }

    /// Whether the coroutine that calls the running native may pause there.
    pub(crate) fn can_pause(&mut self) -> bool {
        !self.in_nested_native() && self.thread().can_pause()
    }

    /// Whether an interrupt handle or a heap limit is set.
    #[inline]
    pub fn has_limits(&self) -> bool {
        self.interrupt.is_some() || self.heap.is_limited() || self.gc.failed
    }

    /// The safepoint poll: the interrupt, then the heap limit.
    #[inline]
    pub fn poll_limits(&mut self) -> LResult<()> {
        if let Some(h) = &self.interrupt {
            if h.is_interrupted() {
                return Err(LuauError::thrown(Value::str(INTERRUPTED)));
            }
        }
        if std::mem::take(&mut self.gc.failed) {
            return Err(crate::table::KeyError::Memory.error());
        }
        if self.heap.left() == 0 {
            return self.make_room(0);
        }
        Ok(())
    }

    /// Whether [`poll_limits`](Runtime::poll_limits) has something to do.
    #[inline]
    pub(crate) fn limits_due(&self) -> bool {
        self.interrupt.as_ref().is_some_and(|h| h.is_interrupted())
            || self.gc.failed
            || self.heap.left() == 0
    }
}
