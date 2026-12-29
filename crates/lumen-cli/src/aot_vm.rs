//! `lumen-cli compile` for the languages on the shared VM (`lumen_vm::bytecode`): bytecode images
//! (`--tier bc`) through each language's image codec, and native images (`--tier mc`) through the
//! shared JIT's ahead-of-time path. Output goes through the same writing, signing and standalone
//! packaging as JavaScript blobs.

use std::path::{Path, PathBuf};

/// What `compile` was asked for, beyond the entry.
pub struct Request<'a> {
    pub entry: &'a Path,
    pub tier: &'a str,
    pub output: Option<PathBuf>,
    /// Standalone executable: the runtime stub to embed the image into.
    pub stub: Option<PathBuf>,
    pub windows_gui: bool,
    pub icon: Option<PathBuf>,
    #[cfg(feature = "signing")]
    pub signing_seed: Option<[u8; 32]>,
}

pub fn is_vm_entry(entry: &Path) -> bool {
    matches!(
        entry.extension().and_then(|e| e.to_str()),
        Some("luau" | "lua" | "gd" | "py" | "pas")
    )
}

pub fn compile(req: Request<'_>) -> Result<(), String> {
    let path = req.entry.to_str().ok_or("entry path must be UTF-8")?;
    let ext = req.entry.extension().and_then(|e| e.to_str()).unwrap_or("");
    let native = match req.tier {
        "bc" => false,
        "mc" => true,
        t => return Err(format!("unknown AOT tier: {t}")),
    };
    let blob = match ext {
        "luau" | "lua" => luau(path, native)?,
        "gd" => gdscript(path, native)?,
        "py" => python(path, native)?,
        "pas" => return Err(format!("{path}: Pascal Script cannot be compiled ahead of time")),
        _ => return Err(format!("{path}: not a shared-VM language source")),
    };
    let out = req.output.unwrap_or_else(|| {
        req.entry.with_extension(if req.stub.is_some() {
            if cfg!(windows) {
                "exe"
            } else {
                ""
            }
        } else if native {
            "lmc"
        } else {
            "lbc"
        })
    });
    if out.canonicalize().ok() == req.entry.canonicalize().ok() {
        return Err("output would overwrite the entry source".into());
    }
    #[cfg(feature = "signing")]
    if let Some(seed) = req.signing_seed {
        let signature = lumen_crypto::native_signature::sign(&blob, &seed)?;
        let sig = PathBuf::from(format!("{}.sig", out.display()));
        std::fs::write(&sig, signature).map_err(|e| format!("{}: {e}", sig.display()))?;
    }
    let len = match &req.stub {
        Some(stub) => lumen_os::embedded::package(
            stub,
            &out,
            &blob,
            lumen_common::target::host_layout()
                .ok_or("unsupported host architecture for executable images")?.0,
            req.windows_gui,
            req.icon.as_deref(),
        )?,
        None => {
            std::fs::write(&out, &blob).map_err(|e| format!("{}: {e}", out.display()))?;
            blob.len()
        }
    };
    println!(
        "{} ({} bytes, AOT-{})",
        out.display(),
        len,
        req.tier.to_uppercase()
    );
    Ok(())
}

#[cfg(feature = "luau")]
fn luau(path: &str, native: bool) -> Result<Vec<u8>, String> {
    let src = std::fs::read(path).map_err(|e| format!("{path}: {e}"))?;
    let src = lumen_luau::lexer::skip_shebang(&src);
    let mut rt = lumen_luau::Runtime::new();
    let chunk = format!("@{path}");
    #[cfg(feature = "jit")]
    if native {
        let (image, skipped) = rt.compile_native_image(src, &chunk).map_err(|e| e.message())?;
        if let Some(bytes) = native_image(image, &skipped) {
            return Ok(bytes);
        }
    }
    #[cfg(not(feature = "jit"))]
    let _ = native;
    rt.compile_image(src, &chunk).map_err(|e| e.message())
}

/// Log interpreter fallbacks consistently across native image codecs.
#[cfg(all(feature = "jit", any(feature = "gdscript", feature = "luau")))]
fn native_image(image: Option<Vec<u8>>, skipped: &[(String, String)]) -> Option<Vec<u8>> {
    if std::env::var_os("LUMEN_VM_JIT_LOG").is_some() {
        for (name, why) in skipped {
            eprintln!("[aot] {name}: interpreted ({why})");
        }
    }
    if image.is_none() {
        eprintln!("warning: no function compiled to native code; writing a bytecode image");
    }
    image
}

#[cfg(not(feature = "luau"))]
fn luau(_: &str, _: bool) -> Result<Vec<u8>, String> {
    Err("built without Luau support".into())
}

#[cfg(feature = "gdscript")]
fn gdscript(path: &str, native: bool) -> Result<Vec<u8>, String> {
    #[cfg(feature = "jit")]
    if native {
        let (image, skipped) = lumen_gdscript::image::compile_native(Path::new(path))?;
        if let Some(bytes) = native_image(image, &skipped) {
            return Ok(bytes);
        }
    }
    #[cfg(not(feature = "jit"))]
    let _ = native;
    lumen_gdscript::image::compile_file(Path::new(path))
}

#[cfg(not(feature = "gdscript"))]
fn gdscript(_: &str, _: bool) -> Result<Vec<u8>, String> {
    Err("built without GDScript support".into())
}

#[cfg(feature = "py")]
fn python(path: &str, native: bool) -> Result<Vec<u8>, String> {
    if native {
        return Err(format!("{path}: Python native images are not implemented"));
    }
    lumen_py::vm::Interp::new().compile_image(path)
}

#[cfg(not(feature = "py"))]
fn python(_: &str, _: bool) -> Result<Vec<u8>, String> {
    Err("built without Python support".into())
}

/// Run an image embedded in a standalone executable when it belongs to a shared-VM language;
/// `None` for JavaScript blobs.
pub fn run_embedded(blob: &[u8], args: &[String]) -> Option<i32> {
    #[cfg(not(any(feature = "py", feature = "gdscript", feature = "luau")))]
    let _ = args;
    use lumen_common::aot::{vm_image, Language};
    match vm_image::image_language(blob)? {
        Language::JavaScript => None,
        #[cfg(feature = "luau")]
        Language::Luau => Some(lumen_luau::cli::run_image(blob, args)),
        #[cfg(feature = "py")]
        Language::Python => {
            let mut it = lumen_py::vm::Interp::new();
            it.set_argv(args);
            Some(it.run_image(blob))
        }
        #[cfg(feature = "gdscript")]
        Language::GDScript => Some(lumen_gdscript::cli::run_image(blob, Path::new("."))),

        #[allow(unreachable_patterns)]
        _ => {
            eprintln!("this runtime cannot run the embedded image's language");
            Some(1)
        }
    }
}
