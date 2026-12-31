//! What the built-ins declared with `lumen_bind` share: the conversions of ECMAScript as parameter types.

use super::{ab, to_index};
use crate::bigint::JsBigInt;
use crate::embed_convert::{run_op, ArgCx, JsHost};
use crate::eval::KeyStr;
use crate::interpreter::{abrupt_value, Interp};
use crate::value::{Gc, Value};
use lumen_bind::{FromArg, Module, Native, Slot};

/// ToIndex.
pub(super) struct ToIndex(pub(super) usize);

impl<'a> FromArg<'a, JsHost> for ToIndex {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        if let Value::Num(n) = v {
            let at = *n as u32;
            if f64::from(at) == *n {
                return Ok(ToIndex(at as usize));
            }
        }
        cx.with_ctx(|i| to_index(i, v)).map(ToIndex)
    }
}

/// ToBigInt.
pub(super) struct ToBigInt(pub(super) JsBigInt);

impl<'a> FromArg<'a, JsHost> for ToBigInt {
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        cx.with_ctx(|i| ab(i.to_bigint(v))).map(ToBigInt)
    }
}

/// ToPropertyKey.
pub(super) struct Key(pub(super) KeyStr);

impl<'a> FromArg<'a, JsHost> for Key {
    #[inline]
    fn from_arg(cx: &'a ArgCx<'_>, v: &'a Value, _: Slot) -> Result<Self, Value> {
        cx.with_ctx(|i| ab(i.to_property_key(v))).map(Key)
    }
}

impl Interp {
    /// What the declared native `N` gives for `args`, without looking up a function that holds it.
    pub(crate) fn run_native<N: Native<JsHost>>(&mut self, args: &[Value]) -> Result<Value, Value> {
        run_op(self, &Value::Undefined, args, N::DESC, N::call)
    }

    /// For an `atomic` native, before its first step that runs script code or that it could not take back:
    /// gives up where it was called without a frame, and the ordinary call is made.
    pub(super) fn needs_frame(&mut self) -> Result<(), Value> {
        if self.wants_script() {
            return Err(abrupt_value(self.too_deep()));
        }
        Ok(())
    }

    /// Defines everything of `M`, whose constants and classes cannot fail, on `target`.
    pub(super) fn install_builtins<M: Module<JsHost>>(&mut self, target: &Gc) {
        let made = self.install_module::<M>(&Value::Obj(target.clone()));
        debug_assert!(made.is_ok());
    }
}
