//! Python on the shared register bytecode, dispatch loop and JIT (`lumen_vm::bytecode`).
//!
//! Behind cargo feature `shared-loop` (on by default); `LUMEN_PY_LOOP=legacy` selects the legacy
//! interpreter, unchanged, at run time. A function's code is translated on its first
//! call ([`translate`]); code that does not translate keeps running on the legacy interpreter,
//! and `LUMEN_PY_LOOP_LOG=1` prints why. See docs/lumen-vm.md, "Python on the shared loop".
//!
//! Frames: the legacy interpreter keeps `Interp::frames`; each entry into the shared loop from
//! Rust runs on its own [`PyThread`] and records a [`Seg`] (the legacy depth at entry and the
//! thread), so the interleaved stack of legacy and shared frames can be walked
//! ([`Interp::py_frames`]).

pub mod ext;
mod gen;
pub mod trace;
mod leaf;
pub use trace::set_debugged;
mod attr_ic;
mod global_ic;
mod jit_field;
mod lang;
pub mod translate;

use std::cell::{Cell, OnceCell};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use lumen_vm::bytecode::{call_closure, Closure, FrameInfo, Proto, Thread};

use crate::bytecode::Code;
use crate::object::*;
use crate::vm::Interp;

pub type PyThread = Thread<Interp>;
pub type PyClosure = Closure<Interp>;
pub type PyProtoRef = Rc<Proto<Interp>>;

/// Language data of a translated prototype.
pub struct PyProto {
    pub code: Weak<Code>,
    /// The legacy op each word of the shared code came from (positions, `f_lasti`).
    pub pcmap: Box<[u32]>,
    /// Arithmetic instructions (their pcs, sorted) with in-place semantics (`x += y`).
    pub inplace: Box<[u32]>,
    pub nlocals: u16,
    /// Locals `0..low` are registers `0..low`; local `i >= low` is register `hi_base + i - low`.
    pub low: u16,
    pub hi_base: u16,
    pub cell_base: u8,
    pub ncells: u8,
    /// Constants up to here are the code's own (`co_consts`); names follow.
    pub nconsts: u32,
    /// Instructions (pc, sorted) whose operands in these stack registers (255: none) die with
    /// them: their slow paths clear the registers, so a temporary is dropped when CPython drops
    /// it (`__del__`, weakref callbacks). Fast paths only ever see trivial values there.
    pub dead: Box<[(u32, [u8; 3])]>,
    /// A generator, coroutine or async generator body: calls build the generator.
    pub gen: bool,
    /// The closure upvalue holding the namespace of a class body or module code run.
    pub ns_at: usize,
    /// A trap twin ([`trace`]): `TRACE` before every legacy op.
    pub twin: bool,
}

impl PyProto {
    /// The register of local `i`.
    pub fn local_reg(&self, i: usize) -> usize {
        if i < self.low as usize {
            i
        } else {
            self.hi_base as usize + i - self.low as usize
        }
    }

    pub fn legacy_pc(&self, pc: usize) -> usize {
        self.pcmap.get(pc).copied().unwrap_or(0) as usize
    }

    pub fn is_inplace(&self, pc: usize) -> bool {
        self.inplace.binary_search(&(pc as u32)).is_ok()
    }

    /// The stack registers instruction `pc` consumes for good ([`PyProto::dead`]).
    pub fn dead_at(&self, pc: usize) -> Option<[u8; 3]> {
        let i = self.dead.binary_search_by_key(&(pc as u32), |d| d.0).ok()?;
        Some(self.dead[i].1)
    }
}

/// Whether Python runs on the shared loop: unless `LUMEN_PY_LOOP=legacy`.
pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LUMEN_PY_LOOP").as_deref() != Ok("legacy"))
}

fn log_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("LUMEN_PY_LOOP_LOG").is_ok_and(|v| !v.is_empty() && v != "0"))
}

