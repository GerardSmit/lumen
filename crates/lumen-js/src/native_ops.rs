//! Boxed operation semantics shared by bytecode execution paths.
#[cfg(feature = "compiler")]
use crate::interpreter::{Abrupt, Interp};
#[cfg(feature = "compiler")]
use crate::value::Value;

pub(crate) const DYNAMIC_CODE: &str = "dynamic code is unavailable in native execution";
pub(crate) const SNAPSHOTS: &str = "source snapshots are unavailable in the Aot profile";
pub(crate) const BYTECODE: &str = "bytecode loading is unavailable in native execution";

pub(crate) fn require_compiler(message: &'static str) -> Result<(), crate::ParseError> {
    if dynamic_code_disabled() {
        return Err(crate::ParseError::unavailable(message));
    }
    Ok(())
}

pub(crate) fn dynamic_code_disabled() -> bool {
    !cfg!(feature = "compiler")
}

#[cfg(feature = "compiler")]
#[inline]
pub(crate) fn unary(i: &mut Interp, operator: &str, value: Value) -> Result<Value, Abrupt> {
    match (operator, value) {
        ("-", Value::Num(n)) => Ok(Value::Num(-n)),
        ("+", Value::Num(n)) => Ok(Value::Num(n)),
        ("~", Value::Num(n)) => Ok(Value::Num(!crate::eval::to_int32(n) as f64)),
        ("!", value) => Ok(Value::Bool(!i.to_boolean(&value))),
        ("void", _) => Ok(Value::Undefined),
        (operator, value) => i.eval_unary_vm(operator, value),
    }
}

#[cfg(feature = "compiler")]
pub(crate) fn delete_property(
    i: &mut Interp,
    base: Value,
    key: &str,
    strict: bool,
) -> Result<Value, Abrupt> {
    if matches!(base, Value::Undefined | Value::Null) {
        return Err(i.throw(
            "TypeError",
            format!("cannot delete property '{key}' of null or undefined"),
        ));
    }
    i.delete_prop_with(base, key, strict)
}

#[cfg(feature = "compiler")]
pub(crate) fn delete_element(
    i: &mut Interp,
    base: Value,
    key: Value,
    strict: bool,
) -> Result<Value, Abrupt> {
    let key = i.to_property_key(&key)?;
    delete_property(i, base, &key, strict)
}

#[cfg(feature = "compiler")]
pub(crate) fn destructure_guard(i: &mut Interp, value: &Value) -> Result<(), Abrupt> {
    if matches!(value, Value::Undefined | Value::Null) {
        return Err(i.throw("TypeError", "cannot destructure null or undefined"));
    }
    Ok(())
}
