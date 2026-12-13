//! `sys.settrace`, `sys.setprofile` and `sys.monitoring` on the shared loop, on the debugging
//! twins of `lumen_vm::bytecode::debug`: Python's trap op is `Lang::DEBUG_TRAP`, so a tracer, a
//! debugger (`debug::Debugger`, `lumen-dap`) or both share one trap op and one twin per
//! prototype. Python adds traps before every legacy op (`Lang::debug_trap_at`) for instruction
//! events. While a tool listens, calls run the twin. The trap first delivers Python's events
//! (call at pc 0, line and instruction events, return before a `Return`, with `f_lineno` jumps),
//! then the generic debugger's (`debug::trap_op`). `throw_at` reports exceptions, `frame_unwind`
//! (`Lang::UNWIND_HOOK`) the return-on-unwind, the generator driver resume and yield events.
//! The events themselves are delivered by `crate::trace` exactly as for legacy frames.
//!
//! Per-frame trace state (`f_trace`, `f_trace_lines`, `f_trace_opcodes`, the line-event
//! bookkeeping, the frame object) lives in a table keyed by the frame's thread and depth,
//! reset when the frame enters. Frame objects of traced frames are live: they read the frame's
//! registers and write `f_locals` and `f_lineno` back.

use std::collections::HashMap;
use std::rc::Rc;

use lumen_vm::bytecode::debug;
use lumen_vm::bytecode::insn::abc;
use lumen_vm::bytecode::{ExtCtx, ExtFlow, Op, Proto, Site, EXT_BASE};

use super::{CodeSlot, PyFrame, PyProto, PyProtoRef, PyThread};
use crate::bytecode::Code;
use crate::object::*;
use crate::trace::ev;
use crate::vm::Interp;

/// The trap op.
pub const TRACE: u8 = EXT_BASE + 119;
/// Its instruction word (`Lang::DEBUG_TRAP`).
pub const TRAP_WORD: u32 = abc(TRACE, 0, 0, 0);

/// A shared frame: its thread and its index from the thread's bottom frame.
pub type TKey = (usize, usize);

pub struct TState {
    pub serial: u64,
    pub trace: Option<Value>,
    pub lines: bool,
    pub opcodes: bool,
    prev_line: u32,
    prev_lpc: usize,
    pub fobj: Option<Obj>,
    /// `f_lineno` was assigned: where to continue and what to unwind.
    pub jump: Option<crate::jump::Plan>,
    /// The call event is being delivered (`f_lineno` is the first line).
    entry: bool,
    /// A line event is being delivered: the legacy op the line starts at.
    at_line: Option<usize>,
}

#[derive(Default)]
pub struct Traces {
    pub map: HashMap<TKey, TState>,
    /// The shared frame events are being delivered for.
    pub cur: Option<TKey>,
    serial: u64,
}

/// A frame object's handle on a traced shared frame.
#[derive(Clone, Copy)]
pub struct ShRef {
    pub key: TKey,
    pub serial: u64,
}

impl CodeSlot {
    /// The debugging twin of `code`'s prototype (`lumen_vm::bytecode::debug::twin`).
    pub fn twin(code: &Rc<Code>) -> Option<&PyProtoRef> {
        code.shared
            .twin
            .get_or_init(|| {
                let p = CodeSlot::proto(code)?;
                let t = debug::twin(p);
                if t.is_none() {
                    super::log_fallback(code, "no trap twin");
                }
                t.map(|t| t.proto.clone())
            })
            .as_ref()
    }
}

/// `Lang::debug_trap_at`: the twin also traps before every legacy op (instruction events) and
/// at pc 0 (the call event; nothing else branches there).
pub(super) fn trap_at(p: &Proto<Interp>, pc: usize) -> bool {
    let d = &p.data;
    pc == 0 || d.pcmap.get(pc) != d.pcmap.get(pc - 1)
}

fn trapped(p: &Proto<Interp>, pc: usize) -> bool {
    trap_at(p, pc) || p.is_line_start(pc) || p.insn(pc).is_some_and(|i| matches!(i.op(), Some(Op::Return | Op::TailCall)))
}

