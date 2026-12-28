//! The coroutine library (`lcorolib.cpp`) over the dispatch loop's threads (`lang::resume`).

use crate::bind::{FuncArg, Multi};
use crate::error::{LResult, LuauError};
use crate::lang;
use crate::obj::{new_native, CoStatus, Finishing, Obj, ObjKind};
use crate::runtime::LuauCtx;
use crate::value::Value;
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;

fn thread_arg(v: Value, fname: &str) -> LResult<Gc<Obj>> {
    match v {
        Value::Thread(g) => Ok(g),
        o => Err(LuauError::rt(format!(
            "invalid argument #1 to '{fname}' (thread expected, got {})",
            o.type_name()
        ))),
    }
}

/// The function `coroutine.wrap` returns (`auxwrap`): resumes the coroutine in its upvalue and
/// raises its errors, positioned at the caller when they are strings.
#[lumen_bind::op(name = "wrap")]
pub fn wrapped(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Multi> {
    let Some(Value::Thread(co)) = rt.callee_upvals().into_iter().next() else {
        return Ok(Multi(Vec::new()));
    };
    let pausable = rt.can_pause();
    let r = lang::resume_pausable(rt, &co, args, pausable);
    if crate::debugger::interrupted(rt, &co, |rt, co, r| wrap_finish(rt, co, 0, r).map(|m| m.0)) {
        return Ok(Multi(Vec::new()));
    }
    wrap_finish(rt, &co, args.len(), r)
}

fn wrap_finish(rt: &mut LuauCtx, co: &Gc<Obj>, nargs: usize, r: Result<Vec<Value>, Value>) -> LResult<Multi> {
    if let ObjKind::Thread(t) = &mut co.borrow_mut().kind {
        if t.status == CoStatus::Dead && !t.finalizers.is_empty() {
            t.finalizers.clear();
            return Err(LuauError::thrown(Value::str("cannot run finalizers from a wrapped coroutine")));
        }
    }
    match r {
        Ok(v) if v.len() + nargs + 2 > MAX_C_STACK => Err(LuauError::rt("too many results to resume")),
        Ok(v) => Ok(Multi(v)),
        Err(e) => Err(LuauError::thrown(match e {
            Value::Str(s) => Value::Str(ByteStr::concat2(rt.where_(1).as_bytes(), s.as_bytes())),
            Value::Num(n) => {
                let s = crate::number::num_to_string(n);
                Value::str(format!("{}{s}", rt.where_(1)))
            }
            e => e,
        })),
    }
}

#[lumen_bind::module(name = "coroutine")]
pub mod coroutine {
    use super::*;

    #[op(coerce)]
    pub fn create(f: FuncArg) -> Value {
        lang::new_coroutine(f.0)
    }

    #[op(coerce, name = "yield")]
    pub fn yield_(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> Multi {
        rt.request_yield();
        Multi(args.to_vec())
    }

    #[op(coerce)]
    pub fn status(rt: &mut LuauCtx, co: Value) -> LResult<&'static str> {
        let co = thread_arg(co, "status")?;
        Ok(lang::co_status_name(rt, &co))
    }

    #[op(coerce)]
    pub fn wrap(f: FuncArg) -> Value {
        let co = lang::new_coroutine(f.0);
        new_native("wrap", <crate::bind::Luau as lumen_bind::Host>::entry::<super::wrapped::Op>().call, vec![co])
    }

    #[op(coerce)]
    pub fn isyieldable(rt: &mut LuauCtx) -> bool {
        let th = rt.thread();
        th.yieldable() && th.nest() == 1 && !rt.in_nested_native()
    }

    #[op(coerce)]
    pub fn running(rt: &mut LuauCtx) -> Value {
        match (rt.co_stack.last(), &rt.main_co) {
            (Some(g), Some(m)) if Gc::ptr_eq(g, m) => Value::Nil,
            (Some(g), _) => Value::Thread(g.clone()),
            (None, _) => Value::Nil,
        }
    }

    /// Register `f` to run when the coroutine finishes, fails or is closed (`lua_addfinalizer`).
    #[op(coerce)]
    pub fn finally(rt: &mut LuauCtx, co: Value, f: Option<Value>) -> LResult<()> {
        let co = thread_arg(co, "finally")?;
        let Some(f) = f.filter(|f| !f.is_nil()) else {
            return Err(LuauError::rt("missing argument #2"));
        };
        if rt.main_co.as_ref().is_some_and(|m| Gc::ptr_eq(m, &co)) {
            return Err(LuauError::thrown(Value::str("cannot register a finalizer on the main thread")));
        }
        if lang::co_status(&co) == CoStatus::Dead {
            return Err(LuauError::thrown(Value::str("cannot register a finalizer on dead coroutine")));
        }
        if let ObjKind::Thread(t) = &mut co.borrow_mut().kind {
            t.finalizers.push(f);
        }
        Ok(())
    }
}

// `coroutine.resume` and `coroutine.close` are bytecode (`lang::LibProtos`), so the finalizers
// they run may yield; these natives are their steps.

/// The values a C function's stack holds (`LUAI_MAXCSTACK`): `resume` passes its arguments and
/// results on it.
const MAX_C_STACK: usize = 8000;

pub fn start_finishing(co: &Gc<Obj>, status: &'static str, args: Vec<Value>, result: Vec<Value>) {
    if let ObjKind::Thread(t) = &mut co.borrow_mut().kind {
        let left = if t.status == CoStatus::Dead { std::mem::take(&mut t.finalizers) } else { Vec::new() };
        t.finishing = Some(Finishing { status, args, left, result });
    }
}

/// Resume `co`; its result and finalizers wait in the coroutine for the next steps.
#[lumen_bind::op(name = "resume")]
pub fn resume_start(rt: &mut LuauCtx, co: Value, #[varargs] args: &[Value]) -> LResult<()> {
    let co = thread_arg(co, "resume")?;
    if args.len() >= MAX_C_STACK {
        return Err(LuauError::rt("too many arguments to resume"));
    }
    let pausable = rt.can_pause();
    let r = lang::resume_pausable(rt, &co, args, pausable);
    if crate::debugger::interrupted(rt, &co, |rt, co, r| resume_finish(rt, co, 0, r).map(|()| Vec::new())) {
        return Ok(());
    }
    resume_finish(rt, &co, args.len(), r)
}

fn resume_finish(_: &mut LuauCtx, co: &Gc<Obj>, nargs: usize, r: Result<Vec<Value>, Value>) -> LResult<()> {
    let co = co.clone();
    match r {
        Ok(v) => {
            if v.len() + nargs + 2 > MAX_C_STACK {
                return Err(LuauError::rt("too many results to resume"));
            }
            let result = std::iter::once(Value::Bool(true)).chain(v.iter().cloned()).collect();
            start_finishing(&co, "finished", v, result);
        }
        Err(e) => start_finishing(&co, "error", vec![e.clone()], vec![Value::Bool(false), e]),
    }
    Ok(())
}

/// Close `co`, running its finalizers with "cancelled" when it had not ended.
#[lumen_bind::op(name = "close")]
pub fn close_start(rt: &mut LuauCtx, co: Value) -> LResult<()> {
    let co = thread_arg(co, "close")?;
    let was_dead = lang::co_status(&co) == CoStatus::Dead;
    let result = match lang::close(rt, &co)? {
        None => vec![Value::Bool(true)],
        Some(e) => vec![Value::Bool(false), e],
    };
    if was_dead {
        if let ObjKind::Thread(t) = &mut co.borrow_mut().kind {
            t.finalizers.clear();
        }
    }
    start_finishing(&co, "cancelled", Vec::new(), result);
    Ok(())
}

/// `true, f, status, args...` for the next finalizer to run, `false` when none is left.
#[lumen_bind::op(name = "finalize")]
pub fn finish_next(co: Value) -> Multi {
    let Value::Thread(co) = co else { return Multi(vec![Value::Bool(false)]) };
    let mut o = co.borrow_mut();
    let ObjKind::Thread(t) = &mut o.kind else { return Multi(vec![Value::Bool(false)]) };
    let Some(fin) = t.finishing.as_mut() else { return Multi(vec![Value::Bool(false)]) };
    match fin.left.pop() {
        Some(f) => {
            let mut v = vec![Value::Bool(true), f, Value::str(fin.status)];
            v.extend(fin.args.iter().cloned());
            Multi(v)
        }
        None => Multi(vec![Value::Bool(false)]),
    }
}

/// A finalizer raised `err`: the rest are skipped and the resume / close fails with it.
#[lumen_bind::op(name = "finalize")]
pub fn finish_error(co: Value, err: Value) {
    if let Value::Thread(co) = co {
        if let ObjKind::Thread(t) = &mut co.borrow_mut().kind {
            if let Some(fin) = t.finishing.as_mut() {
                fin.left.clear();
                fin.result = vec![Value::Bool(false), err];
            }
        }
    }
}

/// The result of the resume / close.
#[lumen_bind::op(name = "finalize")]
pub fn finish_result(co: Value) -> Multi {
    let Value::Thread(co) = co else { return Multi(Vec::new()) };
    let mut o = co.borrow_mut();
    let ObjKind::Thread(t) = &mut o.kind else { return Multi(Vec::new()) };
    Multi(t.finishing.take().map(|f| f.result).unwrap_or_default())
}
