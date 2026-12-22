//! `bun:ffi` backing: a foreign-function bridge on `lumen_codegen::ffi`, with no libffi.
//!
//! A call compiles (once per lowered signature, then cached) a forward thunk with
//! [`lumen_codegen::ffi::call_thunk`]; the arguments go to it as one 8-byte slot each, so the C
//! calling convention (register classes, Win64 positions, stack slots) is the code generator's
//! business. A `JSCallback` is a C function made by [`lumen_codegen::ffi::callback_thunk`] that
//! forwards its arguments to one dispatcher with the callback's registry id baked in. Where code
//! cannot be generated at run time (iOS), both come from `lumen_codegen::ffi`'s precompiled set,
//! which bounds how many JSCallbacks of one signature shape can be alive at once.
//!
//! # What is real
//! - `dlopen`/`dlsym` via [`crate::dylib::DynLib`] (the same loader N-API uses).
//! - Calling arbitrary symbols with any number of register-class arguments (i8..u64, f32/f64,
//!   bool, pointer, cstring, function-pointer), including mixed int/float orders.
//! - `ptr`, `read.*`, `CString`, `toArrayBuffer`, `toBuffer`, `CFunction`.
//! - `JSCallback` with up to 16 integer, pointer or floating-point arguments, re-entering JS on the
//!   loop thread.
//!
//! # What honestly throws
//! - Struct-by-value and varargs (no register-class lowering exists here).
//! - `JSCallback` invoked from a foreign thread, or on a target without native calls (32-bit, wasm).
//! - `cc` (runtime C compilation) and `viewSource`.
//!
//! # Safety
//! Every call speaks a raw C ABI over generated code, so this module is unavoidably `unsafe`. Like
//! N-API (`napi.rs`), JSCallback re-entry recovers `&mut Ctx` from a thread-local raw pointer set
//! for the duration of an outgoing native call; the engine is single-threaded, so the nested
//! borrow is sound as long as callbacks stay on the loop thread (enforced: a null thread-local
//! means "no live call context" and the callback returns 0 rather than fault).

#![allow(clippy::too_many_arguments)]

use std::cell::Cell;
use std::collections::HashMap;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use lumen_js::embed::OpError;
use lumen_bind::NativeError;
use lumen_codegen::ffi::{self, CallThunk, Thunk};
use lumen_codegen::ir::{Signature, Type};
use lumen_host::{Ctx, Value};

use crate::dylib::DynLib;

pub(crate) use bindings::Module;

// ---- FFIType numeric codes (verbatim from bun_ffi.js / Bun v1.2.21) ---------------------------

const T_CHAR: u8 = 0;
const T_I8: u8 = 1;
const T_U8: u8 = 2;
const T_I16: u8 = 3;
const T_U16: u8 = 4;
const T_I32: u8 = 5;
const T_U32: u8 = 6;
const T_I64: u8 = 7;
const T_U64: u8 = 8;
const T_F64: u8 = 9;
const T_F32: u8 = 10;
const T_BOOL: u8 = 11;
const T_PTR: u8 = 12;
const T_VOID: u8 = 13;
const T_CSTRING: u8 = 14;
const T_I64_FAST: u8 = 15;
const T_U64_FAST: u8 = 16;
const T_FUNCTION: u8 = 17;
const T_NAPI_ENV: u8 = 18;
const T_NAPI_VALUE: u8 = 19;
const T_BUFFER: u8 = 20;

/// Is this type carried in the floating-point register file?
fn is_float(code: u8) -> bool {
    code == T_F32 || code == T_F64
}

/// Is this type a pointer (integer register file, but the JS value is a pointer/typed array)?
fn is_pointer(code: u8) -> bool {
    matches!(
        code,
        T_PTR | T_CSTRING | T_FUNCTION | T_BUFFER | T_NAPI_ENV | T_NAPI_VALUE
    )
}

/// The lowered parameter type of an FFI type: 64-bit integers and pointers are `I64`, narrower
/// integers and `bool` are `I32`.
fn lowered(code: u8) -> Type {
    match code {
        T_F32 => Type::F32,
        T_F64 => Type::F64,
        T_I64 | T_U64 | T_I64_FAST | T_U64_FAST => Type::I64,
        _ if is_pointer(code) => Type::I64,
        _ => Type::I32,
    }
}

