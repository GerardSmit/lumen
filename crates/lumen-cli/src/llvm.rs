//! LLVM host tools. Language front ends only supply prototypes. Code generation,
//! optimization, bitcode serialization and binding are shared.

use crate::lang::Lang;
use lumen_codegen::llvm::{Optimization, TargetSpec};
use lumen_vm::bytecode::jit::llvm;
use std::path::{Path, PathBuf};

/// Consume only leading options: never reinterpret a script's own arguments.
pub fn runtime_options(args: &mut Vec<String>) -> Result<(), String> {
    let before = args.get(1).is_some_and(|s| s == "--llvm-stats");
    if before {
        args.remove(1);
    }
    match args.get(1).map(String::as_str) {
        Some("--llvm") => {
            llvm::enable()?;
            args.remove(1);
        }
        Some("--llvm-bitcode") => {
            let path = args
                .get(2)
                .ok_or("--llvm-bitcode requires a trusted .bc file")?;
            let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            // SAFETY: this is an explicit native-code input, never a path discovered
            // by probing the source directory or a script's own arguments.
            unsafe { llvm::load_bitcode(&bytes)? };
            args.drain(1..=2);
        }
        Some("--llvm-library") => {
            let path = args
                .get(2)
                .ok_or("--llvm-library requires a trusted library file")?;
            // SAFETY: as for --llvm-bitcode, native code is an explicit CLI input.
            unsafe { llvm::load_library(path.as_ref())? };
            args.drain(1..=2);
        }
        _ if before => return Err("--llvm-stats requires --llvm, --llvm-bitcode or --llvm-library".into()),
        _ => return Ok(()),
    }
    let after = args.get(1).is_some_and(|s| s == "--llvm-stats");
    if after {
        args.remove(1);
    }
    llvm::set_stats(before || after || std::env::var_os("LUMEN_LLVM_STATS").is_some());
    Ok(())
}

pub fn report() {
    if let Some(s) = llvm::stats() {
        eprintln!(
            "[llvm-stats] installed={} unmatched={} unavailable={} vm_entries={} completed={} resumed={} guard_failures={} exceptions={} suspended={} numeric_sites={} numeric_attempts={} numeric_calls={} numeric_fallbacks={} tail_calls={}",
            s.installed, s.unmatched, s.unavailable, s.entries, s.completed, s.resumed, s.guard_failures,
            s.exceptions, s.suspended, s.numeric_sites, s.numeric_attempts, s.numeric_calls,
            s.numeric_attempts.saturating_sub(s.numeric_calls), s.tail_calls,
        );
    }
}

#[cfg(feature = "llvm-dynamic")]
mod dynamic;
mod program;

#[derive(Clone, Copy)]
pub struct Options<'a> {
    pub program: bool,
    /// Compile the whole program over run-time types, with these numeric C
    /// wrappers.
    pub dynamic: Option<&'a [(&'a str, usize)]>,
    pub emit: &'a str,
    pub optimization: &'a str,
    pub function: Option<&'a str>,
    pub params: Option<&'a str>,
    pub console: bool,
    pub closed: bool,
    pub depth: Option<u32>,
    pub record: Option<(&'a str, usize)>,
    pub target: Option<TargetSpec<'a>>,
}

