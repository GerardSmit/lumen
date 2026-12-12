//! Luau classes (`class` declarations): the runtime side of the class extension ops.

use crate::error::{LResult, LuauError};
use crate::runtime::{Runtime, VmThread};
use crate::value::Value;
use lumen_vm::bytecode::{ExtCtx, ExtFlow};

/// Run a class extension op.
pub fn ext(_rt: &mut Runtime, _th: &mut VmThread, _cx: &ExtCtx<'_, Runtime>) -> LResult<ExtFlow<Value>> {
    Err(LuauError::rt("classes are not supported yet"))
}
