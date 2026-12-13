//! WebAssembly bindings for the lumen engine: a persistent [`Session`] wrapping one
//! [`lumen::Engine`], with the wall clock bridged to the host page's `Date.now()` (the engine's
//! `SystemTime` fallback panics on wasm32-unknown-unknown).

use wasm_bindgen::prelude::*;

#[cfg(feature = "runtime")]
mod runtime;

/// Bridge the engine's wall clock to the embedding page.
fn js_clock_ms() -> f64 {
    js_sys::Date::now()
}

/// The engine's WebAssembly JIT host (see `lumen::set_wasm_jit_host`): instantiate a compiled
/// loop over this module's own memory and function table and append its entry to the table.
/// Browsers cap *synchronous* compilation on the main thread (Chrome: 4 KB modules), so a larger
/// loop fails here and stays interpreted — run the engine in a Worker for the full tier.
fn jit_instantiate(bytes: &[u8]) -> Option<u32> {
    use std::sync::atomic::Ordering::Relaxed;
    match instantiate(bytes) {
        Ok(index) => {
            JIT_MODULES.fetch_add(1, Relaxed);
            Some(index)
        }
        Err(e) => {
            JIT_FAILURES.fetch_add(1, Relaxed);
            JIT_LAST_ERROR.with(|l| *l.borrow_mut() = format!("{e:?}"));
            None
        }
    }
}

fn instantiate(bytes: &[u8]) -> Result<u32, JsValue> {
    use js_sys::{Object, Reflect, WebAssembly};
    use wasm_bindgen::JsCast;
    let module = WebAssembly::Module::new(&js_sys::Uint8Array::from(bytes).into())?;
    let table: WebAssembly::Table = wasm_bindgen::function_table().dyn_into()?;
    let env = Object::new();
    Reflect::set(&env, &"memory".into(), &wasm_bindgen::memory())?;
    Reflect::set(&env, &"table".into(), &table)?;
    let imports = Object::new();
    Reflect::set(&imports, &"env".into(), &env)?;
    let instance = WebAssembly::Instance::new(&module, &imports)?;
    let entry: js_sys::Function = Reflect::get(&instance.exports(), &"f0".into())?.dyn_into()?;
    let index = table.grow(1)?;
    table.set(index, &entry)?;
    Ok(index)
}

static JIT_MODULES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static JIT_FAILURES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
thread_local! {
    static JIT_LAST_ERROR: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

/// JIT statistics: `{ modules, failures, lastError }` — WebAssembly modules the JIT host has
/// instantiated (every tier, every language), modules it could not, and the last such error.
#[wasm_bindgen(js_name = jitStats)]
pub fn jit_stats() -> JsValue {
    use std::sync::atomic::Ordering::Relaxed;
    let out = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&out, &"modules".into(), &JIT_MODULES.load(Relaxed).into());
    let _ = js_sys::Reflect::set(&out, &"failures".into(), &JIT_FAILURES.load(Relaxed).into());
    let last = JIT_LAST_ERROR.with(|l| l.borrow().clone());
    let _ = js_sys::Reflect::set(&out, &"lastError".into(), &last.into());
    out.into()
}
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = log)]
    fn console_log(s: &str);
}

/// Log the shared VM's JIT decisions (compiles, failures, retirements) to `console.log`.
#[wasm_bindgen(js_name = enableVmJitLog)]
pub fn enable_vm_jit_log() {
    lumen_vm::bytecode::jit::set_log_sink(console_log);
}

/// Process-wide set-up every session needs: the wall clock and the JIT host.
fn init() {
    lumen::set_host_clock(js_clock_ms);
    lumen::set_wasm_jit_host(jit_instantiate);
}

/// The shared VM's JIT mode (every language on lumen-vm: Luau, the JS shared loop):
/// "off", "on" (hot code), "eager", or "default".
#[wasm_bindgen(js_name = setVmJit)]
pub fn set_vm_jit(mode: &str) {
    use lumen_vm::bytecode::jit::JitMode;
    JitMode::set_process_default(match mode {
        "off" | "0" => Some(JitMode::Off),
        "on" | "1" => Some(JitMode::On),
        "eager" => Some(JitMode::Eager),
        _ => None,
    });
}

/// Run JS functions compiled from now on on the shared register loop of lumen-vm (`true`) or
/// the JS interpreter (`false`).
#[cfg(feature = "shared-loop")]
#[wasm_bindgen(js_name = setJsSharedLoop)]
pub fn set_js_shared_loop(on: bool) {
    lumen::set_js_shared_loop(Some(on));
}