/// The lowered result type of an FFI type, or none for `void`. Integer results are read as full
/// registers; `marshal_return` keeps the declared width.
fn lowered_result(code: u8) -> Option<Type> {
    match code {
        T_VOID => None,
        T_F32 => Some(Type::F32),
        T_F64 => Some(Type::F64),
        _ => Some(Type::I64),
    }
}

fn type_tag(ty: Type) -> u8 {
    match ty {
        Type::I32 => 0,
        Type::I64 => 1,
        Type::F32 => 2,
        Type::F64 => 3,
        Type::V128 => 4,
    }
}

/// The forward thunk for functions taking `arg_codes` and returning `ret_code`, compiled on first
/// use and cached on its lowered signature.
fn forward_thunk(st: &mut FfiState, arg_codes: &[u8], ret_code: u8) -> Result<CallThunk, String> {
    let params: Vec<Type> = arg_codes.iter().map(|&c| lowered(c)).collect();
    let result = lowered_result(ret_code);
    let mut key: Vec<u8> = params.iter().map(|&t| type_tag(t)).collect();
    key.push(result.map_or(u8::MAX, type_tag));
    if let Some(thunk) = st.forward.get(&key) {
        return Ok(thunk.as_call());
    }
    let thunk = ffi::call_thunk(&Signature::new(params, result.into_iter().collect()))?;
    let call = thunk.as_call();
    st.forward.insert(key, thunk);
    Ok(call)
}

// ---- host state -------------------------------------------------------------------------------

struct CbEntry {
    func: Value,
    arg_codes: Vec<u8>,
    ret_code: u8,
    _thunk: Thunk,
}

/// Per-engine FFI state: opened libraries (kept mapped for the process lifetime, like N-API
/// addons), the compiled forward thunks and the JSCallback registry (indexed by callback id).
#[derive(Default)]
struct FfiState {
    libs: Vec<Option<DynLib>>,
    forward: HashMap<Vec<u8>, Thunk>,
    callbacks: Vec<Option<CbEntry>>,
}

fn ffi_state(ctx: &mut Ctx) -> &mut FfiState {
    if ctx.host_mut::<FfiState>().is_none() {
        ctx.op_state().put(FfiState::default());
    }
    ctx.host_mut::<FfiState>().unwrap()
}

thread_local! {
    /// The engine pointer for the currently-executing outgoing native call, so a JSCallback thunk
    /// can re-enter JS. Null outside any FFI call (a foreign-thread invocation).
    static CURRENT_CTX: Cell<*mut Ctx> = const { Cell::new(std::ptr::null_mut()) };
}

// ---- small arg helpers ------------------------------------------------------------------------

fn type_error(msg: impl Into<String>) -> NativeError {
    NativeError::type_error(msg.into())
}

fn plain_error(msg: impl Into<String>) -> NativeError {
    NativeError::runtime(msg.into())
}

/// Convert a JS value used as a pointer/cstring/function argument into a raw address, matching
/// Bun's acceptance rules: numbers are addresses, typed arrays contribute their backing pointer,
/// null/undefined are 0, and strings/bigints are refused with Bun's exact messages.
fn value_to_pointer(ctx: &mut Ctx, v: &Value) -> Result<u64, NativeError> {
    match v {
        Value::Num(n) => Ok(*n as i64 as u64),
        Value::Null | Value::Undefined => Ok(0),
        Value::Str(_) => Err(type_error("To convert a string to a pointer, encode it as a buffer")),
        Value::BigInt(b) => Err(type_error(format!("Unable to convert {} to a pointer", b.to_i128_wrapping()))),
        Value::Obj(_) => {
            if let Some((_, _, p)) = ctx.typed_array_raw(v) {
                Ok(p as u64)
            } else {
                Err(type_error("To convert a value to a pointer, it must be a TypedArray, number, or null"))
            }
        }
        _ => Ok(0),
    }
}

