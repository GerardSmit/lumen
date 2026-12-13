//! Drives the DAP server through a debug session of a Luau script, as a client would.

#![cfg(feature = "luau")]
mod support;

use std::time::Duration;

use serde_json::{json, Value as Json};
use support::Session;

fn program() -> String {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sample.luau").to_string()
}

fn launch(s: &mut Session, bps: Json) {
    s.request("initialize", json!({ "adapterID": "lumen" }));
    s.event("initialized");
    s.request("launch", json!({ "program": program() }));
    let r = s.request("setBreakpoints", json!({ "source": { "path": program() }, "breakpoints": bps }));
    assert_eq!(r["breakpoints"].as_array().unwrap().len(), bps.as_array().unwrap().len());
    s.request("configurationDone", json!({}));
}

#[test]
fn breakpoint_inspect_step_continue() {
    let mut s = Session::start(|i, o| lumen_dap::serve(lumen_dap::luau::Luau::new(), i, o).unwrap());
    launch(&mut s, json!([{ "line": 2 }]));
    let stop = s.event("stopped");
    assert_eq!(stop["reason"], "breakpoint");
    let top = s.top();
    assert_eq!(top["name"], "add");
    assert_eq!(top["line"], 2);
    assert!(top["source"]["path"].as_str().unwrap().ends_with("sample.luau"));
    let locals = s.locals(&top);
    assert_eq!(locals, [("a".to_string(), "0".to_string()), ("b".to_string(), "1".to_string())]);
    let ev = s.request("evaluate", json!({ "expression": "a + b * 10", "frameId": top["id"] }));
    assert_eq!(ev["result"], "10");

    s.request("next", json!({ "threadId": 1 }));
    assert_eq!(s.event("stopped")["reason"], "step");
    let top = s.top();
    assert_eq!(top["line"], 3);
    assert!(s.locals(&top).contains(&("s".to_string(), "1".to_string())));

    s.request("stepOut", json!({ "threadId": 1 }));
    assert_eq!(s.event("stopped")["reason"], "step");
    let top = s.top();
    assert_eq!(top["name"], "main chunk");
    assert!(s.locals(&top).iter().any(|(n, _)| n == "total"));

    s.request("setBreakpoints", json!({ "source": { "path": program() }, "breakpoints": [] }));
    s.request("continue", json!({ "threadId": 1 }));
    assert_eq!(s.event("exited")["exitCode"], 0);
    s.event("terminated");
    assert_eq!(s.output(), "total\t6\n");
    s.finish();
}

#[test]
fn conditional_breakpoint_and_set_variable() {
    let mut s = Session::start(|i, o| lumen_dap::serve(lumen_dap::luau::Luau::new(), i, o).unwrap());
    launch(&mut s, json!([{ "line": 3, "condition": "a == 1" }]));
    assert_eq!(s.event("stopped")["reason"], "breakpoint");
    let top = s.top();
    let locals = s.locals(&top);
    assert!(locals.contains(&("a".to_string(), "1".to_string())), "{locals:?}");
    assert!(locals.contains(&("b".to_string(), "2".to_string())), "{locals:?}");
    let scopes = s.request("scopes", json!({ "frameId": top["id"] }));
    let r = scopes["scopes"][0]["variablesReference"].clone();
    let set = s.request("setVariable", json!({ "variablesReference": r, "name": "s", "value": "100" }));
    assert_eq!(set["value"], "100");
    s.request("continue", json!({ "threadId": 1 }));
    assert_eq!(s.event("exited")["exitCode"], 0);
    // 0+1 = 1; s rewritten to 100 on the call with a == 1; 100+3 = 103.
    assert_eq!(s.output(), "total\t103\n");
    s.finish();
}

#[test]
fn stop_on_entry_and_pause_free_run() {
    let mut s = Session::start(|i, o| lumen_dap::serve(lumen_dap::luau::Luau::new(), i, o).unwrap());
    s.request("initialize", json!({ "adapterID": "lumen" }));
    s.request("launch", json!({ "program": program(), "stopOnEntry": true }));
    s.request("configurationDone", json!({}));
    let stop = s.event("stopped");
    assert_eq!(stop["reason"], "pause");
    assert_eq!(s.top()["line"], 1);
    s.request("continue", json!({ "threadId": 1 }));
    assert_eq!(s.event("exited")["exitCode"], 0);
    s.finish();
}

#[test]
fn pause_running_loop_then_disconnect() {
    let mut s = Session::start(|i, o| lumen_dap::serve(lumen_dap::luau::Luau::new(), i, o).unwrap());
    let spin = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/spin.luau");
    s.request("initialize", json!({ "adapterID": "lumen" }));
    s.request("launch", json!({ "program": spin }));
    s.request("configurationDone", json!({}));
    std::thread::sleep(Duration::from_millis(50));
    s.request("pause", json!({ "threadId": 1 }));
    assert_eq!(s.event("stopped")["reason"], "pause");
    let top = s.top();
    let n: f64 = s.locals(&top).iter().find(|(k, _)| k == "n").unwrap().1.parse().unwrap();
    assert!(n > 0.0);
    s.finish();
}
