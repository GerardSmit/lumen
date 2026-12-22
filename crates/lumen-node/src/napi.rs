//! N-API (Node-API) host implementation — enough of the stable C ABI to load and run Node
//! native addons (`.node` files), with no third-party crate.
//!
//! # How it fits together
//!
//! A `.node` addon is a shared library. [`crate::dylib::DynLib`] `dlopen`s it and resolves its
//! `napi_register_module_v1` entry point; [`op_load_addon`] calls that entry with the realm's stable
//! [`Env`] and an empty exports object, and returns whatever the addon populated.
//!
//! The addon, in turn, calls back into the `napi_*` C functions defined below. Those symbols are
//! exported from the host executable, so the dynamic linker resolves the addon's undefined
//! `napi_*` references against them — the same mechanism the real `node` binary uses. On macOS and
//! Linux the executable must be linked with `-export_dynamic` / `--export-dynamic`, as lumen-cli
//! is. On Windows `napi_exports!` exports them from any executable that links this crate; an addon
//! imports them from `node.exe`, and its delay-load hook (node-gyp adds one) answers with the running
//! executable.
//!
//! # The handle model
//!
//! - [`napi_env`] is a pointer to an [`Env`], which carries a raw pointer back to the engine
//!   ([`Ctx`]) plus a handle-scope arena of boxed [`Value`]s.
//! - [`napi_value`] is a pointer to one of those boxed `Value`s. Boxing gives each value a stable
//!   address even as the arena grows; the arena keeps it alive for the duration of the call.
//! - [`napi_callback_info`] is a pointer to a [`CbInfo`] holding a native call's `this`, args, and
//!   `data`.
//!
//! # Safety
//!
//! This module executes third-party machine code and speaks a raw C ABI, so it is unavoidably
//! `unsafe`. JS-facing N-API calls run on the owning loop. Addons may retain the stable realm
//! environment for later loop callbacks; each entry refreshes its engine pointer and opens a
//! scoped value arena. Native producer threads use only the threadsafe-function queue API,
//! which delivers callbacks on the owning loop. Cleanup hooks run before realm destruction.

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_int, c_void};
use std::rc::Rc;

use lumen_bind::NativeError;
use lumen_host::{Ctx, NativeClosure, OpError, Value};

use crate::dylib::DynLib;

// ---- ABI handle types ------------------------------------------------------------------------

/// `napi_env` — passed to every N-API call; opaque to the addon.
pub type napi_env = *mut Env;
/// `napi_value` — an opaque handle to a JS value (internally `*const Value` into the env arena).
pub type napi_value = *mut c_void;
/// `napi_callback_info` — opaque handle to an in-flight native call's arguments.
pub type napi_callback_info = *mut CbInfo;
/// `napi_status` — `0` (`napi_ok`) on success.
pub type napi_status = c_int;
/// `napi_handle_scope` — opaque; our arena makes scopes no-ops, so this is a non-null token.
pub type napi_handle_scope = *mut c_void;
/// The addon's C callback: `(env, info) -> return value`.
pub type napi_callback = Option<unsafe extern "C" fn(napi_env, napi_callback_info) -> napi_value>;

// napi_status values (subset of the C enum).
const NAPI_OK: napi_status = 0;
const NAPI_INVALID_ARG: napi_status = 1;
const NAPI_OBJECT_EXPECTED: napi_status = 2;
const NAPI_STRING_EXPECTED: napi_status = 3;
const NAPI_NUMBER_EXPECTED: napi_status = 6;
const NAPI_BOOLEAN_EXPECTED: napi_status = 7;
const NAPI_PENDING_EXCEPTION: napi_status = 10;

// napi_valuetype values (the C enum returned by napi_typeof).
const NAPI_UNDEFINED: c_int = 0;
const NAPI_NULL: c_int = 1;
const NAPI_BOOLEAN: c_int = 2;
const NAPI_NUMBER: c_int = 3;
const NAPI_STRING: c_int = 4;
const NAPI_SYMBOL: c_int = 5;
const NAPI_OBJECT: c_int = 6;
const NAPI_FUNCTION: c_int = 7;
const NAPI_BIGINT: c_int = 9;

/// `NAPI_AUTO_LENGTH` — a length argument meaning "the string is NUL-terminated".
const NAPI_AUTO_LENGTH: usize = usize::MAX;

// ---- env / handle machinery ------------------------------------------------------------------

/// The concrete backing of an [`napi_env`]: a pointer to the engine plus a per-call arena of
/// boxed values that keeps every [`napi_value`] alive for the duration of the call.
pub struct Env {
    interp: *mut Ctx,
    // The `Box` is load-bearing, not redundant: a napi_value is a raw pointer into this arena, so
    // each value needs a stable heap address that survives the Vec growing. (clippy::vec_box.)
    #[allow(clippy::vec_box)]
    handles: Vec<Box<Value>>,
    /// An exception raised by the addon (`napi_throw*`), surfaced to JS once the call returns.
    pending: Option<Value>,
    /// The index of the addon in [`NapiState::envs`].
    addon: usize,
    /// What the addon stored with `napi_set_instance_data`.
    instance_data: *mut c_void,
    /// The last failure, for `napi_get_last_error_info`.
    failure: napi_status,
    error_info: napi_extended_error_info,
}

impl Env {
    fn new(interp: *mut Ctx, addon: usize) -> Env {
        Env {
            interp,
            handles: Vec::new(),
            pending: None,
            addon,
            instance_data: std::ptr::null_mut(),
            failure: NAPI_OK,
            error_info: napi_extended_error_info {
                error_message: std::ptr::null(),
                engine_reserved: std::ptr::null_mut(),
                engine_error_code: 0,
                error_code: NAPI_OK,
            },
        }
    }

    fn fail(&mut self, status: napi_status) -> napi_status {
        self.failure = status;
        status
    }

    /// Box a value into the arena and return a stable `napi_value` handle to it.
    fn handle(&mut self, v: Value) -> napi_value {
        let boxed = Box::new(v);
        let ptr = (&*boxed as *const Value) as *mut c_void;
        self.handles.push(boxed);
        ptr
    }

    /// Recover `&mut Ctx`. Unsafe: relies on the call happening on the engine's loop thread.
    #[allow(clippy::mut_from_ref)]
    unsafe fn interp<'a>(&self) -> &'a mut Ctx {
        &mut *self.interp
    }
}

/// Each addon of a realm owns one stable napi_env; individual native calls delimit their handle
/// arenas. The callbacks of an addon receive the same environment identity on its owning loop.
struct EnvCall {
    env: napi_env,
    base: usize,
    outer_pending: Option<Value>,
}
impl EnvCall {
    fn new(ctx: &mut Ctx, addon: usize) -> Self {
        if ctx.host_mut::<NapiState>().is_none() {
            ctx.op_state().put(NapiState::default());
        }
        let pointer = ctx as *mut Ctx;
        let envs = &mut ctx.host_mut::<NapiState>().unwrap().envs;
        while envs.len() <= addon {
            envs.push(Box::new(Env::new(pointer, envs.len())));
        }
        let env = envs[addon].as_mut() as *mut Env;
        unsafe {
            (*env).interp = pointer;
            Self {
                env,
                base: (*env).handles.len(),
                outer_pending: (*env).pending.take(),
            }
        }
    }
}
impl Drop for EnvCall {
    fn drop(&mut self) {
        unsafe {
            (*self.env).handles.truncate(self.base);
            (*self.env).pending = self.outer_pending.take();
        }
    }
}

/// A native call's arguments, behind an [`napi_callback_info`].
pub struct CbInfo {
    this: Value,
    /// `new.target`, for a class that is being constructed.
    new_target: Option<Value>,
    args: Vec<Value>,
    data: *mut c_void,
}

/// Clone the `Value` behind a handle. A null handle reads as `undefined`.
unsafe fn value_of(v: napi_value) -> Value {
    if v.is_null() {
        Value::Undefined
    } else {
        (*(v as *const Value)).clone()
    }
}

/// Read a possibly-NUL-terminated (`NAPI_AUTO_LENGTH`) or length-counted UTF-8 C string.
unsafe fn read_utf8(s: *const c_char, len: usize) -> String {
    if s.is_null() {
        return String::new();
    }
    let bytes: &[u8] = if len == NAPI_AUTO_LENGTH {
        std::ffi::CStr::from_ptr(s).to_bytes()
    } else {
        std::slice::from_raw_parts(s as *const u8, len)
    };
    String::from_utf8_lossy(bytes).into_owned()
}

/// ECMAScript ToInt32 — the coercion `napi_get_value_int32` applies to a non-integral number.
use lumen_common::float::trunc_i32_wrapping as to_int32;

// ---- the JS-function trampoline --------------------------------------------------------------

