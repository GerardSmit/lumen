//! Python on the shared register bytecode, dispatch loop and JIT (`lumen_vm::bytecode`).
//!
//! Lumen IR writes a function's code on its first call ([`CodeSlot::write`]); code without a
//! prototype raises `SystemError` when it is run. See docs/lumen-vm.md, "Python on the shared
//! loop".
//!
//! Frames: each entry into the shared loop from Rust runs on its own [`PyThread`] and records a
//! [`Seg`] (the thread), so the frames of all the running threads can be walked in call order
//! ([`Interp::py_frames`]).

pub mod ext;
mod gen;
pub mod trace;
#[cfg(feature = "jit")]
mod leaf;
mod math;
pub use trace::set_debugged;
mod attr_ic;
mod global_ic;
#[cfg(feature = "jit")]
mod jit_field;
#[cfg(feature = "jit")]
pub(crate) use jit_field::note_records;
mod lang;

use std::cell::{Cell, OnceCell, RefCell};
use std::ptr::NonNull;
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};

use lumen_vm::bytecode::{call_closure, Closure, FrameInfo, Moved, Proto, Thread};

use crate::bytecode::Code;
use crate::object::*;
use crate::vm::Interp;

pub type PyThread = Thread<Interp>;
pub type PyClosure = Closure<Interp>;
pub type PyProtoRef = Rc<Proto<Interp>>;

/// Language data of a translated prototype.
pub struct PyProto {
    pub code: Weak<Code>,
    /// The Python op each word of the shared code came from (positions, `f_lasti`).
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
    /// A trap twin ([`trace`]): `TRACE` before every Python op.
    pub twin: bool,
    /// Written from Lumen IR: a namespace body takes its namespace as its first parameter.
    pub ir: bool,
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

    /// Follow the code to where constant folding put it.
    fn moved(&mut self, m: &Moved) {
        let mut pcmap = vec![0u32; m.new_len()];
        // In order: an instruction that is gone has the pc of the next one, which follows.
        for (pc, &op) in self.pcmap.iter().enumerate().take(m.old_len()) {
            if let Some(w) = pcmap.get_mut(m.to(pc)) {
                *w = op;
            }
        }
        self.pcmap = pcmap.into();
        let kept = |pc: u32| m.kept(pc as usize).then(|| m.to(pc as usize) as u32);
        self.inplace = self.inplace.iter().filter_map(|&pc| kept(pc)).collect();
        self.dead = self.dead.iter().filter_map(|&(pc, r)| Some((kept(pc)?, r))).collect();
    }
}

