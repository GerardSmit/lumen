//! The runtime state natives and the dispatch loop's slow paths run against: globals, the
//! per-type metatables, the call protocol for natives and the hook through which the loop runs
//! Luau closures. The runtime is also the dispatch loop's language (`impl Lang` in `lang`).

use crate::error::{ErrKind, LResult, LuauError};
use crate::obj::{new_table, table, table_mut, Obj, ObjKind};
use crate::ops::{get_tm, type_name};
use crate::table::{Table, Tm};
use crate::value::Value;
use lumen_vm::heap::Gc;
use std::any::TypeId;
use std::collections::HashMap;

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

/// The runtime state (`lua_State` plus its global state). Natives take it as `&mut LuauCtx`.
pub struct Runtime {
    /// The global table of the running thread (`getfenv(0)`), and of chunks loaded from now on.
    pub globals: Gc<Obj>,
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
    pub(crate) tuples: Vec<Vec<Value>>,
    /// Metatables of `#[class]` types exposed to Luau.
    pub(crate) class_meta: HashMap<TypeId, Gc<Obj>>,
    /// Typed host state for `&State<T>` parameters ([`Runtime::put_state`]).
    pub(crate) state: HashMap<TypeId, Box<dyn std::any::Any>>,
    /// [`Runtime::set_interrupt`]: polled at loop safepoints; `None` costs nothing.
    pub(crate) interrupt: Option<lumen_common::limits::InterruptHandle>,
    /// [`Runtime::set_heap_limit`], and the slab bytes mapped when it was set.
    pub(crate) heap: lumen_common::limits::HeapBudget,
    pub(crate) slab_base: usize,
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
    /// The coroutine `run_main` runs the script on (`coroutine.running()` is nil there, as on
    /// upstream's main thread).
    pub(crate) main_co: Option<Gc<Obj>>,
    /// A native asked to yield its results (`coroutine.yield`).
    pub(crate) yield_req: bool,
    /// The values of the yield in progress.
    pub(crate) yielded: Vec<Value>,
    /// An error the next resume raises at the suspension point (`lua_resumeerror`).
    pub(crate) pending_resume_error: Option<Value>,
    /// The `xpcall` frames (by base slot) whose handler is running.
    pub(crate) xp_active: Vec<usize>,
    /// `trace` starts with the native that raised the error being thrown.
    pub(crate) trace_native: bool,
    /// The largest single allocation `table.create` may make, in bytes (0: no limit). Upstream's
    /// conformance runner fails large reallocations to test out-of-memory errors.
    pub(crate) alloc_limit: usize,
    /// Allocation (in bytes, roughly) since the last automatic collection; the loop's hooks
    /// collect once it passes `gc_threshold` ([`Runtime::gc_debt`]).
    pub(crate) gc_debt: usize,
    pub(crate) gc_threshold: usize,
    /// `collectgarbage("stop")`.
    pub(crate) gc_stopped: bool,
    /// `collectgarbage("step")` work since the last collection, in bytes.
    pub(crate) gc_work: usize,
    /// The continuation of a native yielding through [`Runtime::yield_with`].
    pub(crate) yield_cont: Option<Cont>,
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
    /// Whether the code running is a native (a native it calls has no Luau caller to blame).
    pub(crate) in_native: bool,
    /// Nested calls from Rust (natives and metamethods calling functions, coroutine resumes):
    /// upstream's `nCcalls`, counted against [`MAX_NATIVE_DEPTH`].
    pub(crate) cnest: u32,
    /// The error being raised is a "C stack overflow" (see [`Runtime::enter_ccall`]).
    pub(crate) cstack_overflow: bool,
    /// Argument / result vectors for native calls, reused.
    pub(crate) bufs: Vec<Vec<Value>>,
    /// Built-in functions written in bytecode (`pcall`, `xpcall`, the native trampoline).
    pub(crate) lib: Option<crate::lang::LibProtos>,
    /// How `loadstring` and `require` compile.
    pub compile_opts: crate::compile::Options,
    /// `require` resolves relative to this directory.
    pub script_dir: Option<std::path::PathBuf>,
    /// Field reads of parameters typed as host userdata in native code
    /// ([`crate::extops::GET_UDATA_FIELD`]): `(type name, object, key)` to the value, or `None`
    /// for an ordinary read (upstream's codegen `userdataAccess` hook).
    pub userdata_access: Option<UserdataAccess>,
    /// Ask for native code of every function of the chunks loaded from now on, as upstream's
    /// `CodeGen::compile` of a whole module does.
    pub native_all: bool,
    /// The shared loop's debugger slot (breakpoints, stepping, `lua_break`).
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Runtime>,
    /// `debuginterrupt`: a coroutine this thread resumed stopped at a breakpoint.
    pub debug_interrupt: Option<crate::debugger::InterruptHook>,
    /// `lua_break` was called from a debugger callback.
    pub(crate) break_req: bool,
    /// The yield in progress is a break (a resumed coroutine broke).
    pub(crate) break_yield: bool,
}

