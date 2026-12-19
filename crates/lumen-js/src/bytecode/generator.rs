//! `yield*` over the inner iterator of a generator that Lumen IR wrote.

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