/// Report a function that stays on the legacy interpreter (`LUMEN_PY_LOOP_LOG=1`).
pub fn log_fallback(code: &Code, why: &str) {
    if log_on() {
        eprintln!("lumen-py shared loop: {} ({}:{}) runs legacy: {}", code.qualname, code.filename, code.first_line, why);
    }
}

/// Whether some tool listens (`sys.settrace`, `sys.setprofile`, `sys.monitoring`): calls then
/// run the trap twins ([`trace`]).
static MONITORED: AtomicBool = AtomicBool::new(false);

pub fn note_monitoring(active: bool) {
    MONITORED.store(active, Ordering::Relaxed);
}

#[inline(always)]
pub fn monitored() -> bool {
    MONITORED.load(Ordering::Relaxed)
}

/// A debugger (`lumen_vm::bytecode::debug`) is attached: calls of code it was not told about
/// go through [`Interp::try_call_shared`], which registers it (`debug::loaded`).
static DEBUGGED: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub fn debugged() -> bool {
    DEBUGGED.load(Ordering::Relaxed)
}

/// The translated prototype of a code object, made on first use (`None`: it stays legacy).
#[derive(Default)]
pub struct CodeSlot {
    plain: OnceCell<Option<PyProtoRef>>,
    twin: OnceCell<Option<PyProtoRef>>,
    /// Registered with the attached debugger.
    seen: Cell<bool>,
}

impl CodeSlot {
    pub fn proto(code: &Rc<Code>) -> Option<&PyProtoRef> {
        code.shared
            .plain
            .get_or_init(|| match translate::translate(code) {
                Ok(p) => {
                    if std::env::var_os("LUMEN_PY_LOOP_DIS").is_some() {
                        eprintln!("== {} ({}:{})\n{:?}\n{}", code.qualname, code.filename, code.first_line, code.ops, p.disassemble());
                    }
                    Some(Rc::new(p))
                }
                Err(why) => {
                    log_fallback(code, &why);
                    None
                }
            })
            .as_ref()
    }
}

/// A function's closure on the shared loop: its prototype, then `upvals` = `[globals, free
/// cells...]`. Made on the first call; `off` once `__code__` was replaced.
#[derive(Default)]
pub struct FnSlot {
    cl: OnceCell<Option<PyClosure>>,
    off: Cell<bool>,
    /// The loop may push a frame for the closure (translated, not a generator, not off).
    direct: Cell<bool>,
    /// The closure over the trap twin, while tools listen.
    twin: OnceCell<Option<PyClosure>>,
}

impl FnSlot {
    /// The closure when calls of the function run it in place.
    #[inline(always)]
    pub fn ready(&self) -> Option<&PyClosure> {
        if self.direct.get() {
            if let Some(Some(c)) = self.cl.get() {
                return Some(c);
            }
        }
        None
    }

