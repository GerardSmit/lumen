//! WebAssembly bindings for the lumen engine: a persistent [`Session`] wrapping one
//! [`lumen_js::Engine`], with the wall clock bridged to the host page's `Date.now()` (the engine's
//! `SystemTime` fallback panics on wasm32-unknown-unknown).

use wasm_bindgen::prelude::*;

#[cfg(feature = "runtime")]
mod runtime;

/// Bridge the engine's wall clock to the embedding page.
fn js_clock_ms() -> f64 {
    js_sys::Date::now()
}

/// Module counts and the most recent instantiation error, across all languages.
#[cfg(feature = "jit")]
#[wasm_bindgen(js_name = jitStats)]
pub fn jit_stats() -> JsValue {
    lumen_vm::wasm_host::stats()
}

#[cfg(feature = "jit")]
#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = console, js_name = log)]
    fn console_log(s: &str);
}

/// Log the shared VM's JIT decisions (compiles, failures, retirements) to `console.log`.
#[cfg(feature = "jit")]
#[wasm_bindgen(js_name = enableVmJitLog)]
pub fn enable_vm_jit_log() {
    lumen_vm::bytecode::jit::set_log_sink(console_log);
}

/// Install the wall clock and, when selected, the JIT host.
fn init() {
    lumen_js::set_host_clock(js_clock_ms);
    #[cfg(feature = "jit")]
    lumen_vm::wasm_host::install();
}

/// The shared VM's JIT mode (every language on lumen-vm: JS, Luau, Python, GDScript):
/// "off", "on" (hot code), "leaf-loops", "traces", "eager", or "default".
#[cfg(feature = "jit")]
#[wasm_bindgen(js_name = setVmJit)]
pub fn set_vm_jit(mode: &str) {
    use lumen_vm::bytecode::jit::JitMode;
    JitMode::set_process_default(match mode {
        "off" | "0" => Some(JitMode::Off),
        "on" | "1" => Some(JitMode::On),
        "leaf-loops" => Some(JitMode::LeafLoops),
        "traces" => Some(JitMode::Traces),
        "eager" => Some(JitMode::Eager),
        _ => None,
    });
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
    engine: lumen_js::Engine,
}

#[wasm_bindgen]
impl Session {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Session {
        init();
        let mut engine = lumen_js::Engine::new();
        // The $262 test harness object is meaningless for an embedder, and its agent machinery
        // needs OS threads (a trap on wasm) — drop it from the global.
        let _ = engine.eval("delete globalThis.$262;", false);
        Session { engine }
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
            Ok(lumen_js::Completion::Value(v)) => {
                set("ok", &JsValue::TRUE);
                set("value", &JsValue::from_str(&v));
            }
            Ok(lumen_js::Completion::Throw { name, message }) => {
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

#[cfg(feature = "jit")]
#[wasm_bindgen]
impl Session {
    /// Enable or disable native compilation for this realm.
    #[wasm_bindgen(js_name = setJit)]
    pub fn set_jit(&mut self, on: bool) {
        use lumen_js::JitMode;
        self.engine.set_jit_mode(if on { JitMode::Hot } else { JitMode::Disabled });
    }
}