/// GDScript on the shared VM. Each `run` loads `src` as a fresh script (`main.gd`) on a fresh
/// runtime, instantiates it and calls its `main()` (or `test()`).
#[cfg(feature = "gdscript")]
#[wasm_bindgen]
pub struct GdSession;

#[cfg(feature = "gdscript")]
#[wasm_bindgen]
impl GdSession {
    #[wasm_bindgen(constructor)]
    pub fn new() -> GdSession {
        init();
        GdSession
    }

    /// Returns `{ ok, error?, output }`: `output` is what the script printed.
    pub fn run(&mut self, src: &str) -> JsValue {
        use lumen_gdscript::value::Value;
        use std::cell::RefCell;
        use std::rc::Rc;
        let mut rt = lumen_gdscript::runtime::Runtime::new();
        lumen_gdscript::host::install(&mut rt);
        let src = src.to_string();
        rt.loader = Some(Box::new(move |p| (p == "main.gd").then(|| src.clone())));
        let lines = Rc::new(RefCell::new(String::new()));
        let (o, e) = (lines.clone(), lines.clone());
        rt.output = Box::new(move |s| {
            o.borrow_mut().push_str(s);
            o.borrow_mut().push('\n');
        });
        rt.err_output = Box::new(move |s| {
            e.borrow_mut().push_str(s);
            e.borrow_mut().push('\n');
        });
        lumen_gdscript::bind::enter(&mut rt);
        let mut error = None;
        match lumen_gdscript::compile::load_script(&mut rt, "main.gd") {
            Ok(Value::Class(g)) => match lumen_gdscript::lang::instantiate(&mut rt, &g, &[]) {
                Ok(obj) => {
                    // SAFETY: classes are not mutably borrowed once built.
                    let k = unsafe { lumen_gdscript::class::class_ref(&g) };
                    if let Some(n) = ["main", "test"].into_iter().find(|n| k.methods.contains_key(*n)) {
                        let _ = rt.call_method(&obj, n, &[]);
                    }
                    lumen_gdscript::cli::run_deferred(&mut rt);
                }
                Err(e) => error = Some(e.as_text().unwrap_or("error").to_string()),
            },
            Ok(_) => error = Some("not a class".into()),
            Err(e) => error = Some(e.errors.iter().map(|(l, m)| format!("{l}: {m}")).collect::<Vec<_>>().join("\n")),
        }
        rt.flush_raw();
        let failed = error.is_some() || rt.had_error;
        drop(rt);
        let text = lines.borrow().clone();
        run_result(!failed, error, &text)
    }
}

#[cfg(feature = "gdscript")]
impl Default for GdSession {
    fn default() -> Self {
        Self::new()
    }
}

/// `{ ok, error?, output }`, the result of a script session's `run`.
#[cfg(any(feature = "gdscript", feature = "luau", feature = "python"))]
fn run_result(ok: bool, error: Option<String>, output: &str) -> JsValue {
    let out = js_sys::Object::new();
    let set = |k: &str, v: &JsValue| {
        let _ = js_sys::Reflect::set(&out, &JsValue::from_str(k), v);
    };
    set("ok", &JsValue::from_bool(ok));
    if let Some(e) = error {
        set("error", &JsValue::from_str(&e));
    }
    set("output", &JsValue::from_str(output));
    out.into()
}

/// Luau on the shared VM. Each `run` executes `src` as a fresh chunk on a fresh runtime.
#[cfg(feature = "luau")]
#[wasm_bindgen]
pub struct LuauSession;

#[cfg(feature = "luau")]
#[wasm_bindgen]
impl LuauSession {
    #[wasm_bindgen(constructor)]
    pub fn new() -> LuauSession {
        init();
        LuauSession
    }

    /// Returns `{ ok, error?, output }`: `output` is what the script printed.
    pub fn run(&mut self, src: &str) -> JsValue {
        use std::cell::RefCell;
        use std::rc::Rc;
        let mut rt = lumen_luau::runtime::Runtime::new();
        let bytes = Rc::new(RefCell::new(Vec::<u8>::new()));
        let o = bytes.clone();
        rt.output = Box::new(move |b| o.borrow_mut().extend_from_slice(b));
        let r = rt.load(src.as_bytes(), "=main").and_then(|f| rt.run_main(f, &[]));
        let error = r.err().map(|e| lumen_luau::cli::error_report(&rt, &e));
        drop(rt);
        let text = String::from_utf8_lossy(&bytes.borrow()).into_owned();
        run_result(error.is_none(), error, &text)
    }
}