/// Marshal one JS argument into its 8-byte slot, per its declared type: the raw bits of a float
/// (an `f32` in the low four bytes), or the integer value (only the low bits of the declared width
/// reach the callee, so wrapping matches Bun's `| 0`-style coercion).
fn marshal_arg(ctx: &mut Ctx, code: u8, v: &Value) -> Result<u64, OpError> {
    if is_float(code) {
        let n = ctx.coerce_number(v)?;
        return Ok(if code == T_F32 { (n as f32).to_bits() as u64 } else { n.to_bits() });
    }
    if is_pointer(code) {
        return Ok(value_to_pointer(ctx, v)?);
    }
    Ok(match code {
        T_I64 | T_U64 | T_I64_FAST | T_U64_FAST => match v {
            Value::BigInt(b) => b.to_i128_wrapping() as u64,
            _ => {
                let n = ctx.coerce_number(v)?;
                if n.fract() != 0.0 || !n.is_finite() {
                    return Err(type_error("Not an integer").into());
                }
                n as i64 as u64
            }
        },
        _ => ctx.coerce_number(v)? as i64 as u64,
    })
}

/// Decode a native return value (the raw result slot) into the JS value the declared type implies.
fn marshal_return(raw: u64, code: u8) -> Value {
    match code {
        T_VOID => Value::Undefined,
        T_CHAR | T_I8 => Value::Num((raw as u8 as i8) as f64),
        T_U8 => Value::Num((raw as u8) as f64),
        T_I16 => Value::Num((raw as u16 as i16) as f64),
        T_U16 => Value::Num((raw as u16) as f64),
        T_I32 => Value::Num((raw as u32 as i32) as f64),
        T_U32 => Value::Num((raw as u32) as f64),
        T_BOOL => Value::Bool(raw & 1 != 0),
        T_I64 => Value::bigint_from_i128((raw as i64) as i128),
        T_U64 => Value::bigint_from_u64(raw),
        T_I64_FAST => Value::Num((raw as i64) as f64),
        T_U64_FAST => Value::Num(raw as f64),
        T_F32 => Value::Num(f32::from_bits(raw as u32) as f64),
        T_F64 => Value::Num(f64::from_bits(raw)),
        // A cstring return hands the raw address back so the JS wrapper can build a `CString`.
        T_CSTRING => Value::Num(raw as f64),
        // Other pointer returns are numbers, except a null pointer, which Bun surfaces as `null`.
        _ if is_pointer(code) => {
            if raw == 0 {
                Value::Null
            } else {
                Value::Num(raw as f64)
            }
        }
        _ => Value::Num(raw as f64),
    }
}

// ---- ops --------------------------------------------------------------------------------------

fn arr_len(ctx: &mut Ctx, v: &Value) -> usize {
    match ctx.member_get(v, "length") {
        Ok(Value::Num(n)) => n as usize,
        _ => 0,
    }
}

#[lumen_bind::module(name = "__ffi", needs(native))]
mod bindings {
    use super::*;
    use lumen_js::embed::JsArrayBuffer;

    /// `__ffi.dlopen(path)` -> an opaque library id (kept mapped for the process lifetime).
    #[op(coerce, name = "dlopen")]
    fn op_dlopen(ctx: &mut Ctx, path: String) -> Result<f64, NativeError> {
        let lib = DynLib::open(&path).map_err(|e| plain_error(format!("cannot open library '{path}': {e}")))?;
        let st = ffi_state(ctx);
        st.libs.push(Some(lib));
        Ok((st.libs.len() - 1) as f64)
    }

    /// `__ffi.dlsym(libId, name)` -> the symbol's raw address as a number, or a Bun-style throw.
    #[op(coerce, name = "dlsym")]
    fn op_dlsym(ctx: &mut Ctx, id: f64, name: String) -> Result<f64, NativeError> {
        let addr = ffi_state(ctx).libs.get(id as usize).and_then(|l| l.as_ref()).and_then(|l| l.symbol(&name));
        match addr {
            Some(p) => Ok(p as usize as f64),
            None => Err(plain_error(format!("symbol \"{name}\" not found"))),
        }
    }

    /// `__ffi.dlclose(libId)` - unmap a library (its symbols dangle afterward).
    #[op(coerce, name = "dlclose")]
    fn op_dlclose(ctx: &mut Ctx, id: f64) {
        if let Some(slot) = ffi_state(ctx).libs.get_mut(id as usize) {
            *slot = None;
        }
    }

