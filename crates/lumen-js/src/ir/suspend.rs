//! Generators and asynchronous functions whose bodies Lumen IR wrote. The body runs on a thread of
//! the shared loop of its own, which parks at each `yield` and `await` and continues where it
//! stopped when the generator or the promise resumes it.
use std::rc::Rc;

use lumen_vm::bytecode::{Closure, Insn, Op as B, Proto};
use lumen_vm::exec::{Body, Delivery};

use super::runtime::code;
use crate::bytecode::shared::{enter_root, leave_root, take_abrupt, JsLang, JsThread};
use crate::coroutine::{Resume, Suspend};
use crate::interpreter::stack_trace::ResumeFrame;
use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::{Callable, Object, PackedValue, Value};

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
    th: JsThread,
    /// The function the thread runs. The thread's frame points at it.
    closure: Rc<Closure<JsLang>>,
    env: Env,
    strict: bool,
    /// An async generator: the value a `return()` sends it at a `yield` is awaited first.
    unwraps: bool,
    /// The body is parked at a `yield`, not at an `await`.
    yielded: bool,
    /// The value of a `return()` is awaited.
    returning: bool,
}

/// The completion of a thrown value: a `Value::Empty` stands for the one the shared loop kept.
fn thrown(i: &mut Interp, v: Value) -> Abrupt {
    match v {
        Value::Empty => take_abrupt(i).unwrap_or(Abrupt::Throw(Value::Undefined)),
        v => Abrupt::Throw(v),
    }
}

impl IrCoro {
    /// A body over `closure` with its arguments in place, parked before its first instruction.
    pub(crate) fn new(
        i: &mut Interp,
        closure: Rc<Closure<JsLang>>,
        env: Env,
        this: Value,
        args: &[Value],
        kind: Kind,
    ) -> Result<IrCoro, Abrupt> {
        let chunk = closure.proto.data.chunk();
        let mut slots = Vec::with_capacity(chunk.n_slots + 1);
        crate::bytecode::body_slots(i, chunk, args, &mut slots);
        slots.push(this);
        let mut th = JsThread::default();
        th.set_yieldable(true);
        // SAFETY: the body keeps `closure` for as long as the thread has frames.
        let r = unsafe { th.prepare_closure(JsLang::of(i), Rc::as_ptr(&closure), slots.into_iter()) };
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
            }),
            frame: ResumeFrame::default(),
        })
    }

    pub(crate) fn resume(&mut self, i: &mut Interp, signal: Resume) -> Suspend {
        self.body.resume(i, signal)
    }

    pub(crate) fn done(&self) -> bool {
        self.body.done()
    }

    pub(crate) fn started(&self) -> bool {
        self.body.started()
    }
}

impl IrBody {
    /// The instruction the body is parked at, and where it starts.
    fn parked(&self) -> Option<(usize, Insn)> {
        let after = self.th.parked_pc()?;
        let proto = &self.closure.proto;
        let start = proto.insn_start(after.checked_sub(1)?);
        Some((start, proto.insn(start)?))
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
                let marker = returning(&mut self.th, &self.closure.proto, v);
                Delivery::Run { pending_throw: Some(marker) }
            }
            other => <JsThread as Body<JsLang, Value>>::deliver(&mut self.th, other),
        }
    }

    fn run(&mut self, i: &mut Interp, pending_throw: Option<Value>) -> Suspend {
        let saved_strict = std::mem::replace(&mut i.strict, self.strict);
        let saved_tco = std::mem::replace(&mut i.tco_ok, false);
        let saved_target = std::mem::replace(&mut i.new_target, Value::Undefined);
        enter_root(i, self.closure.proto.data.chunk(), self.env.clone());
        let s = <JsThread as Body<JsLang, Value>>::run(&mut self.th, JsLang::of(i), pending_throw);
        leave_root(i);
        i.strict = saved_strict;
        i.tco_ok = saved_tco;
        i.new_target = saved_target;
        self.yielded = matches!(s, Suspend::Yield(_));
        match s {
            Suspend::Throw(v) => match thrown(i, v) {
                Abrupt::Throw(e) => match returned(&e) {
                    Some(v) => Suspend::Done(v),
                    None => Suspend::Throw(e),
                },
                _ => Suspend::Done(Value::Undefined),
            },
            other => other,
        }
    }

    fn release(self, i: &mut Interp) {
        <JsThread as Body<JsLang, Value>>::release(self.th, JsLang::of(i));
    }
}

/// Finish the parked or running body with `value`, as `return(value)` of a generator does: only the
/// handlers that also run when a suspended function is closed stay, and the value that this
/// returns is thrown through them. The body completes with `value` when it arrives at the top.
pub(crate) fn returning(th: &mut JsThread, proto: &Proto<JsLang>, value: Value) -> Value {
    if let (Some(ir), Some((_, base))) = (proto.data.ir.as_ref(), th.frame_func_base()) {
        let own = th.top_handlers();
        let all = th.handler_stack();
        let kept: Vec<(usize, usize)> = all[all.len() - own..]
            .iter()
            .filter(|h| ir.cleanup.contains(&(h.catch_pc as u32)))
            .map(|h| (h.catch_pc, h.stack_depth - base))
            .collect();
        th.reset_top_handlers(0, &kept);
    }
    let marker = Object::new_bare(None);
    marker.borrow_mut().call = Callable::Cell(PackedValue::pack(value));
    Value::Obj(marker)
}

/// The value that [`returning`] carries, when `v` is its marker.
pub(crate) fn returned(v: &Value) -> Option<Value> {
    let Value::Obj(o) = v else { return None };
    let b = o.borrow();
    match &b.call {
        Callable::Cell(packed) => Some(packed.unpack()),
        _ => None,
    }
}
