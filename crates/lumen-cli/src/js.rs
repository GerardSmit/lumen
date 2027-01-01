//! Execution of JavaScript and TypeScript. Other frontends do not link this module.
use super::{die, dotenv, full_version, lang, options};
use std::io::{IsTerminal, Read};
use std::sync::OnceLock;

use lumen_host::Completion;
use lumen_js::source::string_literal as js_string_literal;
use lumen_os::access::{Access, AccessOptions};
use lumen_os::sched::Watchdog;
#[cfg(feature = "repl")]
use lumen_repl::Repl;
use lumen_runtime::Runtime;

#[cfg(feature = "aot")]
pub(super) fn run_embedded(blob: &'static [u8], args: &[String]) -> i32 {
    let mut runtime = Runtime::new();
    if let Err(message) = runtime.install_embedded_assets(blob) {
        die(1, &message);
    }
    #[cfg(feature = "node")]
    runtime.set_process_args(&args[0], &[], args);
    #[cfg(not(feature = "node"))]
    let _ = args;
    if let Err(message) = runtime.run_precompiled(&lumen_js::Precompiled::from_static(blob)) {
        die(1, &message);
    }
    finish(&mut runtime)
}

fn restricted(opts: &options::Parsed) -> bool {
    opts.flag("--permission") || opts.flag("--experimental-permission")
}

/// A program may always read its entry file, and the `package.json` that says what kind of module
/// that is.
fn allow_entry(opts: &mut options::Parsed, entry: &str) {
    let Ok(given) = std::path::absolute(entry) else { return };
    let real = lumen_host::canonicalize(&given);
    for entry in std::iter::once(given).chain(real.ok()) {
        let package = entry.ancestors().skip(1).map(|dir| dir.join("package.json")).find(|p| p.is_file());
        for path in std::iter::once(entry.clone()).chain(package) {
            opts.add("--allow-fs-read", path.to_string_lossy().into_owned());
        }
    }
}

/// What Node's permission options allow. As in Node, the environment stays readable, and a
/// relative path allows nothing.
fn access(opts: &options::Parsed) -> Result<Access, String> {
    let mut access = AccessOptions::default();
    if !restricted(opts) {
        return access.access();
    }
    access.take("--permission");
    access.take("--allow-system");
    for (flag, allows) in [
        ("--allow-child-process", "--allow-child-process"),
        ("--allow-addons", "--allow-addons"),
        ("--allow-ffi", "--allow-addons"),
        ("--allow-net", "--allow-net"),
    ] {
        if opts.flag(flag) {
            access.take(allows);
        }
    }
    for list in ["--allow-fs-read", "--allow-fs-write"] {
        for path in opts.list(list).iter().filter(|p| *p == "*" || std::path::Path::new(p).has_root()) {
            access.take(&format!("{list}={path}"));
        }
    }
    access.access()
}

