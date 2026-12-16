//! Runtime start-up: what CoreCLR's host does before `Main`.
//!
//! CoreLib expects its host to hand it the runtime properties through `AppContext.Setup` (the
//! `runtimeconfig.json` switches, `System.Globalization.Invariant`, the base directory) and the
//! command line through `Environment.InitializeCommandLineArgs`. Lumen starts in invariant
//! globalization mode: culture data is the invariant culture, ICU is never called, and casing and
//! character classification come from CoreLib's embedded Unicode tables. The managed methods are
//! called only when CoreLib's real `Console` is in use (`corelib::legacy_console() == false`) or
//! `LUMEN_CIL_BOOTSTRAP` is set, because they need the object model the P0 table avoids.

use std::path::Path;

use super::framework::CORELIB;
use super::mem;
use crate::runtime::Runtime;
use crate::types::MethodId;
use crate::value::Value;

/// Whether the start-up methods run before `Main`.
pub fn wanted() -> bool {
    !super::legacy_console() || std::env::var_os("LUMEN_CIL_BOOTSTRAP").is_some()
}

/// The runtime properties of the process: Lumen's own switches, then the `configProperties` of
/// the application's `runtimeconfig.json` (which may override them).
pub fn properties(app: &Path) -> Vec<(String, String)> {
    let mut props: Vec<(String, String)> = vec![
        ("System.Globalization.Invariant".into(), "true".into()),
        ("System.Globalization.PredefinedCulturesOnly".into(), "true".into()),
        ("System.Runtime.TieredCompilation".into(), "false".into()),
        ("RUNTIME_IDENTIFIER".into(), runtime_identifier().into()),
    ];
    if let Some(dir) = app.parent().and_then(|d| d.to_str()) {
        let dir = if dir.is_empty() { "." } else { dir };
        let mut base = dir.replace('\\', "/");
        if !base.ends_with('/') {
            base.push('/');
        }
        props.push(("APP_CONTEXT_BASE_DIRECTORY".into(), base));
    }
    if let Some(name) = app.file_name().and_then(|n| n.to_str()) {
        props.push(("ENTRY_ASSEMBLY".into(), name.into()));
    }
    for (k, v) in config_properties(app) {
        // ICU is unavailable. CoreLib can still create named cultures
        // backed by invariant data when PredefinedCulturesOnly is false.
        if k == "System.Globalization.Invariant" {
            continue;
        }
        match props.iter_mut().find(|(n, _)| *n == k) {
            Some(slot) => slot.1 = v,
            None => props.push((k, v)),
        }
    }
    props
}

fn runtime_identifier() -> &'static str {
    if cfg!(windows) {
        "win-x64"
    } else if cfg!(target_os = "macos") {
        "osx-x64"
    } else {
        "linux-x64"
    }
}

/// `runtimeOptions.configProperties` of `<app>.runtimeconfig.json`, values as text (`true`,
/// `false`, numbers and strings, the way the host passes them to the runtime).
pub fn config_properties(app: &Path) -> Vec<(String, String)> {
    use lumen_common::json::{parse, Value as J};
    let Ok(text) = std::fs::read_to_string(app.with_extension("runtimeconfig.json")) else { return Vec::new() };
    let Ok(doc) = parse(&text) else { return Vec::new() };
    let Some(J::Obj(items)) = doc.get("runtimeOptions").and_then(|o| o.get("configProperties")) else { return Vec::new() };
    items
        .iter()
        .filter_map(|(k, v)| {
            let text = match v {
                J::Bool(b) => b.to_string(),
                J::Num(n) if n.fract() == 0.0 => format!("{}", *n as i64),
                J::Num(n) => n.to_string(),
                J::Str(s) => s.clone(),
                _ => return None,
            };
            Some((k.clone(), text))
        })
        .collect()
}