    /// Compile one C translation unit into a temporary shared library using the host toolchain.
    /// Arguments and the symbols to export are already tokenized by the JS layer and
    /// NUL-separated, so no shell is involved.
    #[op(coerce, name = "cc")]
    fn op_cc(source: String, extra: Option<String>, exports: Option<String>) -> Result<String, NativeError> {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        if !std::path::Path::new(&source).is_file() {
            return Err(plain_error(format!("bun:ffi cc source not found: {source}")));
        }
        let extra = extra.unwrap_or_default();
        let extra: Vec<&str> = extra.split('\0').filter(|arg| !arg.is_empty()).collect();
        let extension = if cfg!(target_os = "macos") {
            "dylib"
        } else if cfg!(windows) {
            "dll"
        } else {
            "so"
        };
        let output = std::env::temp_dir().join(format!(
            "lumen-ffi-cc-{}-{}.{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
            extension
        ));
        let mut candidates = Vec::new();
        if let Ok(cc) = std::env::var("CC") {
            if !cc.is_empty() {
                candidates.push(cc);
            }
        }
        candidates.extend(["cc".to_string(), "clang".to_string()]);
        // A DLL built by an MSVC-style linker exports only what it is told to (Bun's TinyCC
        // exports every symbol); GNU toolchains export everything already and reject the flag,
        // so each compiler is also tried without it.
        let export_flags: Vec<String> = if cfg!(windows) {
            exports
                .unwrap_or_default()
                .split('\0')
                .filter(|name| !name.is_empty())
                .map(|name| format!("-Wl,-export:{name}"))
                .collect()
        } else {
            Vec::new()
        };
        let mut attempts = Vec::new();
        for compiler in candidates {
            if !export_flags.is_empty() {
                attempts.push((compiler.clone(), true));
            }
            attempts.push((compiler, false));
        }
        let mut failures = Vec::new();
        for (compiler, with_exports) in attempts {
            let mut command = Command::new(&compiler);
            #[cfg(target_os = "macos")]
            command.args(["-dynamiclib", "-fPIC", "-undefined", "dynamic_lookup"]);
            #[cfg(all(unix, not(target_os = "macos")))]
            command.args(["-shared", "-fPIC"]);
            #[cfg(windows)]
            command.arg("-shared");
            if with_exports {
                command.args(&export_flags);
            }
            command
                .arg("-O2")
                .arg(&source)
                .args(&extra)
                .arg("-o")
                .arg(&output);
            match command.output() {
                Ok(result) if result.status.success() => {
                    return Ok(output.to_string_lossy().into_owned());
                }
                Ok(result) => failures.push(format!(
                    "{compiler}: {}",
                    String::from_utf8_lossy(&result.stderr).trim()
                )),
                Err(error) => failures.push(format!("{compiler}: {error}")),
            }
        }
        let _ = std::fs::remove_file(&output);
        Err(plain_error(format!("bun:ffi cc failed: {}", failures.join("; "))))
    }

    /// `__ffi.call(fnPtr, retCode, [argCodes], [args])` - marshal, trampoline, and marshal back.
    #[op(coerce, name = "call")]
    fn op_call(ctx: &mut Ctx, fnptr: Value, ret_code: f64, codes: Value, vals: Value) -> Result<Value, OpError> {
        let fnptr = value_to_pointer(ctx, &fnptr)?;
        let ret_code = ret_code as u8;
        let n = arr_len(ctx, &codes);

        let mut arg_codes: Vec<u8> = Vec::with_capacity(n);
        let mut slots: Vec<u64> = Vec::with_capacity(n);
        for i in 0..n {
            let code = ctx.member_get(&codes, &i.to_string())?.as_num_opt().unwrap_or(0.0) as u8;
            let v = ctx.member_get(&vals, &i.to_string())?;
            slots.push(marshal_arg(ctx, code, &v)?);
            arg_codes.push(code);
        }
        let thunk = forward_thunk(ffi_state(ctx), &arg_codes, ret_code).map_err(plain_error)?;

        // Publish the engine pointer so a JSCallback fired *during* this call can re-enter JS.
        let prev = CURRENT_CTX.with(|c| c.replace(ctx as *mut Ctx));
        let mut raw = 0u64;
        // SAFETY: the thunk was compiled for exactly these argument and result types, `slots`
        // holds one slot per argument, and `fnptr` is the address the script says has that signature.
        unsafe { thunk(fnptr, slots.as_ptr(), &mut raw) };
        CURRENT_CTX.with(|c| c.set(prev));

        Ok(marshal_return(raw, ret_code))
    }

