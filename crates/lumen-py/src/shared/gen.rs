//! Generators, coroutines and async generators on the shared loop. The body is a parked
//! [`PyThread`] whose base frame runs the generator's closure; it lives in the `sh` field of the
//! generator's [`Frame`], which otherwise only describes the code, globals and function
//! (`gi_code`, `__qualname__`, the collector's edges). `yield` is the `YIELD` extension op and
//! `yield from` / `await` the `YIELD_FROM` op (see `translate`), both suspending the thread
//! through `ExtFlow::Suspend`; the driver (`gen_send`, `gen_throw`, `gen_close` and everything
//! built on them) resumes it with `lumen_vm::bytecode::run`.

use lumen_vm::bytecode::{run, Exit};
use lumen_vm::exec::Suspend;

use super::ext::YIELD_FROM;
use super::{PyClosure, PyThread};
use crate::object::*;
use crate::vm::{Frame, GenResult, Interp};

impl Interp {
    /// A call of generator function `fo` (closure `cl`): bind the arguments and park the body.
    pub(super) fn make_shared_generator(&mut self, fo: &Obj, func: &Function, cl: *const PyClosure, args: Vec<Value>, kw: Vec<(Obj, Value)>) -> R<Value> {
        // SAFETY: the function object, which the caller holds, owns the closure.
        let np = unsafe { (&(*cl).proto).nparams as usize };
        let code = func.code.borrow().clone();
        let mut frame = self.new_frame(code.clone(), func.globals.clone(), None, Some(fo.clone()), &[]);
        frame.cells.clear();
        let nl = frame.locals.len();
        frame.locals.resize(nl.max(np), None);
        self.bind_into(func, &code, args, kw, &mut frame.locals)?;
        let params: Vec<Value> = frame.locals.drain(..np).map(Option::unwrap_or_default).collect();
        frame.locals.clear();
        frame.locals.resize(nl, None);
        let mut th = Box::<PyThread>::default();
        th.set_yieldable(true);
        // SAFETY: the generator's frame keeps the function, which owns the closure, for as long
        // as the thread has frames.
        if let Err(e) = unsafe { th.prepare_closure(self, cl, Value::default(), params.into_iter()) } {
            return Err(match e {
                Value::Obj(o) => o,
                _ => self.new_exc_str("SystemError", "a non-exception was raised"),
            });
        }
        frame.sh = Some(th);
        Ok(self.make_generator(frame))
    }

    /// Run the shared body of generator `g` (its frame moved out by `begin`): deliver `send`
    /// or raise `throw` at the suspension point, then park the frame or finish the generator.
    pub(crate) fn resume_shared(&mut self, g: &Obj, mut frame: Box<Frame>, send: Option<Value>, throw: Option<Obj>) -> R<GenResult> {
        let Kind::Generator(gd) = &g.kind else { unreachable!() };
        let tp: *mut PyThread = &mut **frame.sh.as_mut().expect("a shared generator body");
        // SAFETY: the thread is boxed in `frame`, which lives until this call parks or drops it
        // (moving the box does not move the thread).
        let th = unsafe { &mut *tp };
        if let Some(v) = send {
            th.deliver_resume(std::slice::from_ref(&v));
        }
        let depth = self.py_depth();
        if depth >= self.recursion_limit || lumen_common::stack::exhausted() {
            gd.end();
            drop(frame);
            return Err(self.new_exc_str("RecursionError", "maximum recursion depth exceeded"));
        }
        th.set_max_depth((self.recursion_limit - depth) as u32);
        self.push_seg(tp, &**g as *const Object);
        if self.mon.active && th.parked_pc() != Some(0) {
            let event = if throw.is_some() { crate::trace::ev::PY_THROW } else { crate::trace::ev::PY_RESUME };
            if let Err(e) = self.shared_gen_event(th, event, None) {
                self.pop_seg();
                gd.park(frame);
                return Err(e);
            }
        }
        let r = self.with_handled_of(&mut frame, |it| run(it, th, throw.map(Value::Obj)));
        if self.mon.active {
            if let Ok(Exit::Suspend(Suspend::Yield(v))) = &r {
                let v = v.clone();
                let _ = self.shared_gen_event(th, crate::trace::ev::PY_YIELD, Some(v));
            }
        }
        self.pop_seg();
        let out = match r {
            Ok(Exit::Suspend(Suspend::Yield(v) | Suspend::Await(v))) => {
                gd.park(frame);
                Ok(GenResult::Yield(v))
            }
            Ok(Exit::Suspend(_)) => unreachable!("Python bodies suspend only by yielding"),
            Ok(Exit::Return(n)) => {
                let top = th.top();
                let v = if n == 0 { Value::None } else { th.slot(top - n).clone() };
                gd.end();
                drop(frame);
                Ok(GenResult::Return(v))
            }
            Err(e) => {
                gd.end();
                drop(frame);
                let e = match e {
                    Value::Obj(o) => o,
                    _ => self.new_exc_str("SystemError", "a non-exception was raised"),
                };
                Err(self.gen_escape(gd.kind, e))
            }
        };
        self.drain_pending();
        out
    }

