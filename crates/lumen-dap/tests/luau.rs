//! Drives the DAP server through a debug session of a Luau script, as a client would.

use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use serde_json::{json, Value as Json};

struct ChanReader {
    rx: Receiver<Vec<u8>>,
    buf: VecDeque<u8>,
}

impl Read for ChanReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.buf.is_empty() {
            match self.rx.recv() {
                Ok(b) => self.buf.extend(b),
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.buf.len());
        for (o, b) in out.iter_mut().zip(self.buf.drain(..n)) {
            *o = b;
        }
        Ok(n)
    }
}

struct ChanWriter(Sender<Vec<u8>>);

impl Write for ChanWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(b.to_vec());
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Session {
    to_server: Option<Sender<Vec<u8>>>,
    msgs: Receiver<Json>,
    seq: i64,
    events: Vec<Json>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    fn start() -> Session {
        let (in_tx, in_rx) = channel();
        let (out_tx, out_rx) = channel();
        let server = std::thread::spawn(move || {
            let input = ChanReader { rx: in_rx, buf: VecDeque::new() };
            lumen_dap::serve(lumen_dap::luau::Luau::new(), input, ChanWriter(out_tx)).unwrap();
        });
        let (msg_tx, msgs) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(ChanReader { rx: out_rx, buf: VecDeque::new() });
            while let Ok(Some(m)) = lumen_dap::read_message(&mut r) {
                if msg_tx.send(m).is_err() {
                    break;
                }
            }
        });
        Session {
            to_server: Some(in_tx),
            msgs,
            seq: 0,
            events: Vec::new(),
            server: Some(server),
        }
    }

    fn next(&mut self) -> Json {
        self.msgs.recv_timeout(Duration::from_secs(20)).expect("no message from the server")
    }

    fn send(&mut self, command: &str, args: Json) -> i64 {
        self.seq += 1;
        let m = json!({ "seq": self.seq, "type": "request", "command": command, "arguments": args });
        let mut buf = Vec::new();
        lumen_dap::write_message(&mut buf, &m).unwrap();
        self.to_server.as_ref().unwrap().send(buf).unwrap();
        self.seq
    }

    fn request(&mut self, command: &str, args: Json) -> Json {
        let seq = self.send(command, args);
        loop {
            let m = self.next();
            if m["type"] == "response" && m["request_seq"] == seq {
                assert_eq!(m["success"], true, "{command} failed: {m}");
                return m["body"].clone();
            }
            self.events.push(m);
        }
    }

    fn event(&mut self, name: &str) -> Json {
        if let Some(i) = self.events.iter().position(|e| e["event"] == name) {
            return self.events.remove(i)["body"].clone();
        }
        loop {
            let m = self.next();
            if m["type"] == "event" && m["event"] == name {
                return m["body"].clone();
            }
            self.events.push(m);
        }
    }

    fn top(&mut self) -> Json {
        let st = self.request("stackTrace", json!({ "threadId": 1 }));
        st["stackFrames"][0].clone()
    }

    fn locals(&mut self, frame: &Json) -> Vec<(String, String)> {
        let scopes = self.request("scopes", json!({ "frameId": frame["id"] }));
        let r = scopes["scopes"][0]["variablesReference"].clone();
        let vars = self.request("variables", json!({ "variablesReference": r }));
        vars["variables"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| (v["name"].as_str().unwrap().to_string(), v["value"].as_str().unwrap().to_string()))
            .collect()
    }

    fn output(&self) -> String {
        self.events
            .iter()
            .filter(|e| e["event"] == "output" && e["body"]["category"] == "stdout")
            .map(|e| e["body"]["output"].as_str().unwrap().to_string())
            .collect()
    }

    fn finish(mut self) {
        self.request("disconnect", json!({}));
        self.to_server = None;
        self.server.take().unwrap().join().unwrap();
    }
}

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
    let mut s = Session::start();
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
    let mut s = Session::start();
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
    let mut s = Session::start();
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
    let mut s = Session::start();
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