    /// `__ffi.ptr(typedArray, byteOffset?)` -> the backing address as a number.
    #[op(coerce, name = "ptr")]
    fn op_ptr(ctx: &mut Ctx, view: Value, off: Option<f64>) -> Result<f64, NativeError> {
        match ctx.typed_array_raw(&view) {
            Some((_, _, p)) => Ok((p as usize + off.unwrap_or(0.0) as usize) as f64),
            None => Err(type_error("bun:ffi ptr expects a TypedArray (ArrayBuffer views are not supported in lumen)")),
        }
    }

    /// `__ffi.read(ptr, offset, kind)` - a DataView-style read from a raw address (little-endian,
    /// as on both supported targets). `kind`: 0=u8 1=i8 2=u16 3=i16 4=u32 5=i32 6=u64 7=i64 8=f32
    /// 9=f64 10=ptr 11=intptr.
    #[op(coerce, name = "read")]
    fn op_read(ctx: &mut Ctx, base: Value, off: Option<f64>, kind: f64) -> Result<Value, NativeError> {
        let base = value_to_pointer(ctx, &base)?;
        let p = (base as usize + off.unwrap_or(0.0) as usize) as *const u8;
        unsafe {
            Ok(match kind as u8 {
                0 => Value::Num(p.read_unaligned() as f64),
                1 => Value::Num((p.read_unaligned() as i8) as f64),
                2 => Value::Num((p as *const u16).read_unaligned() as f64),
                3 => Value::Num((p as *const i16).read_unaligned() as f64),
                4 => Value::Num((p as *const u32).read_unaligned() as f64),
                5 => Value::Num((p as *const i32).read_unaligned() as f64),
                6 => Value::bigint_from_u64((p as *const u64).read_unaligned()),
                7 => Value::bigint_from_i128((p as *const i64).read_unaligned() as i128),
                8 => Value::Num((p as *const f32).read_unaligned() as f64),
                9 => Value::Num((p as *const f64).read_unaligned()),
                10 | 11 => Value::Num((p as *const usize).read_unaligned() as f64),
                _ => Value::Undefined,
            })
        }
    }

    /// `__ffi.readCString(ptr, byteOffset, byteLength)` - decode UTF-8 (`byteLength < 0` = NUL-scan).
    #[op(coerce, name = "readCString")]
    fn op_read_cstring(ctx: &mut Ctx, base: Value, off: Option<f64>, len: Option<f64>) -> Result<String, NativeError> {
        let base = value_to_pointer(ctx, &base)?;
        if base == 0 {
            return Ok(String::new());
        }
        let len = len.unwrap_or(-1.0);
        let p = (base as usize + off.unwrap_or(0.0) as usize) as *const u8;
        let bytes: &[u8] = unsafe {
            if len < 0.0 {
                let mut n = 0usize;
                while *p.add(n) != 0 {
                    n += 1;
                }
                std::slice::from_raw_parts(p, n)
            } else {
                std::slice::from_raw_parts(p, len as usize)
            }
        };
        Ok(String::from_utf8_lossy(bytes).into_owned())
    }

    fn copy_native(ctx: &mut Ctx, base: Value, off: Option<f64>, len: Option<f64>) -> Result<Vec<u8>, NativeError> {
        let base = value_to_pointer(ctx, &base)?;
        let len = len.unwrap_or(0.0) as usize;
        Ok(if base == 0 || len == 0 {
            Vec::new()
        } else {
            unsafe { std::slice::from_raw_parts((base as usize + off.unwrap_or(0.0) as usize) as *const u8, len).to_vec() }
        })
    }

    /// `__ffi.toArrayBuffer(ptr, byteOffset, byteLength)` - a *copy* of native memory as an
    /// ArrayBuffer. (Bun returns a zero-copy view; lumen's ArrayBuffers own their storage, so this
    /// snapshots the bytes: reads match, writes do not propagate back to native memory.)
    #[op(coerce, name = "toArrayBuffer")]
    fn op_to_array_buffer(ctx: &mut Ctx, base: Value, off: Option<f64>, len: Option<f64>) -> Result<JsArrayBuffer, NativeError> {
        copy_native(ctx, base, off, len).map(JsArrayBuffer)
    }

