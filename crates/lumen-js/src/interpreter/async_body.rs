//! Async function calls whose body Lumen IR wrote, driven by an `IrCoro` instead of an OS-thread
//! coroutine.
use super::{Abrupt, Env, Interp};
use crate::ast::Function;
use crate::value::{Gc, Value};
use std::rc::Rc;

impl Interp {
    /// A call of the async function `fn_obj` whose body Lumen IR wrote: the body runs to its first
    /// suspension, and the promise of the call settles when it finishes.
    pub(super) fn call_ir_async(
        &mut self,
        func: &Rc<Function>,
        body: Rc<lumen_vm::bytecode::Closure<crate::bytecode::JsLang>>,
        closure: &Env,
        this: &Value,
        args: &[Value],
        fn_obj: &Gc,
    ) -> Result<Value, Abrupt> {
        let this_val = self.bind_compiled_this_flags(func.is_strict, body.proto.data.chunk(), this.clone(), false);
        let saved_field_init = self.in_field_init_code;
        let saved_agb = self.in_async_gen_body;
        if !func.is_arrow {
            self.in_field_init_code = false;
        }
        self.in_async_gen_body = false;
        let fused = self.take_await_call(fn_obj) && self.promise_hooks.is_none();
        let early = self.promise_hooks.is_some().then(|| self.new_promise());
        use crate::coroutine::Suspend;
        let (coro, suspend) = match crate::ir::suspend::IrCoro::new(self, body, closure.clone(), this_val, args, (&**func).into()) {
            Ok(coro) => {
                let mut coro = crate::coroutine::Coroutine::Ir(Box::new(coro));
                let suspend = coro.resume(self, crate::coroutine::Resume::Next(Value::Undefined));
                (Some(coro), suspend)
            }
            Err(Abrupt::Throw(e)) => (None, Suspend::Throw(e)),
            Err(other) => {
                self.in_field_init_code = saved_field_init;
                self.in_async_gen_body = saved_agb;
                return Err(other);
            }
        };
        self.in_field_init_code = saved_field_init;
        self.in_async_gen_body = saved_agb;
        if fused {
            if let Suspend::Done(v) = &suspend {
                if !matches!(v, Value::Obj(_)) && self.fresh_promise_ctor_get_is_silent() {
                    return Ok(v.clone());
                }
            }
        }
        let promise = match early {
            Some(p) => p,
            None => self.new_promise(),
        };
        match (suspend, coro) {
            (Suspend::Await(awaited), Some(mut coro)) => {
                coro.set_frame(self.resume_frame_for(func, false));
                self.park_async_coro(&promise, coro);
                if let Err(e) = self.await_subscribe(awaited, &promise) {
                    self.drive_async(promise.clone(), crate::coroutine::Resume::Throw(e));
                }
            }
            (Suspend::Yield(v) | Suspend::Done(v) | Suspend::Await(v), _) => self.resolve_promise(&promise, v),
            (Suspend::Throw(e), _) => self.reject_promise(&promise, e),
        }
        Ok(promise)
    }
}
