//! The Pascal Script command line, shared by the `lumen-pascal` binary and the unified `lumen-cli`.
//!
//! `lumen-pascal [--timeout=MS] [--check] script.pas [Procedure [args..]]`: compile the script,
//! run its main block, then call `Procedure` with the remaining arguments (strings, or numbers
//! where the signature asks for them). `--check` only compiles. Units named by `uses` are read
//! from `Name.pas` next to the script (the file name is matched without case).
//!
//! Exit status: 0, 1 for a compile error or an uncaught exception, 2 for a bad command line,
//! 124 when `--timeout` (or `LUMEN_TIMEOUT_MS`) stopped the run.

use std::io::Write;
use std::path::{Path, PathBuf};

use lumen_common::limits::InterruptHandle;
use lumen_os::sched::Watchdog;

use crate::runtime::{Options, Program, Runtime};
use crate::types::{IntTy, RealTy, Type};
use crate::value::Value;

pub const USAGE: &str = "usage: lumen-pascal [--timeout=MS] [--check] script.pas [Procedure [args..]]";

/// Run the command line `args` (after the executable name) and return the exit status. The
/// caller provides a large stack (`lumen_os::thread::run_on_main_stack`).
pub fn run(args: &[String]) -> i32 {
    let mut args = args;
    let mut timeout_ms = None;
    let mut check = false;
    while let Some(a) = args.first() {
        if let Some(ms) = Watchdog::parse_option(a) {
            match ms {
                Ok(ms) => timeout_ms = Some(ms),
                Err(e) => {
                    eprintln!("{e}\n{USAGE}");
                    return 2;
                }
            }
        } else if a == "--check" {
            check = true;
        } else {
            break;
        }
        args = &args[1..];
    }
    match args {
        [path, rest @ ..] if !path.starts_with('-') => {
            run_file(Path::new(path), check, rest, Watchdog::limit_ms(timeout_ms))
        }
        _ => {
            eprintln!("{USAGE}");
            2
        }
    }
}

const CP1252_HIGH: [char; 32] = [
    '\u{20AC}', '\u{81}', '\u{201A}', '\u{192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}', '\u{2C6}', '\u{2030}',
    '\u{160}', '\u{2039}', '\u{152}', '\u{8D}', '\u{17D}', '\u{8F}', '\u{90}', '\u{2018}', '\u{2019}', '\u{201C}',
    '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}', '\u{2DC}', '\u{2122}', '\u{161}', '\u{203A}', '\u{153}', '\u{9D}',
    '\u{17E}', '\u{178}',
];

/// The text of a source file: UTF-8 (a byte order mark is skipped), else Windows-1252.
pub fn decode_source(bytes: &[u8]) -> String {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => bytes
            .iter()
            .map(|&b| match b {
                0x80..=0x9F => CP1252_HIGH[(b - 0x80) as usize],
                _ => b as char,
            })
            .collect(),
    }
}

fn find_unit(dir: &Path, name: &str) -> Option<PathBuf> {
    find_file(dir, &format!("{name}.pas"))
}

/// The file `name` relative to `dir`; its last part is matched without case.
fn find_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let direct = dir.join(name.replace('\\', "/"));
    if direct.is_file() {
        return Some(direct);
    }
    let want = direct.file_name()?.to_string_lossy().into_owned();
    std::fs::read_dir(direct.parent()?)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_string_lossy().eq_ignore_ascii_case(&want))
        .map(|e| e.path())
}

fn run_file(path: &Path, check: bool, rest: &[String], timeout_ms: Option<u64>) -> i32 {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => {
            eprintln!("{}: {e}", path.display());
            return 1;
        }
    };
    let src = decode_source(&bytes);
    let mut rt = file_runtime(path);
    let watchdog = timeout_ms.map(|ms| {
        let handle = InterruptHandle::new();
        rt.set_interrupt(handle.clone());
        Watchdog::start(handle, ms)
    });
    let code = compile_and_run(&mut rt, path, &src, check, rest);
    let _ = std::io::stdout().flush();
    watchdog.as_ref().and_then(|w| w.report("lumen-pascal")).unwrap_or(code)
}

fn file_runtime(path: &Path) -> Runtime {
    let dir = path.parent().map(Path::to_path_buf).unwrap_or_default();
    let include_dir = dir.clone();
    Runtime::with_options(Options {
        output: Box::new(|line| {
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{line}");
        }),
        unit_loader: Some(Box::new(move |name| {
            let p = find_unit(&dir, name)?;
            std::fs::read(p).ok().map(|b| decode_source(&b))
        })),
        include_loader: Some(Box::new(move |name| {
            let p = find_file(&include_dir, name)?;
            std::fs::read(p).ok().map(|b| decode_source(&b))
        })),
        defines: Vec::new(),
    })
}

