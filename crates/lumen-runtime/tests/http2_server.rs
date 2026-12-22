use std::cell::RefCell;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::time::Duration;

use lumen_runtime::{Completion, ConsoleOut, Runtime};

#[derive(Clone, Default)]
struct Captured(Rc<RefCell<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buffer: &[u8]) -> std::io::Result<usize> {
        self.0.borrow_mut().extend_from_slice(buffer);
        Ok(buffer.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Runs `body` on the stack real engine hosts use: the lazily evaluated node glue nests deeply
/// enough in a debug build to overflow a default 2 MiB test thread (the overflow surfaces as a
/// swallowed RangeError inside a callback, leaving the peer waiting forever).
fn on_engine_stack(body: fn()) {
    std::thread::Builder::new()
        .stack_size(lumen_js::THREAD_STACK_SIZE)
        .spawn(body)
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
}

/// A file the server creates once it listens: a debug build can need seconds to get there.
fn ready_file(test: &str) -> PathBuf {
    std::env::temp_dir().join(format!("lumen-http2-{test}-{}.ready", std::process::id()))
}

fn wait_until_listening(ready: &Path) {
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while !ready.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = std::fs::remove_file(ready);
}

#[test]
fn server_handles_multiplexed_node_requests() {
    on_engine_stack(server_handles_multiplexed_node_requests_body);
}

fn server_handles_multiplexed_node_requests_body() {
    if Command::new("node").arg("--version").output().is_err() {
        return;
    }
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let ready = ready_file("plain");
    let listening = ready.clone();
    let client = std::thread::spawn(move || {
        wait_until_listening(&listening);
        let source = format!(
            r#"
          const http2 = require("node:http2");
          const client = http2.connect("http://127.0.0.1:{port}");
          // Failsafe: a protocol regression must fail the test, never hang it.
          setTimeout(() => {{ console.error("client deadline"); process.exit(2); }}, 15000).unref();
          client.on("error", error => {{ console.error(error); process.exit(3); }});
          let complete = 0;
          for (const [path, body] of [["/one", ""], ["/two", "payload"]]) {{
            const request = client.request({{ ":method": body ? "POST" : "GET", ":path": path }});
            let response = "";
            request.on("data", chunk => response += chunk);
            request.on("end", () => {{ console.log(path, response); if (++complete === 2) client.close(); }});
            // A GET's writable side is already ended by newer Node clients.
            if (body) request.end(body); else if (!request.writableEnded) request.end();
          }}
        "#
        );
        Command::new("node").args(["-e", &source]).output().unwrap()
    });

    let mut runtime = Runtime::new();
    let out = Captured::default();
    runtime.engine().ctx().op_state().put(ConsoleOut {
        out: Box::new(out.clone()),
        err: Box::new(Captured::default()),
    });
    let source = format!(
        r#"
        const http2 = require("node:http2");
        let requests = 0, streams = 0;
        const server = http2.createServer((request, response) => {{
          let body = "";
          request.on("data", chunk => body += chunk);
          request.on("end", () => {{
            response.setHeader("x-lumen", "yes");
            response.end(request.url + ":" + body.toUpperCase());
            if (++requests === 2) server.close();
          }});
        }});
        server.on("stream", () => {{ streams++; if (streams === 2) console.log("streams", streams); }});
        // Failsafe: if the client never completes (e.g. it rejected our framing), tear down so
        // the event loop drains and the assertions below report the failure instead of hanging.
        const sessions = new Set();
        server.on("session", session => {{ sessions.add(session); session.on("close", () => sessions.delete(session)); }});
        setTimeout(() => {{ server.close(); for (const session of sessions) session.destroy(); }}, 80000).unref();
        server.listen({port}, "127.0.0.1", () => require("node:fs").writeFileSync({ready:?}, ""));
    "#
    );
    match runtime.eval(&source).expect("source parses") {
        Completion::Value(_) => {}
        Completion::Throw { name, message } => panic!("uncaught {name}: {message}"),
    }
    let child = client.join().unwrap();
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    let child_lines: Vec<_> = String::from_utf8(child.stdout)
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert!(
        child_lines.contains(&"/one /one:".to_string()),
        "{child_lines:?}"
    );
    assert!(
        child_lines.contains(&"/two /two:PAYLOAD".to_string()),
        "{child_lines:?}"
    );
    assert_eq!(
        String::from_utf8(out.0.borrow().clone()).unwrap().trim(),
        "streams 2"
    );
}

#[test]
fn secure_server_negotiates_h2_with_node_client() {
    on_engine_stack(secure_server_negotiates_h2_with_node_client_body);
}

fn secure_server_negotiates_h2_with_node_client_body() {
    if Command::new("node").arg("--version").output().is_err()
        || Command::new("openssl").arg("version").output().is_err()
    {
        return;
    }
    let directory = std::env::temp_dir().join(format!("lumen-http2-server-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let certificate = directory.join("cert.pem");
    let key = directory.join("key.pem");
    let generated = Command::new("openssl")
        .args([
            "req", "-x509", "-newkey", "rsa:2048", "-sha256", "-days", "1", "-nodes",
        ])
        .arg("-keyout")
        .arg(&key)
        .arg("-out")
        .arg(&certificate)
        .args([
            "-subj",
            "/CN=localhost",
            "-addext",
            "subjectAltName=DNS:localhost",
        ])
        .output()
        .unwrap();
    assert!(generated.status.success());
    let reservation = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = reservation.local_addr().unwrap().port();
    drop(reservation);
    let ready = ready_file("secure");
    let listening = ready.clone();
    let client = std::thread::spawn(move || {
        wait_until_listening(&listening);
        let source = format!(
            r#"
          const http2 = require("node:http2");
          const client = http2.connect("https://localhost:{port}", {{ rejectUnauthorized: false }});
          client.on("connect", () => console.log("alpn", client.socket.alpnProtocol));
          const request = client.request({{ ":path": "/secure" }});
          let body = "";
          request.on("data", chunk => body += chunk);
          request.on("end", () => {{ console.log("body", body); client.close(); }});
          request.end();
        "#
        );
        Command::new("node").args(["-e", &source]).output().unwrap()
    });

    let mut runtime = Runtime::new();
    runtime.engine().ctx().op_state().put(ConsoleOut {
        out: Box::new(Captured::default()),
        err: Box::new(Captured::default()),
    });
    let source = format!(
        r#"
        const fs = require("node:fs"), http2 = require("node:http2");
        const server = http2.createSecureServer({{
          cert: fs.readFileSync({certificate:?}), key: fs.readFileSync({key:?})
        }}, (request, response) => {{ response.end("secure:" + request.url); server.close(); }});
        setTimeout(() => server.close(), 80000).unref();
        server.listen({port}, "127.0.0.1", () => fs.writeFileSync({ready:?}, ""));
    "#
    );
    match runtime.eval(&source).expect("source parses") {
        Completion::Value(_) => {}
        Completion::Throw { name, message } => panic!("uncaught {name}: {message}"),
    }
    let child = client.join().unwrap();
    let _ = std::fs::remove_dir_all(directory);
    assert!(
        child.status.success(),
        "{}",
        String::from_utf8_lossy(&child.stderr)
    );
    assert_eq!(
        String::from_utf8(child.stdout)
            .unwrap()
            .lines()
            .collect::<Vec<_>>(),
        ["alpn h2", "body secure:/secure"]
    );
}
