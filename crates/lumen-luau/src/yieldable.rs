//! Natives that call functions which may yield (`lua_callyieldable` / `lua_pcallyieldable`) and
//! continue afterwards, as C functions with continuations do upstream.
//!
//! The dispatch loop cannot suspend a Rust frame, so [`yieldable`] wraps a native in a built-in
//! bytecode function that owns the loop: it runs the native, and when the native asks for a
//! call (or a yield) through [`Runtime::continue_with`], the bytecode function makes that call
//! itself (so the callee may yield across it) and hands the results to the native's
//! continuation.

use crate::bind::Multi;
use crate::error::{LResult, LuauError};
use crate::lang::{finish, new_function};
use crate::obj::{new_native, new_userdata, Obj, ObjKind};
use crate::runtime::{LuauCtx, Runtime};
use crate::value::Value;
use lumen_vm::bytecode::{Builder, Op};
use lumen_vm::heap::Gc;

/// How a call or yield a native asked for ended.
pub struct Outcome {
    /// `false`: a protected call failed and `values` is its error.
    pub ok: bool,
    /// The call's results (adjusted to the requested count), or the values a yield was resumed
    /// with.
    pub values: Vec<Value>,
}

/// What runs after a call or yield.
pub type Then = Box<dyn FnOnce(&mut Runtime, Outcome) -> LResult<Next>>;

/// What a wrapped native, or one of its continuations, does next.
pub enum Next {
    /// Return these values.
    Return(Vec<Value>),
    /// Call `f(args...)`, protected as `pcall` is when `protected`, with `nresults` results (all
    /// of them when `None`).
    Call { f: Value, args: Vec<Value>, protected: bool, nresults: Option<usize>, then: Then },
    /// Yield `values`; the resume values are the outcome.
    Yield { values: Vec<Value>, then: Then },
}

impl Runtime {
    /// From a native wrapped by [`yieldable`]: do `next` once the native returns, instead of
    /// returning its results.
    pub fn continue_with(&mut self, next: Next) {
        self.pending_next = Some(next);
    }
}

/// What the wrapper waits for between steps.
struct Pending {
    then: Option<Then>,
    protected: bool,
    yielding: bool,
    nresults: Option<usize>,
}

fn adjust(mut v: Vec<Value>, n: Option<usize>) -> Vec<Value> {
    if let Some(n) = n {
        v.resize(n, Value::Nil);
    }
    v
}

fn with_pending<R>(state: &Gc<Obj>, f: impl FnOnce(&mut Pending) -> R) -> R {
    let mut o = state.borrow_mut();
    let ObjKind::Userdata(u) = &mut o.kind else { unreachable!("wrapper state is a userdata") };
    f(u.data.downcast_mut::<Pending>().expect("wrapper state"))
}

/// The wrapper's step: `(state, results...)` in, `(state, done, values...)` or
/// `(state, false, callee, args...)` out. `state` is `false` on the first step.
#[lumen_bind::op(name = "yieldable")]
fn step(rt: &mut LuauCtx, state: Value, #[varargs] rest: &[Value]) -> LResult<Multi> {
    let (state, next) = match &state {
        Value::Userdata(g) => {
            let (then, protected, yielding, nresults) =
                with_pending(g, |p| (p.then.take(), p.protected, p.yielding, p.nresults));
            let then = then.ok_or_else(|| LuauError::rt("continuation already ran"))?;
            let outcome = if yielding {
                Outcome { ok: true, values: rest.to_vec() }
            } else if protected {
                match rest.split_first() {
                    Some((Value::Bool(true), r)) => Outcome { ok: true, values: adjust(r.to_vec(), nresults) },
                    Some((_, r)) => Outcome { ok: false, values: vec![r.first().cloned().unwrap_or_default()] },
                    None => Outcome { ok: false, values: vec![Value::Nil] },
                }
            } else {
                Outcome { ok: true, values: adjust(rest.to_vec(), nresults) }
            };
            let next = then(rt, outcome)?;
            (state.clone(), next)
        }
        _ => {
            let inner = rt.callee_upvals().into_iter().next().unwrap_or_default();
            rt.pending_next = None;
            let vals = rt.call(&inner, rest)?;
            let next = rt.pending_next.take().unwrap_or(Next::Return(vals));
            let state = new_userdata(
                0,
                None,
                Box::new(Pending { then: None, protected: false, yielding: false, nresults: None }),
            );
            (state, next)
        }
    };
    let Value::Userdata(g) = &state else { unreachable!("state is a userdata") };
    let mut out = vec![state.clone()];
    match next {
        Next::Return(vals) => {
            out.push(Value::Bool(true));
            out.extend(vals);
        }
        Next::Yield { values, then } => {
            with_pending(g, |p| *p = Pending { then: Some(then), protected: false, yielding: true, nresults: None });
            out.push(Value::Bool(false));
            out.push(new_native("yield", <crate::bind::Luau as lumen_bind::Host>::entry::<yield_::Op>().call, Vec::new()));
            out.extend(values);
        }
        Next::Call { f, args, protected, nresults, then } => {
            with_pending(g, |p| *p = Pending { then: Some(then), protected, yielding: false, nresults });
            out.push(Value::Bool(false));
            if protected {
                let pcall = rt.lib.as_ref().expect("built-ins").pcall.clone();
                out.push(new_function(pcall, Vec::new(), None));
                out.push(f);
            } else {
                out.push(f);
            }
            out.extend(args);
        }
    }
    Ok(Multi(out))
}

#[lumen_bind::op(name = "yield")]
fn yield_(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> Multi {
    rt.request_yield();
    Multi(args.to_vec())
}

/// A function that runs `native` and then whatever it asks for through
/// [`Runtime::continue_with`]; calls it makes and yields it requests may suspend the coroutine.
pub fn yieldable(name: &'static str, native: Value) -> Value {
    let driver = new_native(name, <crate::bind::Luau as lumen_bind::Host>::entry::<step::Op>().call, vec![native]);
    let mut b = Builder::<Runtime>::new(name, 0, true);
    b.upvals(1);
    b.abc(Op::GetUpval, 0, 0, 0);
    b.abc(Op::LoadBool, 1, 0, 0);
    b.abc(Op::Varargs, 2, 0, 0);
    b.abc(Op::Call, 0, 0, 0);
    let top = b.pc();
    let done = b.jump(Op::JumpIf, 1);
    b.abc(Op::Call, 2, 0, 0);
    b.abc(Op::Move, 1, 0, 0);
    b.abc(Op::GetUpval, 0, 0, 0);
    b.abc(Op::Call, 0, 0, 0);
    b.jump_to(Op::JumpBack, 0, None, top).expect("short branch");
    b.here(done).expect("short branch");
    b.abc(Op::Return, 2, 0, 0);
    b.reserve(4);
    new_function(finish(b), vec![driver], None)
}
