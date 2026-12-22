//! The GDScript command line, shared by the `lumen-gdscript` binary and the unified `lumen-cli`.
//!
//! - `script.gd`: load the script (static initializers run), instantiate its class (`_init`
//!   runs), then call `main()` when the class declares one, else `test()`.
//! - `--timeout=MS script.gd` (or `LUMEN_TIMEOUT_MS`): stop the script after `MS` milliseconds,
//!   exiting with status 124.
//! - `--godot-test root rel.gd`: run `root/rel.gd` as Godot's GDScript test runner does and print
//!   its result in the runner's format (status line, warnings, output and errors).
//!
//! Scripts load others (`preload`, `load`, `extends "path"`) relative to the script's directory,
//! which is `res://`; `class_name` classes of every script below it are global.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use lumen_common::limits::InterruptHandle;
use lumen_os::access::{Access, AccessOptions, Files};
use lumen_os::sched::Watchdog;

use crate::compile::{self, ErrorKind};
use crate::runtime::{is_interrupt, Runtime};
use crate::value::Value;

/// A script run as a program starts with the first of these it defines.
pub(crate) const ENTRY_METHODS: [&str; 2] = ["main", "test"];

pub const USAGE: &str = "usage: lumen-gdscript ([--timeout=MS] script.gd | --godot-test root script.gd)";