pub(super) fn run(argv0: &str, mut args: Vec<String>) {
    if args.first().map(String::as_str) == Some("run") {
        args.remove(0);
        if args.is_empty() {
            die(1, "run requires an entry file");
        }
    }
    let force_repl = args.first().map(String::as_str) == Some("repl");
    if force_repl {
        args.remove(0);
    }

    let mut cli = options::Parsed::default();
    if let Err(e) = options::parse(argv0, &args, false, &mut cli) {
        die(e.status, &e.message);
    }
    if cli.help {
        print!("{}", lang::help_text(Some(lang::Lang::Js)));
        return;
    }
    if cli.version {
        println!("{}", lang::version_text(&full_version()));
        return;
    }

    load_env_files(argv0, &cli);

    #[cfg(feature = "node")]
    let opts = {
        let mut opts = cli;
        if let Ok(env) = std::env::var("NODE_OPTIONS") {
            let mut from_env = options::Parsed::default();
            let parsed = options::split_node_options(&env)
                .and_then(|tokens| options::parse(argv0, &tokens, true, &mut from_env));
            if let Err(e) = parsed {
                die(e.status, &e.message);
            }
            opts.merge_env(from_env);
        }

        let permission = restricted(&opts);
        if !permission
            && (!opts.list("--allow-fs-read").is_empty() || !opts.list("--allow-fs-write").is_empty())
        {
            let flag = if opts.list("--allow-fs-read").is_empty() {
                "--allow-fs-write"
            } else {
                "--allow-fs-read"
            };
            die(
                1,
                &format!("{argv0}: --experimental-permission is required for {flag}"),
            );
        }
        if let Some(mode) = opts.string("--unhandled-rejections") {
            if !matches!(
                mode,
                "strict" | "warn" | "none" | "throw" | "warn-with-error-code"
            ) {
                die(
                    9,
                    &format!("{argv0}: invalid value for --unhandled-rejections"),
                );
            }
        }
        if opts.flag("--test") {
            let conflict = if opts.check {
                Some("--check")
            } else if opts.eval.is_some() {
                Some("--eval")
            } else if opts.interactive || force_repl {
                Some("--interactive")
            } else {
                None
            };
            if let Some(other) = conflict {
                die(
                    9,
                    &format!("{argv0}: either --test or {other} can be used, not both"),
                );
            }
            if opts.string("--watch-path").is_some() {
                die(
                    9,
                    &format!("{argv0}: --watch-path cannot be used in combination with --test"),
                );
            }
        }
        opts
    };
    #[cfg(not(feature = "node"))]
    let opts = cli;
    if opts.check && opts.eval.is_some() {
        die(
            9,
            &format!("{argv0}: either --check or --eval can be used, not both"),
        );
    }
    let module_input = match opts.string("--input-type") {
        None => false,
        Some("module") => true,
        Some("commonjs") => false,
        Some(other) => die(
            9,
            &format!("{argv0}: --input-type must be \"module\" or \"commonjs\", got \"{other}\""),
        ),
    };
    if module_input && opts.print {
        die(
            1,
            &format!("{argv0}: --print cannot be used with ESM input"),
        );
    }

    let tier = match opts.string("--tier") {
        None => None,
        Some("bytecode") => Some(lumen_host::Tier::Bytecode),
        Some("interp") => Some(lumen_host::Tier::Interp),
        Some(other) => die(2, &format!("unknown tier '{other}' (interp|bytecode)")),
    };
    let threshold = opts
        .string("--tier-threshold")
        .and_then(|n| n.parse::<u32>().ok());
    let expose_gc = opts.flag("--expose-gc");

    // `--test`: the operands are test files or directories, not a script.
    let test_runner = opts.flag("--test") && opts.eval.is_none();
    let file = if opts.eval.is_none() && !opts.stdin_dash && !test_runner {
        opts.rest.first().cloned()
    } else {
        None
    };
    #[cfg(feature = "node")]
    let script_args: Vec<String> = match &file {
        Some(_) => opts.rest[1..].to_vec(),
        None if opts.stdin_dash => std::iter::once("-".to_string())
            .chain(opts.rest.iter().cloned())
            .collect(),
        None => opts.rest.clone(),
    };

    let mut opts = opts;
    if let Some(entry) = file.as_deref().filter(|_| restricted(&opts)) {
        allow_entry(&mut opts, entry);
    }
    let access = access(&opts).unwrap_or_else(|e| die(9, &format!("{argv0}: {e}")));
    let mut runtime = Runtime::with_access(access);
    #[cfg(feature = "node")]
    {
        let script_argv: Vec<String> = match &file {
            Some(f) => {
                let script = std::path::absolute(f)
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| f.clone());
                std::iter::once(script).chain(script_args).collect()
            }
            None => script_args,
        };
        runtime.set_process_args(argv0, &opts.exec_argv, &script_argv);
        runtime.set_cli_options(&opts.options_json());
    }
    if expose_gc {
        runtime.expose_gc();
    }
    if opts.flag("--expose-externalize-string") {
        runtime.expose_externalize_string();
    }
    #[cfg(feature = "node")]
    runtime.disable_shared_memory(
        opts.negated("--harmony-atomics"),
        opts.negated("--harmony-sharedarraybuffer"),
    );
    #[cfg(feature = "node")]
    if opts.flag("--trace-atomics-wait") {
        runtime.trace_atomics_wait();
    }
    if let Some(t) = tier {
        runtime.engine().set_tier(t);
    }
    if let Some(n) = threshold {
        runtime.engine().set_tier_threshold(n);
    }
    let heap_mb = match opts.string("--max-old-space-size") {
        None => None,
        Some(n) => match n.parse::<f64>() {
            Ok(mb) if mb > 0.0 => Some(mb),
            _ => die(
                2,
                &format!("{argv0}: invalid value for --max-old-space-size={n}"),
            ),
        },
    };
    let timeout_ms = match opts.string("--timeout") {
        Some(n) => match n.parse::<u64>() {
            Ok(ms) => Some(ms),
            Err(_) => die(2, &format!("{argv0}: invalid value for --timeout={n}")),
        },
        None => None,
    };
    if let Some(mb) = heap_mb {
        runtime
            .engine()
            .set_heap_limit((mb * 1024.0 * 1024.0) as usize);
    }
    if let Some(ms) = lumen_os::sched::Watchdog::limit_ms(timeout_ms) {
        WATCHDOG.get_or_init(|| {
            Watchdog::start_with(runtime.interrupt_handle(), ms, || {
                // A native call can stay blocked even after the engine stops.
                lumen_os::sched::Deadline::start(
                    "lumen-timeout-exit",
                    std::time::Duration::from_secs(5),
                    exit_if_timed_out,
                )
                .detach();
            })
        });
    }

    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_string());
    #[cfg(feature = "node")]
    run_prelude(
        &mut runtime,
        "typeof __lumenPrepareMain === 'function' && __lumenPrepareMain()",
    );
    run_preloads(&mut runtime, &opts, &cwd);

    #[cfg(feature = "node")]
    if test_runner {
        run_source(&mut runtime, "__lumenRunTestMain()");
    }

    if opts.check {
        check_only(&mut runtime, file.as_deref(), module_input);
        return;
    }

    #[cfg(feature = "node")]
    if opts.flag("--build-snapshot") {
        build_snapshot(&mut runtime, &opts, argv0, file.as_deref());
        return;
    }
    #[cfg(feature = "node")]
    if let Some(blob) = opts.string("--snapshot-blob") {
        if replay_snapshot(&mut runtime, &opts, argv0, blob) {
            let args = js_string_array(&opts.rest);
            eval_checked(&mut runtime, &format!("{SNAPSHOT_CONTROL}.runMain({args})"));
            finish(&mut runtime);
        }
    }

    if let Some(code) = opts.eval.clone() {
        if module_input {
            run_module_text(&mut runtime, &code, &cwd, "[eval1]");
            finish(&mut runtime);
        } else {
            eval_global(&mut runtime, &code, "[eval]", opts.print);
        }
    } else if let Some(path) = file {
        run_entry(&mut runtime, &path);
        finish(&mut runtime);
    } else if opts.interactive || force_repl || (std::io::stdin().is_terminal() && !opts.stdin_dash)
    {
        #[cfg(not(feature = "repl"))]
        die(2, "lumen-cli: built without the JavaScript repl feature");
        #[cfg(feature = "repl")]
        {
            println!(
                "lumen {} (.help for help, .exit or Ctrl-D to quit)",
                full_version()
            );
            let stdin = std::io::stdin();
            Repl::new(runtime).run(&mut stdin.lock(), &mut std::io::stdout());
        }
    } else {
        let mut src = String::new();
        if std::io::stdin().read_to_string(&mut src).is_err() {
            die(2, "cannot read stdin");
        }
        if module_input {
            run_module_text(&mut runtime, &src, &cwd, "[stdin]");
            finish(&mut runtime);
        } else {
            eval_global(&mut runtime, &src, "[stdin]", false);
        }
    }
}