    /// `__ffi.toBuffer(ptr, byteOffset, byteLength)` - like `toArrayBuffer` but a Uint8Array copy
    /// (the JS glue rewraps it as a Node `Buffer`).
    #[op(coerce, name = "toBuffer")]
    fn op_to_buffer(ctx: &mut Ctx, base: Value, off: Option<f64>, len: Option<f64>) -> Result<Vec<u8>, NativeError> {
        copy_native(ctx, base, off, len)
    }

    /// `__ffi.registerCallback(fn, [argCodes], retCode)` -> `[thunkPtr, id]`.
    #[op(coerce, name = "registerCallback")]
    fn op_register_callback(ctx: &mut Ctx, func: Value, codes: Value, ret_code: Option<f64>) -> Result<Vec<f64>, OpError> {
        if !func.is_callable() {
            return Err(type_error("bun:ffi JSCallback expects a function").into());
        }
        let ret_code = ret_code.unwrap_or(f64::from(T_VOID)) as u8;

        let n = arr_len(ctx, &codes);
        let mut arg_codes = Vec::with_capacity(n);
        for i in 0..n {
            arg_codes.push(ctx.member_get(&codes, &i.to_string())?.as_num_opt().unwrap_or(0.0) as u8);
        }

        let st = ffi_state(ctx);
        let id = st.callbacks.iter().position(|c| c.is_none()).unwrap_or(st.callbacks.len());
        let sig = Signature::new(arg_codes.iter().map(|&c| lowered(c)).collect(), if ret_code == T_VOID { Vec::new() } else { vec![lowered(ret_code)] });
        let thunk = ffi::callback_thunk(&sig, id as u64, jscb_entry).map_err(plain_error)?;
        let entry = CbEntry { func, arg_codes, ret_code, _thunk: thunk };
        let ptr = entry._thunk.entry() as f64;
        if id == st.callbacks.len() {
            st.callbacks.push(Some(entry));
        } else {
            st.callbacks[id] = Some(entry);
        }
        Ok(vec![ptr, id as f64])
    }

    /// `__ffi.unregisterCallback(id)` - free a JSCallback and its thunk.
    #[op(coerce, name = "unregisterCallback")]
    fn op_unregister_callback(ctx: &mut Ctx, id: f64) {
        if let Some(slot) = ffi_state(ctx).callbacks.get_mut(id as usize) {
            *slot = None;
        }
    }
}


/// What every callback thunk calls: the callback's registry id, then its raw argument words.
unsafe extern "C" fn jscb_entry(
    id: u64,
    a0: u64,
    a1: u64,
    a2: u64,
    a3: u64,
    a4: u64,
    a5: u64,
    a6: u64,
    a7: u64,
    a8: u64,
    a9: u64,
    a10: u64,
    a11: u64,
    a12: u64,
    a13: u64,
    a14: u64,
    a15: u64,
) -> u64 {
    jscb_dispatch(id as usize, &[a0, a1, a2, a3, a4, a5, a6, a7, a8, a9, a10, a11, a12, a13, a14, a15])
}

/// Forward a native invocation of callback `id` into its registered JS function. Re-enters the
/// engine via the thread-local call context.
fn jscb_dispatch(id: usize, raw_args: &[u64]) -> u64 {
    let ptr = CURRENT_CTX.with(|c| c.get());
    if ptr.is_null() {
        // No live call context: a foreign thread invoked us. We cannot safely touch the
        // single-threaded engine, so decline rather than fault.
        return 0;
    }
    // SAFETY: single-threaded engine; the outgoing native call in `op_call` is on this same stack
    // and is not using `&mut Ctx` while the callee runs (mirrors the N-API re-entry contract).
    let ctx = unsafe { &mut *ptr };

    let (func, arg_codes, ret_code) = match ffi_state(ctx).callbacks.get(id).and_then(|c| c.as_ref()) {
        Some(e) => (e.func.clone(), e.arg_codes.clone(), e.ret_code),
        None => return 0,
    };

    let mut js_args = Vec::with_capacity(arg_codes.len());
    for (i, &code) in arg_codes.iter().enumerate() {
        let raw = raw_args.get(i).copied().unwrap_or(0);
        js_args.push(cb_arg_to_value(raw, code));
    }

    match ctx.invoke(func, Value::Undefined, &js_args) {
        Ok(v) => cb_return_to_raw(ctx, &v, ret_code),
        Err(e) => {
            let msg = ctx
                .coerce_string(&e)
                .map(|s| s.to_string())
                .unwrap_or_default();
            eprintln!("uncaught exception in bun:ffi JSCallback: {msg}");
            0
        }
    }
}