pub fn compile(
    entry: PathBuf,
    output: Option<PathBuf>,
    options: Options<'_>,
    script: bool,
    spec: lumen_aot::build::Spec,
    mut inputs: Vec<PathBuf>,
) -> Result<(), String> {
    let Options { emit, target, console, .. } = options;
    let extension = match emit {
        "llvm-bc" | "bitcode" => "bc",
        "llvm-ir" => "ll",
        "obj" => {
            if target.map_or(cfg!(windows), |t| t.triple.contains("windows")) {
                "obj"
            } else {
                "o"
            }
        }
        other => {
            return Err(format!(
                "unknown LLVM output {other:?} (llvm-bc, llvm-ir, obj)"
            ))
        }
    };
    let out = output.unwrap_or_else(|| entry.with_extension(extension));
    let (module, summary, requirements) = if options.program {
        inputs.push(entry.clone());
        program::compile(&entry, &mut inputs, spec, options)?
    } else {
        let unit = compile_unit(entry, options, script, spec, &mut inputs, None)?;
        (unit.module, unit.summary, None)
    };
    check_output(&out, &inputs)?;
    let report = PathBuf::from(format!("{}.json", out.display()));
    if requirements.is_some() {
        check_output(&report, &inputs)?;
    }
    if console {
        let (major, minor, patch) = module.llvm_version();
        println!("LLVM producer {major}.{minor}.{patch}");
    }
    let bytes = match emit {
        "obj" => module.object()?,
        "llvm-ir" => module.ir()?.into_bytes(),
        _ => module.bitcode()?,
    };
    write_output(&out, &bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    if let Some(data) = requirements {
        write_output(&report, &data).map_err(|e| format!("{}: {e}", report.display()))?;
    }
    println!("{} ({} bytes, LLVM {summary})", out.display(), bytes.len());
    Ok(())
}

fn check_output(out: &Path, inputs: &[PathBuf]) -> Result<(), String> {
    if let Ok(existing) = out.canonicalize() {
        if inputs
            .iter()
            .any(|p| p.canonicalize().is_ok_and(|p| p == existing))
        {
            return Err("LLVM output would overwrite an input".into());
        }
    }
    Ok(())
}

struct Unit {
    module: lumen_codegen::llvm::Module,
    summary: String,
    abi: Option<(String, Vec<String>, String)>,
    initializers: Vec<String>,
    max_frames: Option<u32>,
}

fn compile_unit(
    entry: PathBuf,
    options: Options<'_>,
    script: bool,
    spec: lumen_aot::build::Spec,
    inputs: &mut Vec<PathBuf>,
    context: Option<&mut program::Context>,
) -> Result<Unit, String> {
    let Options { optimization, function, params, console, closed, depth, record, target, .. } = options;
    let opt = match optimization {
        "none" => Optimization::None,
        "speed" => Optimization::Speed,
        "size" => Optimization::Size,
        other => {
            return Err(format!(
                "unknown LLVM optimization {other:?} (none, speed, size)"
            ))
        }
    };
    let path = entry.to_str().ok_or("entry path must be UTF-8")?;
    if let Some(ext) = entry.extension().and_then(|s| s.to_str()) {
        match ext.to_ascii_lowercase().as_str() {
            "cs" => return Err(
                "build the C# project with dotnet and pass its managed .dll to the LLVM backend"
                    .into(),
            ),
            "lbc" | "lmc" => {
                return Err(
                    "LLVM compilation requires the original source or managed assembly".into(),
                )
            }
            _ => {}
        }
    }
    let lang = Lang::from_extension(path).ok_or("unrecognized LLVM source extension")?;
    lang.require_enabled()?;
    inputs.push(entry.clone());
    #[cfg(feature = "llvm-dynamic")]
    if let Some(exports) = options.dynamic {
        let mut compiler = llvm::Compiler::for_function(opt, "lumen_program_main", target)?;
        if console {
            compiler.set_console_abi()?;
            compiler.set_source_file(path)?;
        }
        for &(name, arity) in exports { compiler.export_dynamic(name, arity)?; }
        dynamic::compile(lang, &entry, spec, inputs, exports, &mut compiler)?;
        let needed = compiler.runtime_features();
        if !needed.is_empty() {
            eprintln!("runtime features: {}", needed.join(" "));
        }
        let count = compiler.compiled;
        let summary = format!("{}, {count} native functions, C ABI lumen_program_open, lumen_program_main", lang.name());
        return Ok(Unit { module: compiler.finish()?, summary, abi: None, initializers: vec![], max_frames: None });
    }
    let mut compiler = match function {
        Some(name) => llvm::Compiler::for_function(opt, name, target)?,
        None => llvm::Compiler::new(opt)?,
    };
    if console {
        compiler.set_console_abi()?;
        compiler.set_source_file(path)?;
    }
    if closed {
        compiler.close_numeric(depth)?;
    }
    if let Some(ctx) = context.as_deref() {
        compiler.select_module(ctx.ordinal, ctx.first)?;
        #[cfg(feature = "llvm-managed")]
        if let Some(observe) = ctx.managed {
            compiler.select_managed(observe)?;
            #[cfg(feature = "llvm-suspension")]
            if let Some(mode) = ctx.resume { compiler.select_resume(mode, ctx.wake_input)?; }
        }
        #[cfg(feature = "llvm-managed")]
        if ctx.guarded {
            compiler.select_guarded()?;
        }
        #[cfg(feature = "llvm-stream")]
        let closed = if let Some(stream) = &ctx.stream {
            stream.select(&ctx.imports, &mut compiler)?;
            false
        } else {
            closed
        };
        if closed {
            for (name, native) in &ctx.imports {
                #[cfg(all(feature = "llvm-stream", not(feature = "llvm-output")))]
                if native.result == lumen_bind::Scalar::Void { continue; }
                #[cfg(feature = "llvm-output")]
                if native.result == lumen_bind::Scalar::Void {
                    if ctx.output.as_ref() != Some(name) { continue; }
                    use lumen_bind::{freestanding::Argument, Scalar};
                    let ty = match native.args.as_slice() {
                        [Argument::Scalar(Scalar::I32)] => lumen_codegen::Type::I32,
                        [Argument::I64] => lumen_codegen::Type::I64,
                        _ => return Err(format!("invalid output binding {name}")),
                    };
                    compiler.import_output(name, &native.symbol, ty)?;
                    continue;
                }
                #[cfg(feature = "llvm-script")]
                if native.args.len() > 1 && native.args.last() == Some(&lumen_bind::freestanding::Argument::Bytes) {
                    compiler.import_literal(name, &native.symbol, native.args.len() - 1)?;
                    continue;
                }
                if native.args == [lumen_bind::freestanding::Argument::Bytes] {
                    compiler.import_bytes(name, &native.symbol)?;
                } else {
                    compiler.import_numeric(name, &native.symbol, native.args.len(), !native.may_unwind)?;
                }
            }
        }
    }
    if let Some((names, count)) = record {
        compiler.set_standalone_records(
            names.split(',').map(|s| s.trim().to_owned()).collect(),
            count,
        )?;
    }
    if let Some(list) = params {
        use lumen_codegen::Type;
        let types = list
            .split(',')
            .map(|name| match name.trim() {
                "f64" => Ok(Type::F64),
                "f32" => Ok(Type::F32),
                "i64" => Ok(Type::I64),
                "i32" => Ok(Type::I32),
                other => Err(format!(
                    "invalid LLVM parameter {other:?} (f64, f32, i64, i32)"
                )),
            })
            .collect::<Result<Vec<_>, _>>()?;
        compiler.set_standalone_params(types)?;
    }
    #[cfg(not(feature = "js"))]
    let _ = (script, spec);
    match lang {
        #[cfg(feature = "llvm-script")]
        Lang::Js if context.as_deref().is_some_and(|ctx| ctx.script.is_some()) => {
            let mode = context.as_deref().and_then(|ctx| ctx.script).unwrap();
            let src = lumen_aot::build::read_script(&entry)?;
            lumen_js::precompiled::compile_script(&src, function.ok_or("expected script entry")?,
                matches!(mode, program::Script::Strict), &mut compiler)?;
        }
        #[cfg(feature = "js")]
        Lang::Js => {
            let mut context = context;
            let cached = context.as_deref().filter(|_| closed)
                .and_then(|ctx| ctx.graphs.get(&ctx.ordinal)).cloned();
            let graph = if let Some(graph) = cached {
                graph
            } else {
                let mut spec = spec;
                if script {
                    spec.scripts.push(entry);
                } else {
                    spec.entry = Some(entry);
                }
                // Cache lexical proof and Rc bytecode per entry graph. Export
                // selection and target-specific lowering still run separately.
                spec.no_bytecode = true;
                let mut graph = program::Graph::default();
                let bundle = lumen_aot::build::bundle_visiting(
                    ".".as_ref(), &spec, false,
                    |path, src, kind, opts, jsx, ts| {
                        graph.modules.compile(path, src, kind, opts, jsx, ts, &mut compiler)
                    },
                    |from, request, to| {
                        if closed {
                            graph.links.push((from.to_owned(), request.to_owned(), to.to_owned()));
                        }
                    },
                )?;
                for warning in bundle.warnings {
                    eprintln!("warning: {warning}");
                }
                inputs.extend(bundle.inputs);
                if let Some(ctx) = context.as_deref_mut().filter(|_| closed) {
                    ctx.graphs.insert(ctx.ordinal, graph.clone());
                }
                graph
            };
            if closed {
                graph.modules.finish(&mut compiler, graph.links, |path| match context.as_deref_mut() {
                    Some(ctx) => ctx.dependency(path),
                    None => Ok((0, false)),
                })?;
            }
        }
        #[cfg(feature = "luau")]
        Lang::Luau => {
            let mut rt = lumen_luau::Runtime::new();
            let bytes = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
            rt.compile_llvm(&bytes, &format!("@{path}"), &mut compiler)?;
        }
        #[cfg(feature = "gdscript")]
        Lang::Gd => lumen_gdscript::image::compile_llvm(&entry, &mut compiler)?,
        #[cfg(feature = "py")]
        Lang::Py => lumen_py::vm::Interp::new().compile_llvm(path, &mut compiler)?,
        #[cfg(feature = "pascal")]
        Lang::Pascal => lumen_pascal::cli::compile_llvm(&entry, &mut compiler)?,
        #[cfg(feature = "cil")]
        Lang::Cil => {
            use lumen_cil::runtime::LlvmAssembly;
            if let Some(ctx) = context {
                use std::collections::btree_map::Entry;
                let assembly = match ctx.assemblies.entry(ctx.ordinal) {
                    Entry::Vacant(slot) => slot.insert(LlvmAssembly::load(&entry)?),
                    Entry::Occupied(slot) => slot.into_mut(),
                };
                assembly.compile(&mut compiler)?;
            } else {
                LlvmAssembly::load(&entry)?.compile(&mut compiler)?;
            }
        }
        #[allow(unreachable_patterns)]
        other => return Err(format!("built without {} support", other.name())),
    }
    let pointers = std::mem::take(&mut compiler.pointer_params);
    let count = compiler.compiled;
    let exported = compiler.exported.take();
    let guarded = compiler.guarded_params;
    let direct = compiler.direct_calls;
    let skipped = compiler.skipped.len();
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        for (name, why) in &compiler.skipped {
            eprintln!("[llvm] {name}: skipped ({why})");
        }
    }
    let max_frames = compiler.max_frames;
    let initializers = std::mem::take(&mut compiler.initializers);
    let module = compiler.finish()?;
    let abi = exported.map(|(symbol, sig)| {
        let args = sig.params.iter().enumerate()
            .map(|(i, t)| pointers.get(&i).cloned().unwrap_or_else(|| format!("{t:?}")))
            .collect::<Vec<_>>();
        let result = sig.results.first().map_or_else(|| "void".to_owned(), |t| format!("{t:?}"));
        (symbol, args, result)
    });
    let summary = if let Some((symbol, args, result)) = &abi {
        format!("{}, C ABI {symbol}({}) -> {result}", lang.name(), args.join(", "))
    } else {
        format!("{}, {count} prototypes, {guarded} guarded parameters, {direct} numeric call sites, {skipped} skipped", lang.name())
    };
    Ok(Unit { module, summary, abi, initializers, max_frames })
}

// Commit a complete file in one rename. This also keeps source data intact
// if the destination happens to be another hard link to an input.
fn write_output(out: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::{fs, io::Write};
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let temp = out.with_extension(format!("llvm-stage-{}", std::process::id()));
    let mut file = fs::File::create_new(&temp)?;
    let result = file.write_all(bytes);
    drop(file);
    let result = result.and_then(|_| fs::rename(&temp, out));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