#[cfg(feature = "node")]
const SNAPSHOT_MAGIC: &str = "LUMEN-SNAPSHOT 1";
#[cfg(feature = "node")]
const SNAPSHOT_CONTROL: &str = "require('v8').startupSnapshot[Symbol.for('lumen.snapshotControl')]";

/// The startup-snapshot emulation: a blob records the entry script and the V8 flags it was built
/// with; loading it replays that script (see `startupSnapshot` in stdlib_extras.js).
#[cfg(feature = "node")]
fn v8_flag_signature(opts: &options::Parsed) -> String {
    opts.exec_argv
        .iter()
        .filter(|a| a.starts_with("--harmony") || a.starts_with("--js-flags"))
        .cloned()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(feature = "node")]
fn js_string_array(items: &[String]) -> String {
    let parts: Vec<String> = items.iter().map(|s| js_string_literal(s)).collect();
    format!("[{}]", parts.join(","))
}

fn eval_checked(runtime: &mut Runtime, code: &str) -> String {
    completion(runtime.eval(code))
}

fn completion(result: Result<Completion, lumen_host::ParseError>) -> String {
    match result {
        Ok(Completion::Value(v)) => v,
        Ok(Completion::Throw { name, message }) if name.is_empty() => {
            die(1, &format!("Uncaught {message}"))
        }
        Ok(Completion::Throw { name, message }) => die(1, &format!("Uncaught {name}: {message}")),
        Err(e) => die(1, &format!("SyntaxError: {} (line {})", e.message, e.line)),
    }
}