/// `Lang::twin_data`.
pub(super) fn twin_data(p: &Proto<Interp>, map: &[usize]) -> PyProto {
    let d = &p.data;
    let n = p.code.len();
    let len = map[n];
    let mut pcmap = vec![0u32; len.max(1)];
    let starts: Vec<usize> = (0..n).filter(|&s| map[s] != usize::MAX).collect();
    for (k, &s) in starts.iter().enumerate() {
        let end = starts.get(k + 1).map_or(len, |&e| map[e]);
        for w in pcmap.iter_mut().take(end).skip(map[s]) {
            *w = d.pcmap[s];
        }
    }
    let own = |pc: usize| (map[pc] + trapped(p, pc) as usize) as u32;
    PyProto {
        code: d.code.clone(),
        pcmap: pcmap.into(),
        inplace: d.inplace.iter().map(|&pc| own(pc as usize)).collect(),
        nlocals: d.nlocals,
        low: d.low,
        hi_base: d.hi_base,
        cell_base: d.cell_base,
        ncells: d.ncells,
        nconsts: d.nconsts,
        dead: d.dead.iter().map(|&(pc, r)| (own(pc as usize), r)).collect(),
        gen: d.gen,
        ns_at: d.ns_at,
        twin: true,
    }
}

/// The key of the innermost frame of `th`.
fn top_key(th: &PyThread) -> TKey {
    (th as *const PyThread as usize, th.depth().saturating_sub(1))
}

impl Interp {
    /// The trap op: Python's tracer, then the generic debugger.
    pub(super) fn trace_trap(&mut self, th: &mut PyThread, cx: &ExtCtx<'_, Interp>) -> Result<ExtFlow<Value>, Value> {
        if self.mon.active {
            let saved = th.swap_top_pc(cx.pc + 1);
            let r = self.py_trap(th, cx);
            th.swap_top_pc(saved);
            if let ExtFlow::Jump(to) = r? {
                return Ok(ExtFlow::Jump(to));
            }
        }
        if self.sh.debug.attached() {
            return debug::trap_op(self, th, cx);
        }
        Ok(ExtFlow::Next)
    }

    fn py_trap(&mut self, th: &mut PyThread, cx: &ExtCtx<'_, Interp>) -> Result<ExtFlow<Value>, Value> {
        let key = top_key(th);
        let Some(code) = cx.proto.data.code.upgrade() else { return Ok(ExtFlow::Next) };
        let lpc = cx.proto.data.legacy_pc(cx.pc);
        if cx.pc == 0 {
            self.sh.tr.serial += 1;
            let serial = self.sh.tr.serial;
            self.sh.tr.map.insert(
                key,
                TState { serial, trace: None, lines: true, opcodes: false, prev_line: 0, prev_lpc: usize::MAX, fobj: None, jump: None, entry: true, at_line: None },
            );
            let r = self.shared_event(key, ev::PY_START, &code, 0, vec![Value::Int(0)]);
            if let Some(st) = self.sh.tr.map.get_mut(&key) {
                st.entry = false;
            }
            r?;
        }
        let Some(st) = self.sh.tr.map.get_mut(&key) else { return Ok(ExtFlow::Next) };
        let next_op = cx.proto.insn(cx.pc + 1).and_then(|i| i.op());
        if st.prev_lpc != lpc {
            let back = st.prev_lpc != usize::MAX && lpc < st.prev_lpc;
            st.prev_lpc = lpc;
            let events = self.events_for(&code);
            if events & ev::LINE != 0 {
                let cur = code.line_at(lpc);
                // Legacy ops that translate to no instruction (constants, folded loads) have no
                // trap: a line starting at one of them starts at the next trapped op.
                let pm = &cx.proto.data.pcmap;
                let first = match cx.pc.checked_sub(1).map(|p| pm[p] as usize) {
                    Some(prev) if prev < lpc => prev + 1,
                    Some(_) => lpc,
                    None => 0,
                };
                let starts = &code.info().line_starts;
                let start = (first..=lpc).rev().find(|&l| starts.get(l).copied().unwrap_or(false));
                let candidate = start.is_some();
                let st = self.sh.tr.map.get_mut(&key).expect("trace state");
                let prev = std::mem::replace(&mut st.prev_line, cur);
                if lumen_common::lineno::line_event_due(candidate, prev, cur, back) {
                    st.at_line = Some(start.unwrap_or(lpc));
                    let r = self.shared_event(key, ev::LINE, &code, 2 * lpc, vec![Value::Int(cur as i64)]);
                    if let Some(st) = self.sh.tr.map.get_mut(&key) {
                        st.at_line = None;
                    }
                    r?;
                    if let Some(plan) = self.sh.tr.map.get_mut(&key).and_then(|s| s.jump.take()) {
                        return Ok(ExtFlow::Jump(self.apply_jump(th, cx.proto, plan)));
                    }
                }
            }
            if events & ev::INSTRUCTION != 0 {
                self.shared_event(key, ev::INSTRUCTION, &code, 2 * lpc, vec![Value::Int(2 * lpc as i64)])?;
            }
        }
        if next_op == Some(Op::Return) {
            let w = cx.proto.code[cx.pc + 1];
            let (a, b) = ((w >> 8) as u8 as usize, (w >> 16) as u8 as usize);
            let v = if b >= 2 { th.slot(cx.base + a).clone() } else { Value::None };
            let off = 2 * lpc;
            let r = self.shared_event(key, ev::PY_RETURN, &code, off, vec![Value::Int(off as i64), v]);
            self.bury_shared(th, key);
            r?;
        }
        Ok(ExtFlow::Next)
    }