fn utf16_cstring(s: &str) -> usize {
    let units: Vec<u16> = s.encode_utf16().chain(std::iter::once(0)).collect();
    let p = mem::malloc(units.len() * 2, 8, false);
    // SAFETY: `p` is `units.len() * 2` fresh bytes.
    unsafe { mem::bytes_mut(p, units.len() * 2).copy_from_slice(units.iter().flat_map(|u| u.to_le_bytes()).collect::<Vec<u8>>().as_slice()) };
    p
}

fn pointer_array(items: &[String]) -> usize {
    let p = mem::malloc(items.len().max(1) * 8, 8, true);
    for (i, s) in items.iter().enumerate() {
        // SAFETY: slot `i` is inside the array just allocated.
        unsafe { mem::write::<usize>(p + i * 8, utf16_cstring(s)) };
    }
    p
}

fn free_pointer_array(p: usize, n: usize) {
    for i in 0..n {
        // SAFETY: slot `i` was written by `pointer_array`.
        mem::free(unsafe { mem::read::<usize>(p + i * 8) });
    }
    mem::free(p);
}

/// The method `ty::name` of CoreLib with `arity` parameters.
pub(crate) fn corelib_method(rt: &mut Runtime, namespace: &str, ty: &str, name: &str, arity: usize) -> Result<MethodId, String> {
    let asm = rt.ts.universe.assembly_named(CORELIB).ok_or_else(|| format!("{CORELIB} was not found in the framework search path"))?;
    let def = rt.ts.universe.find_in(asm, namespace, ty).ok_or_else(|| format!("{namespace}.{ty} is not in {CORELIB}"))?;
    let t = rt.ts.type_from_def(def)?;
    rt.ts
        .ty(t)
        .methods
        .iter()
        .copied()
        .find(|&m| rt.ts.method(m).name == name && rt.ts.method(m).sig().params.len() == arity)
        .ok_or_else(|| format!("{namespace}.{ty}.{name} with {arity} parameters is not in {CORELIB}"))
}

fn call(rt: &mut Runtime, m: MethodId, args: &[Value]) -> Result<Value, String> {
    let f = rt.method_value(m);
    let th = rt.th;
    // SAFETY: the main thread outlives the call and nothing else holds a reference to it.
    lumen_vm::bytecode::call1(rt, unsafe { &mut *th }, f, args).map_err(|e| rt.exception_text(&e))
}

/// The managed method `ty::name` taking `arity` parameters, or else one taking `fallback`.
fn startup_method(rt: &mut Runtime, ty: &str, name: &str, arity: usize, fallback: usize) -> Result<(MethodId, usize), String> {
    match corelib_method(rt, "System", ty, name, arity) {
        Ok(m) => Ok((m, arity)),
        Err(_) => corelib_method(rt, "System", ty, name, fallback).map(|m| (m, fallback)),
    }
}

fn check_exception_slot(slot: usize, what: &str) -> Result<(), String> {
    // SAFETY: `slot` is the 8-byte cell the caller allocated for the callee's exception out-parameter.
    if unsafe { mem::read::<usize>(slot) } != 0 {
        return Err(format!("{what} threw"));
    }
    Ok(())
}

/// Run the static constructor of a framework type the translator does not trigger itself.
fn init_type(rt: &mut Runtime, name: &'static str) -> Result<(), String> {
    let t = rt.ts.known_type(name)?;
    let th = rt.th;
    // SAFETY: the main thread outlives the call and nothing else holds a reference to it.
    rt.ensure_class_init(unsafe { &mut *th }, t).map_err(|e| rt.exception_text(&e))
}

/// `String.Empty` is set by the runtime in CoreCLR, not by a static constructor.
fn set_string_empty(rt: &mut Runtime) -> Result<(), String> {
    let t = rt.ts.known_type("System.String")?;
    let f = rt.ts.static_field_named(t, "Empty").ok_or("System.String.Empty is missing")?;
    let empty = rt.intern("").map_err(|e| rt.exception_text(&e))?;
    rt.store_static(f, empty);
    Ok(())
}

