//! The Luau command line, as upstream's `luau` CLI: shared by the `lumen-luau` binary and the
//! unified `lumen-cli`.
//!
//! - `script.luau [args...]`: run a file; its `...` are the arguments (strings) and the global
//!   `arg` holds them too, with the script at `arg[0]` (as `lua` does).
//! - `-e code [args...]`: run a string; `- [args...]`: run standard input.
//! - no script: an interactive prompt when stdin is a terminal (or with `--repl`), else run
//!   standard input.
//! - `--disasm script.luau`: print the compiled bytecode instead of running it.
//! - `--timeout=MS` (or `LUMEN_TIMEOUT_MS`): stop the script after `MS` milliseconds, exiting
//!   with status 124.
//!
//! An uncaught error prints the message and the stack trace to stderr and exits with status 1.
//! `os.exit([code])` ends the process (a CLI extension; Luau's `os` library has no `exit`).

use crate::bind::Multi;
use crate::error::LResult;
use crate::obj::table_mut;
use crate::{LuauError, Runtime, Value};
use lumen_common::limits::InterruptHandle;
use lumen_os::access::{Access, AccessOptions};
use lumen_os::sched::Watchdog;
use std::io::{BufRead, IsTerminal, Read, Write};

pub const USAGE: &str = "usage: lumen-luau [--disasm] [--timeout=MS] (script.luau | -e code | - | --repl) [args...]";

/// What the command line runs.
pub enum Source {
    File(String),
    Eval(String),
    Stdin,
    Repl,
}

/// A parsed command line.
pub struct Command {
    pub source: Source,
    pub disasm: bool,
    pub timeout_ms: Option<u64>,
    pub args: Vec<String>,
    /// What the script may reach.
    pub access: Access,
}

/// Parse the arguments after the executable name.
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    let mut disasm = false;
    let mut timeout_ms = None;
    let mut access = AccessOptions::default();
    let mut i = 0;
    let source = loop {
        match args.get(i).map(String::as_str) {
            Some("--disasm") => disasm = true,
            Some(a) if a.starts_with("--timeout=") => {
                timeout_ms = Watchdog::parse_option(a).transpose().map_err(|e| format!("{e}\n{USAGE}"))?;
            }
            Some(a) if access.take(a) => {}
            Some("--repl") => break Source::Repl,
            Some("-e" | "--eval") => {
                let code = args.get(i + 1).ok_or_else(|| format!("{} requires an argument", args[i]))?;
                i += 1;
                break Source::Eval(code.clone());
            }
            Some("-") => break Source::Stdin,
            Some("--") => {
                i += 1;
                break match args.get(i) {
                    Some(path) => Source::File(path.clone()),
                    None => default_source(),
                };
            }
            Some(a) if a.starts_with('-') => return Err(format!("unknown option '{a}'\n{USAGE}")),
            Some(path) => break Source::File(path.to_string()),
            None => break default_source(),
        }
        i += 1;
    };
    let rest = args.get(i + 1..).unwrap_or_default().to_vec();
    if disasm && !matches!(source, Source::File(_)) {
        return Err(format!("--disasm needs a script\n{USAGE}"));
    }
    Ok(Command { source, disasm, timeout_ms: Watchdog::limit_ms(timeout_ms), args: rest, access: access.access()? })
}

fn default_source() -> Source {
    if std::io::stdin().is_terminal() {
        Source::Repl
    } else {
        Source::Stdin
    }
}

/// Run the command line `args` (after the executable name) on the calling thread and return the
/// exit status. Luau recurses natively, so the caller needs a large stack
/// (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    match parse_args(args) {
        Ok(cmd) => run_command(cmd),
        Err(msg) => {
            eprintln!("{msg}");
            2
        }
    }
}

pub fn run_command(cmd: Command) -> i32 {
    let mut rt = Runtime::new();
    rt.access = cmd.access.clone();
    install_cli_extensions(&mut rt);
    // Upstream's CLI runs every script in a sandboxed thread (`luaL_sandbox`, `luaL_sandboxthread`).
    rt.sandbox();
    let (src, chunk, arg0) = match &cmd.source {
        Source::Repl => return repl(&mut rt),
        Source::File(path) => match std::fs::read(path) {
            Ok(src) => {
                rt.script_dir = std::path::Path::new(path).parent().map(|p| p.to_path_buf());
                (src, format!("@{path}"), path.clone())
            }
            Err(e) => {
                eprintln!("{path}: {e}");
                return 1;
            }
        },
        Source::Eval(code) => (code.clone().into_bytes(), "=(command line)".to_string(), "-e".to_string()),
        Source::Stdin => {
            let mut src = Vec::new();
            if let Err(e) = std::io::stdin().read_to_end(&mut src) {
                eprintln!("stdin: {e}");
                return 1;
            }
            (src, "=stdin".to_string(), "-".to_string())
        }
    };
    // Only a file that is run may name the program to run it with.
    let src = match cmd.source {
        Source::File(_) | Source::Stdin => crate::lexer::skip_shebang(&src).to_vec(),
        _ => src,
    };
    if cmd.disasm {
        return disasm(&rt, &src, &chunk);
    }
    set_arg_table(&mut rt, &arg0, &cmd.args);
    let script_args: Vec<Value> = cmd.args.iter().map(Value::str).collect();
    let loaded = if lumen_common::aot::vm_image::is_vm_image(&src) {
        rt.load_image(&src).map(|(f, _)| f)
    } else {
        rt.load(&src, &chunk)
    };
    let watchdog = cmd.timeout_ms.map(|ms| {
        let handle = InterruptHandle::new();
        rt.set_interrupt(handle.clone());
        Watchdog::start(handle, ms)
    });
    let r = loaded.and_then(|f| rt.run_main(f, &script_args));
    if let Some(code) = watchdog.as_ref().and_then(|w| w.report("lumen-luau")) {
        return code;
    }
    finish(&rt, r.map(drop))
}