    /// [`FnSlot::ready`], translating the code on the first call.
    #[inline]
    pub fn direct<'a>(&'a self, f: &Function) -> Option<&'a PyClosure> {
        if let Some(c) = self.ready() {
            return Some(c);
        }
        self.closure(f)?;
        self.ready()
    }

    /// The closure, translating the code on the first call (generator bodies included).
    pub fn closure<'a>(&'a self, f: &Function) -> Option<&'a PyClosure> {
        if self.off.get() {
            return None;
        }
        let c = self
            .cl
            .get_or_init(|| {
                let code = f.code.borrow().clone();
                let proto = CodeSlot::proto(&code)?.clone();
                let mut upvals = Vec::with_capacity(1 + f.closure.len());
                upvals.push(Value::Obj(f.globals.clone()));
                upvals.extend(f.closure.iter().map(|c| Value::Obj(c.clone())));
                Some(Closure { proto, upvals: upvals.into_boxed_slice() })
            })
            .as_ref()?;
        if !c.proto.data.gen {
            self.direct.set(true);
        }
        Some(c)
    }

    /// The closure over the trap twin ([`trace`]), made on first use.
    pub fn traced<'a>(&'a self, f: &Function) -> Option<&'a PyClosure> {
        let plain = self.closure(f)?;
        self.twin
            .get_or_init(|| {
                let code = f.code.borrow().clone();
                let proto = CodeSlot::twin(&code)?.clone();
                Some(Closure { proto, upvals: plain.upvals.clone() })
            })
            .as_ref()
    }

    /// [`FnSlot::traced`] when calls run the closure in place.
    pub fn traced_direct<'a>(&'a self, f: &Function) -> Option<&'a PyClosure> {
        self.direct(f)?;
        self.traced(f)
    }

    pub fn twin_upvals(&self) -> &[Value] {
        match self.twin.get() {
            Some(Some(c)) => &c.upvals,
            _ => &[],
        }
    }

    /// `__code__` was replaced: the function runs on the legacy interpreter from now on.
    pub fn invalidate(&self) {
        self.off.set(true);
        self.direct.set(false);
    }

    /// The objects the closure references (the collector's edges).
    pub fn upvals(&self) -> &[Value] {
        match self.cl.get() {
            Some(Some(c)) => &c.upvals,
            _ => &[],
        }
    }
}

/// The globals of a shared function.
pub fn globals_of(cl: &PyClosure) -> Obj {
    match cl.upvals.first() {
        Some(Value::Obj(g)) => g.clone(),
        _ => unreachable!("a shared closure starts with its globals"),
    }
}

/// An entry into the shared loop from Rust: the legacy frame depth then, and the thread.
#[derive(Clone, Copy)]
pub struct Seg {
    pub py_depth: usize,
    pub th: *const PyThread,
    /// The generator whose body the thread runs (null: a call).
    pub gen: *const Object,
    attn_prev: *mut u32,
}

impl Interp {
    /// Starts running shared thread `th` (a call or a generator body `gen`): its segment of the
    /// frame stack, and its attention word for collections that come due meanwhile.
    pub(crate) fn push_seg(&mut self, th: *mut PyThread, gen: *const Object) {
        // SAFETY: the caller keeps the thread alive and in place until `pop_seg`.
        let prev = crate::heap::set_attention(unsafe { (*th).attention_ptr() });
        self.sh.segs.push(Seg { py_depth: self.frames.len(), th, gen, attn_prev: prev });
    }

    pub(crate) fn pop_seg(&mut self) {
        if let Some(s) = self.sh.segs.pop() {
            crate::heap::set_attention(s.attn_prev);
        }
    }
}

#[derive(Default)]
pub struct State {
    pub segs: Vec<Seg>,
    threads: Vec<Box<PyThread>>,
    /// Scratch for argument binding.
    bind_buf: Vec<Option<Value>>,
    pub tr: trace::Traces,
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Interp>,
    /// The error of a step native code's `FOR_ITER` leaf ran, raised by the op's helper, which
    /// native code calls next.
    leaf_err: Option<Value>,
}

/// A frame of the interleaved stack ([`Interp::py_frames`]).
pub enum PyFrame<'a> {
    Legacy(usize),
    /// A shared frame (its `pc` the instruction it runs) and its thread.
    Shared(FrameInfo<'a, Interp>, &'a PyThread),
}

impl PyFrame<'_> {
    pub fn code(&self, it: &Interp) -> Option<Rc<Code>> {
        match self {
            PyFrame::Legacy(i) => Some(it.frames[*i].code.clone()),
            PyFrame::Shared(f, _) => f.proto.data.code.upgrade(),
        }
    }

    pub fn globals(&self, it: &Interp) -> Obj {
        match self {
            PyFrame::Legacy(i) => it.frames[*i].globals.clone(),
            PyFrame::Shared(f, _) => globals_of(f.closure),
        }
    }

    /// The current legacy op index.
    pub fn lasti(&self, it: &Interp) -> usize {
        match self {
            PyFrame::Legacy(i) => it.frames[*i].pc.saturating_sub(1),
            PyFrame::Shared(f, _) => f.proto.data.legacy_pc(f.pc),
        }
    }
}

