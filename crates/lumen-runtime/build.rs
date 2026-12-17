//! Generate snapshots only for glue selected by this runtime.

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "precompile")]
    precompile();
}

#[cfg(feature = "precompile")]
fn precompile() {
    use std::path::PathBuf;

    let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for name in [
        "error_shim",
        #[cfg(feature = "node")]
        "node_error_policy",
        #[cfg(feature = "node")]
        "process",
        #[cfg(feature = "node")]
        "env_proxy",
    ] {
        let path = manifest.join("src/js").join(format!("{name}.js"));
        println!("cargo:rerun-if-changed={}", path.display());
        let src = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let blob = lumen_aot::precompile_glue(&src, name)
            .unwrap_or_else(|e| panic!("{name}.js failed to precompile: {e}"));
        std::fs::write(out.join(format!("{name}.aot")), blob).unwrap();
    }
}
