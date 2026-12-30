//! Generators and asynchronous functions whose bodies Lumen IR wrote. The body runs on a thread of
//! the shared loop of its own, which parks at each `yield` and `await` and continues where it
//! stopped when the generator or the promise resumes it.
use lumen_vm::bytecode::{go_on, Insn, Op as B, Went};
use lumen_vm::exec::{Body, Delivery};

use super::runtime::code;
use crate::bytecode::shared::{body_ended, body_thread, enter_root_in, leave_root, take_abrupt, FnBody, JsLang, JsThread};
use crate::coroutine::{Resume, Suspend};
use crate::interpreter::stack_trace::ResumeFrame;
use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::{Callable, Object, Value};

/// The driver side of a suspended body, as [`crate::coroutine::Coroutine`] holds it.
pub struct IrCoro {
    body: lumen_vm::exec::Coroutine<IrBody>,
    /// The stack-trace frame each resume runs under.
    pub(crate) frame: ResumeFrame,
}

/// What the driver of a suspended body has to know about its source.
#[derive(Clone, Copy)]
pub(crate) struct Kind {
    pub strict: bool,
    pub async_generator: bool,
}

impl From<&crate::ast::Function> for Kind {
    fn from(f: &crate::ast::Function) -> Kind {
        Kind { strict: f.is_strict, async_generator: f.is_async && f.is_generator }
    }
}

/// The parked frame of an [`IrCoro`].
struct IrBody {
    th: Box<JsThread>,
    /// The function the thread runs. The thread's frame points at it.
    closure: FnBody,
    env: Env,
    strict: bool,
    /// An async generator: the value a `return()` sends it at a `yield` is awaited first.
    unwraps: bool,
    /// The body is parked at a `yield`, not at an `await`.
    yielded: bool,
    /// The value of a `return()` is awaited.
    returning: bool,
    /// Where it was parked last, and the instruction there with its start.
    last: Option<(usize, (usize, Insn))>,
}

/// The completion of a thrown value: a `Value::Empty` stands for the one the shared loop kept.
fn thrown(i: &mut Interp, v: Value) -> Abrupt {
    match v {
        Value::Empty => take_abrupt(i).unwrap_or(Abrupt::Throw(Value::Undefined)),
        v => Abrupt::Throw(v),
    }
}

impl IrCoro {
    /// A body over `closure`, the code of `callee`, with its arguments in place, parked before its first
    /// instruction.
    pub(crate) fn new(
        i: &mut Interp,
        closure: FnBody,
        callee: Value,
        env: Env,
        this: Value,
        args: &[Value],
        kind: Kind,
    ) -> Result<IrCoro, Abrupt> {
        let chunk = closure.proto.data.chunk();
        let mut slots = Vec::with_capacity(chunk.n_slots + 1);
        crate::bytecode::body_slots(i, chunk, args, &mut slots);
        slots.push(this);
        let mut th = body_thread(i);
        // SAFETY: the body keeps `closure` for as long as the thread has frames.
        let r = unsafe { th.prepare_closure(JsLang::of(i), &raw const *closure, callee, slots.into_iter()) };
        if let Err(v) = r {
            return Err(thrown(i, v));
        }
        Ok(IrCoro {
            body: lumen_vm::exec::Coroutine::new(IrBody {
                th,
                closure,
                env,
                strict: kind.strict,
                unwraps: kind.async_generator,
                yielded: false,
                returning: false,
                last: None,
            }),
            frame: ResumeFrame::default(),
        })
    }

    pub(crate) fn resume(&mut self, i: &mut Interp, signal: Resume) -> Suspend {
        self.body.resume(i, signal)
    }

