//! Variant helpers.

use lumen_bind::Var;

use crate::obj::{alloc, payload, ObjKind, RefObj};
use crate::ops::{self, R};
use crate::runtime::PasCtx;
use crate::system::{out_of_range, rd, wr};
use crate::value::Value;

const VAR_ARRAY_OF_VARIANT: u16 = 0x2000 | 12;

fn type_code(v: &Value) -> u16 {
    match v {
        Value::Nil => 0,
        Value::Null => 1,
        Value::Bool(_) => 11,
        Value::Int(n) if i32::try_from(*n).is_ok() => 3,
        Value::Int(_) => 20,
        Value::Float(_) => 5,
        Value::Str(_) | Value::Char(_) => 0x102,
        Value::Array(_) => VAR_ARRAY_OF_VARIANT,
        _ => 13,
    }
}

fn text(v: &Value) -> R<String> {
    match v {
        Value::Nil | Value::Null => Ok(String::new()),
        v => ops::variant_text(v),
    }
}

fn array_len(v: &Value) -> R<usize> {
    match v {
        Value::Array(g) => {
            // SAFETY: no mutable borrow of the array is live inside a native call.
            match unsafe { &payload(g).kind } {
                ObjKind::Array(a) => Ok(a.len()),
                _ => Ok(0),
            }
        }
        Value::Nil => Ok(0),
        _ => Err(ops::throw(12, "Variant array expected")),
    }
}

fn element(v: &Value, i: i32) -> R<Value> {
    if let (Value::Array(g), Ok(i)) = (v, usize::try_from(i)) {
        // SAFETY: no mutable borrow of the array is live inside a native call.
        if let ObjKind::Array(a) = unsafe { &payload(g).kind } {
            if let Some(x) = a.get(i) {
                return Ok(x.clone());
            }
        }
    }
    array_len(v)?;
    Err(out_of_range("Out of range"))
}

#[lumen_bind::module(name = "variants")]
pub mod fns {
    use super::*;

    #[op(only(pascal))]
    pub fn unassigned() -> Value {
        Value::Nil
    }

    #[op(only(pascal))]
    pub fn null() -> Value {
        Value::Null
    }

    /// `Copy` of a dynamic array, from index 0; the compiler gives the result the array's type.
    #[op(only(pascal), name = "!copyarr")]
    pub fn copy_array(v: &Value, from: i32, count: i32) -> Value {
        let mut items = ops::items(v);
        let from = (from.max(0) as usize).min(items.len());
        items.drain(..from);
        items.truncate(count.max(0) as usize);
        ops::new_array(items.iter().map(ops::copy_value).collect())
    }

    #[op(only(pascal))]
    pub fn var_is_empty(v: &Value) -> bool {
        matches!(v, Value::Nil)
    }

    #[op(only(pascal))]
    pub fn var_is_clear(v: &Value) -> bool {
        matches!(v, Value::Nil)
    }

    #[op(only(pascal))]
    pub fn var_is_null(v: &Value) -> bool {
        matches!(v, Value::Null)
    }

    #[op(only(pascal))]
    pub fn var_type(v: &Value) -> u16 {
        type_code(v)
    }

    #[op(only(pascal))]
    pub fn var_to_str(v: &Value) -> R<String> {
        text(v)
    }

    #[op(only(pascal))]
    pub fn var_to_str_def(v: &Value, default: &str) -> R<String> {
        match v {
            Value::Nil | Value::Null => Ok(default.to_string()),
            v => text(v),
        }
    }

    #[op(only(pascal))]
    pub fn var_array_get(s: &mut Var<Value>, i: i32) -> R<Value> {
        element(&rd(s), i)
    }

    #[op(only(pascal))]
    pub fn var_array_set(cx: &mut PasCtx, c: &Value, i: i32, s: &mut Var<Value>) -> R<()> {
        let arr = rd(s);
        element(&arr, i)?;
        let Value::Array(g) = &arr else { return Err(out_of_range("Out of range")) };
        let r = Value::Ref(alloc(ObjKind::Ref(RefObj::Elem(Value::Array(g.clone()), i as usize))));
        ops::write_ref(cx, &r, c.clone())?;
        wr(s, arr);
        Ok(())
    }
}
