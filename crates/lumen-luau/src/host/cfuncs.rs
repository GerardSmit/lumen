//! The C functions with continuations of upstream's test host (`cyield.luau`) and its coroutine
//! host API (`coroutinehost.luau`). Yields and yieldable calls go through
//! [`lumen_luau::yieldable`]: a wrapped native asks for them with `continue_with`, and its
//! continuations are closures holding what the C functions keep on their stacks.

use lumen_luau::bind::{AnyArg, Multi};
use lumen_luau::error::{LResult, LuauError};
use lumen_luau::lang;
use lumen_luau::obj::{new_native, CoStatus, ObjKind};
use lumen_luau::stdlib::coroutine::start_finishing;
use lumen_luau::yieldable::{yieldable, Next, Outcome, Then};
use lumen_luau::{LuauCtx, Value};

fn wrapped<N: lumen_bind::Native<lumen_luau::bind::Luau>>(name: &'static str, upvals: Vec<Value>) -> Value {
    let inner = new_native(name, <lumen_luau::bind::Luau as lumen_bind::Host>::entry::<N>().call, upvals);
    yieldable(name, inner)
}

fn num(n: i64) -> Value {
    Value::Num(n as f64)
}

fn first(o: Outcome) -> Vec<Value> {
    o.values.into_iter().take(1).collect()
}

fn ret(o: Outcome) -> LResult<Next> {
    Ok(Next::Return(o.values))
}

fn once(f: impl FnOnce(&mut LuauCtx, Outcome) -> LResult<Next> + 'static) -> Then {
    Box::new(f)
}

/// `singleYield`: yields 2, and returns 4 when resumed.
#[lumen_bind::op(name = "singleYield")]
fn single_yield(rt: &mut LuauCtx) {
    rt.continue_with(Next::Yield {
        values: vec![num(2)],
        then: once(|_, _| Ok(Next::Return(vec![num(4)]))),
    });
}

fn multiple_yields_then(base: i64, pos: i64) -> Then {
    once(move |_, _| {
        let pos = pos + 1;
        if pos < 4 {
            Ok(Next::Yield { values: vec![num(base + pos)], then: multiple_yields_then(base, pos) })
        } else {
            Ok(Next::Return(vec![num(base + pos)]))
        }
    })
}

/// `multipleYields(base)`: yields `base + 1` to `base + 3`, then returns `base + 4`.
#[lumen_bind::op(name = "multipleYields")]
fn multiple_yields(rt: &mut LuauCtx, base: i64) {
    rt.continue_with(Next::Yield { values: vec![num(base + 1)], then: multiple_yields_then(base, 1) });
}

/// `nestedMultipleYieldHelper`: yields `100 + context`, returns `110 + context`.
#[lumen_bind::op(name = "nestedMultipleYieldHelper")]
fn nested_helper(rt: &mut LuauCtx) -> LResult<()> {
    let ctx = context(rt)?;
    rt.continue_with(Next::Yield {
        values: vec![num(100 + ctx)],
        then: once(move |_, _| Ok(Next::Return(vec![num(110 + ctx)]))),
    });
    Ok(())
}

/// `nestedMultipleYieldHelperNonYielding`: returns `105 + context`.
#[lumen_bind::op(name = "nestedMultipleYieldHelperNonYielding")]
fn nested_helper_plain(rt: &mut LuauCtx) -> LResult<f64> {
    Ok((105 + context(rt)?) as f64)
}

fn context(rt: &LuauCtx) -> LResult<i64> {
    match rt.callee_upvals().first() {
        Some(Value::Num(n)) => Ok(*n as i64),
        _ => Err(LuauError::rt("missing upvalue")),
    }
}

fn nested_then(base: i64, state: i64) -> Then {
    once(move |_, o| match state {
        0 => Ok(Next::Yield { values: o.values, then: nested_then(base, 1) }),
        1 => Ok(Next::Yield { values: vec![num(base + 200)], then: nested_then(base, 2) }),
        _ => Ok(Next::Return(vec![num(base + 210)])),
    })
}

/// `multipleYieldsWithNestedCall(base, nestedShouldYield)`.
#[lumen_bind::op(name = "multipleYieldsWithNestedCall")]
fn multiple_yields_nested(rt: &mut LuauCtx, base: i64, nested_should_yield: bool) {
    let helper = if nested_should_yield {
        wrapped::<nested_helper::Op>("nestedMultipleYieldHelper", vec![Value::Num(5.0)])
    } else {
        new_native(
            "nestedMultipleYieldHelperNonYielding",
            <lumen_luau::bind::Luau as lumen_bind::Host>::entry::<nested_helper_plain::Op>().call,
            vec![Value::Num(5.0)],
        )
    };
    rt.continue_with(Next::Call {
        f: helper,
        args: Vec::new(),
        protected: false,
        nresults: Some(1),
        then: nested_then(base, 0),
    });
}

