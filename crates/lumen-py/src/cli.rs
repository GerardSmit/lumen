//! The `lumen-py` command line: option parsing, the `--timeout` watchdog and Ctrl-C.
//!
//! `--permission` runs the script with only what the `--allow-*` options give it (see
//! [`AccessOptions`]); the script file itself may always be read.

use crate::limits::DEFAULT_INT_MAX_STR_DIGITS;
use crate::object::Value;
use crate::platform::{Access, StdPlatform};
use crate::vm::{dict_get_str, dict_set_str, Interp};
#[cfg(not(target_arch = "wasm32"))]
use lumen_common::limits::Deadline;
use lumen_os::access::AccessOptions;
use std::io::{IsTerminal, Read};
use std::sync::atomic::{AtomicU64, Ordering};

const USAGE: &str =
    "usage: lumen-py [--timeout=MS] [--max-memory=MB] [--permission [--allow-*]] [-X int_max_str_digits=N] [-i] [<script.py> | -m module | -c command | -] [args]\n";

/// Syntax errors that mean the input stops mid-statement, so the prompt reads another line.
const INCOMPLETE: &[&str] = &["was never closed", "unterminated triple-quoted", "unexpected EOF"];

/// The interactive interpreter, as CPython's basic REPL (`PyRun_InteractiveLoop`): lines are read
/// with the builtin `input` (so `sys.stdin` keeps one buffer) under `sys.ps1` / `sys.ps2`,
/// compiled in interactive mode (expression statements print through `sys.displayhook`) and run
/// in `__main__`. A compound statement reads up to a blank line, other input until it compiles.
fn repl(it: &mut Interp) -> i32 {
    let main = it.new_module("__main__");
    let globals = it.module_dict(&main);
    dict_set_str(&globals, "__builtins__", Value::Obj(it.builtins.clone()));
    it.register_module("__main__", &main);
    it.main_globals = Some(globals.clone());
    if let Some(sys) = it.sys_module.clone() {
        let d = it.module_dict(&sys);
        dict_set_str(&d, "ps1", Value::str(">>> "));
        dict_set_str(&d, "ps2", Value::str("... "));
    }
    let version = sys_str(it, "version");
    let platform = sys_str(it, "platform");
    it.write_stderr(&format!(
        "Python {version} on {platform} (lumen)\nType \"help\", \"copyright\", \"credits\" or \"license\" for more information.\n",
    ));
    let Some(input) = dict_get_str(&it.builtins, "input") else { return 1 };
    let mut lines: Vec<String> = Vec::new();
    let code = loop {
        let ps = if lines.is_empty() { "ps1" } else { "ps2" };
        let prompt = Value::str(&sys_str(it, ps));
        let line = match it.call(&input, vec![prompt], Vec::new()) {
            Ok(v) => it.str_of(&v).unwrap_or_default(),
            Err(e) if it.exc_is(&e, "EOFError") => {
                it.write_stderr("\n");
                break 0;
            }
            Err(e) if it.exc_is(&e, "KeyboardInterrupt") => {
                it.interrupt.clear();
                it.write_stderr("\nKeyboardInterrupt\n");
                lines.clear();
                continue;
            }
            Err(e) => break it.report_uncaught(&e),
        };
        let blank = line.trim().is_empty();
        lines.push(line);
        let opens_block = lines[0].trim_end().ends_with(':') || lines.last().is_some_and(|l| l.ends_with('\\'));
        if !blank && opens_block {
            continue;
        }
        let src = lines.join("\n") + "\n";
        let compiled = match it.compile_source_mode(&src, "<stdin>", true) {
            Ok(c) => c,
            Err(e) => {
                let msg = it.get_attr_str(&Value::Obj(e.clone()), "msg").ok().and_then(|m| it.str_of(&m).ok());
                if !blank && msg.is_some_and(|m| INCOMPLETE.iter().any(|p| m.contains(p))) {
                    continue;
                }
                lines.clear();
                it.report_uncaught(&e);
                continue;
            }
        };
        lines.clear();
        if let Err(e) = it.run_code(compiled, globals.clone(), globals.clone()) {
            if it.exc_is(&e, "SystemExit") {
                break it.report_uncaught(&e);
            }
            if it.exc_is(&e, "KeyboardInterrupt") {
                it.interrupt.clear();
            }
            it.flush_out();
            it.report_uncaught(&e);
        }
    };
    it.run_exit_hooks();
    code
}

/// `str(sys.<name>)`, or empty.
fn sys_str(it: &mut Interp, name: &str) -> String {
    let v = it.sys_module.clone().and_then(|m| dict_get_str(&it.module_dict(&m), name));
    v.and_then(|v| it.str_of(&v).ok()).unwrap_or_default()
}