    /// [`IrCoro::resume`] with `next(v)` where the body goes on in the most usual way: what came of it is in
    /// `v` then. `None`, with nothing done, for another.
    pub(crate) fn go_on(&mut self, i: &mut Interp, v: &mut Value) -> Option<Went> {
        let f = self.body.frame_mut()?;
        if f.unwraps || f.returning {
            return None;
        }
        let (start, insn) = f.parked()?;
        if insn.op() == Some(B::Yield) || insn.opcode() == code::AWAIT {
            return self.body.again(i, |i, f| f.go_on(i, v));
        }
        if insn.opcode() != code::DELEGATE {
            return None;
        }
        // The generator that it goes over gives its values to whoever resumes this one, without a round of
        // `yield*` for each.
        let record = f.th.frame_reg_mut(0, insn.b())?;
        let [iterator, next, _] = super::runtime::record(record)?;
        let went = crate::builtins::go_on(i, &iterator, &next, v)?;
        if went == Went::Yielded {
            return Some(went);
        }
        self.body.again(i, |i, f| {
            let Went::Returned = went else {
                f.th.deliver_resume(&[]);
                return f.went(i, Some(std::mem::take(v)), v);
            };
            if let Some(r) = f.th.frame_reg_mut(0, insn.b()) {
                super::runtime::set_state(r, Value::Num(super::runtime::ENDED));
            }
            if let Some(r) = f.th.frame_reg_mut(0, insn.a()) {
                *r = std::mem::take(v);
            }
            f.th.set_parked_pc(start);
            f.went(i, None, v)
        })
    }

    pub(crate) fn done(&self) -> bool {
        self.body.done()
    }

    pub(crate) fn started(&self) -> bool {
        self.body.started()
    }
}

impl IrBody {
    /// `run` with what the interpreter keeps for the function that runs set for the body.
    #[inline]
    fn within<R>(&mut self, i: &mut Interp, run: impl FnOnce(&mut Interp, &mut JsThread) -> R) -> R {
        let saved_strict = std::mem::replace(&mut i.strict, self.strict);
        let saved_tco = std::mem::replace(&mut i.tco_ok, false);
        let saved_target = std::mem::replace(&mut i.new_target, Value::Undefined);
        // SAFETY: the body keeps its environment.
        unsafe { enter_root_in(i, self.closure.proto.data.chunk(), &self.env) };
        let r = run(i, &mut self.th);
        leave_root(i);
        i.strict = saved_strict;
        i.tco_ok = saved_tco;
        i.new_target = saved_target;
        r
    }

    /// [`IrCoro::go_on`], where the parked instruction takes `v`; and whether the body ended.
    fn go_on(&mut self, i: &mut Interp, v: &mut Value) -> (Went, bool) {
        let went = self.within(i, |i, th| go_on(JsLang::of(i), th, v));
        self.ended(i, went, v)
    }

    /// [`IrBody::go_on`] with nothing to take but, if there is one, what is thrown there.
    fn went(&mut self, i: &mut Interp, pending_throw: Option<Value>, v: &mut Value) -> (Went, bool) {
        let s = self.within(i, |i, th| <JsThread as Body<JsLang, Value>>::run(th, JsLang::of(i), pending_throw));
        let (first, went) = match s {
            Suspend::Yield(x) => (x, Went::Yielded),
            Suspend::Await(x) => (x, Went::Awaits),
            Suspend::Done(x) => (x, Went::Returned),
            Suspend::Throw(x) => (x, Went::Threw),
        };
        *v = first;
        self.ended(i, went, v)
    }

    #[inline]
    fn ended(&mut self, i: &mut Interp, mut went: Went, v: &mut Value) -> (Went, bool) {
        self.yielded = went == Went::Yielded;
        if went == Went::Threw {
            (*v, went) = match thrown(i, std::mem::take(v)) {
                Abrupt::Throw(e) => match returned(&e) {
                    Some(v) => (v, Went::Returned),
                    None => (e, Went::Threw),
                },
                _ => (Value::Undefined, Went::Returned),
            };
        }
        (went, matches!(went, Went::Returned | Went::Threw))
    }