    /// Run `f`, with the exception that the generator body `frame` handles as the one that is handled.
    fn with_handled_of<T>(&mut self, frame: &mut Frame, f: impl FnOnce(&mut Interp) -> T) -> T {
        let outside = std::mem::replace(&mut self.handled, frame.handled.take());
        let further_outside = self.handled_outside.take();
        self.handled_outside = outside.clone().or_else(|| further_outside.clone());
        let result = f(self);
        frame.handled = std::mem::replace(&mut self.handled, outside);
        self.handled_outside = further_outside;
        result
    }

    /// `throw(exc)` into a started shared generator: a body parked in `yield from` / `await`
    /// throws into its subiterator first (`close` for `GeneratorExit`), as CPython does.
    pub(crate) fn throw_shared(&mut self, g: &Obj, mut frame: Box<Frame>, exc: Obj) -> R<GenResult> {
        let Kind::Generator(gd) = &g.kind else { unreachable!() };
        let th = frame.sh.as_deref().expect("a shared generator body");
        let Some((a, exit)) = yield_from_at(th) else {
            return self.resume_shared(g, frame, None, Some(exc));
        };
        let base = th.frames().next().map_or(0, |f| f.base);
        let sub = th.slot(base + a).clone();
        let is_close = self.exc_is(&exc, "GeneratorExit");
        match self.with_handled_of(&mut frame, |it| it.throw_into_iter(&sub, exc, is_close)) {
            Ok(GenResult::Yield(y)) => {
                gd.park(frame);
                Ok(GenResult::Yield(y))
            }
            Ok(GenResult::Return(v)) => {
                let th = frame.sh.as_deref_mut().expect("a shared generator body");
                if let Some(r) = th.frame_reg_mut(0, a + 1) {
                    *r = Value::Unbound;
                }
                if let Some(r) = th.frame_reg_mut(0, a) {
                    *r = v;
                }
                th.set_parked_pc(exit);
                self.resume_shared(g, frame, None, None)
            }
            Err(e) => self.resume_shared(g, frame, None, Some(e)),
        }
    }

    /// The frame of a shared generator body as a snapshot (parked: from its thread; running:
    /// from the stack of running frames).
    pub fn shared_gen_frame_object(&mut self, g: &Obj, parked: Option<&Frame>) -> Option<Value> {
        if let Some(f) = parked {
            let th = f.sh.as_deref()?;
            let fi = th.frames().last()?;
            let mut snap = self.shared_snapshot(&fi, th)?;
            if th.parked_pc() == Some(0) {
                snap.pc = 0;
            }
            return Some(self.snapshot_frame_object(snap, None));
        }
        let gp = &**g as *const Object;
        let seg = *self.sh.segs.iter().rev().find(|s| s.gen == gp)?;
        let k = self.py_frames().iter().rposition(|f| std::ptr::eq(f.1, seg.th))?;
        Some(self.py_frame_object(k))
    }
}

/// Where a parked body waits in a `yield from`: the iterator register and the exit pc.
fn yield_from_at(th: &PyThread) -> Option<(usize, usize)> {
    let pc = th.parked_pc()?;
    let f = th.frames().next()?;
    let start = f.proto.insn_start(pc.checked_sub(1)?);
    let insn = f.proto.insn(start)?;
    (insn.opcode() == YIELD_FROM && start + insn.len as usize == pc).then(|| (insn.a(), insn.aux as usize))
}
