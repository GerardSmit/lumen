//! Generator calls (sync and async) whose body Lumen IR wrote: the generator object is driven by an
//! `IrCoro` instead of an OS-thread coroutine.
use super::{Abrupt, Env, Interp};
use crate::ast::Function;
use crate::value::{Gc, Value};
use std::rc::Rc;

impl Interp {
    /// Rebuild the private iterator of a loop at a guard exit. The register
    /// image is consumed by prepare_closure, before anything can enter the body.
    #[cfg(feature = "jit")]
    pub(crate) fn parked_generator(&mut self, callee: &Value, prototype: &Value, pc: usize, regs: &[Value]) -> Value {
        let object = callee.as_obj().expect("a suspended call");
        let (func, env) = {
            let o = object.borrow();
            let crate::value::Callable::User(u) = &o.call else { unreachable!("a suspended function") };
            (u.func.clone(), u.env.clone())
        };
        let body = crate::bytecode::shared::FnBody::Of(object.clone());
        self.vm_shared.parked = Some((pc, regs.to_vec()));
        let Ok(mut c) = crate::ir::suspend::IrCoro::new(self, body, callee.clone(), env, Value::Undefined, &[], (&*func).into()) else {
            unreachable!("restoring a frame cannot enter user code")
        };
        if pc != 0 {
            // Put the driver in suspendedYield. The thread gives back the
            // already parked yield without dispatching even one instruction.
            let yielded = c.resume(self, crate::coroutine::Resume::Next(Value::Undefined));
            debug_assert!(matches!(yielded, lumen_vm::exec::Suspend::Yield(_)));
        }
        let mut coro = crate::coroutine::Coroutine::Ir(Box::new(c));
        coro.set_frame(self.resume_frame_for(&func, false));
        self.make_generator(false, Some(prototype.clone()), coro)
    }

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
        Ok(self.make_generator(func.is_async, gen_proto, coro))
    }
}
