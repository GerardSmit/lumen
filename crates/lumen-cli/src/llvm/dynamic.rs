//! Whole programs over run-time types. Frontends parse and adapt. The shared
//! compiler emits the image, every body and the host entry points.
use crate::lang::Lang;
use lumen_vm::bytecode::jit::llvm::Compiler;
use std::path::{Path, PathBuf};

pub(super) fn compile(
    lang: Lang, entry: &Path, spec: lumen_aot::build::Spec, inputs: &mut Vec<PathBuf>, exports: &[(&str, usize)],
    compiler: &mut Compiler,
) -> Result<(), String> {
    let path = entry.to_str().ok_or("entry path must be UTF-8")?;
    let source = || std::fs::read_to_string(entry).map_err(|e| format!("{path}: {e}"));
    #[cfg(not(feature = "js"))]
    let _ = (&spec, &inputs);
    let _ = &source;
    match lang {
        #[cfg(feature = "luau")]
        Lang::Luau => {
            let bytes = std::fs::read(entry).map_err(|e| format!("{path}: {e}"))?;
            lumen_luau::compile_dynamic(compiler, &bytes, path)
        }
        #[cfg(feature = "gdscript")]
        Lang::Gd => lumen_gdscript::dynamic::compile_dynamic(compiler, &source()?, path),
        #[cfg(feature = "py")]
        Lang::Py => lumen_py::import::compile_dynamic(compiler, &source()?, path),
        #[cfg(feature = "pascal")]
        Lang::Pascal => lumen_pascal::cli::compile_dynamic(compiler, &source()?, path),
        #[cfg(feature = "cil")]
        Lang::Cil => {
            let names: Vec<String> = exports.iter().map(|(name, _)| name.to_string()).collect();
            lumen_cil::runtime::LlvmAssembly::load(entry)?.compile_dynamic(compiler, &names)
        }
        #[cfg(feature = "js")]
        Lang::Js => {
            let (mut sources, mut modules) = (Vec::new(), false);
            let spec = lumen_aot::build::Spec { entry: Some(entry.to_owned()), no_bytecode: true, ..spec };
            let bundle = lumen_aot::build::bundle_visiting(
                ".".as_ref(), &spec, false,
                |path, src, kind, opts, jsx, _| {
                    modules |= kind == lumen_js::precompiled::SourceKind::Module;
                    sources.push((path.to_string_lossy().into_owned(), src.to_owned()));
                    lumen_js::precompiled::CompiledUnit::compile_with_jsx_options(src, kind, opts, jsx)
                },
                |_, _, _| {},
            )?;
            inputs.extend(bundle.inputs);
            lumen_js::precompiled::compile_dynamic(compiler, &sources, modules)
        }
        #[allow(unreachable_patterns)]
        other => Err(format!("built without {} support", other.name())),
    }
}
