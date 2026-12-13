#![no_main]
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: &str| {
    let source = input.to_owned();
    lumen_fuzz::on_worker(move || {
        for ts in [false, true] {
            let options = lumen_js::JsxOptions::default();
            let _ = lumen_js::bench_api::parse_module_jsx(&source, ts, &options);
            let _ = lumen_js::transpile_jsx(&source, ts, &options);
        }
    });
});