    /// Deliver `event` for shared frame `key` (the innermost Python frame).
    pub(crate) fn shared_event(&mut self, key: TKey, event: u32, code: &Rc<Code>, offset: usize, args: Vec<Value>) -> Result<(), Value> {
        if self.mon.in_callback || self.events_for(code) & event == 0 {
            return Ok(());
        }
        let outer = self.sh.tr.cur.replace(key);
        let r = self.fire(event, code, offset, args);
        self.sh.tr.cur = outer;
        r.map_err(Value::Obj)
    }

    /// A traced frame left (returned or unwound): its frame object keeps a snapshot.
    fn bury_shared(&mut self, th: &PyThread, key: TKey) {
        let Some(st) = self.sh.tr.map.remove(&key) else { return };
        let Some(fo) = st.fobj else { return };
        let snap = th.frames().next().and_then(|mut f| {
            f.pc = f.proto.insn_start(f.pc.saturating_sub(1));
            self.shared_snapshot(&f, th)
        });
        let snap = snap.map(|mut s| {
            s.trace = st.trace;
            s.trace_lines = st.lines;
            s.trace_opcodes = st.opcodes;
            s
        });
        crate::builtins::sysextra::bury_shared_frame(&fo, snap);
    }

    /// `Lang::frame_unwind`: the return-on-unwind event of a traced frame.
    pub(super) fn shared_unwind(&mut self, th: &mut PyThread, exc: &Value) {
        let key = top_key(th);
        if !self.sh.tr.map.contains_key(&key) {
            return;
        }
        let _ = exc;
        if let Some(f) = th.frames().next() {
            if let Some(code) = f.proto.data.code.upgrade() {
                let off = 2 * f.proto.data.legacy_pc(f.proto.insn_start(f.pc.saturating_sub(1)));
                let _ = self.shared_event(key, ev::PY_UNWIND, &code, off, vec![Value::Int(off as i64), exc.clone()]);
            }
        }
        self.bury_shared(th, key);
    }

