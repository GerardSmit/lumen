//! Runtime start-up: what CoreCLR's host does before `Main`.
//!
//! CoreLib expects its host to hand it the runtime properties through `AppContext.Setup` (the
//! `runtimeconfig.json` switches, `System.Globalization.Invariant`, the base directory) and the
//! command line through `Environment.InitializeCommandLineArgs`. CoreLib's invariant engine
//! provides casing and character classification without requiring ICU. On desktop hosts we
//! supply numeric conventions for named cultures unless the app requests invariant data.
//! Embedded targets default to invariant data and UTC. The managed methods are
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

#[derive(Default)]
pub(crate) struct Globalization {
    pub(crate) allow_named: bool,
    pub(crate) named_numbers: bool,
    pub(crate) invariant_time: bool,
}

fn boolean(s: &str) -> Option<bool> {
    if s == "1" || s.eq_ignore_ascii_case("true") {
        Some(true)
    } else if s == "0" || s.eq_ignore_ascii_case("false") {
        Some(false)
    } else {
        None
    }
}

fn globalization(config: &[(String, String)], embedded: bool, env: impl Fn(&str) -> Option<String>) -> Globalization {
    // AppContextConfigHelper consults the environment before runtimeconfig.
    let setting = |property: &str, variable: &str| {
        env(variable).as_deref().and_then(boolean).or_else(|| {
            config.iter().rev().find(|(k, _)| k == property).and_then(|(_, v)| boolean(v))
        })
    };
    let invariant = embedded || setting("System.Globalization.Invariant", "DOTNET_SYSTEM_GLOBALIZATION_INVARIANT").unwrap_or(false);
    let predefined = setting("System.Globalization.PredefinedCulturesOnly", "DOTNET_SYSTEM_GLOBALIZATION_PREDEFINED_CULTURES_ONLY")
        .unwrap_or(invariant);
    let invariant_time = embedded || setting("System.TimeZoneInfo.Invariant", "DOTNET_SYSTEM_TIMEZONE_INVARIANT").unwrap_or(false);
    Globalization { allow_named: !predefined, named_numbers: !predefined && !invariant, invariant_time }
}

/// The runtime properties of the process: Lumen's own switches, then the `configProperties` of
/// the application's `runtimeconfig.json` (which may override them).
pub fn properties(app: &Path) -> Vec<(String, String)> {
    startup_properties(app).0
}

fn startup_properties(app: &Path) -> (Vec<(String, String)>, Globalization) {
    properties_with(app, |k| std::env::var(k).ok())
}

fn properties_with(app: &Path, env: impl Fn(&str) -> Option<String>) -> (Vec<(String, String)>, Globalization) {
    let config = config_properties(app);
    let embedded = cfg!(any(feature = "gc-embedded", target_os = "none", target_arch = "wasm32"));
    let mode = globalization(&config, embedded, env);
    let mut props: Vec<(String, String)> = vec![
        ("System.Globalization.Invariant".into(), "true".into()),
        ("System.Globalization.PredefinedCulturesOnly".into(), (!mode.allow_named).to_string()),
        ("System.TimeZoneInfo.Invariant".into(), mode.invariant_time.to_string()),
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
    for (k, v) in config {
        // These switches have already been resolved above.
        if matches!(k.as_str(), "System.Globalization.Invariant" | "System.Globalization.PredefinedCulturesOnly" | "System.TimeZoneInfo.Invariant") {
            continue;
        }
        match props.iter_mut().find(|(n, _)| *n == k) {
            Some(slot) => slot.1 = v,
            None => props.push((k, v)),
        }
    }
    (props, mode)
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

pub(super) const MAIN_THREAD_ID: i32 = 1;

/// CoreCLR initializes this thread-static before entering managed code.
/// Zero is the unlocked sentinel used by System.Threading.Lock. Older
/// framework versions read the ID directly from the Thread object.
pub(super) fn set_thread_id(rt: &mut Runtime, id: i32) {
    if let Ok(t) = rt.ts.known_type("System.Threading.ManagedThreadId") {
        if let Some(f) = rt.ts.static_field_named(t, "t_currentManagedThreadId") {
            rt.store_static(f, Value::i4(id));
        }
    }
}

/// Hand CoreLib its properties and command line, the way the runtime host does:
/// `AppContext.Setup` (it creates the data store `AppContext.TryGetSwitch` and every
/// `GlobalizationMode` read go through), then `Environment.InitializeCommandLineArgs`. Both take a
/// trailing exception out-pointer in the CoreCLR flavour.
pub fn startup(rt: &mut Runtime, app: &Path) -> Result<(), String> {
    prepare_main(rt, Some(app))
}

/// Preloaded assemblies can run without the host's AppContext setup, but
/// all managed entry points need a nonzero thread ID before the first lock.
pub(crate) fn prepare_main(rt: &mut Runtime, app: Option<&Path>) -> Result<(), String> {
    set_thread_id(rt, MAIN_THREAD_ID);
    let Some(app) = app else { return Ok(()) };
    init_type(rt, "System.String")?;
    set_string_empty(rt)?;
    let (props, mode) = startup_properties(app);
    rt.globalization = mode;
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
    fn properties_enable_the_managed_unicode_engine_and_keep_runtimeconfig_properties() {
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
        assert_eq!(get("X.Count"), Some("3"));
        assert_eq!(get("X.Name"), Some("n"));
        assert!(get("APP_CONTEXT_BASE_DIRECTORY").unwrap().ends_with('/'));
        std::fs::write(
            app.with_extension("runtimeconfig.json"),
            r#"{"runtimeOptions":{"configProperties":{"System.Globalization.PredefinedCulturesOnly":false}}}"#,
        )
        .unwrap();
        let (p, _) = properties_with(&app, |_| None);
        assert!(p.iter().any(|(k, v)| k == "System.Globalization.Invariant" && v == "true"));
        assert!(p.iter().any(|(k, v)| k == "System.Globalization.PredefinedCulturesOnly" && v == "false"));
        let _ = std::fs::remove_file(app.with_extension("runtimeconfig.json"));
    }

    #[test]
    fn missing_runtimeconfig_keeps_the_defaults() {
        let p = properties(Path::new("nowhere/app.dll"));
        assert!(p.iter().any(|(k, v)| k == "System.Globalization.Invariant" && v == "true"));
    }

    #[test]
    fn named_numbers_are_host_only_and_respect_explicit_switches() {
        let host = globalization(&[], false, |_| None);
        assert!(host.allow_named && host.named_numbers && !host.invariant_time);
        let embedded = globalization(&[], true, |_| None);
        assert!(!embedded.allow_named && !embedded.named_numbers && embedded.invariant_time);
        let invariant = ("System.Globalization.Invariant".into(), "true".into());
        let predefined = ("System.Globalization.PredefinedCulturesOnly".into(), "false".into());
        let strict = globalization(std::slice::from_ref(&invariant), false, |_| None);
        assert!(!strict.allow_named);
        let placeholder = globalization(&[invariant, predefined], false, |_| None);
        assert!(placeholder.allow_named && !placeholder.named_numbers);
        let explicit = globalization(&[], false, |k| match k {
            "DOTNET_SYSTEM_GLOBALIZATION_PREDEFINED_CULTURES_ONLY" | "DOTNET_SYSTEM_TIMEZONE_INVARIANT" => Some("1".into()),
            _ => None,
        });
        assert!(!explicit.allow_named && explicit.invariant_time);
    }
}
