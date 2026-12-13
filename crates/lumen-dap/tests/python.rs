//! Drives the DAP server through a debug session of a Python script, as a client would.

#![cfg(feature = "python")]

mod support;

use serde_json::json;
use support::Session;

fn program() -> String {
    concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/sample.py").to_string()
}

fn start() -> Session {
    Session::start(|i, o| lumen_dap::serve(lumen_dap::python::Python::new(), i, o).unwrap())
}

#[test]
fn breakpoint_inspect_step_continue() {
    let mut s = start();
    s.request("initialize", json!({ "adapterID": "lumen" }));
    s.event("initialized");
    s.request("launch", json!({ "program": program() }));
    s.request("setBreakpoints", json!({ "source": { "path": program() }, "breakpoints": [{ "line": 2, "condition": "a == 1" }] }));
    s.request("configurationDone", json!({}));
    assert_eq!(s.event("stopped")["reason"], "breakpoint");
    let top = s.top();
    assert_eq!(top["name"], "add");
    assert_eq!(top["line"], 2);
    let locals = s.locals(&top);
    assert!(locals.contains(&("a".to_string(), "1".to_string())), "{locals:?}");
    assert!(locals.contains(&("b".to_string(), "2".to_string())), "{locals:?}");
    let ev = s.request("evaluate", json!({ "expression": "a + b * 10", "frameId": top["id"] }));
    assert_eq!(ev["result"], "21");

    s.request("next", json!({ "threadId": 1 }));
    assert_eq!(s.event("stopped")["reason"], "step");
    let top = s.top();
    assert_eq!(top["line"], 3);
    assert!(s.locals(&top).contains(&("s".to_string(), "3".to_string())));

    s.request("setBreakpoints", json!({ "source": { "path": program() }, "breakpoints": [] }));
    s.request("continue", json!({ "threadId": 1 }));
    assert_eq!(s.event("exited")["exitCode"], 0);
    s.event("terminated");
    assert_eq!(s.output(), "total 3\n");
    s.finish();
}