/// [`Runtime::userdata_access`].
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

impl Runtime {
    /// A runtime with empty globals and no libraries.
    pub fn bare() -> Runtime {
        let mut main = Box::new(VmThread::new());
        main.set_max_depth(MAX_CALLS);
        let main = Box::into_raw(main);
        let mut rt = Runtime {
            globals: empty_table(),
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
            state: HashMap::new(),
            interrupt: None,
            heap: lumen_common::limits::HeapBudget::NONE,
            slab_base: 0,
            rng: (0, 0),
            depth: 0,
            th: main,
            main_th: main,
            err_kind: ErrKind::Runtime,
            trace: Vec::new(),
            co_stack: Vec::new(),
            main_co: None,
            yield_req: false,
            yielded: Vec::new(),
            pending_resume_error: None,
            xp_active: Vec::new(),
            trace_native: false,
            alloc_limit: 0,
            gc_debt: 0,
            gc_threshold: GC_MIN_THRESHOLD,
            gc_stopped: false,
            gc_work: 0,
            yield_cont: None,
            pending_next: None,
            coverage: std::collections::HashMap::new(),
            namecall: None,
            dead_frames: Vec::new(),
            next_fn: None,
            inext_fn: None,
            in_native: false,
            cnest: 0,
            cstack_overflow: false,
            bufs: Vec::new(),
            lib: None,
            compile_opts: crate::compile::Options::default(),
            userdata_access: None,
            native_all: false,
            script_dir: None,
            debug: Default::default(),
            debug_interrupt: None,
            break_req: false,
            break_yield: false,
        };
        crate::stdlib::math::seed(&mut rt, 0);
        rt.lib = Some(crate::lang::LibProtos::new());
        rt
    }

    /// A runtime with the standard library opened.
    pub fn new() -> Runtime {
        let mut rt = Runtime::bare();
        crate::stdlib::open_all(&mut rt);
        rt
    }