/// Run an image (embedded in a standalone executable): `args[0]` is the program, the rest its
/// arguments.
pub fn run_image(image: &[u8], args: &[String]) -> i32 {
    let mut rt = Runtime::new();
    rt.access = Access::full();
    install_cli_extensions(&mut rt);
    let arg0 = args.first().cloned().unwrap_or_default();
    let rest = args.get(1..).unwrap_or_default();
    set_arg_table(&mut rt, &arg0, rest);
    let script_args: Vec<Value> = rest.iter().map(Value::str).collect();
    let r = rt.load_image(image).and_then(|(f, _)| rt.run_main(f, &script_args));
    finish(&rt, r.map(drop))
}

/// The exit status of a script's result; an error prints as upstream's CLI prints it.
pub fn finish(rt: &Runtime, r: LResult<()>) -> i32 {
    let _ = std::io::stdout().flush();
    match r {
        Ok(()) => 0,
        Err(e) => {
            eprint!("{}", error_report(rt, &e));
            1
        }
    }
}

/// The message of `e` and the stack trace of where it was raised.
pub fn error_report(rt: &Runtime, e: &LuauError) -> String {
    let mut msg = e.message();
    msg += "\nstacktrace:\n";
    for line in &rt.trace {
        msg += line;
        msg.push('\n');
    }
    msg
}

/// `--disasm`: print the bytecode of `src` and its nested functions.
pub fn disasm(rt: &Runtime, src: &[u8], chunk: &str) -> i32 {
    let compiled = crate::parser::parse(src, chunk).map_err(|e| (e.line, e.msg)).and_then(|body| {
        crate::lang::compile_body(body, chunk, &rt.compile_opts).map_err(|e| (e.line, e.msg))
    });
    match compiled {
        Ok(p) => {
            print_protos(&p);
            0
        }
        Err((line, msg)) => {
            eprintln!("{line}: {msg}");
            1
        }
    }
}

fn print_protos(p: &lumen_vm::bytecode::Proto<Runtime>) {
    println!("function {} ({}:{})", p.name, p.data.src, p.data.line);
    print!("{}", p.disassemble());
    for c in p.protos.iter() {
        print_protos(c);
    }
}

/// The global `arg`: the script at 0, its arguments from 1.
pub fn set_arg_table(rt: &mut Runtime, arg0: &str, args: &[String]) {
    let t = crate::obj::new_table(crate::table::Table::new());
    if let Value::Table(g) = &t {
        let mut tb = table_mut(g);
        tb.set_int(0, Value::str(arg0));
        for (i, a) in args.iter().enumerate() {
            tb.set_int(i as i64 + 1, Value::str(a));
        }
    }
    rt.set_global("arg", t);
}

#[lumen_bind::module(name = "os")]
mod os_ext {
    use super::*;

    /// `os.exit([code])`: `true` or none is 0, `false` is 1, a number is that status.
    #[op]
    pub fn exit(#[varargs] args: &[Value]) -> LResult<Multi> {
        let code = match args.first() {
            None | Some(Value::Nil) | Some(Value::Bool(true)) => 0,
            Some(Value::Bool(false)) => 1,
            Some(Value::Num(n)) => *n as i32,
            Some(v) => {
                return Err(LuauError::rt(format!(
                    "invalid argument #1 to 'exit' (number expected, got {})",
                    v.type_name()
                )))
            }
        };
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        std::process::exit(code)
    }
}

/// The functions the CLI adds to the standard library.
pub fn install_cli_extensions(rt: &mut Runtime) {
    let Ok(Value::Table(ext)) = <crate::bind::Luau as lumen_bind::Host>::module_object::<os_ext::Module>(rt) else {
        return;
    };
    let Value::Table(os) = rt.get_global("os") else { return };
    for (k, v) in crate::obj::table(&ext).entries() {
        let _ = table_mut(&os).set(k, v);
    }
}

/// A minimal interactive prompt, as upstream's `luau` with no script: each input runs as
/// `return <input>` when that compiles (its results print), else as a chunk; input that ends
/// mid-statement continues on a `>>` prompt. Errors print and the session continues.
pub fn repl(rt: &mut Runtime) -> i32 {
    println!("Luau (lumen {})", env!("CARGO_PKG_VERSION"));
    let stdin = std::io::stdin();
    let mut lines = stdin.lock();
    let mut buffer = String::new();
    loop {
        print!("{}", if buffer.is_empty() { "> " } else { ">> " });
        let _ = std::io::stdout().flush();
        let mut line = String::new();
        match lines.read_line(&mut line) {
            Ok(0) | Err(_) => {
                println!();
                return 0;
            }
            Ok(_) => {}
        }
        buffer.push_str(&line);
        let as_expr = format!("return {buffer}");
        let f = match rt.load(as_expr.as_bytes(), "=stdin") {
            Ok(f) => f,
            Err(_) => match crate::parser::parse(buffer.as_bytes(), "=stdin") {
                Err(e) if e.msg.contains("<eof>") => continue,
                _ => match rt.load(buffer.as_bytes(), "=stdin") {
                    Ok(f) => f,
                    Err(e) => {
                        eprintln!("{}", e.message());
                        buffer.clear();
                        continue;
                    }
                },
            },
        };
        buffer.clear();
        match rt.run_main(f, &[]) {
            Ok(vals) if !vals.is_empty() => {
                let print = rt.get_global("print");
                if let Err(e) = rt.call(&print, &vals) {
                    eprintln!("{}", e.message());
                }
            }
            Ok(_) => {}
            Err(e) => eprint!("{}", error_report(rt, &e)),
        }
    }
}