fn exc_obj(it: &mut Interp, e: Value) -> Obj {
    match e {
        Value::Obj(o) => o,
        _ => it.new_exc_str("SystemError", "a non-exception was raised"),
    }
}

impl Interp {
    /// Run a call of `func` on the shared loop when it qualifies; `None` leaves it to the legacy
    /// interpreter.
    pub(crate) fn try_call_shared(&mut self, fo: &Obj, func: &Function, args: Vec<Value>, kw: Vec<(Obj, Value)>) -> Result<R<Value>, (Vec<Value>, Vec<(Obj, Value)>)> {
        if !enabled() {
            return Err((args, kw));
        }
        if debugged() {
            let code = func.code.borrow().clone();
            self.debug_register(&code);
        }
        let cl = if self.mon.active { func.shared.traced(func) } else { func.shared.closure(func) };
        let Some(cl) = cl else {
            return Err((args, kw));
        };
        if cl.proto.data.gen {
            let cl = cl as *const PyClosure;
            return Ok(self.make_shared_generator(fo, func, cl, args, kw));
        }
        let cl = cl as *const PyClosure;
        Ok(self.run_shared(func, cl, args, kw))
    }

    /// Run code with a namespace (a class body, module code, `exec`) on the shared loop when
    /// it translates: a closure of its own carries `[globals, free cells..., ns]`.
    pub(crate) fn try_run_ns(&mut self, code: &Rc<Code>, globals: &Obj, ns: &Obj, cells: &[Obj]) -> Option<R<Value>> {
        if !enabled() || cells.len() != code.freevars.len() {
            return None;
        }
        if debugged() {
            self.debug_register(code);
        }
        let proto = if self.mon.active { CodeSlot::twin(code) } else { CodeSlot::proto(code) }?.clone();
        if proto.data.gen || proto.nparams != 0 {
            return None;
        }
        let mut upvals = Vec::with_capacity(2 + cells.len());
        upvals.push(Value::Obj(globals.clone()));
        upvals.extend(cells.iter().map(|c| Value::Obj(c.clone())));
        upvals.push(Value::Obj(ns.clone()));
        let cl = Closure { proto, upvals: upvals.into_boxed_slice() };
        Some(self.run_closure(&cl, Vec::new()))
    }

    /// `f(*args)` for a translated Python function whose parameters `args` fill exactly,
    /// positionally (no keyword-only, `*args` or `**kw` parameters, no defaults to fill): its
    /// closure runs on a pooled thread without the argument binder, as a direct call from the
    /// loop would. `Err(args)` hands anything else back.
    pub(crate) fn call_exact_shared(&mut self, f: &Value, args: Vec<Value>) -> Result<R<Value>, Vec<Value>> {
        let Value::Obj(fo) = f else { return Err(args) };
        let Kind::Function(func) = &fo.kind else { return Err(args) };
        if !enabled() || self.mon.active || debugged() || lumen_common::stack::exhausted() {
            return Err(args);
        }
        let Some(cl) = func.shared.ready() else { return Err(args) };
        if cl.proto.bind || cl.proto.nparams as usize != args.len() {
            return Err(args);
        }
        // `run_closure` needs the closure alive for the call: `f`, which the caller holds, owns it.
        let cl = cl as *const PyClosure;
        Ok(self.run_closure(cl, args))
    }