/// Run the command line `args` (after the executable name) and return the exit status. The
/// caller provides a large stack (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    let (access, args) = match AccessOptions::split(args) {
        Ok(split) => split,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            return 2;
        }
    };
    let mut args = args.as_slice();
    let mut timeout_ms = None;
    while let Some(ms) = args.first().and_then(|a| Watchdog::parse_option(a)) {
        match ms {
            Ok(ms) => timeout_ms = Some(ms),
            Err(e) => {
                eprintln!("{e}\n{USAGE}");
                return 2;
            }
        }
        args = &args[1..];
    }
    match args {
        [flag, root, rel] if flag == "--godot-test" => {
            let r = godot_test(Path::new(root), rel);
            print!("{r}");
            let _ = std::io::stdout().flush();
            0
        }
        [path] if !path.starts_with('-') => run_file(Path::new(path), Watchdog::limit_ms(timeout_ms), access),
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

/// Every `.gd` file below `dir`, relative to it with `/` separators.
fn scripts_below(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, d: &Path, out: &mut Vec<String>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
        entries.sort();
        for p in entries {
            if p.is_dir() {
                walk(base, &p, out);
            } else if p.extension().is_some_and(|e| e == "gd") {
                if let Ok(r) = p.strip_prefix(base) {
                    out.push(r.to_string_lossy().replace('\\', "/"));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

/// The `class_name` a script declares (before its first member).
fn declared_class_name(src: &str) -> Option<String> {
    for line in src.lines() {
        let t = line.trim_start();
        if line.starts_with(|c: char| c.is_whitespace()) {
            continue;
        }
        let t = t.strip_prefix("@abstract").map(str::trim_start).unwrap_or(t);
        if let Some(rest) = t.strip_prefix("class_name") {
            let name: String = rest.trim_start().chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            return (!name.is_empty()).then_some(name);
        }
        if t.starts_with("func ") || t.starts_with("var ") || t.starts_with("class ") || t.starts_with("static ") {
            return None;
        }
    }
    None
}

/// Point the runtime's loader at `root` (as `res://`) in `files` and register its global classes.
pub fn setup_project(rt: &mut Runtime, root_dir: &Path, files: &Files) {
    crate::host::install(rt);
    let (root, files) = (root_dir.to_path_buf(), files.clone());
    let read = move |rel: &str| String::from_utf8(files.read_file(&root.join(rel).to_string_lossy(), 0).ok()?).ok();
    for rel in scripts_below(root_dir) {
        if let Some(src) = read(&rel) {
            if let Some(n) = declared_class_name(&src) {
                rt.global_scripts.entry(n.into()).or_insert_with(|| rel.clone().into());
            }
        }
    }
    rt.loader = Some(Box::new(read));
}

/// Shared output: `print` and errors go to one buffer, in order.
fn capture(rt: &mut Runtime) -> Rc<RefCell<String>> {
    let buf = Rc::new(RefCell::new(String::new()));
    let (a, b) = (buf.clone(), buf.clone());
    rt.output = Box::new(move |s| {
        let mut o = a.borrow_mut();
        o.push_str(s);
        o.push('\n');
    });
    rt.err_output = Box::new(move |s| {
        let mut o = b.borrow_mut();
        o.push_str(s);
        o.push('\n');
    });
    buf
}

/// Run `root/rel` as Godot's test runner (`modules/gdscript/tests/gdscript_test_runner.cpp`) and
/// return what it would write to the `.out` file.
pub fn godot_test(root: &Path, rel: &str) -> String {
    let mut rt = Runtime::new();
    setup_project(&mut rt, root, &Files::host());
    let buf = capture(&mut rt);
    let rel = rel.replace('\\', "/");
    let src = match std::fs::read_to_string(root.join(&rel)) {
        Ok(s) => s,
        Err(e) => return format!("GDTEST_LOAD_ERROR\n{e}\n"),
    };
    crate::bind::enter(&mut rt);
    let key: Rc<str> = compile::normalize_path(&rel).into();
    rt.loading.push(key.clone());
    let r = compile::compile_script(&mut rt, &key, &src);
    rt.loading.retain(|p| *p != key);
    let loaded = match r {
        Ok(l) => l,
        Err(e) => {
            return match e.kind {
                ErrorKind::Parser => format!("GDTEST_PARSER_ERROR\n{}\n", e.errors.first().map_or("", |x| x.1.as_str())),
                ErrorKind::Analyzer => {
                    let mut out = String::from("GDTEST_ANALYZER_ERROR\n");
                    for (l, m) in &e.errors {
                        out += &format!(">> ERROR at line {l}: {m}\n");
                    }
                    out
                }
            };
        }
    };
    let mut header = String::new();
    for w in &loaded.warnings {
        header += &format!("~~ WARNING at line {}: ({}) {}\n", w.line, w.code, w.msg);
    }
    rt.scripts.insert(key, loaded.class.clone());
    rt.had_error = false;
    compile::run_static_init(&mut rt, &loaded.class);
    if !rel.contains(".norun.") {
        run_test_function(&mut rt, &loaded.class);
    }
    rt.flush_raw();
    let status = if rt.had_error { "GDTEST_RUNTIME_ERROR" } else { "GDTEST_OK" };
    let body = buf.borrow().clone();
    format!("{status}\n{header}{body}")
}

/// Instantiate the script's class and call `test()`, then free the object unless it is
/// reference counted.
fn run_test_function(rt: &mut Runtime, class: &Value) {
    let Value::Class(g) = class else { return };
    let obj = match crate::lang::instantiate(rt, g, &[]) {
        Ok(o) => o,
        Err(e) => {
            if let Some(m) = e.as_text() {
                rt.engine_error(m, None);
            }
            return;
        }
    };
    if let Err(e) = rt.call_method(&obj, "test", &[]) {
        if let Some(m) = e.as_text() {
            rt.engine_error(m, None);
        }
    }
    run_deferred(rt);
    // SAFETY: classes are immutable once built.
    if !unsafe { crate::class::class_ref(g) }.ref_counted && !crate::ops::is_freed(&obj) {
        let _ = crate::builtins::object::object_methods::free(rt, &obj);
    }
}

/// Run queued `call_deferred` calls (including ones they queue); an interrupt drops the rest.
pub fn run_deferred(rt: &mut Runtime) {
    while !rt.deferred.is_empty() {
        let calls = std::mem::take(&mut rt.deferred);
        for (c, args) in calls {
            if rt.interrupted() {
                rt.deferred.clear();
                return;
            }
            if let Err(e) = rt.call_callable(&c, &args) {
                if let Some(m) = e.as_text().filter(|_| !is_interrupt(&e)) {
                    rt.engine_error(m, None);
                }
            }
        }
    }
}

/// Run a script file (or an image): instantiate it and call `main()` (or `test()`). With
/// `timeout_ms`, the run stops once that has passed and exits with [`Watchdog::EXIT_STATUS`].
pub fn run_file(path: &Path, timeout_ms: Option<u64>, access: Access) -> i32 {
    let mut rt = Runtime::new();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    setup_project(&mut rt, &dir, access.files());
    rt.access = access;
    crate::bind::enter(&mut rt);
    let watchdog = timeout_ms.map(|ms| {
        let handle = InterruptHandle::new();
        rt.set_interrupt(handle.clone());
        Watchdog::start(handle, ms)
    });
    let code = load_and_run(&mut rt, path);
    watchdog.as_ref().and_then(|w| w.report("lumen-gdscript")).unwrap_or(code)
}

fn load_and_run(rt: &mut Runtime, path: &Path) -> i32 {
    if let Ok(bytes) = std::fs::read(path) {
        if lumen_common::aot::vm_image::is_vm_image(&bytes) {
            return run_loaded_image(rt, &bytes);
        }
    }
    let rel = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let class = match compile::load_script(rt, &rel) {
        Ok(c) => c,
        Err(e) => {
            for (l, m) in &e.errors {
                eprintln!("{}:{l}: {m}", path.display());
            }
            return 1;
        }
    };
    run_class(rt, &class)
}

/// Run an image (from a file or embedded in a standalone executable) as [`run_file`] runs a
/// script; `dir` is where scripts the image does not contain load from.
pub fn run_image(image: &[u8], dir: &Path) -> i32 {
    let mut rt = Runtime::new();
    rt.access = Access::full();
    setup_project(&mut rt, dir, &Files::host());
    crate::bind::enter(&mut rt);
    run_loaded_image(&mut rt, image)
}

fn run_loaded_image(rt: &mut Runtime, image: &[u8]) -> i32 {
    match crate::image::load(rt, image) {
        Ok(class) => run_class(rt, &class),
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Instantiate a loaded script class, call `main()` (or `test()`), run deferred calls. An
/// interrupt ends the run quietly (the caller reports it).
fn run_class(rt: &mut Runtime, class: &Value) -> i32 {
    let Value::Class(g) = class else { return 1 };
    let obj = match crate::lang::instantiate(rt, g, &[]) {
        Ok(o) => o,
        Err(e) if is_interrupt(&e) => return 1,
        Err(e) => {
            eprintln!("{}", e.as_text().unwrap_or("error"));
            return 1;
        }
    };
    // SAFETY: as above.
    let k = unsafe { crate::class::class_ref(g) };
    let entry = ENTRY_METHODS.into_iter().find(|n| k.methods.contains_key(*n));
    if let Some(n) = entry {
        if rt.interrupted() || rt.call_method(&obj, n, &[]).is_err_and(|e| is_interrupt(&e)) {
            rt.flush_raw();
            return 1;
        }
    }
    run_deferred(rt);
    rt.flush_raw();
    let _ = std::io::stdout().flush();
    if rt.had_error {
        1
    } else {
        0
    }
}
