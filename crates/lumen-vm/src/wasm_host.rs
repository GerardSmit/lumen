//! Browser host for the shared compiler. All languages in one wasm-bindgen
//! instance share its linear memory, growable table and compilation statistics.
//! A rejected module leaves its code interpreted.

use wasm_bindgen::prelude::*;

/// Install the browser host once per instance. Link with `--growable-table`.
pub fn install() {
    crate::exec::native::set_wasm_host(jit_instantiate);
}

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

/// Module counts and the most recent instantiation error, across all languages.
pub fn stats() -> JsValue {
    use std::sync::atomic::Ordering::Relaxed;
    let out = js_sys::Object::new();
    let _ = js_sys::Reflect::set(&out, &"modules".into(), &JIT_MODULES.load(Relaxed).into());
    let _ = js_sys::Reflect::set(&out, &"failures".into(), &JIT_FAILURES.load(Relaxed).into());
    let last = JIT_LAST_ERROR.with(|l| l.borrow().clone());
    let _ = js_sys::Reflect::set(&out, &"lastError".into(), &last.into());
    out.into()
}