fn call_through(rt: &mut LuauCtx, args: &[Value], nresults: Option<usize>, then: fn(Outcome) -> LResult<Next>) {
    let mut it = args.iter().cloned();
    let f = it.next().unwrap_or_default();
    rt.continue_with(Next::Call { f, args: it.collect(), protected: false, nresults, then: once(move |_, o| then(o)) });
}

/// `passthroughCall(f, x, y)`: `f(x, y)` with one result.
#[lumen_bind::op(name = "passthroughCall")]
fn passthrough_call(rt: &mut LuauCtx, #[varargs] args: &[Value]) {
    let a: Vec<Value> = args.iter().take(3).cloned().chain(std::iter::repeat(Value::Nil)).take(3).collect();
    call_through(rt, &a, Some(1), |o| Ok(Next::Return(first(o))));
}

/// `passthroughCallMoreResults(f, x, y)`: `f(x, y)` asked for ten results, returns the first.
#[lumen_bind::op(name = "passthroughCallMoreResults")]
fn passthrough_more(rt: &mut LuauCtx, #[varargs] args: &[Value]) {
    let a: Vec<Value> = args.iter().take(3).cloned().chain(std::iter::repeat(Value::Nil)).take(3).collect();
    call_through(rt, &a, Some(10), |o| Ok(Next::Return(first(o))));
}

/// `passthroughCallArgReuse(f, x, y)`: calls the values on its stack in place.
#[lumen_bind::op(name = "passthroughCallArgReuse")]
fn passthrough_reuse(rt: &mut LuauCtx, #[varargs] args: &[Value]) {
    let a: Vec<Value> = args.iter().take(3).cloned().chain(std::iter::repeat(Value::Nil)).take(3).collect();
    call_through(rt, &a, Some(1), |o| Ok(Next::Return(first(o))));
}

/// `passthroughCallVaradic(f, ...)`: every result of `f(...)`.
#[lumen_bind::op(name = "passthroughCallVaradic")]
fn passthrough_varadic(rt: &mut LuauCtx, f: AnyArg, #[varargs] rest: &[Value]) {
    let args: Vec<Value> = std::iter::once(f.0).chain(rest.iter().cloned()).collect();
    call_through(rt, &args, None, ret);
}

/// `passthroughCallWithState(f, ...)`: as `passthroughCallVaradic`, with scratch state below.
#[lumen_bind::op(name = "passthroughCallWithState")]
fn passthrough_state(rt: &mut LuauCtx, f: AnyArg, #[varargs] rest: &[Value]) {
    let args: Vec<Value> = std::iter::once(f.0).chain(rest.iter().cloned()).collect();
    call_through(rt, &args, None, ret);
}

fn pcall_then_second(multiplier: Value) -> Then {
    once(move |_, o| {
        let value = if o.ok { o.values.last().cloned() } else { None };
        let m = lumen_luau::ops::to_number(&multiplier).unwrap_or(0.0);
        let v = value.as_ref().and_then(lumen_luau::ops::to_number).unwrap_or(-1.0);
        Ok(Next::Return(vec![Value::Num(m * v)]))
    })
}

/// `pcallThenCall(f, g)` / `pcallThenPcall(f, g)` (upvalue 1 picks the variant): `pcall(f)`, then
/// `g` (protected for the second), returning the product of the results.
#[lumen_bind::op(name = "pcallThenXCall")]
fn pcall_then(rt: &mut LuauCtx, f: AnyArg, g: AnyArg) {
    let variant = matches!(rt.callee_upvals().first(), Some(Value::Num(n)) if *n != 0.0);
    let g = g.0;
    rt.continue_with(Next::Call {
        f: f.0,
        args: Vec::new(),
        protected: true,
        nresults: Some(1),
        then: once(move |_, o| {
            let multiplier = if o.ok { o.values.into_iter().next().unwrap_or_default() } else { num(-1) };
            Ok(Next::Call {
                f: g,
                args: Vec::new(),
                protected: variant,
                nresults: None,
                then: pcall_then_second(multiplier),
            })
        }),
    });
}

