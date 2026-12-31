//! `Atomics`.

use super::*;
use crate::embed_convert::{ArgCx, JsHost};
use lumen_bind::{FromArg, Slot};

/// The integer TypedArray `v`, which can be written if `write`.
#[inline(always)]
fn integer_view(i: &Interp, v: &Value, write: bool) -> Result<TaInfo, Value> {
    let info = map_ptr(v)
        .and_then(|ptr| i.typed_arrays.get(&ptr).copied())
        .ok_or_else(|| i.make_error("TypeError", "Atomics: not an integer TypedArray"))?;
    if matches!(info.kind, TaKind::F16 | TaKind::F32 | TaKind::F64 | TaKind::U8Clamped) {
        return Err(i.make_error("TypeError", "Atomics requires an integer TypedArray"));
    }
    if write && i.buffer_immutable(info.buffer) {
        return Err(i.make_error("TypeError", "Atomics: cannot write into a view over an immutable ArrayBuffer"));
    }
    Ok(info)
}

/// ValidateAtomicAccess. The length is read before the index converts, which may detach or resize the buffer.
fn element(i: &mut Interp, info: &TaInfo, index: &Value) -> Result<usize, Value> {
    let len = i.ta_len(info).ok_or_else(|| i.make_error("TypeError", "Atomics: detached TypedArray"))?;
    let at = integer(i, index)?;
    if at < 0.0 || !at.is_finite() || at as usize >= len {
        return Err(i.make_error("RangeError", "Atomics: index out of range"));
    }
    Ok(at as usize)
}

/// RevalidateAtomicAccess after a value conversion, which may detach or shrink the buffer.
fn revalidate(i: &Interp, info: &TaInfo, idx: usize) -> Result<(), Value> {
    if i.ta_len(info).map(|l| idx < l) != Some(true) {
        return Err(i.make_error("TypeError", "Atomics: buffer was detached or shrunk during value coercion"));
    }
    Ok(())
}

/// ToIntegerOrInfinity.
fn integer(i: &mut Interp, v: &Value) -> Result<f64, Value> {
    let n = ab(i.to_number(v))?;
    Ok(if n.is_nan() { 0.0 } else { n.trunc() + 0.0 })
}

/// The low 64 bits of an integer, which are all that an element can hold.
fn low_bits(n: f64) -> i128 {
    if n.is_finite() { (n % 18446744073709551616.0) as i128 } else { 0 }
}

/// What `v` is for an element of `info`.
fn operand(i: &mut Interp, info: &TaInfo, v: &Value) -> Result<i128, Value> {
    if info.kind.is_bigint() {
        Ok(ab(i.to_bigint(v))?.to_i128_wrapping())
    } else {
        integer(i, v).map(low_bits)
    }
}

fn element_value(info: &TaInfo, n: i128) -> Value {
    if info.kind.is_bigint() { Value::BigInt(n.into()) } else { Value::Num(n as f64) }
}

fn read_i128(i: &Interp, info: &TaInfo, idx: usize) -> i128 {
    match i.ta_read(info, idx) {
        Value::Num(n) => n as i128,
        Value::BigInt(n) => n.to_i128_wrapping(),
        _ => 0,
    }
}

/// Truncate `v` to the element type's bit width (unsigned domain) for raw comparison.
fn wrap_bits(kind: TaKind, v: i128) -> u128 {
    let bits = kind.elsize() * 8;
    (v as u128) & (u128::MAX >> (128 - bits))
}

fn modify(i: &mut Interp, info: TaInfo, index: &Value, value: &Value, f: fn(i128, i128) -> i128) -> Result<Value, Value> {
    let idx = element(i, &info, index)?;
    let val = operand(i, &info, value)?;
    revalidate(i, &info, idx)?;
    // One atomic read-modify-write (a shared buffer's lock is held across both halves).
    let old = i.ta_modify(&info, idx, |o| Some(f(o, val))).unwrap_or(0);
    Ok(element_value(&info, old))
}

/// The view that a function of `Atomics` works on.
struct Integers<const WRITE: bool>(TaInfo);

impl<'a, const WRITE: bool> FromArg<'a, JsHost> for Integers<WRITE> {
    #[inline(always)]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        integer_view(cx.interp(), v, WRITE).map(Integers)
    }
}

#[lumen_bind::module(name = "Atomics")]
mod ops {
    use super::*;