fn run_entry(runtime: &mut Runtime, path: &str) {
    #[cfg(feature = "aot")]
    let image = crate::aot::run_blob(runtime, path);
    #[cfg(not(feature = "aot"))]
    let image = None;
    let result = if let Some(result) = image {
        result
    } else {
        runtime.run_file(path)
    };
    if let Err(e) = result {
        if lumen_js::typescript::is_node_uncaught_text(&e) {
            die(1, &e);
        }
        die(1, &format!("Uncaught {e}"));
    }
}

#[cfg(feature = "node")]
fn build_snapshot(runtime: &mut Runtime, opts: &options::Parsed, argv0: &str, file: Option<&str>) {
    let Some(entry) = file else {
        die(
            9,
            &format!("{argv0}: --build-snapshot must be used with an entry point script."),
        );
    };
    if entry == "node:embedded_snapshot_main" {
        die(
            9,
            &format!("{argv0}: Node.js was built without embedded snapshot"),
        );
    }
    let entry = absolute(entry);
    run_entry(runtime, &entry);
    eval_checked(runtime, &format!("{SNAPSHOT_CONTROL}.endBuild()"));
    let blob = opts
        .string("--snapshot-blob")
        .map(str::to_string)
        .unwrap_or_else(|| absolute("snapshot.blob"));
    let text = format!("{SNAPSHOT_MAGIC}\n{entry}\n{}\n", v8_flag_signature(opts));
    if let Err(e) = std::fs::write(&blob, text) {
        die(1, &format!("{argv0}: Cannot write {blob}: {e}"));
    }
    finish(runtime);
}

/// Replay a snapshot blob's entry script; true when it registered a deserialize main function.
#[cfg(feature = "node")]
fn replay_snapshot(runtime: &mut Runtime, opts: &options::Parsed, argv0: &str, blob: &str) -> bool {
    let text = std::fs::read_to_string(blob)
        .unwrap_or_else(|_| die(14, &format!("{argv0}: Cannot open {blob}")));
    let mut lines = text.lines();
    let (magic, entry, flags) = (lines.next(), lines.next(), lines.next().unwrap_or(""));
    let Some(entry) = entry.filter(|_| magic == Some(SNAPSHOT_MAGIC)) else {
        die(
            14,
            &format!("{argv0}: Failed to load the startup snapshot {blob}"),
        );
    };
    if flags != v8_flag_signature(opts) {
        die(14, &format!("{argv0}: Failed to load the startup snapshot {blob}: V8 flags differ from those it was built with"));
    }
    eval_checked(runtime, &format!("{SNAPSHOT_CONTROL}.beginReplay()"));
    run_entry(runtime, entry);
    eval_checked(runtime, &format!("String({SNAPSHOT_CONTROL}.endReplay())")) == "true"
}

/// Load each `--env-file` into the process environment. Variables already set in the real
/// environment win; a later file overrides an earlier one.
fn load_env_files(argv0: &str, cli: &options::Parsed) {
    let original: std::collections::HashSet<String> = std::env::vars_os()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let optional: std::collections::HashSet<&String> =
        cli.list("--env-file-if-exists").iter().collect();
    let files = cli
        .list("--env-file")
        .iter()
        .chain(cli.list("--env-file-if-exists"));
    for path in files {
        let text = match std::fs::read_to_string(path) {
            Ok(t) => t,
            Err(_) if optional.contains(path) => continue,
            Err(_) => die(9, &format!("{argv0}: {path}: not found")),
        };
        for (key, value) in dotenv::parse(&text) {
            if !original.contains(&key) {
                std::env::set_var(key, value);
            }
        }
    }
}

