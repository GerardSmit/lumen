//! The exception internal calls of CoreLib: the frozen stack trace `ExceptionDispatchInfo` captures
//! and restores, and the unwinder queries the managed code only needs to answer "nothing".

use super::assembly::managed_frames;
use super::methodinfo::{method_info, set_named};
use crate::bind::{Addr, CilCtx};
use crate::exceptions::TraceFrame;
use crate::objects::{load, store};
use crate::types::Store;
use crate::value::Value;

type R<T> = Result<T, Value>;

fn current_frames(rt: &mut CilCtx) -> R<Vec<TraceFrame>> {
    let asm = rt.ts.corelib_asm();
    let core = rt.lift(asm)?;
    Ok(managed_frames(rt).into_iter().skip_while(|&(m, _)| {
        let md = rt.ts.method(m);
        md.asm == core && rt.ts.ty(md.owner).name.starts_with("System.Diagnostics.")
    }).map(|(m, il)| TraceFrame { method: Some(m), il }).collect())
}

fn populate_frame(rt: &mut CilCtx, obj: &Value, frame: Option<&TraceFrame>, foreign: bool) -> R<()> {
    let ty = rt.ts.known_type("System.Diagnostics.StackFrame");
    let ty = rt.lift(ty)?;
    let mut offset = -1;
    if let Some(&TraceFrame { method: Some(m), il }) = frame {
        let method = method_info(rt, m)?;
        set_named(rt, obj, ty, "_method", method)?;
        offset = il as i32;
    }
    // Managed frames have IL locations. A machine offset and a source file
    // require additional native and portable PDB mappings.
    set_named(rt, obj, ty, "_ilOffset", Value::i4(offset))?;
    set_named(rt, obj, ty, "_nativeOffset", Value::i4(-1))?;
    if foreign {
        set_named(rt, obj, ty, "_isLastFrameFromForeignExceptionStackTrace", Value::bool(true))?;
    }
    Ok(())
}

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

    #[op(rename(cil = "override System.Diagnostics.StackFrame::BuildStackFrame(i4,bool)"))]
    pub fn build_frame(rt: &mut CilCtx, this: Value, skip: i32, _files: bool) -> R<()> {
        let frames = current_frames(rt)?;
        populate_frame(rt, &this, frames.get(skip as usize), false)
    }

    #[op(rename(cil = "override System.Diagnostics.StackTrace::CaptureStackTrace/3"))]
    pub fn capture_trace(rt: &mut CilCtx, this: Value, skip: i32, _files: bool, error: Value) -> R<()> {
        let frames = if error.is_null() { current_frames(rt)? } else { rt.trace_frames(&error) };
        let ft = rt.ts.known_type("System.Diagnostics.StackFrame");
        let ft = rt.lift(ft)?;
        let mut objects = Vec::new();
        for (i, frame) in frames.iter().enumerate().filter(|(_, f)| f.method.is_some()).skip(skip.max(0) as usize) {
            let obj = rt.new_object(ft)?;
            populate_frame(rt, &obj, Some(frame), frames.get(i + 1).is_some_and(|f| f.method.is_none()))?;
            objects.push(obj);
        }
        let array = rt.new_ref_array("System.Diagnostics.StackFrame", &objects)?;
        let st = rt.ts.known_type("System.Diagnostics.StackTrace");
        let st = rt.lift(st)?;
        set_named(rt, &this, st, "_stackFrames", array)?;
        set_named(rt, &this, st, "_methodsToSkip", Value::i4(0))?;
        set_named(rt, &this, st, "_numOfFrames", Value::i4(objects.len() as i32))
    }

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
