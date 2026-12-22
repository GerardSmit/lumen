//! `yield*` over the inner iterator of a generator.
use super::for_await;
use crate::coroutine::Resume;

use crate::interpreter::{Abrupt, Interp};
use crate::value::Value;

/// One `yield*` step over the inner iterator in `slots[it]` / `slots[it + 1]`, with
/// `[received, mode]` on top of `stack`. `Ok(None)`: the delegation finished and `[value,
/// returning]` was pushed. `Ok(Some(result))`: park, forwarding the inner result object.
pub(crate) fn delegate_step(
    i: &mut Interp,
    slots: &[Value],
    it: u16,
    stack: &mut Vec<Value>,
) -> Result<Option<Value>, Abrupt> {
    let mode = match stack.pop() {
        Some(Value::Num(n)) => n as u8,
        _ => 0,
    };
    let received = stack.pop().unwrap_or(Value::Undefined);
    let iterator = slots[it as usize].clone();
    let (result, returning) = match mode {
        0 => {
            let next = slots[it as usize + 1].clone();
            (i.call(next, iterator.clone(), &[received])?, false)
        }
        1 => {
            // GetMethod(iterator, "throw"): absent → close the inner iterator (close errors
            // propagate), then a protocol TypeError.
            let throw = i.get_member(&iterator, "throw")?;
            if matches!(throw, Value::Undefined | Value::Null) {
                i.iterator_close_normal(&iterator)?;
                return Err(i.throw("TypeError", "the delegated iterator has no 'throw' method"));
            }
            if !throw.is_callable() {
                return Err(i.throw("TypeError", "iterator 'throw' is not callable"));
            }
            (i.call(throw, iterator.clone(), &[received])?, false)
        }
        _ => {
            let ret = i.get_member(&iterator, "return")?;
            if matches!(ret, Value::Undefined | Value::Null) {
                stack.push(received);
                stack.push(Value::Bool(true));
                return Ok(None);
            }
            if !ret.is_callable() {
                return Err(i.throw("TypeError", "iterator 'return' is not callable"));
            }
            (i.call(ret, iterator.clone(), &[received])?, true)
        }
    };
    if !matches!(result, Value::Obj(_)) {
        return Err(i.throw("TypeError", "iterator result is not an object"));
    }
    let done = i.get_member(&result, "done")?;
    if i.to_boolean(&done) {
        let v = i.get_member(&result, "value")?;
        stack.push(v);
        stack.push(Value::Bool(returning));
        return Ok(None);
    }
    // GeneratorYield forwards the inner result object as-is (the driver must not re-wrap it).
    i.yield_raw_result = true;
    Ok(Some(result))
}

/// What a round of `yield*` in an async generator stops for.
pub(crate) enum Delegated {
    /// The next round starts with what this value settles to.
    Await(Value),
    /// The next round starts with what the generator is sent; a value of `return()` is awaited first.
    Yield(Value),
    /// The delegation is over, and with `returning` the generator too.
    Done { value: Value, returning: bool },
}

/// Where a delegation stands, as one number in the state of its record: whether the iterator is a
/// sync one (as [`for_await::get_async_iter`] leaves it), what the round was sent as, what it
/// waits for, and whether the step that it settles was the last one or answered a `return()`.
#[derive(Clone, Copy)]
struct Stage(u32);

impl Stage {
    const SYNC: u32 = 1;
    const SENT: u32 = 1 << 1;
    const WAITS: u32 = 1 << 3;
    const LAST: u32 = 1 << 6;
    const RETURNING: u32 = 1 << 7;

    const START: u32 = 0;
    const RESUMED: u32 = 1;
    const RESULT: u32 = 2;
    const VALUE: u32 = 3;
    const CLOSED: u32 = 4;
    const RETURNED: u32 = 5;

    fn of(state: &Value) -> Stage {
        Stage(if let Value::Num(n) = state { *n as u32 } else { 0 })
    }

    fn value(self) -> Value {
        Value::Num(f64::from(self.0))
    }

    fn has(self, flag: u32) -> bool {
        self.0 & flag != 0
    }

    fn waits(self) -> u32 {
        self.0 / Self::WAITS % 8
    }

    fn waiting(self, what: u32, flags: u32) -> Value {
        Stage(self.0 & Self::SYNC | what * Self::WAITS | flags).value()
    }
}

