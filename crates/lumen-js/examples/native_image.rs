//! Compile a trusted local script to a shared-VM native image or run it
//! without runtime compilation. Use the same build for both steps.
use lumen_js::precompiled::{PrecompileBundle, SourceKind};
use lumen_js::{Completion, Engine, Precompiled};
use lumen_vm::bytecode::jit::JitMode;
use std::fs;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match args.as_slice() {
        [cmd, src, dest] if cmd == "compile" => {
            let mut bundle = PrecompileBundle::new();
            bundle.set_shared_native(true);
            bundle.add("app.js", &fs::read_to_string(src)?, SourceKind::Script)?;
            let image = Precompiled::from_bytes(bundle.finish().into());
            if image.shared_native_units()? == 0 {
                return Err("no native code generated for this script".into());
            }
            fs::write(dest, image.as_bytes())?;
        }
        [cmd, path] if cmd == "run" => {
            if std::env::var_os("LUMEN_NO_JIT").is_some() {
                return Err("unset LUMEN_NO_JIT to allow installed native code".into());
            }
            JitMode::set_process_default(Some(JitMode::AotOnly));
            let image = Precompiled::from_bytes(fs::read(path)?.into());
            image.validate()?;
            if image.shared_native_units()? == 0 {
                return Err("expected a native image".into());
            }
            let mut engine = Engine::new();
            let result = engine.load_precompiled(&image).map_err(|e| e.message)?;
            for line in engine.take_console() {
                println!("{line}");
            }
            if let Completion::Throw { name, message } = result {
                return Err(format!("{name}: {message}").into());
            }
        }
        _ => return Err("usage: native_image compile SOURCE OUTPUT | run TRUSTED_IMAGE".into()),
    }
    Ok(())
}