/// A generator body parks at every `yield`, which native code exits for: it would enter and
/// leave native code on every resume.
pub(crate) fn keep_interpreted(proto: &Proto<Interp>) {
    #[cfg(feature = "jit")]
    if proto.data.gen {
        proto.tier.fstate.set(lumen_vm::exec::tier::FS_DEAD);
    }
    #[cfg(not(feature = "jit"))]
    let _ = proto;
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
/// go through [`Interp::call_shared`], which registers it (`debug::loaded`).
static DEBUGGED: AtomicBool = AtomicBool::new(false);

#[inline(always)]
pub fn debugged() -> bool {
    DEBUGGED.load(Ordering::Relaxed)
}

/// The prototype of a code object, written on first use (an error: why it has none).
#[derive(Default)]
pub struct CodeSlot {
    plain: OnceCell<Result<PyProtoRef, String>>,
    twin: OnceCell<Option<PyProtoRef>>,
    /// Registered with the attached debugger.
    seen: Cell<bool>,
    /// The module written from Lumen IR that writes the prototype on first use, and the function.
    pub(crate) later: RefCell<Option<(Rc<crate::ir::target::Unit>, lumen_vm::ir::FuncId)>>,
}

impl CodeSlot {
    /// Gives `code` the prototype it was written as.
    pub fn preset(&self, proto: PyProtoRef) {
        let _ = self.plain.set(Ok(proto));
    }

    /// Writes the prototype of code that comes from Lumen IR, when it has not been written yet.
    pub fn write(&self) {
        let later = self.later.borrow_mut().take();
        if let Some((unit, id)) = later {
            let _ = self.plain.set(unit.write(id));
        }
    }

    pub fn proto(code: &Rc<Code>) -> Option<&PyProtoRef> {
        code.shared.write();
        code.shared
            .plain
            .get_or_init(|| {
                Err(format!("{} was not written from Lumen IR", code.qualname))
            })
            .as_ref()
            .ok()
    }

    /// Why `code` has no prototype.
    pub fn why(code: &Code) -> String {
        match code.shared.plain.get() {
            Some(Err(why)) => why.clone(),
            _ => String::from("no trap twin"),
        }
    }
}

/// A list of closures that only ever grows, with the newest one cached: a call that still runs
/// an earlier closure (after `__code__` was replaced) keeps a valid pointer.
#[derive(Default)]
struct Closures {
    all: RefCell<Vec<Box<PyClosure>>>,
    cur: Cell<Option<NonNull<PyClosure>>>,
}

impl Closures {
    #[inline(always)]
    fn current(&self) -> Option<&PyClosure> {
        // SAFETY: boxes are only appended; none is dropped or moved before `self` is.
        self.cur.get().map(|p| unsafe { &*p.as_ptr() })
    }

    fn adopt(&self, c: PyClosure) -> &PyClosure {
        let b = Box::new(c);
        let p = NonNull::from(&*b);
        self.all.borrow_mut().push(b);
        self.cur.set(Some(p));
        // SAFETY: as in `current`.
        unsafe { &*p.as_ptr() }
    }

    fn forget(&self) {
        self.cur.set(None);
    }

    fn upvals(&self) -> &[Value] {
        match self.current() {
            Some(c) => &c.upvals,
            None => &[],
        }
    }
}

/// A function's closure on the shared loop: its prototype, then `upvals` = `[globals, free
/// cells...]`. Made on the first call, and again once `__code__` was replaced.
#[derive(Default)]
pub struct FnSlot {
    plain: Closures,
    /// The loop may push a frame for the closure (translated, not a generator).
    direct: Cell<bool>,
    /// The closure over the trap twin, while tools listen.
    twin: Closures,
}

impl FnSlot {
    /// The closure when calls of the function run it in place.
    #[inline(always)]
    pub fn ready(&self) -> Option<&PyClosure> {
        if self.direct.get() {
            return self.plain.current();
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
        let c = match self.plain.current() {
            Some(c) => c,
            None => {
                let code = f.code.borrow().clone();
                let proto = CodeSlot::proto(&code)?.clone();
                let mut upvals = Vec::with_capacity(1 + f.closure.len());
                upvals.push(Value::Obj(f.globals.clone()));
                upvals.extend(f.closure.iter().map(|c| Value::Obj(c.clone())));
                self.plain.adopt(Closure { proto, upvals: upvals.into_boxed_slice() })
            }
        };
        if !c.proto.data.gen {
            self.direct.set(true);
        }
        Some(c)
    }

    /// The closure over the trap twin ([`trace`]), made on first use.
    pub fn traced<'a>(&'a self, f: &Function) -> Option<&'a PyClosure> {
        let plain = self.closure(f)?;
        if let Some(c) = self.twin.current() {
            return Some(c);
        }
        let code = f.code.borrow().clone();
        let proto = CodeSlot::twin(&code)?.clone();
        Some(self.twin.adopt(Closure { proto, upvals: plain.upvals.clone() }))
    }

    /// [`FnSlot::traced`] when calls run the closure in place.
    pub fn traced_direct<'a>(&'a self, f: &Function) -> Option<&'a PyClosure> {
        self.direct(f)?;
        self.traced(f)
    }

    pub fn twin_upvals(&self) -> &[Value] {
        self.twin.upvals()
    }

    /// `__code__` was replaced: the next call translates the new code.
    pub fn invalidate(&self) {
        self.plain.forget();
        self.twin.forget();
        self.direct.set(false);
    }

    /// The objects the closure references (the collector's edges).
    pub fn upvals(&self) -> &[Value] {
        self.plain.upvals()
    }
}