    /// `Lang::throw_at` of a traced frame: its raise / reraise event.
    pub(super) fn shared_raise(&mut self, at: &Site<'_, Interp>, exc: &Obj, reraise: bool) {
        if !at.proto.data.twin {
            return;
        }
        let Some(seg) = self.sh.segs.last() else { return };
        // SAFETY: the running thread outlives this hook.
        let key = top_key(unsafe { &*seg.th });
        let Some(code) = at.proto.data.code.upgrade() else { return };
        let off = 2 * at.proto.data.legacy_pc(at.pc);
        let event = if reraise { ev::RERAISE } else { ev::RAISE };
        let _ = self.shared_event(key, event, &code, off, vec![Value::Int(off as i64), Value::Obj(exc.clone())]);
    }

    /// Resume / throw / yield events of a traced generator body (`event`), from its driver.
    pub(crate) fn shared_gen_event(&mut self, th: &PyThread, event: u32, arg: Option<Value>) -> Result<(), Obj> {
        let Some(f) = th.frames().last() else { return Ok(()) };
        if !f.proto.data.twin || th.parked_pc() == Some(0) {
            return Ok(());
        }
        let key = (th as *const PyThread as usize, 0);
        let Some(code) = f.proto.data.code.upgrade() else { return Ok(()) };
        let off = 2 * f.proto.data.legacy_pc(f.pc);
        let mut args = vec![Value::Int(off as i64)];
        args.extend(arg);
        if !self.sh.tr.map.contains_key(&key) {
            return Ok(());
        }
        self.shared_event(key, event, &code, off, args).map_err(|e| match e {
            Value::Obj(o) => o,
            _ => unreachable!(),
        })
    }

    // ---- the current traced frame, for `crate::trace` ---------------------------------------

    /// The trace state of the shared frame events are delivered for.
    pub(crate) fn cur_trace_state(&mut self) -> Option<&mut TState> {
        let k = self.sh.tr.cur?;
        self.sh.tr.map.get_mut(&k)
    }

    /// The frame object of the shared frame events are delivered for.
    pub(crate) fn cur_trace_frame(&mut self) -> Option<Value> {
        let k = self.sh.tr.cur?;
        self.traced_frame_object(k)
    }

    /// The live frame object of traced frame `key` (the same one every time).
    pub(crate) fn traced_frame_object(&mut self, key: TKey) -> Option<Value> {
        let st = self.sh.tr.map.get(&key)?;
        if let Some(o) = &st.fobj {
            return Some(Value::Obj(o.clone()));
        }
        let serial = st.serial;
        let snap = self.traced_snapshot(key)?;
        let v = crate::builtins::sysextra::live_shared_frame(self, snap, ShRef { key, serial });
        if let (Value::Obj(o), Some(st)) = (&v, self.sh.tr.map.get_mut(&key)) {
            st.fobj = Some(o.clone());
        }
        Some(v)
    }

    /// The thread of traced frame `key` when it is still alive: running (a segment) or parked
    /// (a generator's body).
    fn traced_thread(&self, key: TKey) -> Option<&PyThread> {
        if self.sh.segs.iter().any(|s| s.th as usize == key.0) {
            // SAFETY: a listed segment's thread is alive.
            return Some(unsafe { &*(key.0 as *const PyThread) });
        }
        None
    }

    /// The legacy-style copy of traced frame `key` while it runs.
    pub(crate) fn traced_snapshot(&self, key: TKey) -> Option<crate::vm::Frame> {
        let th = self.traced_thread(key)?;
        let n = th.depth();
        let k = n.checked_sub(key.1 + 1)?;
        let mut f = th.frames().nth(k)?;
        if k == 0 {
            f.pc = f.proto.insn_start(f.pc.saturating_sub(1));
        }
        let mut snap = self.shared_snapshot(&f, th)?;
        if let Some(st) = self.sh.tr.map.get(&key) {
            snap.trace = st.trace.clone();
            snap.trace_lines = st.lines;
            snap.trace_opcodes = st.opcodes;
            if st.entry {
                snap.pc = 0;
            } else if let Some(l) = st.at_line {
                snap.pc = l + 1;
            }
        }
        Some(snap)
    }

