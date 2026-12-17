//! Both module loaders should expose the same named imports from a CJS chain.

use std::path::Path;

use lumen_aot::build::{compile, Spec};
use lumen_js::Completion;
use lumen_runtime::Runtime;

#[cfg(not(feature = "jit"))]
#[test]
fn native_request_without_a_native_compiler_reports_the_feature() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let spec = Spec {
        entry: Some("tests/cjs/main.mjs".into()),
        shared_native: true,
        ..Default::default()
    };
    let error = compile(base, &spec).err().expect("native request must fail");
    assert!(error.contains("jit feature"), "{error}");
}

fn result(runtime: &mut Runtime) -> String {
    match runtime.eval("globalThis.result").expect("read result") {
        Completion::Value(value) => value,
        Completion::Throw { name, message } => panic!("{name} {message}"),
    }
}

#[test]
fn commonjs_facades_match_on_disk_and_in_a_bundle() {
    let base = Path::new(env!("CARGO_MANIFEST_DIR"));
    let entry = base.join("tests/cjs/main.mjs");
    let disk = {
        let mut runtime = Runtime::new();
        runtime.run_module(&entry.to_string_lossy()).expect("run from disk");
        result(&mut runtime)
    };
    assert_eq!(disk, "[1,2,3,4,5,6,7,8,true,false,false]");

    let bundle = compile(base, &Spec {
        entry: Some(entry),
        walk: true,
        ..Default::default()
    }).expect("bundle CommonJS graph");
    assert!(bundle.inputs.iter().any(|path| path.ends_with("tests/cjs/values.cjs")));
    let mut runtime = Runtime::new();
    runtime.run_precompiled_owned(bundle.blob.into()).expect("run bundle");
    assert_eq!(result(&mut runtime), disk);
}