    /// The instruction the body is parked at, and where it starts.
    fn parked(&mut self) -> Option<(usize, Insn)> {
        let after = self.th.parked_pc()?;
        if let Some((_, found)) = self.last.filter(|l| l.0 == after) {
            return Some(found);
        }
        let proto = &self.closure.proto;
        let start = proto.insn_start(after.checked_sub(1)?);
        let found = (start, proto.insn(start)?);
        self.last = Some((after, found));
        Some(found)
    }
}

impl Body<Interp, Value> for IrBody {
    fn deliver(&mut self, signal: Resume) -> Delivery<Value> {
        let signal = match signal {
            Resume::Return(v) if self.unwraps && self.yielded => {
                (self.yielded, self.returning) = (false, true);
                return Delivery::Finish(Suspend::Await(v));
            }
            Resume::Next(v) if std::mem::take(&mut self.returning) => Resume::Return(v),
            signal => signal,
        };
        self.returning = false;
        let Some((start, insn)) = self.parked() else {
            return Delivery::Finish(Suspend::Done(Value::Undefined));
        };
        if insn.opcode() == code::DELEGATE_ASYNC {
            if let Some(record) = self.th.frame_reg_mut(0, insn.b()) {
                let state = super::runtime::record(record).map(|[_, _, state]| state).unwrap_or_default();
                let (state, sent) = crate::bytecode::generator::resumed(&state, signal);
                super::runtime::set_state(record, state);
                if let Some(r) = self.th.frame_reg_mut(0, insn.a()) {
                    *r = sent;
                }
            }
            self.th.set_parked_pc(start);
            return Delivery::Run { pending_throw: None };
        }
        if insn.opcode() == code::DELEGATE {
            // `yield*` runs its round again with what was sent and how.
            let (mode, sent) = match signal {
                Resume::Next(v) => (0.0, v),
                Resume::Throw(e) => (1.0, e),
                Resume::Return(v) => (2.0, v),
            };
            if let Some(r) = self.th.frame_reg_mut(0, insn.a()) {
                *r = sent;
            }
            if let Some(record) = self.th.frame_reg_mut(0, insn.b()) {
                super::runtime::set_state(record, Value::Num(mode));
            }
            self.th.set_parked_pc(start);
            return Delivery::Run { pending_throw: None };
        }
        match signal {
            Resume::Return(v) if insn.op() == Some(B::Yield) => {
                self.th.deliver_resume(&[]);
                Delivery::Run { pending_throw: Some(closing(v)) }
            }
            other => <JsThread as Body<JsLang, Value>>::deliver(&mut self.th, other),
        }
    }

    fn run(&mut self, i: &mut Interp, pending_throw: Option<Value>) -> Suspend {
        let mut v = Value::Undefined;
        match self.went(i, pending_throw, &mut v).0 {
            Went::Yielded => Suspend::Yield(v),
            Went::Awaits => Suspend::Await(v),
            Went::Returned => Suspend::Done(v),
            Went::Threw => Suspend::Throw(v),
        }
    }

    fn release(self, i: &mut Interp) {
        body_ended(i, self.th);
    }
}

#[cfg(feature = "embed")]
pub(crate) use saved::ParkedCoro;

/// Suspended bodies in a saved state.
#[cfg(feature = "embed")]
mod saved {
    use std::ptr::NonNull;

    use lumen_vm::bytecode::saved::Parked;
    use lumen_vm::exec::{Coroutine, State};

    use super::{IrBody, IrCoro};
    use crate::bytecode::shared::{body_of, FnBody, JsLang};
    use crate::interpreter::stack_trace::ResumeFrame;
    use crate::interpreter::Env;
    use crate::saved::{Loader, Reader, Saver, Writer};

    const CREATED: u8 = 0;
    const SUSPENDED: u8 = 1;
    const ENDED: u8 = 2;

