fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "precompile")]
    {
        println!("cargo:rerun-if-changed=src/performance_timeline.js");
        let source = include_str!("src/performance_timeline.js");
        let blob = lumen_aot::precompile_glue(source, "performance-timeline")
            .unwrap_or_else(|e| panic!("Performance Timeline failed to precompile: {e}"));
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::write(out.join("performance_timeline.aot"), blob).unwrap();
    }
}