/// The globals of a shared function.
pub fn globals_of(cl: &PyClosure) -> Obj {
    match cl.upvals.first() {
        Some(Value::Obj(g)) => g.clone(),
        _ => unreachable!("a shared closure starts with its globals"),
    }
}

/// An entry into the shared loop from Rust: its thread.
#[derive(Clone, Copy)]
pub struct Seg {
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
        self.sh.segs.push(Seg { th, gen, attn_prev: prev });
    }

    pub(crate) fn pop_seg(&mut self) {
        if let Some(s) = self.sh.segs.pop() {
            crate::heap::set_attention(s.attn_prev);
        }
    }
}

#[derive(Default)]
pub struct State {
    /// Allocated on the first numeric binding. Pure Python runs pay no training cost.
    pub(crate) records: Option<Box<crate::bind::Records>>,
    pub(crate) ordinary_records: bool,
    pub segs: Vec<Seg>,
    threads: Vec<Box<PyThread>>,
    /// Scratch for argument binding.
    bind_buf: Vec<Option<Value>>,
    pub tr: trace::Traces,
    pub debug: lumen_vm::bytecode::debug::DebugSlot<Interp>,
    /// The error of a step native code's `FOR_ITER` leaf ran, raised by the op's helper, which
    /// native code calls next.
    #[cfg(feature = "jit")]
    leaf_err: Option<Value>,
}

/// A Python frame on the stack ([`Interp::py_frames`]): a frame of the loop and its thread.
pub struct PyFrame<'a>(pub FrameInfo<'a, Interp>, pub &'a PyThread);

fn exc_obj(it: &mut Interp, e: Value) -> Obj {
    match e {
        Value::Obj(o) => o,
        _ => it.new_exc_str("SystemError", "a non-exception was raised"),
    }
}

impl Interp {
    /// The error of running code that does not translate.
    pub(crate) fn untranslatable(&mut self, code: &Code) -> Obj {
        let msg = format!("cannot run {} ({}:{}): {}", code.qualname, code.filename, code.first_line, CodeSlot::why(code));
        self.new_exc_str("SystemError", &msg)
    }

    /// Run a call of `func` on the shared loop (a generator function builds its generator).
    pub(crate) fn call_shared(&mut self, fo: &Obj, func: &Function, args: Vec<Value>, kw: Vec<(Obj, Value)>) -> R<Value> {
        if debugged() {
            let code = func.code.borrow().clone();
            self.debug_register(&code);
        }
        let cl = if self.mon.active { func.shared.traced(func) } else { func.shared.closure(func) };
        let Some(cl) = cl else {
            let code = func.code.borrow().clone();
            return Err(self.untranslatable(&code));
        };
        if cl.proto.data.gen {
            let cl = cl as *const PyClosure;
            return self.make_shared_generator(fo, func, cl, args, kw);
        }
        let cl = cl as *const PyClosure;
        self.run_shared(func, cl, args, kw)
    }

    /// Run code with a namespace (a class body, module code, `exec`) on the shared loop: a
    /// closure of its own carries `[globals, free cells..., ns]`.
    pub(crate) fn run_ns(&mut self, code: &Rc<Code>, globals: &Obj, ns: &Obj, cells: &[Obj]) -> R<Value> {
        if cells.len() != code.freevars.len() {
            let msg = format!("code object requires a closure of exactly length {}", code.freevars.len());
            return Err(self.type_error(&msg));
        }
        if debugged() {
            self.debug_register(code);
        }
        let proto = if self.mon.active { CodeSlot::twin(code) } else { CodeSlot::proto(code) };
        let Some(proto) = proto.cloned() else {
            return Err(self.untranslatable(code));
        };
        if proto.data.gen {
            return Err(self.new_exc_str("SystemError", "a generator body cannot run as a namespace body"));
        }
        let mut params = vec![Value::Unbound; proto.nparams as usize];
        let mut upvals = Vec::with_capacity(2 + cells.len());
        upvals.push(Value::Obj(globals.clone()));
        upvals.extend(cells.iter().map(|c| Value::Obj(c.clone())));
        match params.first_mut() {
            Some(first) if proto.data.ir && code.has(crate::bytecode::CO_CLASS_BODY) => *first = Value::Obj(ns.clone()),
            _ => upvals.push(Value::Obj(ns.clone())),
        }
        let cl = Closure { proto, upvals: upvals.into_boxed_slice() };
        self.run_closure(&cl, params)
    }