/// `-r` modules through the CommonJS loader, then `--import` modules through the ESM one.
fn run_preloads(runtime: &mut Runtime, opts: &options::Parsed, cwd: &str) {
    #[cfg(feature = "node")]
    {
        let required = opts.list("--require");
        if !required.is_empty() {
            let mut seen = std::collections::HashSet::new();
            let unique: Vec<String> = required
                .iter()
                .filter(|r| seen.insert(r.as_str()))
                .map(|r| js_string_literal(r))
                .collect();
            let src = format!("require('module')._preloadModules([{}]);", unique.join(","));
            run_prelude(runtime, &src);
        }
    }
    let imports = opts.list("--import");
    if !imports.is_empty() {
        let src: String = imports
            .iter()
            .map(|i| format!("import {};\n", js_string_literal(i)))
            .collect();
        run_module_text(runtime, &src, cwd, "[preload]");
    }
}

#[cfg(feature = "node")]
fn run_prelude(runtime: &mut Runtime, src: &str) {
    completion(runtime.engine().eval(src, false));
}

fn run_module_text(runtime: &mut Runtime, src: &str, cwd: &str, name: &str) {
    let key = std::path::Path::new(cwd)
        .join(name)
        .to_string_lossy()
        .into_owned();
    if let Err(e) = runtime.run_module_source(src, &key) {
        die(1, &format!("Uncaught {e}"));
    }
}

fn finish(runtime: &mut Runtime) -> ! {
    let code = runtime.finish_process();
    exit_if_timed_out();
    mem_report(runtime);
    #[cfg(feature = "jit-profile")]
    if code == 0 { lumen_vm::bytecode::jit::profile_file::finish(); }
    runtime.exit(code)
}

/// `--check`: parse the script (a file, or stdin) without running it.
fn check_only(runtime: &mut Runtime, file: Option<&str>, module_input: bool) {
    let (name, source, module) = match file {
        Some(path) => {
            let resolved = resolve_script(path).unwrap_or_else(|| {
                die(
                    1,
                    &format!("Error: Cannot find module '{}'", absolute(path)),
                )
            });
            match std::fs::read_to_string(&resolved) {
                Ok(s) => {
                    let module = lumen_runtime::is_module_entry(std::path::Path::new(&resolved), Some(&s));
                    (resolved, s, module)
                }
                Err(_) => die(
                    1,
                    &format!("Error: Cannot find module '{}'", absolute(path)),
                ),
            }
        }
        None => {
            let mut src = String::new();
            if std::io::stdin().read_to_string(&mut src).is_err() {
                die(2, "cannot read stdin");
            }
            ("[stdin]".to_string(), src, module_input)
        }
    };
    let source = match source.strip_prefix("#!") {
        Some(rest) => format!("//{rest}"),
        None => source,
    };
    let source = if lumen_js::typescript::is_ts_path(&name) {
        lumen_js::typescript::strip_types(&source)
            .unwrap_or_else(|error| die(1, &format!("{name}: {error}")))
    } else {
        source
    };
    #[cfg(feature = "node")]
    let wrapper = patched_wrapper(runtime);
    #[cfg(not(feature = "node"))]
    let wrapper: Option<(String, String)> = {
        let _ = runtime;
        None
    };
    let result = match (&wrapper, module) {
        (Some((open, close)), false) => {
            lumen_js::check_script_syntax(&format!("{open}{source}{close}"))
        }
        #[cfg(not(feature = "node"))]
        (_, false) => lumen_js::check_script_syntax(&source),
        _ => lumen_js::check_syntax(&source, module),
    };
    if let Err(e) = result {
        let text = source
            .lines()
            .nth((e.line as usize).saturating_sub(1))
            .unwrap_or("");
        die(
            1,
            &format!(
                "{name}:{}\n{text}\n\nSyntaxError: {}\n\nNode.js {}",
                e.line,
                e.message,
                full_version()
            ),
        );
    }
}