/// Compile the main block, units and procedures without running initializers.
pub fn compile_llvm(path: &Path, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler) -> Result<(), String> {
    use lumen_vm::bytecode::{Callee, Lang};
    let src = decode_source(&std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut rt = file_runtime(path);
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let p = rt.load(&name, &src).map_err(|e| format!("{}{e}", path.display()))?;
    for f in std::iter::once(&p.main).chain(&rt.globals[p.first_global as usize..]) {
        let Callee::Closure(c) = Runtime::callee(f) else { continue };
        if !compiler.wants_record(&c.proto.name) {
            compiler.tree(&rt, &c.proto)?;
            continue;
        }
        use crate::extops;
        use crate::types::{RealTy, Type};
        use lumen_vm::bytecode::jit::llvm::RecordOp;
        // Only a var parameter has caller-visible writes. A by-value record
        // normally gets copied at the call site and cannot use this ABI.
        let params = p.procs.values()
            .find(|info| std::ptr::eq(&rt.globals[info.slot as usize], f))
            .and_then(|info| info.sig.params.get(..compiler.record_parameter_count()))
            .ok_or("missing var record parameter")?;
        let Some(ty @ Type::Record(record)) = params[0].ty.as_deref() else {
            return Err("a standalone record requires a var record parameter".into());
        };
        if !params.iter().all(|q| matches!(q.mode, crate::ast::ParamMode::Var)
            && q.ty.as_deref().is_some_and(|other| crate::types::same(ty, other)))
        {
            return Err("expected var record parameters of the same type".into());
        }
        compiler.add_with_fields(&rt, &c.proto, 0..usize::from(c.proto.nparams), 0, |i, fields| {
            if i.opcode() == extops::REFGET {
                return Some(RecordOp::Borrow { dst: i.a(), base: i.b() });
            }
            let (name, ty) = record.fields.get(i.aux as usize)?;
            if !matches!(**ty, Type::Real(RealTy::Double)) {
                return None;
            }
            let field = fields.index(name)?;
            match i.opcode() {
                extops::FIELD => Some(RecordOp::Load { dst: i.a(), base: i.b(), field }),
                extops::SETFIELD => Some(RecordOp::Store { src: i.a(), base: i.b(), field }),
                _ => None,
            }
        })?;
        for child in c.proto.protos.iter() {
            compiler.tree(&rt, child)?;
        }
    }
    Ok(())
}

fn compile_and_run(rt: &mut Runtime, path: &Path, src: &str, check: bool, rest: &[String]) -> i32 {
    let name = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let program = match rt.load(&name, src) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("{}{e}", path.display());
            return 1;
        }
    };
    if check {
        return 0;
    }
    if let Err(e) = rt.run_main(&program) {
        return report(rt, &e);
    }
    let Some((proc, proc_args)) = rest.split_first() else { return 0 };
    let args = match proc_arguments(&program, proc, proc_args) {
        Ok(a) => a,
        Err(m) => {
            eprintln!("{m}");
            return 2;
        }
    };
    match rt.call(&program, proc, &args) {
        Ok(_) => 0,
        Err(e) => report(rt, &e),
    }
}

fn report(rt: &Runtime, e: &Value) -> i32 {
    if !rt.interrupted() {
        eprintln!("{}", rt.error_text(e));
    }
    1
}

fn proc_arguments(program: &Program, proc: &str, given: &[String]) -> Result<Vec<Value>, String> {
    let info = program.procs.get(&proc.to_ascii_lowercase()).ok_or_else(|| format!("no procedure named {proc}"))?;
    let params = &info.sig.params;
    if params.len() != given.len() {
        return Err(format!("{proc} takes {} argument(s), {} given", params.len(), given.len()));
    }
    params
        .iter()
        .zip(given)
        .map(|(p, text)| {
            let bad = |what: &str| format!("argument {} of {proc}: {what} expected, got '{text}'", p.name);
            Ok(match p.ty.as_deref() {
                Some(Type::Int(t)) => {
                    let n: i64 = text.trim().parse().map_err(|_| bad("an integer"))?;
                    Value::Int(if *t == IntTy::U64 { n } else { t.wrap(n) })
                }
                Some(Type::Real(r)) => {
                    let x: f64 = text.trim().parse().map_err(|_| bad("a number"))?;
                    Value::Float(if *r == RealTy::Single { x as f32 as f64 } else { x })
                }
                Some(Type::Bool) => match text.to_ascii_lowercase().as_str() {
                    "true" | "1" => Value::Bool(true),
                    "false" | "0" => Value::Bool(false),
                    _ => return Err(bad("True or False")),
                },
                _ => Value::str(text),
            })
        })
        .collect()
}
