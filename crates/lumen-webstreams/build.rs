fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    #[cfg(feature = "precompile")]
    {
        println!("cargo:rerun-if-changed=../lumen-node/src/js/webstreams_browser.js");
        let source = include_str!("../lumen-node/src/js/webstreams_browser.js");
        let blob = lumen_aot::precompile_glue(source, "web-streams-glue")
            .unwrap_or_else(|error| panic!("web streams glue failed to precompile: {error}"));
        let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        std::fs::write(out.join("webstreams_browser.aot"), blob).unwrap();
    }
}