/// The file a script argument names: as given, with a registered extension appended, or a
/// directory's index file.
fn resolve_script(path: &str) -> Option<String> {
    const EXTENSIONS: [&str; 6] = [".js", ".json", ".node", ".cjs", ".mjs", ".ts"];
    let base = absolute(path);
    let file = std::path::Path::new(&base);
    if file.is_file() {
        return Some(base);
    }
    for ext in EXTENSIONS {
        let candidate = format!("{base}{ext}");
        if std::path::Path::new(&candidate).is_file() {
            return Some(candidate);
        }
    }
    if file.is_dir() {
        for ext in EXTENSIONS {
            let candidate = format!("{base}/index{ext}");
            if std::path::Path::new(&candidate).is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// The `Module.wrapper` pair when a preload replaced it, else `None`.
#[cfg(feature = "node")]
fn patched_wrapper(runtime: &mut Runtime) -> Option<(String, String)> {
    let probe = "(function () { const w = require('module').wrapper; \
        if (w[0] === '(function (exports, require, module, __filename, __dirname) { ' && w[1] === '\\n});') return ''; \
        return String(w[0]) + '\\u0001' + String(w[1]); })()";
    let Ok(lumen_js::Completion::Value(pair)) = runtime.eval(probe) else {
        return None;
    };
    let (open, close) = pair.split_once('\u{1}')?;
    Some((open.to_string(), close.to_string()))
}

fn absolute(path: &str) -> String {
    std::path::absolute(path)
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_string())
}

/// Node supplies lazy builtins and a synthetic CommonJS module for global scripts.
fn eval_global(runtime: &mut Runtime, code: &str, name: &str, print: bool) {
    #[cfg(feature = "node")]
    {
        let setup = format!(
            "(function () {{ try {{ const M = require('module'); const m = new M({name}); \
             m.filename = process.platform === 'win32' ? require('path').join(process.cwd(), {name}) : process.cwd().replace(/\\/+$/, '') + '/' + {name}; \
             if (typeof M._nodeModulePaths === 'function') m.paths = M._nodeModulePaths(process.cwd()); \
             globalThis.module = m; globalThis.exports = m.exports; }} catch {{}} \
             globalThis.__filename = {name}; globalThis.__dirname = '.'; \
             try {{ for (const name of require('module').builtinModules) {{ \
               if (name.startsWith('_') || name.includes('/') || (name in globalThis && name !== 'fs')) continue; \
               const setReal = (v) => Object.defineProperty(globalThis, name, {{ value: v, writable: true, enumerable: true, configurable: true }}); \
               Object.defineProperty(globalThis, name, {{ get() {{ const v = require(name); \
                 Object.defineProperty(globalThis, name, {{ get: () => v, set: setReal, enumerable: false, configurable: true }}); return v; }}, \
                 set: setReal, enumerable: false, configurable: true }}); }} }} catch {{}} }})();",
            name = js_string_literal(name)
        );
        let _ = runtime.eval(&setup);
    }
    let base = std::env::current_dir()
        .map(|dir| dir.join(name).to_string_lossy().into_owned())
        .unwrap_or_else(|_| name.to_string());
    runtime.install_module_loader(&base, true);
    #[cfg(feature = "node")]
    if print {
        // Node's -p: the script's completion value is console.log'd at process exit.
        let wrapped = format!(
            "(function (r) {{ process.on(\"exit\", function () {{ console.log(r); }}); }})((0, eval)({}));",
            js_string_literal(code)
        );
        run_source(runtime, &wrapped);
    } else {
        run_source(runtime, code);
    }
    #[cfg(not(feature = "node"))]
    {
        let value = eval_checked(runtime, code);
        if print {
            println!("{value}");
        }
        finish(runtime);
    }
}

/// `LUMEN_MEM_STATS=1`: the memory breakdown at a normal exit (see `lumen_js::memstats`).
fn mem_report(runtime: &mut Runtime) {
    if lumen_js::memstats::enabled() {
        runtime.engine().ctx().mem_report();
    }
}

#[cfg(feature = "node")]
/// Evaluate + loop to quiescence; uncaught top-level throws exit 1 (console output already
/// streamed as the script ran).
fn run_source(runtime: &mut Runtime, src: &str) -> ! {
    eval_checked(runtime, src);
    finish(runtime)
}

// The CLI executes one program per process. Keeping its watchdog here also
// covers early exits through the JS host and errors during the preload phase.
static WATCHDOG: OnceLock<Watchdog> = OnceLock::new();

pub(super) fn exit_if_timed_out() {
    if let Some(status) = WATCHDOG.get().and_then(|watchdog| watchdog.report("lumen")) {
        std::process::exit(status);
    }
}