    /// Install the host state `&State<T>` / `&mut State<T>` parameters receive.
    pub fn put_state<T: 'static>(&mut self, value: T) {
        self.state.insert(TypeId::of::<T>(), Box::new(value));
    }

    pub fn get_global(&self, name: &str) -> Value {
        table(&self.globals).get_str(name.as_bytes())
    }

    pub fn set_global(&mut self, name: &str, v: Value) {
        table_mut(&self.globals).set_str(name, v);
    }

    /// `f(args...)`, results in `out` (cleared first): natives directly, Luau closures through
    /// the call hook, other values through `__call`.
    pub fn call_into(&mut self, f: &Value, args: &[Value], out: &mut Vec<Value>) -> LResult<()> {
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
                    let from_native = std::mem::replace(&mut self.in_native, true);
                    let r = nf(self, args, out);
                    self.in_native = from_native;
                    self.callee = prev;
                    self.depth -= 1;
                    self.cnest -= 1;
                    if std::mem::take(&mut self.yield_req) {
                        return Err(LuauError::rt("attempt to yield across metamethod/C-call boundary"));
                    }
                    match r {
                        // A native called by a native: `luaL_where(1)` names no Luau line.
                        Err(e) if from_native && e.kind == ErrKind::Runtime => Err(LuauError::thrown(e.value)),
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
        if tm.is_nil() {
            return Err(LuauError::rt(format!(
                "attempt to call a {} value",
                type_name(self, f)
            )));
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

    /// Count a call from Rust (`luaD_call`'s `++nCcalls` and `luaD_checkCstack`): reaching
    /// [`MAX_NATIVE_DEPTH`] is a "C stack overflow"; an error handler may go past it, up to
    /// upstream's hard limit of an eighth more, then it fails with "error in error handling".
    /// The caller decrements `cnest` when the call returns.
    pub(crate) fn enter_ccall(&mut self) -> LResult<()> {
        let n = self.cnest + 1;
        if n == MAX_NATIVE_DEPTH {
            self.cstack_overflow = true;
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
        // Break the usual cycles (`_G._G`, library tables reachable from metatables) so the
        // runtime's objects die by refcount; anything else waits for a collection.
        self.type_meta = Default::default();
        self.class_meta.clear();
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
    }
}

impl Runtime {
    /// The largest single allocation that succeeds (0: unlimited), as a host's limited allocator.
    pub fn set_alloc_limit(&mut self, bytes: usize) {
        self.alloc_limit = bytes;
        crate::table::set_alloc_limit(bytes);
    }

    /// Fail with upstream's out-of-memory error when `bytes` exceeds [`Runtime::alloc_limit`].
    pub fn check_alloc(&self, bytes: usize) -> LResult<()> {
        if self.alloc_limit != 0 && bytes > self.alloc_limit {
            return Err(LuauError::thrown(Value::str("not enough memory")));
        }
        Ok(())
    }
}

/// The least allocation between two automatic collections.
const GC_MIN_THRESHOLD: usize = 4 << 20;

impl Runtime {
    /// Count `bytes` of allocation toward the next automatic collection.
    #[inline]
    pub(crate) fn gc_debt(&mut self, bytes: usize) {
        self.gc_debt += bytes;
    }

    /// Past the threshold, run the cycle collector (so weak tables clear without an explicit
    /// `collectgarbage`). Called only at the loop's collection points, where no object is
    /// borrowed.
    #[inline]
    pub(crate) fn gc_check(&mut self) {
        if self.gc_debt > self.gc_threshold && !self.gc_stopped {
            self.gc_full();
        }
    }

    /// The heap size `collectgarbage("count")` reports: the live objects (estimated at 64 bytes
    /// each) plus what was allocated since the last collection, so it grows and drops as a
    /// tracing collector's heap does even though most objects are freed as soon as unreferenced.
    pub fn heap_bytes(&self) -> usize {
        crate::obj::live_objects().max(0) as usize * 64 + self.gc_debt
    }

    /// A full collection, then the next threshold (twice the live heap, as upstream's default
    /// goal of 200%).
    pub(crate) fn gc_full(&mut self) {
        crate::obj::collect_garbage();
        self.gc_debt = 0;
        self.gc_work = 0;
        let live = crate::obj::live_objects().max(0) as usize * 64;
        self.gc_threshold = (2 * live).max(GC_MIN_THRESHOLD);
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
        self.yield_cont = Some(cont);
    }
}

/// The error a script stopped by [`Runtime::set_interrupt`] fails with.
pub const INTERRUPTED: &str = "interrupted";

impl Runtime {
    /// Stop the running script when `handle` is interrupted (from any thread): it fails with
    /// [`INTERRUPTED`] (a `pcall` catches it, but the next safepoint raises it again while the
    /// flag stays set). The flag is polled at loop backedges and bound native calls.
    pub fn set_interrupt(&mut self, handle: lumen_common::limits::InterruptHandle) {
        self.interrupt = Some(handle);
    }

    pub fn interrupt_handle(&self) -> Option<lumen_common::limits::InterruptHandle> {
        self.interrupt.clone()
    }

    /// Cap the bytes the script may hold, measured from now (0 removes the cap): the shared
    /// heap's slab chunks plus, when `ClassAlloc` is the global allocator, every allocation
    /// this thread makes. Crossing it collects, then fails with "not enough memory".
    pub fn set_heap_limit(&mut self, bytes: usize) {
        self.heap = lumen_common::limits::HeapBudget::thread(bytes);
        self.slab_base = crate::obj::slab_bytes();
    }

    /// Bytes counted against the heap limit: the larger of the object slabs mapped since the
    /// limit was set (every GC object lives in them; exact without any allocator support) and
    /// what this thread allocated through `ClassAlloc` when that is the global allocator (which
    /// also sees string and table payloads, and may or may not see the slabs, by platform).
    pub fn heap_used(&self) -> usize {
        let slab = crate::obj::slab_bytes().saturating_sub(self.slab_base);
        slab.max(self.heap.used().unwrap_or(0))
    }

    /// Whether an interrupt handle or a heap limit is set.
    #[inline]
    pub fn has_limits(&self) -> bool {
        self.interrupt.is_some() || self.heap.is_set()
    }

    /// The safepoint poll: the interrupt, then the heap limit.
    #[inline]
    pub fn poll_limits(&mut self) -> LResult<()> {
        if let Some(h) = &self.interrupt {
            if h.is_interrupted() {
                return Err(LuauError::thrown(Value::str(INTERRUPTED)));
            }
        }
        if self.heap.is_set() {
            return self.check_heap();
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn check_heap(&mut self) -> LResult<()> {
        if self.heap_used() > self.heap.limit() {
            self.gc_full();
            if self.heap_used() > self.heap.limit() {
                return Err(LuauError::thrown(Value::str("not enough memory")));
            }
        }
        Ok(())
    }
}
