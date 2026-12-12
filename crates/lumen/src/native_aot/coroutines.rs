//! Owner-local native continuations, shared with the promise and generator drivers.
use super::{NativeFrame, NativeProgram, STATUS_OK, STATUS_SUSPEND, STATUS_THROW};
use crate::coroutine::{Resume, Suspend};
use crate::interpreter::{Abrupt, Env, Interp};
use crate::value::Value;
use std::rc::Rc;

pub(crate) use crate::coroutine::Parked;

/// A native-code async body or generator: a [`lumen_vm::exec::Coroutine`] over its parked
/// frame.
pub struct NativeCoro {
    body: lumen_vm::exec::Coroutine<Box<NativeFrame>>,
    pub(crate) frame: crate::interpreter::stack_trace::ResumeFrame,
}

impl NativeCoro {
    pub(crate) fn prologue(&mut self, i: &mut Interp) -> Result<(), Abrupt> {
        let frame = self.body.frame_mut().expect("live native coroutine frame");
        let outcome = step(frame, i);
        let at_start = frame.parked == Parked::Start;
        if outcome.is_final() {
            self.body.finish();
        }
        match outcome {
            Suspend::Yield(_) if at_start => Ok(()),
            Suspend::Throw(error) => Err(Abrupt::Throw(error)),
            _ => Err(i.throw(
                "Error",
                "native generator prologue did not reach initial yield",
            )),
        }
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

impl lumen_vm::exec::Resumable<Interp, Value> for NativeCoro {
    fn resume(&mut self, i: &mut Interp, signal: Resume) -> Suspend {
        NativeCoro::resume(self, i, signal)
    }
    fn done(&self) -> bool {
        NativeCoro::done(self)
    }
    fn started(&self) -> bool {
        NativeCoro::started(self)
    }
}

impl lumen_vm::exec::Body<Interp, Value> for Box<NativeFrame> {
    fn deliver(&mut self, signal: Resume) -> lumen_vm::exec::Delivery<Value> {
        crate::coroutine::deliver(self.parked, signal, &mut self.stack)
    }

    fn run(&mut self, i: &mut Interp, pending_throw: Option<Value>) -> Suspend {
        if pending_throw.is_some() {
            self.pending_resume = pending_throw;
        }
        step(self, i)
    }
}

fn step(frame: &mut NativeFrame, i: &mut Interp) -> Suspend {
    frame.interp = i as *mut Interp;
    frame.tail_allowed = false;
    let flags = frame.program.metadata.functions[frame.function as usize].flags;
    let saved = (
        i.strict,
        i.tco_ok,
        i.in_field_init_code,
        i.in_async_gen_body,
    );
    i.strict = flags & 2 != 0;
    i.tco_ok = false;
    if flags & 1 == 0 {
        i.in_field_init_code = false;
    }
    i.in_async_gen_body = flags & (4 | 8) == (4 | 8);
    let status = super::execute_frame(frame);
    (
        i.strict,
        i.tco_ok,
        i.in_field_init_code,
        i.in_async_gen_body,
    ) = saved;
    let result = std::mem::replace(&mut frame.result, Value::Undefined);
    match status {
        STATUS_OK => Suspend::Done(result),
        STATUS_THROW => Suspend::Throw(std::mem::replace(&mut frame.exception, Value::Undefined)),
        STATUS_SUSPEND => match frame.parked {
            Parked::Await => Suspend::Await(result),
            _ => Suspend::Yield(result),
        },
        _ => Suspend::Throw(i.make_error("Error", "invalid native coroutine status")),
    }
}

pub(crate) fn call(
    i: &mut Interp,
    program: &Rc<NativeProgram>,
    index: u32,
    env: &Env,
    this: Value,
    args: &[Value],
) -> Result<Value, Abrupt> {
    let flags = program.metadata.functions[index as usize].flags;
    let mut state = super::prepare_frame(i, program, index, env, this, args)?;
    state.tail_allowed = false;
    let coroutine = NativeCoro {
        body: lumen_vm::exec::Coroutine::new(state),
        frame: Default::default(),
    };
    i.call_native_coroutine(coroutine, flags)
}
