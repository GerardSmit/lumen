//! Generator calls (sync and async) whose body Lumen IR wrote: the generator object is driven by an
//! `IrCoro` instead of an OS-thread coroutine.
use super::{Abrupt, Env, Interp};
use crate::ast::Function;
use crate::value::{Gc, Value};
use std::rc::Rc;

impl Interp {
    /// A call of the (possibly async) generator function `fn_obj` whose body Lumen IR wrote: the
    /// generator object, over a coroutine parked before the first instruction of the body.
    pub(super) fn call_ir_generator(
        &mut self,
        func: &Rc<Function>,
        body: crate::bytecode::shared::FnBody,
        closure: &Env,
        this: &Value,
        args: &[Value],
        fn_obj: &Gc,
    ) -> Result<Value, Abrupt> {
        let this_val = self.bind_compiled_this_flags(func.is_strict, body.proto.data.chunk(), this.clone(), false);
        let body_flags = body.proto.data.fn_flags.get();
        let coro = crate::ir::suspend::IrCoro::new(self, body, Value::Obj(fn_obj.clone()), closure.clone(), this_val, args, (&**func).into())?;
        let mut coro = crate::coroutine::Coroutine::Ir(Box::new(coro));
        coro.set_frame(self.resume_frame_for(func, false));
        if body_flags & crate::bytecode::shared::FN_PRIMED != 0 {
            if let lumen_vm::exec::Suspend::Throw(e) = coro.resume(self, crate::coroutine::Resume::Next(Value::Undefined)) {
                return Err(Abrupt::Throw(e));
            }
        }
        let gen_proto = fn_obj.borrow().props.get("prototype").map(|p| p.value());
        let obj = self.make_generator(func.is_async, gen_proto);
        if let Value::Obj(o) = &obj {
            self.gc_pin(o);
            self.generators.insert(Gc::as_ptr(o) as usize, coro);
            if func.is_async {
                self.async_gens.insert(Gc::as_ptr(o) as usize);
            }
        }
        Ok(obj)
    }
}