fn thread_arg(v: Value, fname: &str) -> LResult<lumen_vm::heap::Gc<lumen_luau::obj::Obj>> {
    match v {
        Value::Thread(g) => Ok(g),
        o => Err(LuauError::rt(format!(
            "invalid argument #1 to '{fname}' (thread expected, got {})",
            o.type_name()
        ))),
    }
}

fn has_finalizers(co: &lumen_vm::heap::Gc<lumen_luau::obj::Obj>) -> bool {
    matches!(&co.borrow().kind, ObjKind::Thread(t) if !t.finalizers.is_empty())
}

/// `runfinalizery`: the function `lua_pushfinalizerfunction` pushes starts the finalizers once;
/// called again (it has no thread any more) it raises.
#[lumen_bind::op(name = "finalize")]
fn finalize_start(co: Value) -> LResult<()> {
    match co {
        Value::Thread(_) => Ok(()),
        _ => Err(LuauError::thrown(Value::str("finalizer function has already been called"))),
    }
}

/// `runFinalizers`: the finalizers of the coroutine `co` ended with the state `start_finishing`
/// prepared, run by the finalizer function on a call of its own.
fn run_finalizers(rt: &mut LuauCtx, co: lumen_vm::heap::Gc<lumen_luau::obj::Obj>) -> LResult<Multi> {
    let start = new_native("finalize", <lumen_luau::bind::Luau as lumen_bind::Host>::entry::<finalize_start::Op>().call, Vec::new());
    let fin = lang::new_function(lang::finishing_proto("finalize", false, start), Vec::new(), None);
    Ok(Multi(rt.call(&fin, &[Value::Thread(co)])?))
}

#[lumen_bind::module(name = "_G")]
pub mod coroutine_host {
    use super::*;

    /// `hostresume(co)`: resumes `co`; a yield returns nothing, a finished or failed coroutine
    /// with finalizers runs them and returns `success, results...`.
    #[op]
    pub fn hostresume(rt: &mut LuauCtx, co: Value) -> LResult<Multi> {
        let co = thread_arg(co, "hostresume")?;
        let r = lang::resume(rt, &co, &[]);
        if lang::co_status(&co) != CoStatus::Dead || !has_finalizers(&co) {
            return Ok(Multi(Vec::new()));
        }
        match r {
            Ok(v) => {
                let result = std::iter::once(Value::Bool(true)).chain(v.iter().cloned()).collect();
                start_finishing(&co, "finished", v, result);
            }
            Err(e) => start_finishing(&co, "error", vec![e.clone()], vec![Value::Bool(false), e]),
        }
        run_finalizers(rt, co)
    }

    /// `hostcancel(co)`: closes `co`, running its finalizers with "cancelled".
    #[op]
    pub fn hostcancel(rt: &mut LuauCtx, co: Value) -> LResult<Multi> {
        let co = thread_arg(co, "hostcancel")?;
        let finalizers = has_finalizers(&co);
        let closed = lang::close(rt, &co)?;
        if !finalizers {
            return Ok(Multi(vec![Value::Bool(true)]));
        }
        let result = match closed {
            None => vec![Value::Bool(true)],
            Some(e) => vec![Value::Bool(false), e],
        };
        start_finishing(&co, "cancelled", Vec::new(), result);
        run_finalizers(rt, co)
    }
}

/// The globals `cyield.luau` uses.
pub fn cyield_globals() -> Vec<(&'static str, Value)> {
    vec![
        ("singleYield", wrapped::<single_yield::Op>("singleYield", Vec::new())),
        ("multipleYields", wrapped::<multiple_yields::Op>("multipleYields", Vec::new())),
        ("multipleYieldsWithNestedCall", wrapped::<multiple_yields_nested::Op>("multipleYieldsWithNestedCall", Vec::new())),
        ("passthroughCall", wrapped::<passthrough_call::Op>("passthroughCall", Vec::new())),
        ("passthroughCallMoreResults", wrapped::<passthrough_more::Op>("passthroughCallMoreResults", Vec::new())),
        ("passthroughCallArgReuse", wrapped::<passthrough_reuse::Op>("passthroughCallArgReuse", Vec::new())),
        ("passthroughCallVaradic", wrapped::<passthrough_varadic::Op>("passthroughCallVaradic", Vec::new())),
        ("passthroughCallWithState", wrapped::<passthrough_state::Op>("passthroughCallWithState", Vec::new())),
        ("pcallThenCall", wrapped::<pcall_then::Op>("pcallThenCall", vec![num(0)])),
        ("pcallThenPcall", wrapped::<pcall_then::Op>("pcallThenPcall", vec![num(1)])),
    ]
}