    #[op(atomic, hint(js(builtin)))]
    pub fn add(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        modify(i, view.0, &index, &value, |o, v| o.wrapping_add(v))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn sub(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        modify(i, view.0, &index, &value, |o, v| o.wrapping_sub(v))
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn and(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        modify(i, view.0, &index, &value, |o, v| o & v)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn or(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        modify(i, view.0, &index, &value, |o, v| o | v)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn xor(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        modify(i, view.0, &index, &value, |o, v| o ^ v)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn exchange(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        modify(i, view.0, &index, &value, |_o, v| v)
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn load(i: &mut Interp, view: Integers<false>, index: Value) -> Result<Value, Value> {
        let idx = element(i, &view.0, &index)?;
        revalidate(i, &view.0, idx)?;
        Ok(i.ta_read(&view.0, idx))
    }

    /// Gives the converted value, not what the element holds of it.
    #[op(atomic, hint(js(builtin)))]
    pub fn store(i: &mut Interp, view: Integers<true>, index: Value, value: Value) -> Result<Value, Value> {
        let info = view.0;
        let idx = element(i, &info, &index)?;
        if info.kind.is_bigint() {
            let n = ab(i.to_bigint(&value))?;
            revalidate(i, &info, idx)?;
            i.ta_write_bigint(&info, idx, n.to_i128_wrapping());
            Ok(Value::BigInt(n))
        } else {
            let n = integer(i, &value)?;
            revalidate(i, &info, idx)?;
            i.ta_write(&info, idx, low_bits(n) as f64);
            Ok(Value::Num(n))
        }
    }

    #[op(atomic, hint(js(builtin)))]
    pub fn compare_exchange(
        i: &mut Interp,
        view: Integers<true>,
        index: Value,
        expected: Value,
        replacement: Value,
    ) -> Result<Value, Value> {
        let info = view.0;
        let idx = element(i, &info, &index)?;
        let expected = operand(i, &info, &expected)?;
        let replacement = operand(i, &info, &replacement)?;
        revalidate(i, &info, idx)?;
        // The raw bytes are compared, so the expected value wraps to the element type first (68547 matches an
        // Int16 2979); the compare and the conditional write happen under one lock hold.
        let old = i
            .ta_modify(&info, idx, |o| (wrap_bits(info.kind, o) == wrap_bits(info.kind, expected)).then_some(replacement))
            .unwrap_or(0);
        Ok(element_value(&info, old))
    }

    #[op(coerce, pure, hint(js(builtin)))]
    pub fn is_lock_free(size: f64) -> bool {
        matches!(size as i64, 1 | 2 | 4 | 8)
    }
}

/// `Atomics` over integer TypedArrays. Shared backing stores synchronize read-modify-write
/// operations and real agent wait/notify through the process-wide waiter table.
pub(super) fn install_atomics(it: &mut Interp) {
    let atomics = Object::new(Some(it.object_proto.clone()));

    it.install_builtins::<ops::Module>(&atomics);

    // ValidateIntegerTypedArray(ta, waitable=true): only a non-detached Int32Array / BigInt64Array,
    // checked BEFORE any index/value coercion (so a poisoned index doesn't run first).
    fn require_waitable(i: &mut Interp, ta: &Value) -> Result<TaInfo, Value> {
        let err = || {
            i.make_error(
                "TypeError",
                "Atomics.wait/notify requires an Int32Array or BigInt64Array",
            )
        };
        let info = map_ptr(ta)
            .and_then(|p| i.typed_arrays.get(&p).copied())
            .ok_or_else(err)?;
        if !matches!(info.kind, TaKind::I32 | TaKind::I64) {
            return Err(err());
        }
        // A detached buffer (regular buffer removed from the store) has no [[ArrayBufferData]].
        if !i.array_buffers.contains_key(&info.buffer)
            && !i.shared_buffers.contains_key(&info.buffer)
        {
            return Err(i.make_error("TypeError", "Atomics.wait/notify: buffer is detached"));
        }
        Ok(info)
    }
    it.def_method(&atomics, "wait", 4, |i, _t, a| {
        let winfo = require_waitable(i, &arg(a, 0))?;
        // Atomics.wait needs a *shared* buffer — checked before ValidateAtomicAccess (index coercion).
        let id = match i.shared_buffers.get(&winfo.buffer) {
            Some(&id) => id,
            None => {
                return Err(i.make_error(
                    "TypeError",
                    "Atomics.wait requires a SharedArrayBuffer-backed array",
                ));
            }
        };
        let info = integer_view(i, &arg(a, 0), false)?;
        let idx = element(i, &info, &arg(a, 1))?;
        let expected = operand(i, &info, &arg(a, 2))?;
        // timeout: ToNumber (NaN → +Infinity), clamped at 0.
        let q = ab(i.to_number(&arg(a, 3)))?;
        let timeout = if q.is_nan() || q == f64::INFINITY {
            None
        } else {
            Some(std::time::Duration::from_millis(q.max(0.0) as u64))
        };
        // Only an agent with [[CanBlock]] may suspend (the main agent cannot).
        if !i.can_block {
            return Err(i.make_error(
                "TypeError",
                "Atomics.wait: the calling agent cannot be suspended",
            ));
        }
        let byte_index = info.offset + idx * info.kind.elsize();
        let timeout_ms = if q.is_nan() {
            f64::INFINITY
        } else {
            q.max(0.0)
        };
        let report = |i: &Interp, phase| {
            if let Some(hook) = &i.atomics_wait_hook {
                hook(&crate::interpreter::AtomicsWaitEvent {
                    phase,
                    buffer: id,
                    byte_index,
                    value: expected,
                    timeout_ms,
                });
            }
        };
        report(i, crate::interpreter::AtomicsWaitPhase::Started);
        let waiter = lumen_common::wait::Waiter::new();
        let registered = crate::interpreter::futex_register_if(&waiter, id, byte_index, || {
            wrap_bits(info.kind, read_i128(i, &info, idx)) == wrap_bits(info.kind, expected)
        });
        if !registered {
            report(i, crate::interpreter::AtomicsWaitPhase::NotEqual);
            return Ok(Value::str("not-equal"));
        }
        let interrupt = i.stop.interrupt_flag().cloned();
        let woken =
            crate::interpreter::futex_block(&waiter, id, byte_index, timeout, interrupt.as_deref());
        if !woken {
            ab(i.poll_interrupt())?;
        }
        report(
            i,
            if woken {
                crate::interpreter::AtomicsWaitPhase::Woken
            } else {
                crate::interpreter::AtomicsWaitPhase::TimedOut
            },
        );
        Ok(Value::str(if woken { "ok" } else { "timed-out" }))
    });
    it.def_method(&atomics, "notify", 3, |i, _t, a| {
        require_waitable(i, &arg(a, 0))?;
        let info = integer_view(i, &arg(a, 0), false)?;
        let idx = element(i, &info, &arg(a, 1))?;
        // count = ToIntegerOrInfinity(arg2), default +Infinity (= all); negative clamps to 0.
        let count: i64 = match arg(a, 2) {
            Value::Undefined => -1,
            v => {
                let n = ab(i.to_number(&v))?;
                if n.is_nan() || n < 0.0 {
                    0
                } else if n == f64::INFINITY {
                    -1
                } else {
                    n as i64
                }
            }
        };
        // notify is a no-op (returns 0) on a non-shared buffer.
        match i.shared_buffers.get(&info.buffer) {
            Some(&id) => {
                let byte_index = info.offset + idx * info.kind.elsize();
                Ok(Value::Num(
                    crate::interpreter::futex_notify(id, byte_index, count) as f64,
                ))
            }
            None => Ok(Value::Num(0.0)),
        }
    });
    it.def_method(&atomics, "waitAsync", 4, |i, _t, a| {
        // ValidateIntegerTypedArray(waitable) runs before any index/value coercion.
        let winfo = require_waitable(i, &arg(a, 0))?;
        let id = match i.shared_buffers.get(&winfo.buffer) {
            Some(&id) => id,
            None => {
                return Err(i.make_error(
                    "TypeError",
                    "Atomics.waitAsync requires a SharedArrayBuffer-backed array",
                ));
            }
        };
        let info = integer_view(i, &arg(a, 0), false)?;
        let idx = element(i, &info, &arg(a, 1))?;
        let expected = operand(i, &info, &arg(a, 2))?;
        // timeout: ToNumber (NaN → +Infinity); None means "no timeout".
        let q = ab(i.to_number(&arg(a, 3)))?;
        let timeout = if q.is_nan() || q == f64::INFINITY {
            None
        } else {
            Some(std::time::Duration::from_millis(q.max(0.0) as u64))
        };
        let result = i.new_object();
        // The value already differs ⇒ resolved synchronously (not async).
        if wrap_bits(info.kind, read_i128(i, &info, idx)) != wrap_bits(info.kind, expected) {
            set_data(&result, "async", Value::Bool(false));
            set_data(&result, "value", Value::str("not-equal"));
            return Ok(Value::Obj(result));
        }
        // A zero timeout times out immediately (still synchronous).
        if matches!(timeout, Some(d) if d.is_zero()) {
            set_data(&result, "async", Value::Bool(false));
            set_data(&result, "value", Value::str("timed-out"));
            return Ok(Value::Obj(result));
        }
        // Otherwise the waiter joins the wait list now (a notify later in this same job must see it)
        // and the event loop resolves the promise when it is woken or its time is over.
        let byte_index = info.offset + idx * info.kind.elsize();
        let park = i.agent_park();
        let waiter = lumen_common::wait::Waiter::noticed(move || {
            if let Some(park) = &park {
                park.unpark();
            }
        });
        let registered = crate::interpreter::futex_register_if(&waiter, id, byte_index, || {
            wrap_bits(info.kind, read_i128(i, &info, idx)) == wrap_bits(info.kind, expected)
        });
        if !registered {
            set_data(&result, "async", Value::Bool(false));
            set_data(&result, "value", Value::str("not-equal"));
            return Ok(Value::Obj(result));
        }
        let promise = i.new_promise();
        i.pending_async_waits.push(crate::interpreter::AsyncWait::new(promise.clone(), waiter, (id, byte_index), timeout));
        set_data(&result, "async", Value::Bool(true));
        set_data(&result, "value", promise);
        Ok(Value::Obj(result))
    });
    it.def_method(&atomics, "pause", 0, |i, _t, a| {
        // The optional iterationNumber, if present, must be an integral Number.
        match arg(a, 0) {
            Value::Undefined => {}
            Value::Num(n) if n.fract() == 0.0 && n.is_finite() => {}
            _ => {
                return Err(i.make_error(
                    "TypeError",
                    "Atomics.pause iterationNumber must be an integer",
                ));
            }
        }
        Ok(Value::Undefined)
    });
    set_to_string_tag(it, &atomics, "Atomics");
    set_builtin(&it.global, "Atomics", Value::Obj(atomics));
}