    /// Whether `r` still names a live traced frame.
    pub(crate) fn traced_live(&self, r: ShRef) -> bool {
        self.sh.tr.map.get(&r.key).is_some_and(|s| s.serial == r.serial) && self.traced_thread(r.key).is_some()
    }

    /// Write a snapshot's locals and trace fields back into traced frame `r`.
    pub(crate) fn traced_write_back(&mut self, r: ShRef, snap: &crate::vm::Frame) {
        if let Some(st) = self.sh.tr.map.get_mut(&r.key) {
            st.trace = snap.trace.clone();
            st.lines = snap.trace_lines;
            st.opcodes = snap.trace_opcodes;
        }
        if self.traced_thread(r.key).is_none() {
            return;
        }
        // SAFETY: checked alive above; no loop reads these registers while a callback runs.
        let th = unsafe { &mut *(r.key.0 as *mut PyThread) };
        let k = th.depth().saturating_sub(r.key.1 + 1);
        let Some((nl, regs)) = th.frames().nth(k).map(|f| {
            let d = &f.proto.data;
            (d.nlocals as usize, (0..d.nlocals as usize).map(|i| d.local_reg(i)).collect::<Vec<_>>())
        }) else {
            return;
        };
        for (i, l) in snap.locals.iter().enumerate().take(nl) {
            if let Some(reg) = th.frame_reg_mut(k, regs[i]) {
                let v = l.clone().unwrap_or(Value::Unbound);
                if !reg.is(&v) || matches!(v, Value::Unbound) != matches!(reg, Value::Unbound) {
                    *reg = v;
                }
            }
        }
    }

    /// Moves the innermost frame as `plan` says: drops the stack slots the target does not
    /// have (an `except` block's saved exception becomes the handled one again), re-roots the
    /// handler stack on the blocks both positions share, and returns the target pc.
    fn apply_jump(&mut self, th: &mut PyThread, p: &Proto<Interp>, plan: crate::jump::Plan) -> usize {
        let sbase = p.data.cell_base as usize + p.data.ncells as usize;
        for &(d, prev_exc) in plan.drop.iter().rev() {
            let v = th.take_reg(sbase + d);
            if prev_exc {
                self.handled = v.as_obj().cloned();
            }
        }
        let push: Vec<(usize, usize)> = plan
            .push_blocks
            .iter()
            .map(|&(h, d)| (legacy_to_shared(p, h), sbase + d))
            .collect();
        th.reset_top_handlers(plan.keep_blocks, &push);
        legacy_to_shared(p, plan.target)
    }

    /// `frame.f_lineno = line` on traced frame `r` from its line event.
    pub(crate) fn traced_set_lineno(&mut self, r: ShRef, line: i64) -> R<()> {
        let event = self.mon.cur_event;
        if event == 0 || self.sh.tr.cur != Some(r.key) {
            return Err(self.value_error("f_lineno can only be set by a trace function"));
        }
        let Some(snap) = self.traced_snapshot(r.key) else {
            return Err(self.value_error("f_lineno can only be set by a trace function"));
        };
        if event & (ev::PY_START | ev::PY_RESUME | ev::PY_THROW) != 0 {
            return Err(self.value_error("can't jump from the 'call' trace event of a new frame"));
        }
        if event != ev::LINE {
            return Err(self.value_error("can only jump from a 'line' trace event"));
        }
        let plan = crate::jump::plan(self, &snap.code, snap.pc, line)?;
        if let Some(st) = self.sh.tr.map.get_mut(&r.key) {
            st.jump = Some(plan);
        }
        Ok(())
    }

    /// The frame object for the `k`-th entry of `py_frames` when it is a traced shared frame.
    pub(crate) fn traced_frame_at(&self, f: &PyFrame<'_>) -> Option<TKey> {
        let PyFrame::Shared(fi, th) = f else { return None };
        let idx = th.frames().position(|x| x.base == fi.base)?;
        let key = (*th as *const PyThread as usize, th.depth() - 1 - idx);
        self.sh.tr.map.contains_key(&key).then_some(key)
    }
}