/// Wrap an addon C callback (`cb` + its `data`) as a lumen function value. When JS calls it, a
/// scoped [`Env`] entry and fresh [`CbInfo`] are built and the C callback is invoked.
fn make_callback_fn(
    interp: &mut Ctx,
    addon: usize,
    name: &str,
    cb: napi_callback,
    data: *mut c_void,
) -> Value {
    // The raw C pointers are Copy and move into a 'static closure. They are not `Send`, but a
    // NativeClosure runs only on the engine's own `!Send` loop thread, so that is fine.
    let closure = move |ip: &mut Ctx, this: Value, args: &[Value]| -> Result<Value, Value> {
        let args = args.to_vec();
        ip.on_driver(move |ip| invoke_napi_callback(ip, addon, cb, data, this, None, &args))
    };
    interp.new_native_fn(name, 0, Rc::new(closure) as Rc<NativeClosure>)
}

/// Drive one call into an addon C callback, translating its return / thrown exception back into
/// the engine's `Result<Value, Value>`.
fn invoke_napi_callback(
    ip: &mut Ctx,
    addon: usize,
    cb: napi_callback,
    data: *mut c_void,
    this: Value,
    new_target: Option<Value>,
    args: &[Value],
) -> Result<Value, Value> {
    let cb = match cb {
        Some(f) => f,
        None => return Ok(Value::Undefined),
    };
    let _loop_guard = tsfn::LoopGuard::enter();
    let call = EnvCall::new(ip, addon);
    let mut info = CbInfo {
        this,
        new_target,
        args: args.to_vec(),
        data,
    };
    let ret = unsafe { cb(call.env, &mut info as *mut CbInfo) };
    if let Some(err) = unsafe { (*call.env).pending.take() } {
        return Err(err);
    }
    Ok(unsafe { value_of(ret) })
}

// ---- the loader op ---------------------------------------------------------------------------

/// Loaded native libraries, kept alive for the process lifetime: an addon's function pointers
/// dangle the moment its library is `dlclose`d, and (like Node) addons are never unloaded.
#[derive(Default)]
pub struct AddonRegistry {
    libs: Vec<DynLib>,
    cleanup_hooks: Vec<(unsafe extern "C" fn(*mut c_void), *mut c_void)>,
}

impl Drop for AddonRegistry {
    fn drop(&mut self) {
        // Hooks execute in reverse registration order while every addon library is mapped.
        while let Some((hook, data)) = self.cleanup_hooks.pop() {
            unsafe { hook(data) };
        }
    }
}

/// Persistent N-API state that outlives individual calls: references (values kept alive past a
/// handle scope), object wraps (native pointers attached to JS objects), promise deferreds, and
/// registered async work. Lives in `OpState`, reached from an [`Env`] via the engine pointer.
#[derive(Default)]
struct NapiState {
    /// The environment of each loaded addon. Boxed: addons keep the pointer.
    #[allow(clippy::vec_box)]
    envs: Vec<Box<Env>>,
    tsfns: std::collections::HashMap<usize, Rc<tsfn::Main>>,
    shutting_down: bool,
    refs: Vec<Option<RefEntry>>,
    ref_free: Vec<usize>,
    /// object heap-address → wrapped native pointer (`napi_wrap`). Finalizers are not run:
    /// memory is reclaimed at process exit, which is sufficient for a run-and-exit tool.
    wraps: std::collections::HashMap<usize, *mut c_void>,
    deferreds: Vec<Option<Deferred>>,
    async_works: Vec<Option<AsyncWork>>,
}

struct RefEntry {
    value: Value,
    count: u32,
}

struct Deferred {
    resolve: Value,
    reject: Value,
}

struct AsyncWork {
    execute: napi_async_execute_callback,
    complete: napi_async_complete_callback,
    data: *mut c_void,
}

/// `napi_ref` — an opaque handle to a reference; internally `index + 1` (non-null) into
/// `NapiState::refs`.
pub type napi_ref = *mut c_void;
/// `napi_deferred` — the resolve/reject side of a promise; `index + 1` into `NapiState::deferreds`.
pub type napi_deferred = *mut c_void;
/// `napi_async_work` — a registered unit of async work; `index + 1` into `NapiState::async_works`.
pub type napi_async_work = *mut c_void;
/// `napi_threadsafe_function` — opaque producer queue owned by one native realm.
pub type napi_threadsafe_function = *mut c_void;

/// The off-thread half of an async work item: `(env, data)`. Must not touch JS.
pub type napi_async_execute_callback = Option<unsafe extern "C" fn(napi_env, *mut c_void)>;
/// The on-loop-thread half of an async work item: `(env, status, data)`.
pub type napi_async_complete_callback =
    Option<unsafe extern "C" fn(napi_env, napi_status, *mut c_void)>;

/// A property descriptor for `napi_define_class` / `napi_define_properties` (C ABI layout).
#[repr(C)]
pub struct napi_property_descriptor {
    utf8name: *const c_char,
    name: napi_value,
    method: napi_callback,
    getter: napi_callback,
    setter: napi_callback,
    value: napi_value,
    attributes: c_int,
    data: *mut c_void,
}

/// `napi_static` attribute bit — the property lives on the constructor, not the prototype.
const NAPI_STATIC: c_int = 1 << 10;
/// `napi_enumerable` attribute bit.
const NAPI_ENUMERABLE: c_int = 1 << 1;

impl Env {
    /// The process-wide N-API state, lazily installed in `OpState`.
    #[allow(clippy::mut_from_ref)]
    unsafe fn napi_state(&self) -> &mut NapiState {
        let os = (*self.interp).op_state();
        if os.get::<NapiState>().is_none() {
            os.put(NapiState::default());
        }
        os.get_mut::<NapiState>().unwrap()
    }
}

/// Encode a `NapiState` slot index as a non-null opaque handle.
fn encode_slot(idx: usize) -> *mut c_void {
    (idx + 1) as *mut c_void
}

/// Decode an opaque handle back to a slot index (`None` for a null handle).
fn decode_slot(handle: *mut c_void) -> Option<usize> {
    if handle.is_null() {
        None
    } else {
        Some(handle as usize - 1)
    }
}

pub(crate) use bindings::Module;

#[lumen_bind::module(name = "__node")]
mod bindings {
    use super::*;

    /// `__node.loadNativeAddon(path)` - dlopen a `.node` addon, run its N-API registration, and
    /// return the exports object.
    #[op(coerce, name = "loadNativeAddon", needs(native))]
    fn load_native_addon(ctx: &mut Ctx, path: String) -> Result<Value, OpError> {
        ctx.on_driver(move |ctx| load_addon_on_driver(ctx, &path).map_err(|e| e.to_value(ctx)))
            .map_err(OpError::from)
    }
}

fn load_addon_on_driver(ctx: &mut Ctx, path: &str) -> Result<Value, OpError> {
    keep_napi_exports();

    let lib = DynLib::open(path)
        .map_err(|e| NativeError::runtime(format!("cannot load native addon '{path}': {e}")))?;
    #[cfg(windows)]
    {
        let missing = lib.missing_host_imports("node.exe");
        if !missing.is_empty() {
            return Err(NativeError::runtime(format!(
                "cannot load native addon '{path}': undefined symbol: {}",
                missing.join(", ")
            ))
            .into());
        }
    }
    let sym = lib.symbol("napi_register_module_v1").ok_or_else(|| {
        NativeError::runtime(format!(
            "'{path}' is not an N-API addon (no napi_register_module_v1)"
        ))
    })?;

    type Register = unsafe extern "C" fn(napi_env, napi_value) -> napi_value;
    let register: Register = unsafe { std::mem::transmute::<*mut c_void, Register>(sym) };

    // Build the exports object and the call env, then hand control to the addon.
    let exports = Value::Obj(ctx.new_object());
    let _loop_guard = tsfn::LoopGuard::enter();
    let addon = ctx.host_mut::<NapiState>().map_or(0, |state| state.envs.len());
    let call = EnvCall::new(ctx, addon);
    let exports_handle = unsafe { (*call.env).handle(exports.clone()) };
    let ret = unsafe { register(call.env, exports_handle) };
    let pending = unsafe { (*call.env).pending.take() };
    let result = if ret.is_null() {
        exports
    } else {
        unsafe { value_of(ret) }
    };

    // Retain the library so its code stays mapped for the process lifetime.
    if ctx.host_mut::<AddonRegistry>().is_none() {
        ctx.op_state().put(AddonRegistry::default());
    }
    ctx.host_mut::<AddonRegistry>().unwrap().libs.push(lib);

    match pending {
        Some(err) => Err(err.into()),
        None => Ok(result),
    }
}

// ---- napi_* C ABI surface --------------------------------------------------------------------
//
// Every function here is `#[no_mangle] extern "C"` so a dlopened addon resolves it. They are the
// host side of the N-API contract; see the module docs for the handle model. Unsupported N-API
// functions are simply absent, so an addon that needs one fails loudly at `dlopen` (RTLD_NOW)
// naming the missing symbol, rather than misbehaving at runtime.

