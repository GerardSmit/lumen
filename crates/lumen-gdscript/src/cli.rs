//! The GDScript command line, shared by the `lumen-gdscript` binary and the unified `lumen-cli`.
//!
//! - `script.gd`: load the script (static initializers run), instantiate its class (`_init`
//!   runs), then call `main()` when the class declares one, else `test()`.
//! - `--godot-test root rel.gd`: run `root/rel.gd` as Godot's GDScript test runner does and print
//!   its result in the runner's format (status line, warnings, output and errors).
//!
//! Scripts load others (`preload`, `load`, `extends "path"`) relative to the script's directory,
//! which is `res://`; `class_name` classes of every script below it are global.

use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use crate::compile::{self, ErrorKind};
use crate::runtime::Runtime;
use crate::value::Value;

pub const USAGE: &str = "usage: lumen-gdscript (script.gd | --godot-test root script.gd)";

/// Run the command line `args` (after the executable name) and return the exit status. The
/// caller provides a large stack (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    match args {
        [flag, root, rel] if flag == "--godot-test" => {
            let r = godot_test(Path::new(root), rel);
            print!("{r}");
            let _ = std::io::stdout().flush();
            0
        }
        [path] if !path.starts_with('-') => run_file(Path::new(path)),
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

/// Point the runtime's loader at `root` (as `res://`) and register its global classes.
pub fn setup_project(rt: &mut Runtime, root: &Path) {
    crate::host::install(rt);
    let root = root.to_path_buf();
    for rel in scripts_below(&root) {
        if let Ok(src) = std::fs::read_to_string(root.join(&rel)) {
            if let Some(n) = declared_class_name(&src) {
                rt.global_scripts.entry(n.into()).or_insert_with(|| rel.clone().into());
            }
        }
    }
    rt.loader = Some(Box::new(move |p| std::fs::read_to_string(root.join(p)).ok()));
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
    setup_project(&mut rt, root);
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

/// Run queued `call_deferred` calls (including ones they queue).
pub fn run_deferred(rt: &mut Runtime) {
    while !rt.deferred.is_empty() {
        let calls = std::mem::take(&mut rt.deferred);
        for (c, args) in calls {
            if let Err(e) = rt.call_callable(&c, &args) {
                if let Some(m) = e.as_text() {
                    rt.engine_error(m, None);
                }
            }
        }
    }
}

/// Run a script file: instantiate it and call `main()` (or `test()`).
pub fn run_file(path: &Path) -> i32 {
    if let Ok(bytes) = std::fs::read(path) {
        if lumen_common::aot::vm_image::is_vm_image(&bytes) {
            return run_image(&bytes, path.parent().unwrap_or(Path::new("")));
        }
    }
    let mut rt = Runtime::new();
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    setup_project(&mut rt, &dir);
    crate::bind::enter(&mut rt);
    let rel = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let class = match compile::load_script(&mut rt, &rel) {
        Ok(c) => c,
        Err(e) => {
            for (l, m) in &e.errors {
                eprintln!("{}:{l}: {m}", path.display());
            }
            return 1;
        }
    };
    run_class(&mut rt, &class)
}

/// Run an image (from a file or embedded in a standalone executable) as [`run_file`] runs a
/// script; `dir` is where scripts the image does not contain load from.
pub fn run_image(image: &[u8], dir: &Path) -> i32 {
    let mut rt = Runtime::new();
    setup_project(&mut rt, dir);
    crate::bind::enter(&mut rt);
    match crate::image::load(&mut rt, image) {
        Ok(class) => run_class(&mut rt, &class),
        Err(e) => {
            eprintln!("{e}");
            1
        }
    }
}

/// Instantiate a loaded script class, call `main()` (or `test()`), run deferred calls.
fn run_class(rt: &mut Runtime, class: &Value) -> i32 {
    let Value::Class(g) = class else { return 1 };
    let obj = match crate::lang::instantiate(rt, g, &[]) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{}", e.as_text().unwrap_or("error"));
            return 1;
        }
    };
    // SAFETY: as above.
    let k = unsafe { crate::class::class_ref(g) };
    let entry = ["main", "test"].into_iter().find(|n| k.methods.contains_key(*n));
    if let Some(n) = entry {
        let _ = rt.call_method(&obj, n, &[]);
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