    /// `f(*args)` for a translated Python function whose parameters `args` fill exactly,
    /// positionally (no keyword-only, `*args` or `**kw` parameters, no defaults to fill): its
    /// closure runs on a pooled thread without the argument binder, as a direct call from the
    /// loop would. `Err(args)` hands anything else back.
    pub(crate) fn call_exact_shared(&mut self, f: &Value, args: Vec<Value>) -> Result<R<Value>, Vec<Value>> {
        let Value::Obj(fo) = f else { return Err(args) };
        let Kind::Function(func) = &fo.kind else { return Err(args) };
        if self.mon.active || debugged() || lumen_common::stack::exhausted() {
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

    /// Python frames on the stack.
    pub fn py_depth(&self) -> usize {
        self.sh
            .segs
            .iter()
            // SAFETY: a segment's thread lives on the Rust stack below the current call.
            .map(|s| unsafe { (*s.th).depth() })
            .sum()
    }

    /// The Python frames, innermost first, in the order they were called.
    pub fn py_frames(&self) -> Vec<PyFrame<'_>> {
        let mut out = Vec::new();
        for s in self.sh.segs.iter().rev() {
            // SAFETY: as in `py_depth`.
            let th = unsafe { &*s.th };
            for (k, mut f) in th.frames().enumerate() {
                if k == 0 {
                    // The running frame saved the pc past its instruction.
                    f.pc = f.proto.insn_start(f.pc.saturating_sub(1));
                }
                out.push(PyFrame(f, th));
            }
        }
        out
    }

    /// The innermost Python frame.
    pub fn top_shared(&self) -> Option<FrameInfo<'_, Interp>> {
        let s = self.sh.segs.last()?;
        // SAFETY: as in `py_depth`.
        let th = unsafe { &*s.th };
        th.frames().next()
    }

    /// A copy of shared frame `f` (locals, cells, position) for introspection: frame objects
    /// and `locals()` of shared frames are snapshots.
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

    /// The innermost frame as a snapshot.
    pub fn shared_top_snapshot(&self) -> Option<crate::vm::Frame> {
        self.seg_top_snapshot(&self.sh.segs)
    }

    /// [`Interp::shared_top_snapshot`] of a frame stack given by its segments (a parked
    /// thread's).
    pub fn seg_top_snapshot(&self, segs: &[Seg]) -> Option<crate::vm::Frame> {
        let s = segs.last()?;
        // SAFETY: a segment's thread lives on the Rust stack of the thread that owns it, which
        // is parked (or running this call) while the segment is listed.
        let th = unsafe { &*s.th };
        let mut f = th.frames().next()?;
        f.pc = f.proto.insn_start(f.pc.saturating_sub(1));
        self.shared_snapshot(&f, th)
    }

    /// The frame object of the `k`-th Python frame from the top (a snapshot whose `f_back`
    /// chain is built at once; a traced frame's is live).
    pub fn py_frame_object(&mut self, k: usize) -> Value {
        enum F {
            Shared(Option<crate::vm::Frame>),
            Live(trace::TKey),
        }
        let plan: Vec<F> = self
            .py_frames()
            .into_iter()
            .skip(k)
            .map(|p| match self.traced_frame_at(&p) {
                Some(key) => F::Live(key),
                None => F::Shared(self.shared_snapshot(&p.0, p.1)),
            })
            .collect();
        // Build from the outermost frame needed: a snapshot links to the object below it, and
        // the chain stops at the first live frame.
        let stop = plan.iter().position(|f| matches!(f, F::Live(_))).unwrap_or(plan.len());
        let mut back = match plan.get(stop) {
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

    /// The globals of the innermost Python frame.
    pub fn cur_globals(&self) -> Option<Obj> {
        self.top_shared().map(|f| globals_of(f.closure))
    }
}