// -- value creation --

#[no_mangle]
pub unsafe extern "C" fn napi_get_undefined(env: napi_env, result: *mut napi_value) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Undefined);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_null(env: napi_env, result: *mut napi_value) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Null);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_global(env: napi_env, result: *mut napi_value) -> napi_status {
    let env = &mut *env;
    let g = env.interp().global_this();
    *result = env.handle(g);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_boolean(
    env: napi_env,
    value: bool,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Bool(value));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_double(
    env: napi_env,
    value: f64,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Num(value));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_int32(
    env: napi_env,
    value: i32,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Num(value as f64));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_uint32(
    env: napi_env,
    value: u32,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Num(value as f64));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_int64(
    env: napi_env,
    value: i64,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    *result = env.handle(Value::Num(value as f64));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_string_utf8(
    env: napi_env,
    s: *const c_char,
    len: usize,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let string = read_utf8(s, len);
    *result = env.handle(Value::from_string(string));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_object(env: napi_env, result: *mut napi_value) -> napi_status {
    let env = &mut *env;
    let o = Value::Obj(env.interp().new_object());
    *result = env.handle(o);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_array(env: napi_env, result: *mut napi_value) -> napi_status {
    let env = &mut *env;
    let a = env.interp().make_array(Vec::new());
    *result = env.handle(a);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_array_with_length(
    env: napi_env,
    length: usize,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let a = env.interp().make_array(vec![Value::Undefined; length]);
    *result = env.handle(a);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_function(
    env: napi_env,
    utf8name: *const c_char,
    length: usize,
    cb: napi_callback,
    data: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let name = read_utf8(utf8name, length);
    let f = make_callback_fn(env.interp(), env.addon, &name, cb, data);
    *result = env.handle(f);
    NAPI_OK
}

// -- value inspection / extraction --

#[no_mangle]
pub unsafe extern "C" fn napi_typeof(
    env: napi_env,
    value: napi_value,
    result: *mut c_int,
) -> napi_status {
    let _ = env;
    let v = value_of(value);
    let t = if matches!(v, Value::Null) {
        NAPI_NULL
    } else {
        match v.type_of() {
            "undefined" => NAPI_UNDEFINED,
            "boolean" => NAPI_BOOLEAN,
            "number" => NAPI_NUMBER,
            "string" => NAPI_STRING,
            "symbol" => NAPI_SYMBOL,
            "bigint" => NAPI_BIGINT,
            "function" => NAPI_FUNCTION,
            _ => NAPI_OBJECT,
        }
    };
    *result = t;
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_double(
    env: napi_env,
    value: napi_value,
    result: *mut f64,
) -> napi_status {
    let _ = env;
    match value_of(value).as_num_opt() {
        Some(n) => {
            *result = n;
            NAPI_OK
        }
        None => (*env).fail(NAPI_NUMBER_EXPECTED),
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_int32(
    env: napi_env,
    value: napi_value,
    result: *mut i32,
) -> napi_status {
    let _ = env;
    match value_of(value).as_num_opt() {
        Some(n) => {
            *result = to_int32(n);
            NAPI_OK
        }
        None => (*env).fail(NAPI_NUMBER_EXPECTED),
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_uint32(
    env: napi_env,
    value: napi_value,
    result: *mut u32,
) -> napi_status {
    let _ = env;
    match value_of(value).as_num_opt() {
        Some(n) => {
            *result = to_int32(n) as u32;
            NAPI_OK
        }
        None => (*env).fail(NAPI_NUMBER_EXPECTED),
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_bool(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    let _ = env;
    match value_of(value) {
        Value::Bool(b) => {
            *result = b;
            NAPI_OK
        }
        _ => (*env).fail(NAPI_BOOLEAN_EXPECTED),
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_string_utf16(
    env: napi_env,
    value: napi_value,
    buf: *mut u16,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    let env = &mut *env;
    let Value::Str(text) = value_of(value) else { return env.fail(NAPI_STRING_EXPECTED) };
    let units = lumen_common::smuggle::utf16_units(&text);
    let copied = if buf.is_null() {
        units.len()
    } else if bufsize == 0 {
        0
    } else {
        let n = units.len().min(bufsize - 1);
        std::ptr::copy_nonoverlapping(units.as_ptr(), buf, n);
        *buf.add(n) = 0;
        n
    };
    if !result.is_null() {
        *result = copied;
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_string_utf8(
    env: napi_env,
    value: napi_value,
    buf: *mut c_char,
    bufsize: usize,
    result: *mut usize,
) -> napi_status {
    let env = &mut *env;
    let v = value_of(value);
    let s = match env.interp().coerce_string(&v) {
        Ok(s) => s,
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };
    let bytes = s.as_bytes();
    if buf.is_null() {
        // Measurement mode: report the byte length (excluding the NUL).
        if !result.is_null() {
            *result = bytes.len();
        }
        return NAPI_OK;
    }
    if bufsize == 0 {
        if !result.is_null() {
            *result = 0;
        }
        return NAPI_OK;
    }
    let n = core::cmp::min(bytes.len(), bufsize - 1);
    std::ptr::copy_nonoverlapping(bytes.as_ptr(), buf as *mut u8, n);
    *buf.add(n) = 0;
    if !result.is_null() {
        *result = n;
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_coerce_to_string(
    env: napi_env,
    value: napi_value,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let v = value_of(value);
    match env.interp().coerce_string(&v) {
        Ok(s) => {
            *result = env.handle(Value::str(s));
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

unsafe fn define_descriptor(
    env: &mut Env,
    target: &Value,
    d: &napi_property_descriptor,
) -> Result<(), Value> {
    let key = if !d.utf8name.is_null() {
        Value::from_string(read_utf8(d.utf8name, NAPI_AUTO_LENGTH))
    } else if !d.name.is_null() {
        value_of(d.name)
    } else {
        return Err(env
            .interp()
            .make_error("TypeError", "native property requires a name"));
    };
    let name = match &key {
        Value::Str(name) => name.to_string(),
        _ => String::new(),
    };
    let descriptor = Value::Obj(env.interp().new_object());
    let enumerable = d.attributes & NAPI_ENUMERABLE != 0;
    env.interp()
        .member_set(&descriptor, "enumerable", Value::Bool(enumerable))?;
    env.interp().member_set(
        &descriptor,
        "configurable",
        Value::Bool(d.attributes & 4 != 0),
    )?;
    if d.getter.is_some() || d.setter.is_some() {
        let getter = d
            .getter
            .map(|_| make_callback_fn(env.interp(), env.addon, &name, d.getter, d.data))
            .unwrap_or(Value::Undefined);
        let setter = d
            .setter
            .map(|_| make_callback_fn(env.interp(), env.addon, &name, d.setter, d.data))
            .unwrap_or(Value::Undefined);
        env.interp().member_set(&descriptor, "get", getter)?;
        env.interp().member_set(&descriptor, "set", setter)?;
    } else {
        let value = if d.method.is_some() {
            make_callback_fn(env.interp(), env.addon, &name, d.method, d.data)
        } else {
            value_of(d.value)
        };
        env.interp().member_set(&descriptor, "value", value)?;
        env.interp()
            .member_set(&descriptor, "writable", Value::Bool(d.attributes & 1 != 0))?;
    }
    env.interp().define_property_value(target, key, &descriptor)
}

#[no_mangle]
pub unsafe extern "C" fn napi_define_properties(
    env: napi_env,
    object: napi_value,
    property_count: usize,
    properties: *const napi_property_descriptor,
) -> napi_status {
    if env.is_null() || object.is_null() || property_count != 0 && properties.is_null() {
        return NAPI_INVALID_ARG;
    }
    let env = &mut *env;
    let object = value_of(object);
    for index in 0..property_count {
        if let Err(error) = define_descriptor(env, &object, &*properties.add(index)) {
            env.pending = Some(error);
            return NAPI_PENDING_EXCEPTION;
        }
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_value_bigint_words(
    env: napi_env,
    value: napi_value,
    sign_bit: *mut i32,
    word_count: *mut usize,
    words: *mut u64,
) -> napi_status {
    if env.is_null()
        || value.is_null()
        || word_count.is_null()
        || sign_bit.is_null() != words.is_null()
    {
        return NAPI_INVALID_ARG;
    }
    let value = value_of(value);
    let Some((negative, magnitude)) = value.bigint_words() else {
        return 17;
    }; // napi_bigint_expected
    if !words.is_null() {
        *sign_bit = i32::from(negative);
        for (index, word) in magnitude.iter().take(*word_count).enumerate() {
            *words.add(index) = *word;
        }
    }
    *word_count = magnitude.len();
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_array_length(
    env: napi_env,
    value: napi_value,
    result: *mut u32,
) -> napi_status {
    if env.is_null() || value.is_null() || result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let env = &mut *env;
    let value = value_of(value);
    match env.interp().is_array_value(&value) {
        Ok(true) => match env.interp().member_get(&value, "length") {
            Ok(length) => {
                *result = length.as_num_opt().unwrap_or(0.0) as u32;
                NAPI_OK
            }
            Err(error) => {
                env.pending = Some(error);
                NAPI_PENDING_EXCEPTION
            }
        },
        Ok(false) => 8, // napi_array_expected
        Err(error) => {
            env.pending = Some(error);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_has_own_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    if env.is_null() || object.is_null() || key.is_null() || result.is_null() {
        return NAPI_INVALID_ARG;
    }
    let env = &mut *env;
    let object = value_of(object);
    let key = value_of(key);
    if !matches!(object, Value::Obj(_)) {
        return 2;
    }
    if !matches!(key, Value::Str(_)) && key.type_of() != "symbol" {
        return 4;
    }
    match env.interp().has_own_property_value(&object, &key) {
        Ok(value) => {
            *result = value;
            NAPI_OK
        }
        Err(error) => {
            env.pending = Some(error);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_add_env_cleanup_hook(
    env: napi_env,
    hook: Option<unsafe extern "C" fn(*mut c_void)>,
    data: *mut c_void,
) -> napi_status {
    if env.is_null() || hook.is_none() {
        return NAPI_INVALID_ARG;
    }
    let ctx = (&mut *env).interp();
    if ctx.host_mut::<AddonRegistry>().is_none() {
        ctx.op_state().put(AddonRegistry::default());
    }
    let hooks = &mut ctx.host_mut::<AddonRegistry>().unwrap().cleanup_hooks;
    let hook = hook.unwrap();
    if hooks
        .iter()
        .any(|(existing, arg)| *existing as usize == hook as usize && *arg == data)
    {
        return NAPI_INVALID_ARG;
    }
    if hooks.len() >= 4096 {
        return 9;
    } // bounded per-realm cleanup registrations
    hooks.push((hook, data));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_remove_env_cleanup_hook(
    env: napi_env,
    hook: Option<unsafe extern "C" fn(*mut c_void)>,
    data: *mut c_void,
) -> napi_status {
    if env.is_null() || hook.is_none() {
        return NAPI_INVALID_ARG;
    }
    let Some(registry) = (&mut *env).interp().host_mut::<AddonRegistry>() else {
        return NAPI_INVALID_ARG;
    };
    let Some(index) = registry
        .cleanup_hooks
        .iter()
        .position(|(existing, arg)| *existing as usize == hook.unwrap() as usize && *arg == data)
    else {
        return NAPI_INVALID_ARG;
    };
    registry.cleanup_hooks.remove(index);
    NAPI_OK
}

// -- properties --

#[no_mangle]
pub unsafe extern "C" fn napi_set_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    value: napi_value,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    let name = read_utf8(utf8name, NAPI_AUTO_LENGTH);
    match env.interp().member_set(&obj, &name, value_of(value)) {
        Ok(()) => NAPI_OK,
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    let name = read_utf8(utf8name, NAPI_AUTO_LENGTH);
    match env.interp().member_get(&obj, &name) {
        Ok(v) => {
            *result = env.handle(v);
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_has_named_property(
    env: napi_env,
    object: napi_value,
    utf8name: *const c_char,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    let name = read_utf8(utf8name, NAPI_AUTO_LENGTH);
    match env.interp().member_get(&obj, &name) {
        Ok(v) => {
            *result = !matches!(v, Value::Undefined);
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_has_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    let object = value_of(object);
    if !matches!(object, Value::Obj(_)) {
        return env.fail(NAPI_OBJECT_EXPECTED);
    }
    match env.interp().reflect_has(&object, &value_of(key)) {
        Ok(found) => {
            *result = found;
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_set_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    value: napi_value,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    let k = match env.interp().coerce_string(&value_of(key)) {
        Ok(k) => k.to_string(),
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };
    match env.interp().member_set(&obj, &k, value_of(value)) {
        Ok(()) => NAPI_OK,
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_property(
    env: napi_env,
    object: napi_value,
    key: napi_value,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    let k = match env.interp().coerce_string(&value_of(key)) {
        Ok(k) => k.to_string(),
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };
    match env.interp().member_get(&obj, &k) {
        Ok(v) => {
            *result = env.handle(v);
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_set_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    value: napi_value,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    match env
        .interp()
        .member_set(&obj, &index.to_string(), value_of(value))
    {
        Ok(()) => NAPI_OK,
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_element(
    env: napi_env,
    object: napi_value,
    index: u32,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(object);
    match env.interp().member_get(&obj, &index.to_string()) {
        Ok(v) => {
            *result = env.handle(v);
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

// -- callbacks / calls --

#[no_mangle]
pub unsafe extern "C" fn napi_get_cb_info(
    env: napi_env,
    cbinfo: napi_callback_info,
    argc: *mut usize,
    argv: *mut napi_value,
    this_arg: *mut napi_value,
    data: *mut *mut c_void,
) -> napi_status {
    let env = &mut *env;
    let info = &*cbinfo;
    if !argc.is_null() {
        let cap = *argc;
        if !argv.is_null() {
            for i in 0..cap {
                let v = info.args.get(i).cloned().unwrap_or(Value::Undefined);
                *argv.add(i) = env.handle(v);
            }
        }
        // Report the true argument count (may exceed the caller's buffer capacity).
        *argc = info.args.len();
    }
    if !this_arg.is_null() {
        *this_arg = env.handle(info.this.clone());
    }
    if !data.is_null() {
        *data = info.data;
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_new_target(
    env: napi_env,
    cbinfo: napi_callback_info,
    result: *mut napi_value,
) -> napi_status {
    *result = match &(*cbinfo).new_target {
        Some(target) => (*env).handle(target.clone()),
        None => std::ptr::null_mut(),
    };
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_call_function(
    env: napi_env,
    recv: napi_value,
    func: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let recv = value_of(recv);
    let func = value_of(func);
    let mut args = Vec::with_capacity(argc);
    for i in 0..argc {
        args.push(value_of(*argv.add(i)));
    }
    match env.interp().invoke(func, recv, &args) {
        Ok(v) => {
            if !result.is_null() {
                *result = env.handle(v);
            }
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

// -- errors / exceptions --

#[no_mangle]
pub unsafe extern "C" fn napi_throw(env: napi_env, error: napi_value) -> napi_status {
    let env = &mut *env;
    env.pending = Some(value_of(error));
    NAPI_OK
}

/// Shared body for the `napi_throw_*_error` family.
unsafe fn throw_named(env: napi_env, kind: &str, msg: *const c_char) -> napi_status {
    let env = &mut *env;
    let message = read_utf8(msg, NAPI_AUTO_LENGTH);
    let err = env.interp().make_error(kind, message);
    env.pending = Some(err);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_throw_error(
    env: napi_env,
    _code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    throw_named(env, "Error", msg)
}

#[no_mangle]
pub unsafe extern "C" fn napi_throw_type_error(
    env: napi_env,
    _code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    throw_named(env, "TypeError", msg)
}

#[no_mangle]
pub unsafe extern "C" fn napi_throw_range_error(
    env: napi_env,
    _code: *const c_char,
    msg: *const c_char,
) -> napi_status {
    throw_named(env, "RangeError", msg)
}

unsafe fn create_named(
    env: napi_env,
    kind: &str,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let message = env
        .interp()
        .coerce_string(&value_of(msg))
        .map(|s| s.to_string())
        .unwrap_or_default();
    let err = env.interp().make_error(kind, message);
    if !code.is_null() {
        if let Err(e) = env.interp().member_set(&err, "code", value_of(code)) {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    }
    *result = env.handle(err);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    create_named(env, "Error", code, msg, result)
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_type_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    create_named(env, "TypeError", code, msg, result)
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_range_error(
    env: napi_env,
    code: napi_value,
    msg: napi_value,
    result: *mut napi_value,
) -> napi_status {
    create_named(env, "RangeError", code, msg, result)
}

/// The names of the `napi_status` values, as Node words them.
const STATUS_TEXT: [&std::ffi::CStr; 23] = [
    c"", c"Invalid argument", c"An object was expected", c"A string was expected",
    c"A string or symbol was expected", c"A function was expected", c"A number was expected",
    c"A boolean was expected", c"An array was expected", c"Unknown failure",
    c"An exception is pending", c"The async work item was cancelled",
    c"napi_escape_handle already called on scope", c"Invalid handle scope usage",
    c"Invalid callback scope usage", c"Thread-safe function queue is full",
    c"Thread-safe function handle is closing", c"A bigint was expected", c"A date was expected",
    c"An arraybuffer was expected", c"A detachable arraybuffer was expected",
    c"Main thread would deadlock", c"External buffers are not allowed",
];

/// Node's record of the last failed call (C ABI layout).
#[repr(C)]
pub struct napi_extended_error_info {
    error_message: *const c_char,
    engine_reserved: *mut c_void,
    engine_error_code: u32,
    error_code: napi_status,
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_last_error_info(
    env: napi_env,
    result: *mut *const napi_extended_error_info,
) -> napi_status {
    let env = &mut *env;
    let status = if env.pending.is_some() { NAPI_PENDING_EXCEPTION } else { env.failure };
    env.error_info.error_code = status;
    env.error_info.error_message = match STATUS_TEXT.get(status as usize) {
        Some(text) if status != NAPI_OK => text.as_ptr(),
        _ => std::ptr::null(),
    };
    env.failure = NAPI_OK;
    *result = &env.error_info;
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_fatal_error(
    location: *const c_char,
    location_len: usize,
    message: *const c_char,
    message_len: usize,
) -> ! {
    eprintln!("FATAL ERROR: {} {}", read_utf8(location, location_len), read_utf8(message, message_len));
    std::process::abort();
}

#[no_mangle]
pub unsafe extern "C" fn napi_is_exception_pending(
    env: napi_env,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    *result = env.pending.is_some();
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_and_clear_last_exception(
    env: napi_env,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let v = env.pending.take().unwrap_or(Value::Undefined);
    *result = env.handle(v);
    NAPI_OK
}

// -- handle scopes (no-ops: our per-call arena keeps every handle alive) --

#[no_mangle]
pub unsafe extern "C" fn napi_open_handle_scope(
    env: napi_env,
    result: *mut napi_handle_scope,
) -> napi_status {
    let _ = env;
    if !result.is_null() {
        // A non-null token; addons only compare it, they don't dereference it.
        *result = 1 as *mut c_void;
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_close_handle_scope(
    env: napi_env,
    scope: napi_handle_scope,
) -> napi_status {
    let _ = (env, scope);
    NAPI_OK
}

/// Handles live as long as the native call, so a scope has nothing to hand out or take back.
#[no_mangle]
pub unsafe extern "C" fn napi_open_escapable_handle_scope(
    env: napi_env,
    result: *mut napi_handle_scope,
) -> napi_status {
    napi_open_handle_scope(env, result)
}

#[no_mangle]
pub unsafe extern "C" fn napi_close_escapable_handle_scope(
    env: napi_env,
    scope: napi_handle_scope,
) -> napi_status {
    napi_close_handle_scope(env, scope)
}

#[no_mangle]
pub unsafe extern "C" fn napi_escape_handle(
    _env: napi_env,
    _scope: napi_handle_scope,
    escapee: napi_value,
    result: *mut napi_value,
) -> napi_status {
    *result = escapee;
    NAPI_OK
}

// -- misc --

#[no_mangle]
pub unsafe extern "C" fn napi_set_instance_data(
    env: napi_env,
    data: *mut c_void,
    _finalize_cb: *mut c_void,
    _finalize_hint: *mut c_void,
) -> napi_status {
    (*env).instance_data = data;
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_instance_data(
    env: napi_env,
    data: *mut *mut c_void,
) -> napi_status {
    *data = (*env).instance_data;
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_version(env: napi_env, result: *mut u32) -> napi_status {
    let _ = env;
    // Node-API version this host targets.
    *result = 8;
    NAPI_OK
}

// -- value predicates --

#[no_mangle]
pub unsafe extern "C" fn napi_is_array(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    match env.interp().is_array_value(&value_of(value)) {
        Ok(is) => {
            *result = is;
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

/// As in Node, every view on an ArrayBuffer counts as a buffer.
#[no_mangle]
pub unsafe extern "C" fn napi_is_buffer(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    *result = env.interp().typed_array_raw(&value_of(value)).is_some();
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_strict_equals(
    env: napi_env,
    lhs: napi_value,
    rhs: napi_value,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    *result = env
        .interp()
        .values_strict_equal(&value_of(lhs), &value_of(rhs));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_is_error(
    env: napi_env,
    value: napi_value,
    result: *mut bool,
) -> napi_status {
    let env = &mut *env;
    *result = env.interp().is_error_value(&value_of(value));
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_prototype(
    env: napi_env,
    object: napi_value,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let proto = env.interp().prototype_of(&value_of(object));
    *result = env.handle(proto);
    NAPI_OK
}

// -- references (values kept alive beyond the handle scope) --

#[no_mangle]
pub unsafe extern "C" fn napi_create_reference(
    env: napi_env,
    value: napi_value,
    initial_refcount: u32,
    result: *mut napi_ref,
) -> napi_status {
    let env = &mut *env;
    let v = value_of(value);
    let state = env.napi_state();
    let entry = RefEntry {
        value: v,
        count: initial_refcount,
    };
    let idx = match state.ref_free.pop() {
        Some(i) => {
            state.refs[i] = Some(entry);
            i
        }
        None => {
            state.refs.push(Some(entry));
            state.refs.len() - 1
        }
    };
    *result = encode_slot(idx);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_delete_reference(env: napi_env, r: napi_ref) -> napi_status {
    let env = &mut *env;
    if let Some(idx) = decode_slot(r) {
        let state = env.napi_state();
        if idx < state.refs.len() && state.refs[idx].take().is_some() {
            state.ref_free.push(idx);
        }
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_reference_value(
    env: napi_env,
    r: napi_ref,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let v = decode_slot(r)
        .and_then(|idx| env.napi_state().refs.get(idx))
        .and_then(|slot| slot.as_ref())
        .map(|e| e.value.clone())
        .unwrap_or(Value::Undefined);
    *result = env.handle(v);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_reference_ref(
    env: napi_env,
    r: napi_ref,
    result: *mut u32,
) -> napi_status {
    let env = &mut *env;
    let mut count = 0;
    if let Some(idx) = decode_slot(r) {
        if let Some(Some(e)) = env.napi_state().refs.get_mut(idx) {
            e.count += 1;
            count = e.count;
        }
    }
    if !result.is_null() {
        *result = count;
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_reference_unref(
    env: napi_env,
    r: napi_ref,
    result: *mut u32,
) -> napi_status {
    let env = &mut *env;
    let mut count = 0;
    if let Some(idx) = decode_slot(r) {
        if let Some(Some(e)) = env.napi_state().refs.get_mut(idx) {
            e.count = e.count.saturating_sub(1);
            count = e.count;
        }
    }
    if !result.is_null() {
        *result = count;
    }
    NAPI_OK
}

// -- object wrapping (attach a native pointer to a JS object) --

#[no_mangle]
pub unsafe extern "C" fn napi_wrap(
    env: napi_env,
    js_object: napi_value,
    native_object: *mut c_void,
    _finalize_cb: *mut c_void,
    _finalize_hint: *mut c_void,
    result: *mut napi_ref,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(js_object);
    let Some(addr) = env.interp().object_addr(&obj) else {
        return NAPI_INVALID_ARG;
    };
    env.napi_state().wraps.insert(addr, native_object);
    // Optionally hand back a reference to the wrapped object.
    if !result.is_null() {
        let mut r: napi_ref = std::ptr::null_mut();
        napi_create_reference(env, js_object, 0, &mut r);
        *result = r;
    }
    NAPI_OK
}

/// Keeps no finalizer, as [`napi_wrap`] does not.
#[no_mangle]
pub unsafe extern "C" fn napi_add_finalizer(
    env: napi_env,
    js_object: napi_value,
    _finalize_data: *mut c_void,
    _finalize_cb: *mut c_void,
    _finalize_hint: *mut c_void,
    result: *mut napi_ref,
) -> napi_status {
    if !matches!(value_of(js_object), Value::Obj(_)) {
        return (*env).fail(NAPI_OBJECT_EXPECTED);
    }
    if result.is_null() {
        return NAPI_OK;
    }
    napi_create_reference(env, js_object, 0, result)
}

#[no_mangle]
pub unsafe extern "C" fn napi_unwrap(
    env: napi_env,
    js_object: napi_value,
    result: *mut *mut c_void,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(js_object);
    let Some(addr) = env.interp().object_addr(&obj) else {
        return NAPI_INVALID_ARG;
    };
    *result = env
        .napi_state()
        .wraps
        .get(&addr)
        .copied()
        .unwrap_or(std::ptr::null_mut());
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_remove_wrap(
    env: napi_env,
    js_object: napi_value,
    result: *mut *mut c_void,
) -> napi_status {
    let env = &mut *env;
    let obj = value_of(js_object);
    let Some(addr) = env.interp().object_addr(&obj) else {
        return NAPI_INVALID_ARG;
    };
    let data = env
        .napi_state()
        .wraps
        .remove(&addr)
        .unwrap_or(std::ptr::null_mut());
    if !result.is_null() {
        *result = data;
    }
    NAPI_OK
}

// -- classes --

#[no_mangle]
pub unsafe extern "C" fn napi_define_class(
    env: napi_env,
    utf8name: *const c_char,
    length: usize,
    constructor: napi_callback,
    data: *mut c_void,
    property_count: usize,
    properties: *const napi_property_descriptor,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let name = read_utf8(utf8name, length);
    let addon = env.addon;
    let interp = env.interp();

    // The prototype instances inherit from, captured by the constructor trampoline so `new`
    // produces an object with the right shape before the C constructor wraps native state onto it.
    let proto = Value::Obj(interp.new_object());
    let proto_for_ctor = proto.clone();
    let closure = move |ip: &mut Ctx, this: Value, args: &[Value]| -> Result<Value, Value> {
        // Under `new`, the construct path passes `this = undefined`; build the instance. A
        // `super()` call passes an existing `this` to graft onto.
        let instance = match this {
            Value::Undefined => ip.new_object_with_proto(&proto_for_ctor),
            other => other,
        };
        let new_target = ip.member_get(&instance, "constructor")?;
        invoke_napi_callback(ip, addon, constructor, data, instance.clone(), Some(new_target), args)?;
        Ok(instance)
    };
    let ctor = interp.new_native_fn(&name, 0, Rc::new(closure) as Rc<NativeClosure>);
    interp.set_constructor_prototype(&ctor, &proto);

    // Attach each declared method / accessor / value to the prototype (or the constructor, for
    // `napi_static` members).
    for i in 0..property_count {
        let d = &*properties.add(i);
        let target = if d.attributes & NAPI_STATIC != 0 {
            ctor.clone()
        } else {
            proto.clone()
        };
        if let Err(error) = define_descriptor(env, &target, d) {
            env.pending = Some(error);
            return NAPI_PENDING_EXCEPTION;
        }
    }

    *result = env.handle(ctor);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_new_instance(
    env: napi_env,
    constructor: napi_value,
    argc: usize,
    argv: *const napi_value,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let ctor = value_of(constructor);
    let mut args = Vec::with_capacity(argc);
    for i in 0..argc {
        args.push(value_of(*argv.add(i)));
    }
    match env.interp().construct_value(ctor, &args) {
        Ok(v) => {
            *result = env.handle(v);
            NAPI_OK
        }
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

// -- promises --

#[no_mangle]
pub unsafe extern "C" fn napi_create_promise(
    env: napi_env,
    deferred: *mut napi_deferred,
    promise: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let interp = env.interp();
    let global = interp.global_this();
    let promise_ctor = match interp.member_get(&global, "Promise") {
        Ok(c) => c,
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };

    // Capture the executor's (resolve, reject) — the Promise constructor calls the executor
    // synchronously, so the slot is populated by the time `construct_value` returns.
    let slot: Rc<std::cell::RefCell<(Value, Value)>> = Rc::new(std::cell::RefCell::new((
        Value::Undefined,
        Value::Undefined,
    )));
    let slot2 = slot.clone();
    let executor = interp.new_native_fn(
        "",
        2,
        Rc::new(move |_ip: &mut Ctx, _this: Value, args: &[Value]| {
            let res = args.first().cloned().unwrap_or(Value::Undefined);
            let rej = args.get(1).cloned().unwrap_or(Value::Undefined);
            *slot2.borrow_mut() = (res, rej);
            Ok(Value::Undefined)
        }) as Rc<NativeClosure>,
    );

    let p = match interp.construct_value(promise_ctor, &[executor]) {
        Ok(p) => p,
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };
    let (resolve, reject) = slot.borrow().clone();

    let state = env.napi_state();
    let idx = {
        state.deferreds.push(Some(Deferred { resolve, reject }));
        state.deferreds.len() - 1
    };
    *deferred = encode_slot(idx);
    *promise = env.handle(p);
    NAPI_OK
}

/// Shared body for resolve/reject: invoke the stored settler with `value` and consume the deferred.
unsafe fn settle_deferred(
    env: napi_env,
    deferred: napi_deferred,
    value: napi_value,
    reject: bool,
) -> napi_status {
    let env = &mut *env;
    let settler = decode_slot(deferred)
        .and_then(|idx| {
            env.napi_state()
                .deferreds
                .get_mut(idx)
                .and_then(|d| d.take())
        })
        .map(|d| if reject { d.reject } else { d.resolve });
    let Some(settler) = settler else {
        return NAPI_INVALID_ARG;
    };
    match env
        .interp()
        .invoke(settler, Value::Undefined, &[value_of(value)])
    {
        Ok(_) => NAPI_OK,
        Err(e) => {
            env.pending = Some(e);
            NAPI_PENDING_EXCEPTION
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn napi_resolve_deferred(
    env: napi_env,
    deferred: napi_deferred,
    resolution: napi_value,
) -> napi_status {
    settle_deferred(env, deferred, resolution, false)
}

#[no_mangle]
pub unsafe extern "C" fn napi_reject_deferred(
    env: napi_env,
    deferred: napi_deferred,
    rejection: napi_value,
) -> napi_status {
    settle_deferred(env, deferred, rejection, true)
}

// -- buffers / typed arrays --

#[no_mangle]
pub unsafe extern "C" fn napi_create_buffer_copy(
    env: napi_env,
    length: usize,
    data: *const c_void,
    result_data: *mut *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    let env = &mut *env;
    let bytes: &[u8] = if data.is_null() || length == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(data as *const u8, length)
    };
    let buf = match env.interp().make_uint8array(bytes) {
        Ok(b) => b,
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };
    if !result_data.is_null() {
        *result_data = env
            .interp()
            .typed_array_raw(&buf)
            .map(|(_, _, p)| p as *mut c_void)
            .unwrap_or(std::ptr::null_mut());
    }
    *result = env.handle(buf);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_create_external_buffer(
    env: napi_env,
    length: usize,
    data: *mut c_void,
    _finalize_cb: *mut c_void,
    _finalize_hint: *mut c_void,
    result: *mut napi_value,
) -> napi_status {
    // No zero-copy over foreign memory: copy the bytes into an engine-owned buffer. The finalize
    // callback is not run (the source is left to the addon / process exit).
    let env = &mut *env;
    let bytes: &[u8] = if data.is_null() || length == 0 {
        &[]
    } else {
        std::slice::from_raw_parts(data as *const u8, length)
    };
    let buf = match env.interp().make_uint8array(bytes) {
        Ok(b) => b,
        Err(e) => {
            env.pending = Some(e);
            return NAPI_PENDING_EXCEPTION;
        }
    };
    *result = env.handle(buf);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_get_typedarray_info(
    env: napi_env,
    typedarray: napi_value,
    ta_type: *mut c_int,
    length: *mut usize,
    data: *mut *mut c_void,
    arraybuffer: *mut napi_value,
    byte_offset: *mut usize,
) -> napi_status {
    let env = &mut *env;
    let v = value_of(typedarray);
    let Some((code, byte_len, ptr)) = env.interp().typed_array_raw(&v) else {
        return NAPI_INVALID_ARG;
    };
    let elem = match code {
        0..=2 => 1usize,
        3 | 4 => 2,
        5..=7 => 4,
        _ => 8,
    };
    if !ta_type.is_null() {
        *ta_type = code as c_int;
    }
    if !length.is_null() {
        *length = byte_len / elem;
    }
    if !data.is_null() {
        *data = ptr as *mut c_void;
    }
    if !byte_offset.is_null() {
        // `data` already points at the view's first element, so the offset relative to it is 0.
        *byte_offset = 0;
    }
    if !arraybuffer.is_null() {
        *arraybuffer = env.handle(Value::Undefined);
    }
    NAPI_OK
}

// -- async work (run synchronously on the loop thread: correct, just not off-thread) --

#[no_mangle]
pub unsafe extern "C" fn napi_create_async_work(
    env: napi_env,
    _async_resource: napi_value,
    _async_resource_name: napi_value,
    execute: napi_async_execute_callback,
    complete: napi_async_complete_callback,
    data: *mut c_void,
    result: *mut napi_async_work,
) -> napi_status {
    let env = &mut *env;
    let state = env.napi_state();
    state.async_works.push(Some(AsyncWork {
        execute,
        complete,
        data,
    }));
    *result = encode_slot(state.async_works.len() - 1);
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_queue_async_work(
    env: napi_env,
    work: napi_async_work,
) -> napi_status {
    let env = &mut *env;
    let Some(w) = decode_slot(work).and_then(|idx| {
        env.napi_state()
            .async_works
            .get_mut(idx)
            .and_then(|w| w.take())
    }) else {
        return NAPI_INVALID_ARG;
    };
    // Run the two halves inline. `execute` must not touch JS (it normally runs off-thread);
    // `complete` runs on the loop thread with JS access, which is where we already are.
    let call = EnvCall::new(env.interp(), env.addon);
    if let Some(execute) = w.execute {
        execute(call.env, w.data);
    }
    if let Some(complete) = w.complete {
        complete(call.env, NAPI_OK, w.data);
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_delete_async_work(
    env: napi_env,
    work: napi_async_work,
) -> napi_status {
    let env = &mut *env;
    if let Some(idx) = decode_slot(work) {
        if let Some(slot) = env.napi_state().async_works.get_mut(idx) {
            *slot = None;
        }
    }
    NAPI_OK
}

#[no_mangle]
pub unsafe extern "C" fn napi_cancel_async_work(
    _env: napi_env,
    _work: napi_async_work,
) -> napi_status {
    // Work runs synchronously on queue, so by the time anything could cancel it, it is done.
    NAPI_OK
}

mod tsfn;
pub use tsfn::{
    napi_acquire_threadsafe_function, napi_call_threadsafe_function,
    napi_create_threadsafe_function, napi_get_threadsafe_function_context,
    napi_ref_threadsafe_function, napi_release_threadsafe_function, napi_unref_threadsafe_function,
};

/// Stop native producers before destroying the realm's JS state or unloading addon libraries.
pub fn shutdown(ctx: &mut Ctx) {
    let addons = ctx.host_mut::<NapiState>().map_or(0, |state| state.envs.len());
    let _scopes: Vec<_> = (0..addons).map(|addon| EnvCall::new(ctx, addon)).collect();
    let hooks = ctx
        .host_mut::<AddonRegistry>()
        .map(|registry| std::mem::take(&mut registry.cleanup_hooks))
        .unwrap_or_default();
    for (hook, data) in hooks.into_iter().rev() {
        unsafe { hook(data) };
    }
    if ctx.host_mut::<NapiState>().is_some() {
        tsfn::shutdown(ctx);
    }
}

/// Every symbol an addon may link against. The Rust link step sees no use of them, so
/// [`keep_napi_exports`] takes their addresses to keep them in the executable. On Windows an
/// executable exports only what the linker is told to, which the `.drectve` section does.
macro_rules! napi_exports {
    ($($name:ident),+ $(,)?) => {
        /// Called once from `loadNativeAddon`.
        pub fn keep_napi_exports() {
            std::hint::black_box([$($name as *const ()),+]);
        }

        #[cfg(windows)]
        const DIRECTIVES: &str = concat!($(" -export:", stringify!($name)),+, " ");

        #[cfg(windows)]
        #[used]
        #[link_section = ".drectve"]
        static EXPORTS: [u8; DIRECTIVES.len()] = {
            let mut bytes = [0; DIRECTIVES.len()];
            bytes.copy_from_slice(DIRECTIVES.as_bytes());
            bytes
        };
    };
}

napi_exports! {
    napi_get_undefined, napi_get_null, napi_get_global, napi_get_boolean, napi_create_double,
    napi_create_int32, napi_create_uint32, napi_create_int64, napi_create_string_utf8,
    napi_create_object, napi_create_array, napi_create_array_with_length, napi_create_function,
    napi_typeof, napi_get_value_double, napi_get_value_int32, napi_get_value_uint32,
    napi_get_value_bool, napi_get_value_string_utf8, napi_coerce_to_string, napi_set_named_property,
    napi_get_named_property, napi_has_named_property, napi_set_property, napi_get_property,
    napi_set_element, napi_get_element, napi_get_cb_info, napi_call_function, napi_throw,
    napi_throw_error, napi_throw_type_error, napi_throw_range_error, napi_create_error,
    napi_is_exception_pending, napi_get_and_clear_last_exception, napi_open_handle_scope,
    napi_close_handle_scope, napi_get_version, napi_strict_equals, napi_is_error,
    napi_get_prototype, napi_create_reference, napi_delete_reference, napi_get_reference_value,
    napi_reference_ref, napi_reference_unref, napi_wrap, napi_unwrap, napi_remove_wrap,
    napi_define_properties, napi_get_value_bigint_words, napi_get_array_length,
    napi_has_own_property, napi_add_env_cleanup_hook, napi_remove_env_cleanup_hook,
    napi_define_class, napi_new_instance, napi_create_promise, napi_resolve_deferred,
    napi_reject_deferred, napi_create_buffer_copy, napi_create_external_buffer,
    napi_get_typedarray_info, napi_create_async_work, napi_queue_async_work, napi_delete_async_work,
    napi_cancel_async_work, napi_create_threadsafe_function, napi_unref_threadsafe_function,
    napi_call_threadsafe_function, napi_acquire_threadsafe_function,
    napi_release_threadsafe_function, napi_get_threadsafe_function_context,
    napi_ref_threadsafe_function, napi_create_type_error, napi_create_range_error,
    napi_get_last_error_info, napi_fatal_error, napi_open_escapable_handle_scope,
    napi_close_escapable_handle_scope, napi_escape_handle, napi_set_instance_data,
    napi_get_instance_data, napi_get_new_target, napi_has_property, napi_is_array, napi_is_buffer,
    napi_add_finalizer, napi_get_value_string_utf16,
}

#[cfg(all(test, feature = "compiler"))]
mod tests {
    use super::*;
    use std::ffi::CString;

    #[test]
    fn to_int32_matches_ecmascript() {
        assert_eq!(to_int32(0.0), 0);
        assert_eq!(to_int32(42.9), 42);
        assert_eq!(to_int32(-1.0), -1);
        assert_eq!(to_int32(4294967296.0), 0); // 2^32 wraps to 0
        assert_eq!(to_int32(4294967297.0), 1); // 2^32 + 1
        assert_eq!(to_int32(2147483648.0), i32::MIN); // 2^31 wraps to negative
        assert_eq!(to_int32(f64::INFINITY), 0);
        assert_eq!(to_int32(f64::NAN), 0);
    }

    #[test]
    fn read_utf8_counted_and_nul_terminated() {
        let s = CString::new("hello").unwrap();
        // NUL-terminated (NAPI_AUTO_LENGTH).
        assert_eq!(unsafe { read_utf8(s.as_ptr(), NAPI_AUTO_LENGTH) }, "hello");
        // Explicit length truncates.
        assert_eq!(unsafe { read_utf8(s.as_ptr(), 3) }, "hel");
        // A null pointer reads as empty.
        assert_eq!(unsafe { read_utf8(std::ptr::null(), NAPI_AUTO_LENGTH) }, "");
    }
    fn eval_value(engine: &mut lumen_host::Engine, source: &str) -> String {
        match engine.eval(source, false).expect("parse test") {
            lumen_js::Completion::Value(value) => value,
            lumen_js::Completion::Throw { name, message } => panic!("{name}: {message}"),
        }
    }
    unsafe extern "C" fn property_callback(env: napi_env, info: napi_callback_info) -> napi_value {
        let value = (*info).data as usize;
        (&mut *env).handle(Value::Num(value as f64))
    }
    unsafe extern "C" fn property_setter(env: napi_env, info: napi_callback_info) -> napi_value {
        let value = (*info).args.first().cloned().unwrap_or(Value::Undefined);
        let env = &mut *env;
        let global = env.interp().global_this();
        env.interp()
            .member_set(&global, "setterValue", value)
            .ok()
            .expect("setter");
        env.handle(Value::Undefined)
    }
    fn descriptor(name: *const c_char, value: napi_value) -> napi_property_descriptor {
        napi_property_descriptor {
            utf8name: name,
            name: std::ptr::null_mut(),
            method: None,
            getter: None,
            setter: None,
            value,
            attributes: 0,
            data: std::ptr::null_mut(),
        }
    }
    unsafe extern "C" fn affinity_callback(env: napi_env, info: napi_callback_info) -> napi_value {
        let log = &mut *((*info).data as *mut Vec<(std::thread::ThreadId, usize)>);
        log.push((std::thread::current().id(), env as usize));
        if let Some(callback) = (*info)
            .args
            .first()
            .filter(|value| value.type_of() == "function")
        {
            (*env)
                .interp()
                .invoke(callback.clone(), Value::Undefined, &[])
                .ok()
                .expect("nested native callback");
        }
        (*env).handle(Value::Num(42.0))
    }
    #[test]
    fn native_callbacks_keep_driver_thread_and_stable_env_across_nested_coroutines_and_moves() {
        let owner = std::thread::current().id();
        let mut log = Vec::<(std::thread::ThreadId, usize)>::new();
        let mut engine = lumen_host::Engine::new();
        let function = make_callback_fn(
            engine.ctx(),
            0,
            "nativeAffinity",
            Some(affinity_callback),
            &mut log as *mut _ as *mut c_void,
        );
        let global = engine.ctx().global_this();
        engine
            .ctx()
            .member_set(&global, "nativeAffinity", function)
            .ok()
            .unwrap();
        eval_value(&mut engine, "nativeAffinity()");
        let mut moved = Box::new(engine);
        eval_value(
            &mut moved,
            r#"var done=false;async function run(){eval('');nativeAffinity();await Promise.resolve();function* nested(){nativeAffinity();yield nativeAffinity()}for(const value of nested()){}await (async()=>{eval('');nativeAffinity()})();nativeAffinity(()=>nativeAffinity());done=true}run();"#,
        );
        moved.run_microtasks();
        assert_eq!(eval_value(&mut moved, "done"), "true");
        assert_eq!(log.len(), 7);
        assert!(log
            .iter()
            .all(|(thread, env)| *thread == owner && *env == log[0].1));
    }

    #[test]
    fn define_properties_preserves_attributes_callbacks_symbols_and_intrinsics() {
        let mut engine = lumen_host::Engine::new();
        let symbol = engine
            .eval_value("Symbol('native')")
            .expect("parse symbol")
            .ok()
            .expect("symbol");
        let mut env = Env::new(engine.ctx() as *mut Ctx, 0);
        let object = Value::Obj(unsafe { env.interp() }.new_object());
        let global = unsafe { env.interp() }.global_this();
        unsafe { env.interp() }
            .member_set(&global, "nativeObject", object.clone())
            .ok()
            .expect("object");
        unsafe { env.interp() }
            .member_set(&global, "nativeSymbol", symbol.clone())
            .ok()
            .expect("symbol");
        let handle = env.handle(object);
        let answer = env.handle(Value::Num(42.0));
        let symbol_handle = env.handle(symbol);
        let data_name = CString::new("answer").unwrap();
        let method_name = CString::new("method").unwrap();
        let accessor_name = CString::new("accessor").unwrap();
        let data = descriptor(data_name.as_ptr(), answer);
        let mut method = descriptor(method_name.as_ptr(), std::ptr::null_mut());
        method.method = Some(property_callback);
        method.data = 73usize as *mut c_void;
        method.attributes = 5;
        let mut accessor = descriptor(accessor_name.as_ptr(), std::ptr::null_mut());
        accessor.getter = Some(property_callback);
        accessor.setter = Some(property_setter);
        accessor.data = 19usize as *mut c_void;
        accessor.attributes = 2;
        let mut symbol_property = descriptor(std::ptr::null(), answer);
        symbol_property.name = symbol_handle;
        symbol_property.attributes = 7 | NAPI_STATIC;
        eval_value(
            &mut engine,
            "Object.defineProperty=()=>{throw new Error('mutated builtin')};",
        );
        assert_eq!(
            unsafe {
                napi_define_properties(
                    &mut env,
                    handle,
                    4,
                    [data, method, accessor, symbol_property].as_ptr(),
                )
            },
            NAPI_OK
        );
        assert_eq!(
            eval_value(
                &mut engine,
                r#"
            nativeObject.accessor=99;
            const d=Object.getOwnPropertyDescriptor(nativeObject,'answer');
            const m=Object.getOwnPropertyDescriptor(nativeObject,'method');
            const a=Object.getOwnPropertyDescriptor(nativeObject,'accessor');
            JSON.stringify([nativeObject.answer,nativeObject.method(),nativeObject.accessor,setterValue,
                nativeObject[nativeSymbol],d.writable,d.enumerable,d.configurable,
                m.writable,m.enumerable,m.configurable,a.enumerable,a.configurable,Object.keys(nativeObject)]);
        "#
            ),
            r#"[42,73,19,99,42,false,false,false,true,false,true,true,false,["accessor"]]"#
        );
        let replacement = descriptor(data_name.as_ptr(), env.handle(Value::Num(7.0)));
        assert_eq!(
            unsafe { napi_define_properties(&mut env, handle, 1, &replacement) },
            NAPI_PENDING_EXCEPTION
        );
        assert!(env.pending.is_some());
    }
    #[test]
    fn native_bigint_words_preserve_sign_zero_and_required_capacity() {
        let mut engine = lumen_host::Engine::new();
        let number = engine
            .eval_value("-((1n << 130n) + 7n)")
            .expect("parse")
            .ok()
            .expect("bigint");
        let mut env = Env::new(engine.ctx() as *mut Ctx, 0);
        let value = env.handle(number);
        let mut count = 0;
        assert_eq!(
            unsafe {
                napi_get_value_bigint_words(
                    &mut env,
                    value,
                    std::ptr::null_mut(),
                    &mut count,
                    std::ptr::null_mut(),
                )
            },
            NAPI_OK
        );
        assert_eq!(count, 3);
        let mut sign = 0;
        let mut words = [99u64; 4];
        count = 1;
        assert_eq!(
            unsafe {
                napi_get_value_bigint_words(
                    &mut env,
                    value,
                    &mut sign,
                    &mut count,
                    words.as_mut_ptr(),
                )
            },
            NAPI_OK
        );
        assert_eq!((sign, count, words), (1, 3, [7, 99, 99, 99]));
        count = 4;
        assert_eq!(
            unsafe {
                napi_get_value_bigint_words(
                    &mut env,
                    value,
                    &mut sign,
                    &mut count,
                    words.as_mut_ptr(),
                )
            },
            NAPI_OK
        );
        assert_eq!(words, [7, 0, 4, 99]);
        let zero = env.handle(Value::bigint_from_i64(0));
        count = 4;
        assert_eq!(
            unsafe {
                napi_get_value_bigint_words(
                    &mut env,
                    zero,
                    &mut sign,
                    &mut count,
                    words.as_mut_ptr(),
                )
            },
            NAPI_OK
        );
        assert_eq!((sign, count), (0, 0));
        let ordinary = env.handle(Value::Num(1.0));
        assert_eq!(
            unsafe {
                napi_get_value_bigint_words(
                    &mut env,
                    ordinary,
                    &mut sign,
                    &mut count,
                    words.as_mut_ptr(),
                )
            },
            17
        );
    }

    #[test]
    fn native_array_and_own_property_queries_use_intrinsics() {
        let mut engine = lumen_host::Engine::new();
        let array = engine
            .eval_value("new Proxy([1,2,3],{})")
            .expect("parse")
            .ok()
            .expect("array");
        let object = engine
            .eval_value("Object.create({inherited:true}, {own:{value:true}})")
            .expect("parse")
            .ok()
            .expect("object");
        eval_value(
            &mut engine,
            "Array.isArray=()=>false; Object.hasOwn=()=>false;",
        );
        let mut env = Env::new(engine.ctx() as *mut Ctx, 0);
        let array = env.handle(array);
        let object = env.handle(object);
        let mut length = 0;
        assert_eq!(
            unsafe { napi_get_array_length(&mut env, array, &mut length) },
            NAPI_OK
        );
        assert_eq!(length, 3);
        assert_eq!(
            unsafe { napi_get_array_length(&mut env, object, &mut length) },
            8
        );
        let mut own = false;
        let key = env.handle(Value::str("own"));
        assert_eq!(
            unsafe { napi_has_own_property(&mut env, object, key, &mut own) },
            NAPI_OK
        );
        assert!(own);
        let inherited = env.handle(Value::str("inherited"));
        assert_eq!(
            unsafe { napi_has_own_property(&mut env, object, inherited, &mut own) },
            NAPI_OK
        );
        assert!(!own);
    }

    unsafe extern "C" fn cleanup_record(data: *mut c_void) {
        (*(data as *mut Vec<usize>)).push(1);
    }
    unsafe extern "C" fn cleanup_record_second(data: *mut c_void) {
        (*(data as *mut Vec<usize>)).push(2);
    }
    #[test]
    fn cleanup_hooks_run_once_in_reverse_order_and_removed_hooks_do_not_run() {
        let mut engine = lumen_host::Engine::new();
        let mut log = Vec::<usize>::new();
        let data = &mut log as *mut _ as *mut c_void;
        let mut env = Env::new(engine.ctx() as *mut Ctx, 0);
        assert_eq!(
            unsafe { napi_add_env_cleanup_hook(&mut env, Some(cleanup_record), data) },
            NAPI_OK
        );
        assert_eq!(
            unsafe { napi_add_env_cleanup_hook(&mut env, Some(cleanup_record), data) },
            NAPI_INVALID_ARG
        );
        assert_eq!(
            unsafe { napi_add_env_cleanup_hook(&mut env, Some(cleanup_record_second), data) },
            NAPI_OK
        );
        assert_eq!(
            unsafe { napi_remove_env_cleanup_hook(&mut env, Some(cleanup_record), data) },
            NAPI_OK
        );
        assert_eq!(
            unsafe { napi_add_env_cleanup_hook(&mut env, Some(cleanup_record), data) },
            NAPI_OK
        );
        drop(env);
        drop(engine);
        assert_eq!(log, [1, 2]);
    }
}