/// What runs as `__main__`.
enum Target<'a> {
    Script(&'a str),
    Module(&'a str),
    Command(&'a str),
    /// The program on standard input: `-`, or no script while stdin is not a terminal.
    Stdin,
    /// The interactive interpreter: no script, with `-i` or while stdin is a terminal.
    Repl,
}

/// The `--timeout` budget in ms once it ran out (0 while it has not).
static TIMED_OUT_AFTER: AtomicU64 = AtomicU64::new(0);

struct Options {
    timeout_ms: Option<u64>,
    max_memory_mb: Option<u64>,
    int_max_str_digits: usize,
    script_args: Vec<String>,
    access: Access,
    /// `-i`: the interactive prompt even when stdin is not a terminal (with no script).
    interactive: bool,
}

fn invalid_digits_limit(origin: &str) -> String {
    format!(
        "Fatal Python error: config_init_int_max_str_digits: {origin}: invalid limit; must be >= {} or 0 for unlimited.\n",
        crate::limits::INT_MAX_STR_DIGITS_THRESHOLD
    )
}

fn parse_digits_limit(text: &str, origin: &str) -> Result<usize, String> {
    match text.trim().parse::<usize>() {
        Ok(n) if n == 0 || n >= crate::limits::INT_MAX_STR_DIGITS_THRESHOLD => Ok(n),
        _ => Err(invalid_digits_limit(origin)),
    }
}

fn parse_args(args: &[String]) -> Result<Options, String> {
    let mut opts = Options {
        timeout_ms: None,
        max_memory_mb: None,
        int_max_str_digits: DEFAULT_INT_MAX_STR_DIGITS,
        script_args: Vec::new(),
        access: Access::full(),
        interactive: false,
    };
    let mut digits_from_x = false;
    let mut access = AccessOptions::default();
    let mut restricted = false;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if let Some(v) = a.strip_prefix("--timeout=") {
            opts.timeout_ms = Some(
                v.parse()
                    .map_err(|_| format!("lumen-py: invalid value for --timeout={v}\n"))?,
            );
        } else if let Some(v) = a.strip_prefix("--max-memory=") {
            opts.max_memory_mb = Some(
                v.parse()
                    .map_err(|_| format!("lumen-py: invalid value for --max-memory={v}\n"))?,
            );
        } else if a == "-X" || (a.starts_with("-X") && a.len() > 2) {
            let spec = if a == "-X" {
                i += 1;
                args.get(i)
                    .map(String::as_str)
                    .ok_or_else(|| "Argument expected for the -X option\n".to_string())?
            } else {
                &a[2..]
            };
            if let Some(v) = spec.strip_prefix("int_max_str_digits=") {
                opts.int_max_str_digits = parse_digits_limit(v, "-X int_max_str_digits")?;
                digits_from_x = true;
            } else if spec == "int_max_str_digits" {
                return Err(invalid_digits_limit("-X int_max_str_digits"));
            }
        } else if access.take(a) {
            restricted |= !a.starts_with("--allow-");
        } else if a == "-i" {
            opts.interactive = true;
        } else if matches!(a, "-I" | "-E" | "-s" | "-B" | "-u" | "-q") {
        } else if a == "--" {
            i += 1;
            break;
        } else {
            break;
        }
        i += 1;
    }
    opts.script_args = args[i..].to_vec();
    let script = opts.script_args.first().filter(|a| !a.starts_with('-') && !a.ends_with('*'));
    if let Some(script) = script.filter(|_| restricted) {
        access.take(&format!("--allow-fs-read={script}"));
    }
    opts.access = access.access().map_err(|e| format!("lumen-py: {e}\n"))?;
    if !digits_from_x {
        if let Ok(v) = std::env::var("PYTHONINTMAXSTRDIGITS") {
            opts.int_max_str_digits = parse_digits_limit(&v, "PYTHONINTMAXSTRDIGITS")?;
        }
    }
    if opts.timeout_ms.is_none() {
        opts.timeout_ms = std::env::var("LUMEN_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.trim().parse().ok());
    }
    Ok(opts)
}

/// Runs the script named by the arguments (after any options) on the calling thread and returns
/// the process exit status. The interpreter recurses natively, so the caller needs a large
/// stack.
pub fn run_main(args: &[String]) -> i32 {
    TIMED_OUT_AFTER.store(0, Ordering::SeqCst);
    let opts = match parse_args(args) {
        Ok(o) => o,
        Err(msg) => {
            eprint!("{msg}");
            return if msg.starts_with("Fatal") { 1 } else { 2 };
        }
    };
    let mut it = Interp::with_platform(Box::new(StdPlatform::with_access(&opts.access)));
    let target = match opts.script_args.first().map(String::as_str) {
        Some(flag @ ("-m" | "-c")) => match opts.script_args.get(1) {
            Some(arg) if flag == "-m" => Target::Module(arg),
            Some(arg) => Target::Command(arg),
            None => {
                it.write_stderr(&format!("Argument expected for the {flag} option\n{USAGE}{}", AccessOptions::USAGE));
                return 2;
            }
        },
        Some("-") => Target::Stdin,
        Some(path) => Target::Script(path),
        None if opts.interactive || std::io::stdin().is_terminal() => Target::Repl,
        None => Target::Stdin,
    };
    it.set_int_max_str_digits(opts.int_max_str_digits);
    if let Some(mb) = opts.max_memory_mb.filter(|&mb| mb > 0) {
        it.set_heap_limit((mb as usize).saturating_mul(1 << 20));
    }
    if let Some(ms) = opts.timeout_ms.filter(|&ms| ms > 0) {
        start_watchdog(&it, ms);
    }
    crate::builtins::signalm::install_default_handlers(&mut it);
    // `sys.path[0]` is the script's directory, or the working directory for -m and -c.
    let first_dir = match target {
        Target::Script(path) => {
            let abs = it.platform.borrow_mut().canonicalize(path);
            crate::platform::parent_dir(&abs)
        }
        _ => it
            .platform
            .borrow_mut()
            .getcwd()
            .unwrap_or_else(|_| ".".into()),
    };
    let mut dirs = vec![first_dir];
    if let Ok(extra) = std::env::var("PYTHONPATH") {
        dirs.extend(extra.split(':').filter(|d| !d.is_empty()).map(String::from));
    }
    it.set_path(&dirs);
    let code = match target {
        Target::Script(path) => {
            it.set_argv(&opts.script_args);
            match std::fs::read(path) {
                Ok(bytes) if lumen_common::aot::vm_image::is_vm_image(&bytes) => it.run_image(&bytes),
                _ => it.run_file(path),
            }
        }
        Target::Module(name) => {
            // runpy replaces argv[0] with the module's path once it finds it.
            let mut argv = vec!["-m".to_string()];
            argv.extend(opts.script_args[2..].iter().cloned());
            it.set_argv(&argv);
            let name = name.replace('\\', "\\\\").replace('\'', "\\'");
            it.run_source(
                &format!("import runpy\nrunpy._run_module_as_main('{name}')\n"),
                "<string>",
            )
        }
        Target::Command(src) => {
            let mut argv = vec!["-c".to_string()];
            argv.extend(opts.script_args[2..].iter().cloned());
            it.set_argv(&argv);
            it.run_source(&lumen_common::dedent::dedent(src), "<string>")
        }
        Target::Stdin => {
            // CPython: `sys.argv[0]` is `-` for an explicit `-`, else the empty string.
            let mut argv = opts.script_args.clone();
            if argv.is_empty() {
                argv.push(String::new());
            }
            it.set_argv(&argv);
            let mut data = Vec::new();
            if let Err(e) = std::io::stdin().read_to_end(&mut data) {
                it.write_stderr(&format!("lumen-py: can't read <stdin>: {e}\n"));
                return 2;
            }
            match it.decode_source(&data, "<stdin>") {
                Ok(src) => it.run_source(&src, "<stdin>"),
                Err(e) => {
                    it.flush_out();
                    it.report_uncaught(&e)
                }
            }
        }
        Target::Repl => {
            it.set_argv(&[String::new()]);
            repl(&mut it)
        }
    };
    if !it.interrupt.is_interrupted() {
        it.finalize_modules();
    }
    it.flush_out();
    let ms = TIMED_OUT_AFTER.load(Ordering::SeqCst);
    if ms != 0 && it.was_interrupted() {
        eprintln!("lumen-py: script timed out after {ms} ms");
        return 124;
    }
    code
}

/// A watchdog thread raises the interpreter's interrupt when the budget runs out.
#[cfg(not(target_arch = "wasm32"))]
fn start_watchdog(it: &Interp, ms: u64) {
    let handle = it.interrupt_handle();
    Deadline::start(
        "lumen-py-timeout",
        std::time::Duration::from_millis(ms),
        move || {
            TIMED_OUT_AFTER.store(ms, Ordering::SeqCst);
            handle.interrupt();
        },
    )
    .detach();
}

/// No threads on wasm32: `--timeout` is not enforced there.
#[cfg(target_arch = "wasm32")]
fn start_watchdog(_: &Interp, _: u64) {}