    impl IrCoro {
        pub(crate) fn save(&self, s: &mut Saver<'_>, w: &mut Writer) -> Result<(), String> {
            let (state, body) = match self.body.state() {
                State::Created(body) => (CREATED, Some(body)),
                State::Suspended(body) => (SUSPENDED, Some(body)),
                State::Done => (ENDED, None),
                State::Running => return Err("it runs".into()),
            };
            w.u8(state);
            let (function, skip_first) = match &self.frame {
                ResumeFrame::Fn { f, skip_first } => (f.upgrade(), *skip_first),
                ResumeFrame::None => (None, false),
                ResumeFrame::Script(_) => return Err("it is the body of a module".into()),
            };
            s.maybe(w, function.as_ref());
            w.bool(skip_first);
            let Some(body) = body else { return Ok(()) };
            match &body.closure {
                FnBody::Of(g) => s.maybe(w, Some(g)),
                FnBody::Own(closure) => {
                    s.maybe(w, None);
                    s.closure(w, closure)?;
                }
            }
            s.env(w, Some(&body.env));
            for flag in [body.strict, body.unwraps, body.yielded, body.returning] {
                w.bool(flag);
            }
            let closure = NonNull::from(&*body.closure);
            body.th.save(w, s, |_| Some(closure))
        }
    }

    /// A body that was read, which can only be put together when all functions are there.
    pub(crate) struct ParkedCoro {
        state: u8,
        frame: ResumeFrame,
        body: Option<ParkedBody>,
    }

    struct ParkedBody {
        th: Parked<JsLang>,
        closure: FnBody,
        env: Env,
        flags: [bool; 4],
    }

    impl ParkedCoro {
        pub(crate) fn read(l: &mut Loader<'_>, r: &mut Reader<'_>) -> Result<ParkedCoro, String> {
            let state = r.u8()?;
            let (function, skip_first) = (l.maybe(r)?, r.bool()?);
            let frame = function.map_or(ResumeFrame::None, |f| ResumeFrame::Fn { f: crate::value::Gc::downgrade(&f), skip_first });
            let body = match state {
                ENDED => None,
                CREATED | SUSPENDED => {
                    let closure = match l.maybe(r)? {
                        Some(g) => FnBody::Of(g),
                        None => FnBody::Own(Box::new(l.closure(r)?)),
                    };
                    let env = l.env(r)?.ok_or("a body without a scope")?;
                    let flags = [r.bool()?, r.bool()?, r.bool()?, r.bool()?];
                    Some(ParkedBody { th: Parked::read(r, l)?, closure, env, flags })
                }
                _ => return Err("a body in an unknown state".into()),
            };
            Ok(ParkedCoro { state, frame, body })
        }

        pub(crate) fn coroutine(self) -> Result<IrCoro, String> {
            let Some(body) = self.body else {
                return Ok(IrCoro { body: Coroutine::finished(), frame: self.frame });
            };
            let closure = match body.closure {
                FnBody::Of(g) => body_of(&g).ok_or("a body without a function")?,
                own => own,
            };
            let at = NonNull::from(&*closure);
            let th = Box::new(body.th.thread(|_| Some(at))?);
            let [strict, unwraps, yielded, returning] = body.flags;
            let parked = IrBody { th, closure, env: body.env, strict, unwraps, yielded, returning, last: None };
            let body = if self.state == CREATED {
                Coroutine::new(parked)
            } else {
                let mut body = Coroutine::finished();
                body.park(parked);
                body
            };
            Ok(IrCoro { body, frame: self.frame })
        }
    }
}

/// What a body throws where it stopped to finish with `value`, as `return(value)` of a generator does. It
/// only reaches the handlers that also run when a suspended function is closed. The body completes with
/// `value` when it arrives at the top.
pub(crate) fn closing(value: Value) -> Value {
    Value::Obj(Object::new_cell(value))
}

pub(crate) fn is_closing(v: &Value) -> bool {
    matches!(v, Value::Obj(o) if matches!(o.borrow().call, Callable::Cell(_)))
}

/// The value that the body is to finish with, when `v` is what [`closing`] gives.
pub(crate) fn returned(v: &Value) -> Option<Value> {
    let Value::Obj(o) = v else { return None };
    let b = o.borrow();
    match &b.call {
        Callable::Cell(packed) => Some(packed.unpack()),
        _ => None,
    }
}