/// The state of a delegation that `signal` resumes, and the value it was sent.
pub(crate) fn resumed(state: &Value, signal: Resume) -> (Value, Value) {
    let (how, sent) = match signal {
        Resume::Next(v) => (0, v),
        Resume::Throw(e) => (1, e),
        Resume::Return(v) => (2, v),
    };
    (Stage(Stage::of(state).0 & !(3 * Stage::SENT) | how * Stage::SENT).value(), sent)
}

/// One round of `yield*` in an async generator over the `[iterator, next, state]` that
/// [`for_await::get_async_iter`] made. [`resumed`] gives the state and `sent` of every round after
/// the first.
pub(crate) fn delegate_step_async(i: &mut Interp, record: &mut [Value], sent: Value) -> Result<Delegated, Abrupt> {
    let stage = Stage::of(&record[2]);
    let (sync, how) = (stage.has(Stage::SYNC), stage.0 / Stage::SENT % 4);
    let finished = |record: &mut [Value], value: Value, last: bool, returning: bool| {
        if last {
            return Delegated::Done { value, returning };
        }
        record[2] = stage.waiting(Stage::RESUMED, 0);
        Delegated::Yield(value)
    };
    match stage.waits() {
        Stage::START | Stage::RESUMED => {}
        _ if how == 1 => return Err(Abrupt::Throw(sent)),
        Stage::RESULT => {
            let (last, value) = step_of(i, &sent)?;
            return Ok(finished(record, value, last, stage.has(Stage::RETURNING)));
        }
        Stage::VALUE => return Ok(finished(record, sent, stage.has(Stage::LAST), stage.has(Stage::RETURNING))),
        Stage::CLOSED => {
            return Err(match sent {
                Value::Obj(_) => no_throw(i),
                _ => i.throw("TypeError", "iterator result is not an object"),
            });
        }
        _ => return Ok(Delegated::Done { value: sent, returning: true }),
    }
    let iterator = record[0].clone();
    let (method, returning) = match how {
        1 => (method(i, &iterator, "throw")?, false),
        2 => (method(i, &iterator, "return")?, true),
        _ => (Some(record[1].clone()), false),
    };
    let Some(method) = method else {
        if returning {
            record[2] = stage.waiting(Stage::RETURNED, 0);
            return Ok(Delegated::Await(sent));
        }
        if sync {
            i.iterator_close_normal(&iterator)?;
        } else if let Some(close) = self::method(i, &iterator, "return")? {
            let closed = i.call(close, iterator, &[])?;
            record[2] = stage.waiting(Stage::CLOSED, 0);
            return Ok(Delegated::Await(closed));
        }
        return Err(no_throw(i));
    };
    let result = i.call(method, iterator.clone(), &[sent])?;
    let flags = if returning { Stage::RETURNING } else { 0 };
    if !sync {
        record[2] = stage.waiting(Stage::RESULT, flags);
        return Ok(Delegated::Await(result));
    }
    let (last, value) = step_of(i, &result)?;
    let settling = for_await::continuation(i, value, (!last && !returning).then_some(&iterator))?;
    record[2] = stage.waiting(Stage::VALUE, flags | if last { Stage::LAST } else { 0 });
    Ok(Delegated::Await(settling))
}

/// Whether an iterator result is the last one, and its value.
fn step_of(i: &mut Interp, result: &Value) -> Result<(bool, Value), Abrupt> {
    if !matches!(result, Value::Obj(_)) {
        return Err(i.throw("TypeError", "iterator result is not an object"));
    }
    let done = i.get_member(result, "done")?;
    Ok((i.to_boolean(&done), i.get_member(result, "value")?))
}

/// GetMethod: None for a method that is not there.
fn method(i: &mut Interp, on: &Value, name: &str) -> Result<Option<Value>, Abrupt> {
    let f = i.get_member(on, name)?;
    if matches!(f, Value::Undefined | Value::Null) {
        return Ok(None);
    }
    if !f.is_callable() {
        return Err(i.throw("TypeError", &format!("iterator '{name}' is not callable")));
    }
    Ok(Some(f))
}

fn no_throw(i: &mut Interp) -> Abrupt {
    i.throw("TypeError", "the delegated iterator has no 'throw' method")
}