/// Present a raw argument word to the JS callback as Bun would: pointers as numbers (0 => null),
/// 64-bit ints as BigInt, narrower ints and floats as numbers, bool as boolean.
fn cb_arg_to_value(raw: u64, code: u8) -> Value {
    if is_pointer(code) {
        return if raw == 0 {
            Value::Null
        } else {
            Value::Num(raw as f64)
        };
    }
    match code {
        T_CHAR | T_I8 => Value::Num((raw as u8 as i8) as f64),
        T_U8 => Value::Num((raw as u8) as f64),
        T_I16 => Value::Num((raw as u16 as i16) as f64),
        T_U16 => Value::Num((raw as u16) as f64),
        T_I32 => Value::Num((raw as u32 as i32) as f64),
        T_U32 => Value::Num((raw as u32) as f64),
        T_BOOL => Value::Bool(raw & 1 != 0),
        T_I64 | T_I64_FAST => Value::bigint_from_i128((raw as i64) as i128),
        T_U64 | T_U64_FAST => Value::bigint_from_u64(raw),
        T_F32 => Value::Num(f32::from_bits(raw as u32) as f64),
        T_F64 => Value::Num(f64::from_bits(raw)),
        _ => Value::Num(raw as f64),
    }
}

/// Reduce a JS callback's return value to the raw word the thunk narrows to the declared result.
fn cb_return_to_raw(ctx: &mut Ctx, v: &Value, ret_code: u8) -> u64 {
    if ret_code == T_VOID {
        return 0;
    }
    if is_float(ret_code) {
        let n = ctx.coerce_number(v).unwrap_or(0.0);
        return if ret_code == T_F32 { (n as f32).to_bits() as u64 } else { n.to_bits() };
    }
    if is_pointer(ret_code) {
        return value_to_pointer(ctx, v).unwrap_or(0);
    }
    match v {
        Value::BigInt(b) => b.to_i128_wrapping() as u64,
        Value::Bool(b) => *b as u64,
        _ => ctx.coerce_number(v).map(|n| n as i64 as u64).unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    //! Exercise the forward thunks directly against real libc symbols, no engine needed. This
    //! validates the lowering and the slot encoding on the host architecture.
    use super::*;
    use crate::dylib::DynLib;
    use std::os::raw::c_void;

    /// The system C (and math) library that carries `strlen`/`pow`/`ldexp`/`getpid`.
    fn libc() -> DynLib {
        #[cfg(target_os = "macos")]
        let path = "libSystem.B.dylib";
        #[cfg(target_os = "linux")]
        let path = "libm.so.6"; // pulls in libc's symbols too via the loader
        #[cfg(windows)]
        let path = "msvcrt.dll";
        DynLib::open(path).expect("open system C library")
    }

    fn sym(lib: &DynLib, name: &str) -> *const c_void {
        lib.symbol(name).unwrap_or_else(|| panic!("resolve {name}")) as *const c_void
    }

    /// Calls `f` as `op_call` does: one `(code, slot)` pair per argument; the raw result slot.
    fn call(f: *const c_void, args: &[(u8, u64)], ret_code: u8) -> u64 {
        let codes: Vec<u8> = args.iter().map(|a| a.0).collect();
        let slots: Vec<u64> = args.iter().map(|a| a.1).collect();
        let mut st = FfiState::default();
        let thunk = forward_thunk(&mut st, &codes, ret_code).expect("thunk");
        let mut ret = 0u64;
        // SAFETY: `f` has the signature the codes describe and `slots` holds one slot per argument.
        unsafe { thunk(f as u64, slots.as_ptr(), &mut ret) };
        ret
    }

    fn f64_slot(x: f64) -> (u8, u64) {
        (T_F64, x.to_bits())
    }

    fn f32_slot(x: f32) -> (u8, u64) {
        (T_F32, x.to_bits() as u64)
    }

    #[test]
    fn call_int_strlen() {
        let lib = libc();
        let f = sym(&lib, "strlen");
        let s = std::ffi::CString::new("hello, ffi").unwrap();
        assert_eq!(call(f, &[(T_PTR, s.as_ptr() as u64)], T_U64), 10);
    }

    #[test]
    fn call_int_no_args_getpid() {
        let lib = libc();
        // getpid lives in libc; on linux libm forwards, on macos it's in libSystem.
        let f = match lib.symbol("getpid") {
            Some(p) => p as *const c_void,
            None => return, // platform without a directly-resolvable getpid: skip
        };
        assert_eq!(call(f, &[], T_I32) as u32 as i32, std::process::id() as i32);
    }

    #[test]
    fn call_f64_pow_all_float() {
        let lib = libc();
        let f = sym(&lib, "pow");
        let r = call(f, &[f64_slot(2.0), f64_slot(10.0)], T_F64);
        assert_eq!(f64::from_bits(r), 1024.0);
    }

    #[test]
    fn call_f64_ldexp_mixes_classes() {
        // ldexp(double x, int exp) mixes classes: `exp` must reach an integer register and `x` a
        // float register (SysV/AAPCS by class count, Win64 by position). ldexp(3.0, 4) = 48.
        let lib = libc();
        let f = sym(&lib, "ldexp");
        let r = call(f, &[f64_slot(3.0), (T_I32, 4)], T_F64);
        assert_eq!(f64::from_bits(r), 48.0);
    }

    #[test]
    fn call_int_masks_narrow_return() {
        // labs(-5) -> 5 (i64). Verifies a signed integer return round-trips through the raw slot.
        let lib = libc();
        let f = sym(&lib, "labs");
        assert_eq!(call(f, &[(T_I64, (-5i64) as u64)], T_I64) as i64, 5);
    }

    extern "C" fn mixed7(a: f64, b: i32, c: f32, d: u64, e: f64, g: f32, h: i8) -> f64 {
        a + b as f64 * 10.0
            + c as f64 * 100.0
            + d as f64 * 1e3
            + e * 1e4
            + g as f64 * 1e5
            + h as f64 * 1e6
    }
    extern "C" fn mixed_f32(a: i32, b: f32, c: f32, d: i64, e: f32) -> f32 {
        a as f32 + b * 2.0 + c * 4.0 + d as f32 * 8.0 + e * 16.0
    }
    extern "C" fn sum10(a: i64, b: f64, c: i32, d: f64, e: i64, f: f64, g: i32, h: f64, i: i64, j: f64) -> f64 {
        a as f64 + b + c as f64 + d + e as f64 + f + g as f64 + h + i as f64 + j
    }

    #[test]
    fn call_mixed_positions_widths_and_stack_slots() {
        // Interleaved classes and widths across register and stack positions.
        let r = call(
            mixed7 as *const c_void,
            &[f64_slot(1.0), (T_I32, 2), f32_slot(3.0), (T_U64, 4), f64_slot(5.0), f32_slot(6.0), (T_I8, (-1i64) as u64)],
            T_F64,
        );
        assert_eq!(f64::from_bits(r), 1.0 + 20.0 + 300.0 + 4e3 + 5e4 + 6e5 - 1e6);
        let r = call(
            mixed_f32 as *const c_void,
            &[(T_I32, 1), f32_slot(0.5), f32_slot(0.25), (T_I64, 3), f32_slot(2.0)],
            T_F32,
        );
        assert_eq!(f32::from_bits(r as u32), 1.0 + 1.0 + 1.0 + 24.0 + 32.0);
    }

    #[test]
    fn call_more_than_eight_arguments() {
        let args: Vec<(u8, u64)> = (1..=10)
            .map(|i| if i % 2 == 0 { f64_slot(i as f64) } else { (T_I64, i as u64) })
            .collect();
        let r = call(sum10 as *const c_void, &args, T_F64);
        assert_eq!(f64::from_bits(r), 55.0);
    }

    #[test]
    fn forward_thunks_are_cached_per_signature() {
        let mut st = FfiState::default();
        forward_thunk(&mut st, &[T_I32, T_U32], T_I64).unwrap();
        forward_thunk(&mut st, &[T_CHAR, T_BOOL], T_U64).unwrap();
        forward_thunk(&mut st, &[T_F32], T_VOID).unwrap();
        assert_eq!(st.forward.len(), 2);
    }
}
