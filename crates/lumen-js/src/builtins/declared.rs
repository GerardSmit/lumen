//! What the built-ins declared with `lumen_bind` share: the conversions of ECMAScript as parameter types.

use super::{ab, to_index};
use crate::bigint::JsBigInt;
use crate::embed_convert::{ArgCx, JsHost};
use crate::interpreter::Interp;
use crate::value::{Gc, Value};
use lumen_bind::{FromArg, Module, Slot};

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

impl Interp {
    /// Defines everything of `M`, whose constants and classes cannot fail, on `target`.
    pub(super) fn install_builtins<M: Module<JsHost>>(&mut self, target: &Gc) {
        let made = self.install_module::<M>(&Value::Obj(target.clone()));
        debug_assert!(made.is_ok());
    }
}
