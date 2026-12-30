//! The coroutine library (`lcorolib.cpp`) over the dispatch loop's threads (`lang::resume`).

use crate::bind::{wrong_type, ArgsFrom, FuncArg, Multi, Stacked};
use crate::error::{LResult, LuauError};
use crate::lang::{self, library_error};
use crate::obj::{new_entry, CoStatus, Finishing, Obj, ObjKind};
use crate::runtime::{LuauCtx, Resumer};
use crate::value::Value;
use lumen_vm::heap::Gc;
use lumen_vm::string::ByteStr;

fn thread_arg(v: &Value, fname: &str) -> LResult<Gc<Obj>> {
    match v {
        Value::Thread(g) => Ok(g.clone()),
        o => Err(wrong_type(o, 1, Some(fname), "thread", o.type_name())),
    }
}

/// The coroutine that the arguments of `resume` / `close` start with.
fn first_thread(args: &[Value], fname: &str) -> LResult<Gc<Obj>> {
    thread_arg(args.first().unwrap_or_else(|| <crate::bind::Luau as lumen_bind::Host>::absent()), fname)
}

/// The function `coroutine.wrap` returns (`auxwrap`): resumes the coroutine in its upvalue and
/// raises its errors, positioned at the caller when they are strings.
#[lumen_bind::op(name = "wrap")]
pub fn wrapped(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Stacked> {
    let Some(Value::Thread(co)) = rt.callee_upval(0) else {
        return Ok(Stacked(rt.tuples.len()));
    };
    let pausable = rt.can_pause();
    let r = lang::resume_into(rt, &co, args, pausable);
    if crate::debugger::interrupted(rt, &co, Resumer::Wrap) {
        return Ok(Stacked(rt.tuples.len()));
    }
    wrap_finish(rt, &co, r)
}

/// What the native `by` makes of the results `r` of a coroutine that went on after a break.
pub(crate) fn resumed_later(
    rt: &mut LuauCtx,
    co: &Gc<Obj>,
    r: Result<Vec<Value>, Value>,
    by: Resumer,
) -> LResult<Vec<Value>> {
    let r = r.map(|values| rt.yielded = values);
    let Stacked(start) = match by {
        Resumer::Resume => resume_finish(rt, co, r)?,
        Resumer::Wrap => wrap_finish(rt, co, r)?,
    };
    Ok(rt.tuples.split_off(start))
}

/// Whether finalizers wait for `co` to end, which it did.
fn has_finalizers(co: &Gc<Obj>) -> bool {
    matches!(&co.borrow().kind, ObjKind::Thread(t) if t.status == CoStatus::Dead && !t.finalizers.is_empty())
}

/// Make the values of a coroutine the last results of the native, which has `others` on its stack.
fn stack_yielded(rt: &mut LuauCtx, others: usize) -> LResult<()> {
    if rt.yielded.len() + others > MAX_C_STACK {
        rt.yielded.clear();
        return Err(LuauError::rt("too many results to resume"));
    }
    rt.tuples.append(&mut rt.yielded);
    Ok(())
}

fn wrap_finish(rt: &mut LuauCtx, co: &Gc<Obj>, r: Result<(), Value>) -> LResult<Stacked> {
    if let ObjKind::Thread(t) = &mut co.borrow_mut().kind {
        if t.status == CoStatus::Dead && !t.finalizers.is_empty() {
            t.finalizers.clear();
            rt.yielded.clear();
            return Err(LuauError::thrown(Value::str("cannot run finalizers from a wrapped coroutine")));
        }
    }
    let start = rt.tuples.len();
    match r {
        Ok(()) => stack_yielded(rt, 1).map(|()| Stacked(start)),
        Err(e) => Err(LuauError::thrown(match e {
            Value::Str(s) => Value::Str(ByteStr::concat2(rt.where_(1).as_bytes(), s.as_bytes())),
            Value::Num(n) => {
                let s = crate::number::num_to_text(n, crate::number::style(rt.lua));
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
    pub fn yield_(rt: &mut LuauCtx, #[varargs] _args: &[Value]) -> ArgsFrom {
        rt.request_yield();
        ArgsFrom(0)
    }

    #[op(coerce, leaf)]
    pub fn status(rt: &mut LuauCtx, co: &Value) -> LResult<&'static str> {
        let co = thread_arg(co, "status")?;
        Ok(lang::co_status_name(rt, &co))
    }

    #[op(coerce)]
    pub fn wrap(f: FuncArg) -> Value {
        let co = lang::new_coroutine(f.0);
        new_entry("wrap", <crate::bind::Luau as lumen_bind::Host>::entry::<super::wrapped::Op>(), vec![co])
    }

    #[op(coerce, leaf)]
    pub fn isyieldable(rt: &mut LuauCtx) -> bool {
        let th = rt.thread();
        th.may_suspend() && !rt.in_nested_native() && rt.may_yield(th)
    }

    #[op(coerce, leaf)]
    pub fn running(rt: &mut LuauCtx) -> Value {
        rt.running_coroutine().map_or(Value::Nil, Value::Thread)
    }

    /// Register `f` to run when the coroutine finishes, fails or is closed (`lua_addfinalizer`).
    #[op(coerce)]
    pub fn finally(rt: &mut LuauCtx, co: &Value, f: Option<Value>) -> LResult<()> {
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

/// Resume `co`: its results, or `nil` and `co` when they wait there for its finalizers.
#[lumen_bind::op(name = "resume")]
pub fn resume_start(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Stacked> {
    let r = resume_step(rt, args);
    r.map_err(|e| library_error(rt, e))
}

fn resume_step(rt: &mut LuauCtx, args: &[Value]) -> LResult<Stacked> {
    let co = first_thread(args, "resume")?;
    let args = &args[1..];
    if args.len() >= MAX_C_STACK {
        return Err(LuauError::rt("too many arguments to resume"));
    }
    let pausable = rt.can_pause();
    let r = lang::resume_into(rt, &co, args, pausable);
    if crate::debugger::interrupted(rt, &co, Resumer::Resume) {
        return Ok(Stacked(rt.tuples.len()));
    }
    resume_finish(rt, &co, r)
}

fn resume_finish(rt: &mut LuauCtx, co: &Gc<Obj>, r: Result<(), Value>) -> LResult<Stacked> {
    let start = rt.tuples.len();
    let status = match r {
        Ok(()) => {
            rt.tuples.push(Value::Bool(true));
            stack_yielded(rt, 2)?;
            "finished"
        }
        Err(e) => {
            rt.tuples.extend([Value::Bool(false), e]);
            "error"
        }
    };
    if has_finalizers(co) {
        let result = rt.tuples.split_off(start);
        start_finishing(co, status, result[1..].to_vec(), result);
        rt.tuples.extend([Value::Nil, Value::Thread(co.clone())]);
    }
    Ok(Stacked(start))
}

/// Close `co`: its results, or `nil` and `co` when they wait there for its finalizers, which run with
/// "cancelled" when it had not ended.
#[lumen_bind::op(name = "close")]
pub fn close_start(rt: &mut LuauCtx, #[varargs] args: &[Value]) -> LResult<Multi> {
    let r = close_step(rt, args);
    r.map_err(|e| library_error(rt, e))
}

fn close_step(rt: &mut LuauCtx, args: &[Value]) -> LResult<Multi> {
    let co = first_thread(args, "close")?;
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
    if !has_finalizers(&co) {
        return Ok(Multi(result));
    }
    start_finishing(&co, "cancelled", Vec::new(), result);
    Ok(Multi(vec![Value::Nil, Value::Thread(co)]))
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
