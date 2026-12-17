//! Run in isolation so a sibling crate cannot enable an optional provider.

use lumen_host::Value;
use lumen_runtime::Runtime;

fn installed(runtime: &mut Runtime, key: &str) -> bool {
    let global = runtime.engine().global_this();
    let value = runtime.engine().ctx().get_member(&global, key)
        .unwrap_or_else(|_| panic!("reading global {key} threw"));
    !matches!(value, Value::Undefined)
}

#[test]
fn selected_providers_boot_without_evaluating_a_user_script() {
    for browser in [false, true] {
        let mut runtime = if browser { Runtime::new_browser() } else { Runtime::new() };
        let node = !browser && cfg!(feature = "node");
        for (global, expected) in [
            ("console", true),
            ("queueMicrotask", true),
            ("reportError", cfg!(feature = "compiler")),
            ("setTimeout", cfg!(feature = "timers")),
            ("process", node),
            ("require", node),
            ("TextEncoder", cfg!(feature = "web")),
            ("MessageChannel", cfg!(feature = "web")),
            ("ReadableStream", node || cfg!(feature = "streams")),
            ("__lumen_node_error_policy", false),
            ("__lumen_fire_error", false),
        ] {
            assert_eq!(installed(&mut runtime, global), expected, "{global}, browser={browser}");
        }
        if browser {
            assert_eq!(installed(&mut runtime, "fetch"), cfg!(feature = "fetch"));
            assert_eq!(installed(&mut runtime, "crypto"), cfg!(feature = "webcrypto"));
            assert_eq!(installed(&mut runtime, "WebAssembly"), cfg!(feature = "wasm"));
        }
        let status = runtime.run_until_idle();
        assert!(status.idle && !status.halted && status.next_timer_ms.is_none());
    }
}

#[cfg(feature = "compiler")]
fn evaluate(runtime: &mut Runtime, script: &str) -> String {
    match runtime.eval(script).expect("script parses") {
        lumen_runtime::Completion::Value(value) => value,
        lumen_runtime::Completion::Throw { name, message } => panic!("{name}: {message}"),
    }
}

#[cfg(not(feature = "compiler"))]
#[test]
fn host_only_build_reports_the_missing_bundle_loader_and_stays_usable() {
    let mut runtime = Runtime::new();
    let error = runtime.run_precompiled_owned(Vec::new().into()).unwrap_err();
    assert!(error.contains("compiler feature"), "{error}");
    assert!(installed(&mut runtime, "queueMicrotask"));
    let status = runtime.run_until_idle();
    assert!(status.idle && !status.halted);
}

#[cfg(feature = "compiler")]
#[test]
fn script_and_module_jobs_share_the_same_event_loop() {
    let mut runtime = Runtime::new();
    evaluate(&mut runtime, r#"
        const processHas = 7;
        globalThis.count = 0;
        queueMicrotask(() => { count += processHas; });
        globalThis.onerror = () => { count++; return true; };
        reportError(new Error("handled"));
    "#);
    runtime.run_module_source(
        "import {value} from 'data:text/javascript,export%20const%20value%3D34'; globalThis.count += value;",
        "entry.mjs",
    ).expect("module evaluation");
    assert_eq!(evaluate(&mut runtime, "count"), "42");
    assert_eq!(runtime.finish_process(), 0);
}

#[cfg(all(feature = "compiler", not(feature = "node")))]
#[test]
fn plain_script_entry_resolves_relative_modules_without_commonjs() {
    let dir = std::env::temp_dir().join(format!("lumen-plain-host-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("main.js");
    let dependency = dir.join("answer.js");
    std::fs::write(&file, "import('./answer.js').then(m => globalThis.result = m.answer)").unwrap();
    std::fs::write(&dependency, "export const answer = 42;").unwrap();
    let mut runtime = Runtime::new();
    let result = runtime.run_main(file.to_str().unwrap());
    std::fs::remove_file(file).unwrap();
    std::fs::remove_file(dependency).unwrap();
    std::fs::remove_dir(dir).unwrap();
    result.expect("plain script entry");
    assert_eq!(evaluate(&mut runtime, "result"), "42");
}

#[cfg(all(feature = "compiler", feature = "timers"))]
#[test]
fn timers_fire_and_run_microtasks_in_both_profiles() {
    for new in [Runtime::new, Runtime::new_browser] {
        let mut runtime = new();
        evaluate(&mut runtime, r#"
            globalThis.trace = [];
            setTimeout(() => {
                trace.push('timer');
                queueMicrotask(() => trace.push('microtask'));
            }, 0);
        "#);
        assert_eq!(evaluate(&mut runtime, "trace.join(',')"), "timer,microtask");
    }
}

#[cfg(feature = "streams")]
#[test]
fn browser_streams_have_their_encoding_and_abort_prerequisites() {
    let mut runtime = Runtime::new_browser();
    assert_eq!(evaluate(&mut runtime, r#"
        const writer = new WritableStream().getWriter();
        new TextEncoderStream().readable instanceof ReadableStream &&
            writer instanceof WritableStreamDefaultWriter
    "#), "true");
}

#[cfg(all(feature = "node", not(any(
    feature = "crypto-openssl", feature = "crypto-cng",
    feature = "crypto-apple", feature = "crypto-rustcrypto"
))))]
#[test]
fn node_without_an_asymmetric_provider_reports_an_operation_error() {
    let mut runtime = Runtime::new();
    assert_eq!(evaluate(&mut runtime, r#"
        (() => {
            const crypto = require("node:crypto");
            try {
                crypto.checkPrimeSync(13n);
            } catch (error) {
                if (crypto.createHash("sha256").update("x").digest().length !== 32)
                    throw new Error("hashes should still work");
                return error.code;
            }
        })()
    "#), "ERR_CRYPTO_UNSUPPORTED_OPERATION");
}

#[cfg(feature = "node")]
#[test]
fn node_process_glue_installs_only_on_the_standard_root() {
    let mut runtime = Runtime::new();
    runtime.set_process_args("lumen", &[], &["app.js".into()]);
    evaluate(&mut runtime, r#"
        globalThis.log = [];
        process.nextTick(() => log.push('tick'));
        const env = process.env;
        if (!env || typeof require('node:path').join !== 'function') throw new Error('Node setup');
        log.push(process.argv[1]);
    "#);
    assert_eq!(evaluate(&mut runtime, "log.join(',')"), "app.js,tick");
    let other = runtime.engine().ctx().create_host_realm();
    runtime.install_browser_realm(&other).unwrap();
    for name in ["process", "require", "__lumenWorkerOps"] {
        let value = runtime.engine().ctx().get_member(&other.global(), name).ok();
        assert!(matches!(value, Some(Value::Undefined)), "{name}");
    }
}

#[cfg(all(feature = "compiler", feature = "dom"))]
#[test]
fn browser_document_rejection_tracking_is_independent_of_network_loaders() {
    let mut runtime = Runtime::new_browser();
    runtime.enable_browser_rejection_events();
    evaluate(&mut runtime, "Promise.reject('pending')");
    assert_eq!(runtime.take_browser_rejection_events().len(), 1);
    assert_eq!(runtime.fatal_exit_code(), None);
}
