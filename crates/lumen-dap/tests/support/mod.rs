//! A DAP client driving the server in-process (shared by the language tests).

#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::{BufReader, Read, Write};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::Duration;

use serde_json::{json, Value as Json};

pub struct ChanReader {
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

pub struct ChanWriter(pub Sender<Vec<u8>>);

impl Write for ChanWriter {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        let _ = self.0.send(b.to_vec());
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

pub struct Session {
    to_server: Option<Sender<Vec<u8>>>,
    msgs: Receiver<Json>,
    seq: i64,
    events: Vec<Json>,
    server: Option<std::thread::JoinHandle<()>>,
}

impl Session {
    /// Run `serve` (a `lumen_dap::serve` with the language's adapter) on a server thread.
    pub fn start(serve: impl FnOnce(ChanReader, ChanWriter) + Send + 'static) -> Session {
        let (in_tx, in_rx) = channel();
        let (out_tx, out_rx) = channel();
        let server = std::thread::spawn(move || {
            let input = ChanReader { rx: in_rx, buf: VecDeque::new() };
            serve(input, ChanWriter(out_tx));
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

    fn next(&mut self, wanted: &str) -> Json {
        let got = self.msgs.recv_timeout(Duration::from_secs(20));
        got.unwrap_or_else(|e| panic!("no {wanted} from the server: {e}; before it: {:?}", self.events))
    }

    pub fn send(&mut self, command: &str, args: Json) -> i64 {
        self.seq += 1;
        let m = json!({ "seq": self.seq, "type": "request", "command": command, "arguments": args });
        let mut buf = Vec::new();
        lumen_dap::write_message(&mut buf, &m).unwrap();
        self.to_server.as_ref().unwrap().send(buf).unwrap();
        self.seq
    }

    pub fn request(&mut self, command: &str, args: Json) -> Json {
        let seq = self.send(command, args);
        loop {
            let m = self.next(command);
            if m["type"] == "response" && m["request_seq"] == seq {
                assert_eq!(m["success"], true, "{command} failed: {m}");
                return m["body"].clone();
            }
            self.events.push(m);
        }
    }

    pub fn event(&mut self, name: &str) -> Json {
        if let Some(i) = self.events.iter().position(|e| e["event"] == name) {
            return self.events.remove(i)["body"].clone();
        }
        loop {
            let m = self.next(name);
            if m["type"] == "event" && m["event"] == name {
                return m["body"].clone();
            }
            self.events.push(m);
        }
    }

    pub fn top(&mut self) -> Json {
        let st = self.request("stackTrace", json!({ "threadId": 1 }));
        st["stackFrames"][0].clone()
    }

    pub fn locals(&mut self, frame: &Json) -> Vec<(String, String)> {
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

    pub fn output(&self) -> String {
        self.events
            .iter()
            .filter(|e| e["event"] == "output" && e["body"]["category"] == "stdout")
            .map(|e| e["body"]["output"].as_str().unwrap().to_string())
            .collect()
    }

    pub fn finish(mut self) {
        self.request("disconnect", json!({}));
        self.to_server = None;
        self.server.take().unwrap().join().unwrap();
    }
}

