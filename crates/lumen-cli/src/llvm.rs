//! LLVM host tools. Language front ends only supply prototypes. Code generation,
//! optimization, bitcode serialization and binding are shared.

use crate::lang::Lang;
use lumen_codegen::llvm::{Optimization, TargetSpec};
use lumen_vm::bytecode::jit::llvm;
use std::path::{Path, PathBuf};

/// Consume only leading options: never reinterpret a script's own arguments.
pub fn runtime_options(args: &mut Vec<String>) -> Result<(), String> {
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
        _ => return Ok(()),
    }
    Ok(())
}

pub struct Options<'a> {
    pub emit: &'a str,
    pub optimization: &'a str,
    pub function: Option<&'a str>,
    pub params: Option<&'a str>,
    pub record: Option<(&'a str, usize)>,
    pub target: Option<TargetSpec<'a>>,
}

pub fn compile(
    entry: PathBuf,
    output: Option<PathBuf>,
    options: Options<'_>,
    script: bool,
    mut spec: lumen_aot::build::Spec,
    mut inputs: Vec<PathBuf>,
) -> Result<(), String> {
    let Options {
        emit,
        optimization,
        function,
        params,
        record,
        target,
    } = options;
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
    let out = output.unwrap_or_else(|| entry.with_extension(extension));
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
    inputs.push(entry.clone());
    let mut compiler = match function {
        Some(name) => llvm::Compiler::for_function(opt, name, target)?,
        None => llvm::Compiler::new(opt)?,
    };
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
    match lang {
        Lang::Js => {
            if script {
                spec.scripts.push(entry);
            } else {
                spec.entry = Some(entry);
            }
            // The walker still resolves imports. Compile functions directly
            // from each unit before dropping offsets and TypeScript facts.
            spec.no_bytecode = true;
            let bundle = lumen_aot::build::bundle_with(
                ".".as_ref(),
                &spec,
                false,
                |src, kind, opts, jsx, ts| {
                    lumen_js::precompiled::CompiledUnit::compile_llvm(
                        src,
                        kind,
                        opts,
                        jsx,
                        ts,
                        &mut compiler,
                    )
                },
            )?;
            for warning in bundle.warnings {
                eprintln!("warning: {warning}");
            }
            inputs.extend(bundle.inputs);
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
        Lang::Cil => lumen_cil::Runtime::new(lumen_cil::metadata::Universe::new())
            .compile_llvm(&entry, &mut compiler)?,
        #[allow(unreachable_patterns)]
        other => return Err(format!("built without {} support", other.name())),
    }
    if let Ok(existing) = out.canonicalize() {
        if inputs
            .iter()
            .any(|p| p.canonicalize().is_ok_and(|p| p == existing))
        {
            return Err("LLVM output would overwrite an input".into());
        }
    }
    let record_count = compiler.record_parameter_count();
    let count = compiler.compiled;
    let exported = compiler.exported.take();
    let guarded = compiler.guarded_params;
    let skipped = compiler.skipped.len();
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        for (name, why) in &compiler.skipped {
            eprintln!("[llvm] {name}: skipped ({why})");
        }
    }
    let module = compiler.finish()?;
    let bytes = match emit {
        "obj" => module.object()?,
        "llvm-ir" => module.ir()?.into_bytes(),
        _ => module.bitcode()?,
    };
    write_output(&out, &bytes).map_err(|e| format!("{}: {e}", out.display()))?;
    if let Some((symbol, sig)) = exported {
        let args = sig
            .params
            .iter()
            .enumerate()
            .map(|(i, t)| {
                if i < record_count {
                    "F64*".to_owned()
                } else {
                    format!("{t:?}")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        println!(
            "{} ({} bytes, LLVM {}, C ABI {symbol}({args}) -> {:?})",
            out.display(),
            bytes.len(),
            lang.name(),
            sig.results[0]
        );
    } else {
        println!("{} ({} bytes, LLVM {}, {count} prototypes, {guarded} guarded parameters, {skipped} skipped)",
            out.display(), bytes.len(), lang.name());
    }
    Ok(())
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