/// The twin pc of legacy op `lpc`'s first instruction.
fn legacy_to_shared(p: &Proto<Interp>, lpc: usize) -> usize {
    (1..p.code.len()).find(|&pc| p.data.pcmap[pc] as usize >= lpc && p.is_start(pc)).unwrap_or(0)
}

impl Interp {
    /// `f_back` of traced frame `key`.
    pub(crate) fn traced_back(&mut self, key: TKey) -> Value {
        let k = self.py_frames().iter().position(|f| self.traced_frame_at(f) == Some(key));
        match k {
            Some(k) => self.py_frame_object(k + 1),
            None => Value::None,
        }
    }
}

impl Interp {
    /// A call of a callable that is not run in place, while tools listen: the call event, then
    /// the C return or C raise event of one that is not a Python function. Pushes the result.
    pub(super) fn native_monitored(
        &mut self,
        th: &mut PyThread,
        f: &Value,
        args: Vec<Value>,
        run: impl FnOnce(&mut Interp, &[Value]) -> R<Value>,
    ) -> Result<(), Value> {
        let (_, missing) = self.monitoring_sentinels();
        let (callable, arg0, is_python) = match f {
            Value::Obj(o) => match &o.kind {
                Kind::Method(func, this) => (func.clone(), this.clone(), matches!(func, Value::Obj(fo) if matches!(fo.kind, Kind::Function(_)))),
                Kind::Function(_) => (f.clone(), args.first().cloned().unwrap_or(missing), true),
                _ => (f.clone(), args.first().cloned().unwrap_or(missing), false),
            },
            _ => (f.clone(), args.first().cloned().unwrap_or(missing), false),
        };
        let key = top_key(th);
        let at = th.frames().next().filter(|fi| fi.proto.data.twin && self.sh.tr.map.contains_key(&key)).and_then(|fi| {
            let code = fi.proto.data.code.upgrade()?;
            let off = 2 * fi.proto.data.legacy_pc(fi.proto.insn_start(fi.pc.saturating_sub(1)));
            Some((code, off))
        });
        if let Some((code, off)) = &at {
            self.shared_event(key, ev::CALL, code, *off, vec![Value::Int(*off as i64), callable.clone(), arg0.clone()])?;
        }
        let r = run(self, &args);
        drop(args);
        match r {
            Ok(v) => {
                if let (Some((code, off)), false) = (&at, is_python) {
                    self.shared_event(key, ev::C_RETURN, code, *off, vec![Value::Int(*off as i64), callable, arg0])?;
                }
                th.push(v);
                self.after_native_call().map_err(Value::Obj)
            }
            Err(e) => {
                if let (Some((code, off)), false) = (&at, is_python) {
                    self.shared_event(key, ev::C_RAISE, code, *off, vec![Value::Int(*off as i64), callable, arg0])?;
                }
                Err(Value::Obj(e))
            }
        }
    }
}

impl Interp {
    /// Install a debugger (`lumen_vm::bytecode::debug`); code that runs from now on is registered
    /// with it as it is first called.
    pub fn attach_debugger(&mut self, d: Box<dyn debug::Debugger<Interp>>) {
        self.sh.debug.attach(d);
        super::DEBUGGED.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn detach_debugger(&mut self) -> Option<Box<dyn debug::Debugger<Interp>>> {
        super::DEBUGGED.store(false, std::sync::atomic::Ordering::Relaxed);
        debug::detach(self)
    }

    /// Tell the attached debugger about `code`'s prototype (`debug::loaded`), once.
    pub(super) fn debug_register(&mut self, code: &Rc<Code>) {
        if code.shared.seen.get() || !self.sh.debug.attached() {
            return;
        }
        code.shared.seen.set(true);
        if let Some(p) = CodeSlot::proto(code).cloned() {
            debug::loaded(self, &p);
        }
    }
}

/// A debugger attached through its `DebugSlot` directly (`lumen-dap`): code is registered as it
/// is first called while this is on.
pub fn set_debugged(on: bool) {
    super::DEBUGGED.store(on, std::sync::atomic::Ordering::Relaxed);
}