#[cfg(feature = "luau")]
impl Default for LuauSession {
    fn default() -> Self {
        Self::new()
    }
}

/// Python on the shared VM. Each `run` executes `src` as `__main__` of a fresh interpreter.
#[cfg(feature = "python")]
#[wasm_bindgen]
pub struct PySession;

#[cfg(feature = "python")]
struct PyCapture(std::rc::Rc<std::cell::RefCell<Vec<u8>>>);

#[cfg(feature = "python")]
impl lumen_py::vm::Output for PyCapture {
    fn write_stdout(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().extend_from_slice(bytes);
    }
    fn write_stderr(&mut self, bytes: &[u8]) {
        self.0.borrow_mut().extend_from_slice(bytes);
    }
}

#[cfg(feature = "python")]
#[wasm_bindgen]
impl PySession {
    #[wasm_bindgen(constructor)]
    pub fn new() -> PySession {
        init();
        PySession
    }

    /// Returns `{ ok, error?, output }`: `output` is what the script wrote to stdout and stderr.
    pub fn run(&mut self, src: &str) -> JsValue {
        let bytes = std::rc::Rc::new(std::cell::RefCell::new(Vec::<u8>::new()));
        let mut it = lumen_py::vm::Interp::new();
        it.set_output(Box::new(PyCapture(bytes.clone())));
        it.set_argv(&[String::new()]);
        let code = it.run_source(src, "<string>");
        it.finalize_modules();
        it.flush_out();
        drop(it);
        let text = String::from_utf8_lossy(&bytes.borrow()).into_owned();
        run_result(code == 0, (code != 0).then(|| format!("exit status {code}")), &text)
    }
}

#[cfg(feature = "python")]
impl Default for PySession {
    fn default() -> Self {
        Self::new()
    }
}
/// One engine realm, persistent across `eval` calls. `reset()` on the JS
/// side is just dropping it and constructing a new one.
#[wasm_bindgen]
pub struct Session {
    engine: lumen::Engine,
}

#[wasm_bindgen]
impl Session {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Session {
        init();
        let mut engine = lumen::Engine::new();
        // The $262 test harness object is meaningless for an embedder, and its agent machinery
        // needs OS threads (a trap on wasm) — drop it from the global.
        let _ = engine.eval("delete globalThis.$262;", false);
        Session { engine }
    }

    /// Turn this realm's JS JIT tiers off (alse) or back to the default (`true`).
    #[wasm_bindgen(js_name = setJit)]
    pub fn set_jit(&mut self, on: bool) {
        self.engine.set_jit_mode(if on { lumen::JitMode::Hot } else { lumen::JitMode::Disabled });
    }

    /// Evaluate `src` as a script. Returns `{ ok, value?, error?, console: string[] }`:
    /// `value` is the last statement's value rendered to a string, `error` the thrown error or
    /// syntax error, and `console` everything written via `console.*` / `print` during the run.
    pub fn eval(&mut self, src: &str) -> JsValue {
        let result = self.engine.eval(src, false);
        let out = js_sys::Object::new();
        let console = js_sys::Array::new();
        for line in self.engine.take_console() {
            console.push(&JsValue::from_str(&line));
        }
        let set = |k: &str, v: &JsValue| {
            let _ = js_sys::Reflect::set(&out, &JsValue::from_str(k), v);
        };
        match result {
            Ok(lumen::Completion::Value(v)) => {
                set("ok", &JsValue::TRUE);
                set("value", &JsValue::from_str(&v));
            }
            Ok(lumen::Completion::Throw { name, message }) => {
                set("ok", &JsValue::FALSE);
                let text = if name.is_empty() {
                    format!("Uncaught: {message}")
                } else {
                    format!("Uncaught {name}: {message}")
                };
                set("error", &JsValue::from_str(&text));
            }
            Err(e) => {
                set("ok", &JsValue::FALSE);
                set(
                    "error",
                    &JsValue::from_str(&format!("SyntaxError (line {}): {}", e.line, e.message)),
                );
            }
        }
        set("console", &console);
        out.into()
    }
}

impl Default for Session {
    fn default() -> Self {
        Self::new()
    }
}