/// Hand CoreLib its properties and command line, the way the runtime host does:
/// `AppContext.Setup` (it creates the data store `AppContext.TryGetSwitch` and every
/// `GlobalizationMode` read go through), then `Environment.InitializeCommandLineArgs`. Both take a
/// trailing exception out-pointer in the CoreCLR flavour.
pub fn startup(rt: &mut Runtime, app: &Path) -> Result<(), String> {
    init_type(rt, "System.String")?;
    set_string_empty(rt)?;
    let props = properties(app);
    let (names, values): (Vec<String>, Vec<String>) = props.into_iter().unzip();
    let (setup, arity) = startup_method(rt, "AppContext", "Setup", 4, 3)?;
    let (pn, pv) = (pointer_array(&names), pointer_array(&values));
    let exc = mem::malloc(8, 8, true);
    let mut args = vec![Value::Ptr(pn), Value::Ptr(pv), Value::i4(names.len() as i32)];
    if arity == 4 {
        args.push(Value::Ptr(exc));
    }
    let r = call(rt, setup, &args);
    free_pointer_array(pn, names.len());
    free_pointer_array(pv, values.len());
    let checked = r.and_then(|_| check_exception_slot(exc, "AppContext.Setup"));
    mem::free(exc);
    checked?;

    if let Ok((init, arity)) = startup_method(rt, "Environment", "InitializeCommandLineArgs", 5, 3) {
        let exe = utf16_cstring(&app.to_string_lossy());
        let argv = pointer_array(&[]);
        let (result, exc) = (mem::malloc(8, 8, true), mem::malloc(8, 8, true));
        let mut args = vec![Value::Ptr(exe), Value::i4(0), Value::Ptr(argv)];
        if arity == 5 {
            args.extend([Value::Ptr(result), Value::Ptr(exc)]);
        }
        let r = call(rt, init, &args);
        let checked = r.and_then(|_| check_exception_slot(exc, "Environment.InitializeCommandLineArgs"));
        for p in [exe, argv, result, exc] {
            mem::free(p);
        }
        checked?;
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn properties_are_invariant_and_runtimeconfig_adds_the_rest() {
        let dir = std::env::temp_dir().join("lumen-cil-bootstrap-test");
        std::fs::create_dir_all(&dir).unwrap();
        let app = dir.join("app.dll");
        std::fs::write(
            app.with_extension("runtimeconfig.json"),
            r#"{"runtimeOptions":{"configProperties":{"System.Globalization.Invariant":false,"X.Count":3,"X.Name":"n"}}}"#,
        )
        .unwrap();
        let p = properties(&app);
        let get = |k: &str| p.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        assert_eq!(get("System.Globalization.Invariant"), Some("true"));
        assert_eq!(get("System.Globalization.PredefinedCulturesOnly"), Some("true"));
        assert_eq!(get("X.Count"), Some("3"));
        assert_eq!(get("X.Name"), Some("n"));
        assert!(get("APP_CONTEXT_BASE_DIRECTORY").unwrap().ends_with('/'));
        std::fs::write(
            app.with_extension("runtimeconfig.json"),
            r#"{"runtimeOptions":{"configProperties":{"System.Globalization.PredefinedCulturesOnly":false}}}"#,
        )
        .unwrap();
        let p = properties(&app);
        assert!(p.iter().any(|(k, v)| k == "System.Globalization.Invariant" && v == "true"));
        assert!(p.iter().any(|(k, v)| k == "System.Globalization.PredefinedCulturesOnly" && v == "false"));
        let _ = std::fs::remove_file(app.with_extension("runtimeconfig.json"));
    }

    #[test]
    fn missing_runtimeconfig_keeps_the_defaults() {
        let p = properties(Path::new("nowhere/app.dll"));
        assert!(p.iter().any(|(k, v)| k == "System.Globalization.Invariant" && v == "true"));
    }
}
