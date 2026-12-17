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

pub(crate) fn file_runtime(path: &Path) -> Runtime {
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

#[cfg(feature = "aot-control")]
fn caught(unit: &crate::ast::Unit, proto: &lumen_vm::bytecode::Proto<Runtime>)
    -> Result<lumen_vm::bytecode::jit::llvm::CaughtReturn, String>
{
    use crate::ast::{BinOp, Decl, Expr, ExprKind as E, ParamMode, ProcBody, Stmt, StmtKind as S, TryPart, TypeKind};
    use lumen_vm::bytecode::{Op, jit::llvm::CaughtReturn};
    let [Decl::Proc(proc)] = unit.decls.as_slice() else { return Err("ambiguous Pascal exception binding".into()) };
    let ProcBody::Block { decls, body, .. } = &proc.body else { return Err("missing Pascal exception body".into()) };
    let double = |ty: &crate::ast::TypeExpr| matches!(&ty.kind, TypeKind::Name(n) if n.eq_ignore_ascii_case("double"));
    if !decls.is_empty() || !proc.name.name.eq_ignore_ascii_case(&proto.data.name)
        || !proc.sig.ret.as_ref().is_some_and(double)
        || proc.sig.params.len() != usize::from(proto.nparams)
        || proc.sig.params.iter().any(|p| p.mode != ParamMode::Value || !p.ty.as_deref().is_some_and(double)
            || matches!(p.name.key().as_str(), "raiseexception" | "erexception" | "result"))
    {
        return Err("expected a Pascal function of plain double parameters".into());
    }
    let param = |value: &Expr| -> Result<usize, String> {
        let E::Name(name) = &value.kind else { return Err("expected Pascal parameter".into()) };
        proc.sig.params.iter().position(|p| name.eq_ignore_ascii_case(&p.name.name))
            .ok_or_else(|| "unknown Pascal parameter".into())
    };
    let result = |statement: &Stmt| -> Result<usize, String> {
        let S::Assign { target, value } = &statement.kind else { return Err("expected Result assignment".into()) };
        if !matches!(&target.kind, E::Name(n) if n.eq_ignore_ascii_case("result")) {
            return Err("expected Pascal result variable".into());
        }
        param(value)
    };
    let [outer] = body.as_slice() else { return Err("expected one Pascal protected statement".into()) };
    let S::Try { body, parts } = &outer.kind else { return Err("expected Pascal try".into()) };
    let ([test, normal], [TryPart::Except(except)]) = (body.as_slice(), parts.as_slice())
        else { return Err("unsupported Pascal exception block".into()) };
    let [alternate] = except.as_slice() else { return Err("expected one Pascal exception result".into()) };
    let S::If { cond, then, other: None } = &test.kind else { return Err("unproved Pascal raise guard".into()) };
    let E::Binary(op, lhs, rhs) = &cond.kind else { return Err("expected Pascal comparison".into()) };
    let E::Real(limit) = rhs.kind else { return Err("expected Pascal double limit".into()) };
    let branch = match op {
        BinOp::Lt => Op::JumpIfLt, BinOp::Le => Op::JumpIfLe, BinOp::Gt => Op::JumpIfGt,
        BinOp::Ge => Op::JumpIfGe, BinOp::Eq => Op::JumpIfEq,
        _ => return Err("unsupported Pascal exception comparison".into()),
    };
    let S::Expr(call) = &then.kind else { return Err("expected Pascal exception call".into()) };
    let E::Call(func, args) = &call.kind else { return Err("expected Pascal RaiseException".into()) };
    let [error, param_text] = args.as_slice() else { return Err("expected Pascal exception pair".into()) };
    let E::Str(message) = &param_text.kind else { return Err("expected literal Pascal exception text".into()) };
    if !matches!(&func.kind, E::Name(n) if n.eq_ignore_ascii_case("raiseexception"))
        || !matches!(&error.kind, E::Name(n) if n.eq_ignore_ascii_case("erexception"))
        || !proto.consts.iter().any(|v| {
            native(v).is_some_and(|n| n.name.eq_ignore_ascii_case("raiseexception"))
        })
    {
        return Err("unproved Pascal exception code or builtin".into());
    }
    Ok(CaughtReturn { test: param(lhs)?, branch, limit, success: result(normal)?, caught: result(alternate)?,
        line: then.pos.line, message: Some((lumen_vm::aot_abi::UTF16, message.as_bytes().to_vec())) })
}

#[cfg(feature = "aot-stream")]
mod output;

#[cfg(feature = "aot-dynamic")]
pub use crate::dynamic::compile_dynamic;

#[cfg(feature = "llvm")]
pub(crate) fn native(v: &Value) -> Option<&crate::obj::NativeFn> {
    use crate::obj::{payload, ObjKind};
    let Value::Func(g) = v else { return None };
    // SAFETY: the live function owns the immutable descriptor.
    match unsafe { &payload(g).kind } {
        ObjKind::Native(f) => Some(f),
        _ => None,
    }
}

/// Compile the main block, units and procedures without running initializers.
#[cfg(feature = "llvm")]
pub fn compile_llvm(path: &Path, compiler: &mut lumen_vm::bytecode::jit::llvm::Compiler) -> Result<(), String> {
    use lumen_vm::bytecode::{Callee, Lang};
    let src = decode_source(&std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?);
    let mut rt = file_runtime(path);
    let name = path.file_stem().unwrap_or_default().to_string_lossy();
    let (p, unit) = crate::compile::compile_with_unit(&mut rt, &name, &src)
        .map_err(|e| format!("{}{e}", path.display()))?;
    #[cfg(feature = "aot-stream")]
    if compiler.stream() {
        if !unit.uses.is_empty() || !unit.finalization.is_empty() {
            return Err("Pascal streams require a standalone program".into());
        }
        return output::compile(&rt, &p, compiler);
    }
    #[cfg(feature = "aot-lowering")]
    let managed = compiler.managed();
    #[cfg(not(feature = "aot-lowering"))]
    let managed = false;
    if (compiler.closed_numeric() || managed) && (!unit.uses.is_empty() || !unit.main.is_empty()
        || !unit.finalization.is_empty() || !unit.decls.iter().all(|d| matches!(d, crate::ast::Decl::Proc(_))))
    {
        return Err("closed Pascal exports require a function-only unit with no initialization".into());
    }
    if compiler.closed_numeric() {
        use lumen_vm::bytecode::{Op, jit::llvm::{NumericBody, NumericTarget}};
        let mut graph = Vec::new();
        for info in p.procs.values() {
            let Callee::Closure(c) = Runtime::callee(&rt.globals[info.slot as usize]) else { continue };
            let proto = &c.proto;
            let mut body = NumericBody::new(proto, 0..usize::from(proto.nparams));
            for (pc, i) in proto.insns() {
                if i.opcode() == crate::extops::LDGLOB {
                    let slot = i.aux as usize;
                    if !p.procs.values().any(|q| q.slot as usize == slot) {
                        return Err("read of mutable Pascal global".into());
                    }
                    let Callee::Closure(target) = Runtime::callee(&rt.globals[slot]) else {
                        return Err("indirect Pascal call requires the runtime".into());
                    };
                    body.bind(pc, i.a(), NumericTarget::Function(target.proto.name.to_string()));
                } else if matches!(i.op(), Some(Op::LoadK | Op::LoadKX)) {
                    let key = if i.op() == Some(Op::LoadK) { i.du() } else { i.aux as usize };
                    if let Some(n) = native(&proto.consts[key]) {
                        if n.name.eq_ignore_ascii_case("abs") {
                            body.bind(pc, i.a(), NumericTarget::Absolute);
                        }
                        #[cfg(feature = "aot-builtins")]
                        {
                            // Only total, scalar operations. Domain-checked
                            // Pascal natives require an exception edge.
                            let name = n.name.to_ascii_lowercase();
                            let op = match name.as_str() {
                                "arctan" => "atan",
                                "arctan2" => "atan2",
                                "sin" | "cos" | "tan" | "exp" => name.as_str(),
                                _ => continue,
                            };
                            body.bind(pc, i.a(), compiler.math_target(op)?);
                        }
                    }
                }
            }
            graph.push(body);
        }
        compiler.add_numeric(&rt, &graph)?;
        return Ok(());
    }
    for f in std::iter::once(&p.main).chain(&rt.globals[p.first_global as usize..]) {
        let Callee::Closure(c) = Runtime::callee(f) else { continue };
        #[cfg(feature = "aot-lowering")]
        if compiler.managed() {
            use lumen_vm::bytecode::{Op, jit::llvm::ManagedOp as M};
            use lumen_vm::aot_abi::ZERO_BASED;
            use crate::extops;
            let proto = &c.proto;
            if !compiler.wants_function(&proto.name) { continue; }
            #[cfg(feature = "aot-control")]
            if proto.insns().any(|(_, i)| i.op() == Some(Op::PushHandler)) {
                let proof = caught(&unit, proto)?;
                let data = crate::lang::PasProto { name: proto.data.name.clone(), cols: vec![] };
                compiler.add_caught_return(&rt, proto, data, proof)?;
                continue;
            }
            let mut prefix = vec![];
            let array = proto.insns().any(|(_, i)| matches!(i.opcode(), extops::SETLEN | extops::COPY));
            compiler.add_managed(&rt, proto, 0..usize::from(proto.nparams), None, |pc, i| {
                let (a, b, c) = (i.a(), i.b(), i.c());
                // Only fresh local templates and the first SetLength of
                // an empty local are construction. Copying or resizing a
                // live array requires Pascal's value and aliasing rules.
                if array && i.target(pc).is_some() { return Err("unproved Pascal initializer path".into()); }
                if let Some(Value::Str(text)) = M::literal(i).and_then(|k| proto.consts.get(k)) {
                    return Ok(Some(M::Text { dst: a, mode: lumen_vm::aot_abi::UTF16,
                        bytes: text.as_str().as_bytes().to_vec() }));
                }
                let op = match i.opcode() {
                    extops::LENGTH => Some(M::Length { dst: a, base: b }),
                    extops::COPY if a == b => {
                        let template = prefix.last().filter(|prev: &&lumen_vm::bytecode::Insn| prev.a() == b)
                            .and_then(M::literal).and_then(|k| proto.consts.get(k));
                        let Some(value @ Value::Array(_)) = template else {
                            return Err("Pascal array copy requires a constant template".into());
                        };
                        let items = crate::ops::items(value);
                        if !items.iter().all(|v| matches!(v, Value::Float(x) if x.to_bits() == 0)) {
                            return Err("Pascal array requires a zeroed floating template".into());
                        }
                        Some(M::Dense { dst: a, first: None, count: items.len(), policy: ZERO_BASED, integer_only: true })
                    }
                    extops::SETLEN => {
                        let [.., nil, len, zero] = &prefix[..] else { return Err("missing Pascal initializer".into()) };
                        if nil.op() != Some(Op::LoadNil) || nil.a() != a || len.a() != b || zero.a() != c
                            || len.op() != Some(Op::LoadInt) || len.d() < 0
                            || !matches!(M::literal(zero).and_then(|k| proto.consts.get(k)),
                                Some(Value::Float(x)) if x.to_bits() == 0)
                        {
                            return Err("SetLength requires a fresh nil array and constant length".into());
                        }
                        Some(M::Dense { dst: a, first: None, count: len.d() as usize, policy: ZERO_BASED, integer_only: true })
                    }
                    _ => None,
                };
                prefix.push(*i);
                Ok(op)
            })?;
            continue;
        }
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