    fn run_shared(&mut self, func: &Function, cl: *const PyClosure, args: Vec<Value>, kw: Vec<(Obj, Value)>) -> R<Value> {
        // SAFETY: the function object, which the caller holds, owns the closure.
        let proto = unsafe { &(*cl).proto };
        let np = proto.nparams as usize;
        let code = func.code.borrow().clone();
        let mut locals = std::mem::take(&mut self.sh.bind_buf);
        locals.clear();
        locals.resize(code.varnames.len().max(np), None);
        if let Err(e) = self.bind_into(func, &code, args, kw, &mut locals) {
            self.sh.bind_buf = locals;
            return Err(e);
        }
        let params: Vec<Value> = locals.drain(..np).map(Option::unwrap_or_default).collect();
        self.sh.bind_buf = locals;
        self.run_closure(cl, params)
    }

    /// Run closure `cl` with exactly its parameters on a fresh shared thread.
    pub(crate) fn run_closure(&mut self, cl: *const PyClosure, params: Vec<Value>) -> R<Value> {
        let mut boxed = self.sh.threads.pop().unwrap_or_default();
        let depth = self.py_depth();
        boxed.set_max_depth(self.recursion_limit.saturating_sub(depth) as u32);
        let tp: *mut PyThread = &mut *boxed;
        self.push_seg(tp, std::ptr::null());
        // SAFETY: the caller keeps the closure alive for the call; `tp` points into `boxed`,
        // which is not touched otherwise until the call returns.
        let r = unsafe { call_closure(self, &mut *tp, cl, params.into_iter()) };
        let th = &mut *boxed;
        self.pop_seg();
        let out = match r {
            Ok(rets) => {
                let v = th.rets(rets).first().cloned().unwrap_or(Value::None);
                th.pop_rets(rets);
                Ok(v)
            }
            Err(e) => Err(exc_obj(self, e)),
        };
        th.reset();
        if self.sh.threads.len() < 16 {
            self.sh.threads.push(boxed);
        }
        self.drain_pending();
        out
    }

    /// Python frames on the stack (legacy and shared).
    pub fn py_depth(&self) -> usize {
        let shared: usize = self
            .sh
            .segs
            .iter()
            // SAFETY: a segment's thread lives on the Rust stack below the current call.
            .map(|s| unsafe { (*s.th).depth() })
            .sum();
        self.frames.len() + shared
    }

