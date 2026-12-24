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
        body: crate::bytecode::shared::FnBody,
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
        let callee = Value::Obj(fn_obj.clone());
        let (coro, suspend) = match crate::ir::suspend::IrCoro::new(self, body, callee, closure.clone(), this_val, args, (&**func).into()) {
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
                    #[cfg(test)]
                    self.lang.promise.fused_calls.set(self.lang.promise.fused_calls.get() + 1);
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

#[cfg(test)]
mod tests {
    use crate::Engine;

    /// Run `body` in an async function; the text it leaves in `out` and the calls that needed no promise.
    fn run(body: &str) -> (String, u32) {
        let mut engine = Engine::new();
        let source = format!(
            "var out = [];
             async function f(x) {{ return x; }}
             async function later(x) {{ await null; return x; }}
             async function boxed(x) {{ return {{ x }}; }}
             async function fails(x) {{ throw x; }}
             (async () => {{ {body} }})().catch((e) => out.push('failed ' + e));"
        );
        engine.eval(&source, false).expect("parse");
        let out = match engine.eval("out.join()", false).expect("parse") {
            crate::Completion::Value(v) => v,
            crate::Completion::Throw { name, message } => panic!("{name}: {message}"),
        };
        (out, engine.interp.lang.promise.fused_calls.get())
    }

    #[test]
    fn an_awaited_call_that_finishes_needs_no_promise() {
        assert_eq!(run("for (let i = 0; i < 100; i++) out.length = await f(i);"), (",".repeat(98), 100));
        assert_eq!(run("const o = { f }; out.push(await o.f(1), await f(await f(2)));"), ("1,2".into(), 3));
    }

    #[test]
    fn a_promise_that_something_else_reads_stays() {
        assert_eq!(run("const p = f(1); out.push(await p, p instanceof Promise);"), ("1,true".into(), 0));
        assert_eq!(run("let p; out.push(await (p = f(1)), p instanceof Promise);"), ("1,true".into(), 0));
        assert_eq!(run("const p = f(1), q = p; out.push(await q, p instanceof Promise);"), ("1,true".into(), 0));
        assert_eq!(run("let p = f(1); const g = () => p; await p; out.push(g() instanceof Promise);"), ("true".into(), 0));
        assert_eq!(run("out.push(await f(f(1)));"), ("1".into(), 0));
    }

    #[test]
    fn results_with_effects_of_their_own_settle_a_promise() {
        assert_eq!(run("out.push((await boxed(1)).x, await later(2)); try { await fails(3); } catch (e) { out.push(e); }"), ("1,2,3".into(), 0));
        let reads = "let n = 0; const old = Object.getOwnPropertyDescriptor(Promise.prototype, 'constructor');
            Object.defineProperty(Promise.prototype, 'constructor', { configurable: true, get() { n++; return old.value; } });
            await f(1); out.push(n);";
        assert_eq!(run(reads), ("2".into(), 0));
    }

    #[test]
    fn an_awaited_call_takes_one_turn_of_the_queue() {
        let body = "let p = Promise.resolve(); for (let i = 0; i < 4; i++) p = p.then(() => out.push(i));
            out.push('a' + await f(1)); out.push('b' + await f(2)); out.push('c' + await later(3));";
        assert_eq!(run(body).0, "0,a1,1,b2,2,3,c3");
    }
}
