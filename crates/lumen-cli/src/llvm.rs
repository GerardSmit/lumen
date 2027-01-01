//! Ahead-of-time compilation: a program's Lumen IR becomes an LLVM module, written as bitcode,
//! an object or an executable.

use crate::lang::Lang;
use lumen_llvm::{Optimization, TargetSpec};
use std::path::{Path, PathBuf};

mod dynamic;
#[cfg(all(feature = "llvm-parallel-macho", target_os = "macos"))]
mod macho;

#[derive(Clone, Copy)]
pub struct Options<'a> {
    /// Numeric C wrappers requested for the compiled program.
    pub dynamic: &'a [(&'a str, usize)],
    /// Native modules the runtime the program links with registers, as `NAME` or as
    /// `NAME=FILE` with the file of their signatures (`lumen_bind::signature`).
    pub natives: &'a [&'a str],
    pub emit: &'a str,
    pub optimization: &'a str,
    /// Threads that compile a large program, or as many as the machine has up to a limit.
    pub threads: Option<usize>,
    pub console: bool,
    pub standalone: bool,
    pub runtime_manifest: bool,
    pub target: Option<TargetSpec<'a>>,
}

pub fn compile(
    entry: PathBuf,
    output: Option<PathBuf>,
    options: Options<'_>,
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
    #[cfg(all(feature = "llvm-stream-macho", target_os = "macos"))]
    if emit == "obj" && target.is_none() && !console && options.threads != Some(1) {
        macho::configure_allocator()?;
    }
    let out = output.unwrap_or_else(|| entry.with_extension(extension));
    let Unit { compiler, summary } = compile_unit(entry, options, spec, &mut inputs)?;
    check_output(&out, &inputs)?;
    let manifest = if options.runtime_manifest {
        let path = out.with_extension("runtime.json");
        check_output(&path, &inputs)?;
        let json = serde_json::to_vec_pretty(&compiler.runtime_manifest()).map_err(|e| e.to_string())?;
        Some((path, json))
    } else {
        None
    };
    if console {
        let (major, minor, patch) = compiler.llvm_version();
        println!("LLVM producer {major}.{minor}.{patch}");
    }
    let bytes = match emit {
        #[cfg(all(feature = "llvm-parallel-macho", target_os = "macos"))]
        "obj" if target.is_none() && !console && options.threads != Some(1) => {
            #[cfg(all(feature = "llvm-stream-macho", not(feature = "system-allocator")))]
            lumen_common::fastalloc::trim();
            compiler.finish_object_with_linker(macho::link)?
        }
        "obj" => compiler.finish_object()?,
        "llvm-ir" => compiler.finish()?.ir()?.into_bytes(),
        _ => compiler.finish()?.bitcode()?,
    };
    write_output(&out, &bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    if let Some((path, json)) = manifest {
        write_output(&path, &json).map_err(|e| format!("{}: {e}", path.display()))?;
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
    compiler: lumen_vm::bytecode::jit::llvm::Compiler,
    summary: String,
}

fn compile_unit(
    entry: PathBuf,
    options: Options<'_>,
    spec: lumen_aot::build::Spec,
    inputs: &mut Vec<PathBuf>,
) -> Result<Unit, String> {
    let Options { optimization, threads, console, target, dynamic, natives, emit, standalone, .. } = options;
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
    let mut compiler = lumen_vm::bytecode::jit::llvm::Compiler::for_function(opt, "lumen_program_main", target)?;
    if standalone { compiler.enable_standalone_host(); }
    if let Some(threads) = threads { compiler.set_threads(threads); }
    // An object without a target is one for this machine; bitcode without one stays portable.
    if emit == "obj" && target.is_none() && !console {
        compiler.target_host()?;
        #[cfg(all(feature = "llvm-stream-macho", target_os = "macos"))]
        if threads != Some(1) { compiler.stream_bodies(); }
    }
    if console {
        compiler.set_console_abi()?;
        compiler.set_source_file(path)?;
    }
    for &(name, arity) in dynamic { compiler.export_dynamic(name, arity)?; }
    for spec in natives {
        match spec.split_once('=') {
            Some((name, file)) => {
                let text = std::fs::read_to_string(file).map_err(|e| format!("--llvm-native {name}: {file}: {e}"))?;
                inputs.push(PathBuf::from(file));
                compiler.add_native_signatures(name, text);
            }
            None => compiler.add_native(spec),
        }
    }
    dynamic::compile(lang, &entry, spec, inputs, &mut compiler)?;
    let needed = compiler.runtime_features();
    if !needed.is_empty() {
        eprintln!("runtime features: {}", needed.join(" "));
    }
    if standalone {
        eprintln!("runtime ABI: {}", if compiler.output_only() { "output" } else { "managed" });
    }
    let count = compiler.compiled;
    let abi = if compiler.output_only() { "lumen_program_start" } else { "lumen_program_open, lumen_program_main" };
    let summary = format!("{}, {count} native functions, C ABI {abi}", lang.name());
    Ok(Unit { compiler, summary })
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
