//! The exception internal calls of CoreLib: the frozen stack trace `ExceptionDispatchInfo` captures
//! and restores, and the unwinder queries the managed code only needs to answer "nothing".

use crate::bind::{Addr, CilCtx};
use crate::objects::{load, store};
use crate::types::Store;
use crate::value::Value;

type R<T> = Result<T, Value>;

/// The reference a `ObjectHandleOnStack` / `StringHandleOnStack` points at.
///
/// # Safety
/// `handle` is the address of such a struct built from `ref` to a live local.
unsafe fn handle_target(handle: Addr) -> *mut u8 {
    *(handle.0 as *const usize) as *mut u8
}

#[lumen_bind::module(name = "exception")]
pub mod exception {
    use super::*;

    #[op(rename(cil = "override System.Exception::GetStackTrace()"))]
    pub fn get_stack_trace(rt: &mut CilCtx, exception: Value) -> R<Value> {
        let frames = rt.trace_frames(&exception);
        let text = rt.format_trace(&frames);
        rt.new_string(&text)
    }

    #[op(rename(cil = "QCall!ExceptionNative_GetFrozenStackTrace"))]
    pub fn get_frozen_stack_trace(rt: &mut CilCtx, exception: Addr, ret: Addr) {
        // SAFETY: both handles come from `ObjectHandleOnStack.Create(ref local)`.
        unsafe {
            let exc = load(handle_target(exception), Store::Ref);
            let frozen = rt.frozen_stack_trace(&exc);
            store(handle_target(ret), Store::Ref, &frozen);
        }
    }

    #[op(rename(cil = "QCall!ExceptionNative_GetMessageFromNativeResources"))]
    pub fn message_from_native_resources(rt: &mut CilCtx, kind: i32, ret: Addr) -> R<()> {
        let text = match kind {
            1 => "Thread was being aborted.",
            2 => "Thread was interrupted from a waiting state.",
            _ => "Insufficient memory to continue the execution of the program.",
        };
        let s = rt.new_string(text)?;
        // SAFETY: the handle comes from `StringHandleOnStack.Create(ref local)`.
        unsafe { store(handle_target(ret), Store::Ref, &s) };
        Ok(())
    }

    #[op(rename(cil = "System.Exception::GetExceptionCount"))]
    pub fn exception_count() -> u32 {
        0
    }

    #[op(rename(cil = "System.Exception::PrepareForForeignExceptionRaise"))]
    pub fn prepare_for_foreign_exception_raise(rt: &mut CilCtx) {
        rt.prepare_foreign_raise();
    }

    #[op(rename(cil = "System.Exception::IsImmutableAgileException"))]
    pub fn is_immutable_agile_exception(_exception: Value) -> bool {
        false
    }

    #[op(rename(cil = "System.Runtime.InteropServices.Marshal::GetExceptionPointers"))]
    pub fn exception_pointers() -> Addr {
        Addr(0)
    }

    #[op(rename(cil = "System.Runtime.InteropServices.Marshal::GetExceptionCode"))]
    pub fn exception_code() -> i32 {
        0
    }
}

pub fn install(table: &mut crate::bind::Table) {
    crate::bind::install::<exception::Module>(table);
}