    /// The Python frames, innermost first (legacy and shared, interleaved as they were called).
    pub fn py_frames(&self) -> Vec<PyFrame<'_>> {
        let mut out = Vec::new();
        let mut legacy_hi = self.frames.len();
        for s in self.sh.segs.iter().rev() {
            for i in (s.py_depth..legacy_hi).rev() {
                out.push(PyFrame::Legacy(i));
            }
            legacy_hi = s.py_depth.min(legacy_hi);
            // SAFETY: as in `py_depth`.
            let th = unsafe { &*s.th };
            for (k, mut f) in th.frames().enumerate() {
                if k == 0 {
                    // The running frame saved the pc past its instruction.
                    f.pc = f.proto.insn_start(f.pc.saturating_sub(1));
                }
                out.push(PyFrame::Shared(f, th));
            }
        }
        for i in (0..legacy_hi).rev() {
            out.push(PyFrame::Legacy(i));
        }
        out
    }

    /// The innermost shared frame, when it is the innermost Python frame.
    pub fn top_shared(&self) -> Option<FrameInfo<'_, Interp>> {
        let s = self.sh.segs.last()?;
        if s.py_depth != self.frames.len() {
            return None;
        }
        // SAFETY: as in `py_depth`.
        let th = unsafe { &*s.th };
        th.frames().next()
    }

    /// A legacy-style copy of shared frame `f` (locals, cells, position) for introspection:
    /// frame objects and `locals()` of shared frames are snapshots.
    pub fn shared_snapshot(&self, f: &FrameInfo<'_, Interp>, th: &PyThread) -> Option<crate::vm::Frame> {
        let code = f.proto.data.code.upgrade()?;
        let ns = match f.closure.upvals.get(f.proto.data.ns_at) {
            Some(Value::Obj(o)) => Some(o.clone()),
            _ => None,
        };
        let mut fr = self.new_frame(code.clone(), globals_of(f.closure), ns, None, &[]);
        for (i, l) in fr.locals.iter_mut().enumerate() {
            *l = match th.slot(f.base + f.proto.data.local_reg(i)) {
                Value::Unbound => None,
                v => Some(v.clone()),
            };
        }
        let cb = f.proto.data.cell_base as usize;
        fr.cells = (0..f.proto.data.ncells as usize)
            .map(|k| match th.slot(f.base + cb + k) {
                Value::Obj(o) => o.clone(),
                _ => Object::new(Kind::Cell(std::cell::RefCell::new(None))),
            })
            .collect();
        fr.pc = f.proto.data.legacy_pc(f.pc) + 1;
        Some(fr)
    }

    /// The innermost frame as a snapshot when it is a shared one.
    pub fn shared_top_snapshot(&self) -> Option<crate::vm::Frame> {
        self.seg_top_snapshot(&self.sh.segs, self.frames.len())
    }

    /// [`Interp::shared_top_snapshot`] of a frame stack given by its segments and legacy depth
    /// (a parked thread's).
    pub fn seg_top_snapshot(&self, segs: &[Seg], legacy: usize) -> Option<crate::vm::Frame> {
        let s = segs.last()?;
        if s.py_depth != legacy {
            return None;
        }
        // SAFETY: a segment's thread lives on the Rust stack of the thread that owns it, which
        // is parked (or running this call) while the segment is listed.
        let th = unsafe { &*s.th };
        let mut f = th.frames().next()?;
        f.pc = f.proto.insn_start(f.pc.saturating_sub(1));
        self.shared_snapshot(&f, th)
    }

    /// The frame object of the `k`-th Python frame from the top (legacy frames: the live
    /// object; shared frames: a snapshot whose `f_back` chain is built at once).
    pub fn py_frame_object(&mut self, k: usize) -> Value {
        enum F {
            Legacy(usize),
            Shared(Option<crate::vm::Frame>),
            Live(trace::TKey),
        }
        let plan: Vec<F> = self
            .py_frames()
            .into_iter()
            .skip(k)
            .map(|f| match f {
                PyFrame::Legacy(i) => F::Legacy(i),
                ref p @ PyFrame::Shared(ref f, th) => match self.traced_frame_at(p) {
                    Some(key) => F::Live(key),
                    None => F::Shared(self.shared_snapshot(f, th)),
                },
            })
            .collect();
        // Build from the outermost frame needed: a snapshot links to the object below it, and
        // the chain stops at the first legacy frame (whose `f_back` is live).
        let stop = plan.iter().position(|f| matches!(f, F::Legacy(_) | F::Live(_))).unwrap_or(plan.len());
        let mut back = match plan.get(stop) {
            Some(F::Legacy(i)) => Some(self.frame_object(*i)),
            Some(F::Live(key)) => self.traced_frame_object(*key),
            _ => None,
        };
        let mut plan = plan;
        plan.truncate(stop);
        for f in plan.into_iter().rev() {
            if let F::Shared(Some(fr)) = f {
                back = Some(self.snapshot_frame_object(fr, back.take()));
            }
        }
        back.unwrap_or(Value::None)
    }

    /// `f_back` of the running legacy frame at depth `d`.
    pub fn legacy_back(&mut self, d: usize) -> Value {
        let k = self.py_frames().iter().position(|f| matches!(f, PyFrame::Legacy(i) if *i == d));
        match k {
            Some(k) => self.py_frame_object(k + 1),
            None => Value::None,
        }
    }

    /// The globals of the innermost Python frame.
    pub fn cur_globals(&self) -> Option<Obj> {
        if let Some(f) = self.top_shared() {
            return Some(globals_of(f.closure));
        }
        self.frames.last().map(|f| f.globals.clone())
    }
}
