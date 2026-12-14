//! Stopping a running program: the runtime's interrupt handle, and the CLI's `--timeout` (or
//! `LUMEN_TIMEOUT_MS`), end a C# program within a short time, in loops and in loopless
//! recursion, and no `catch` or `finally` of the program sees the stop. C# programs are built
//! with the installed .NET SDK (cached by source hash under `<target dir>/cil-interrupt/`);
//! without an SDK and a cached build the tests do nothing.

#[path = "support/dotnet.rs"]
mod dotnet;

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

use lumen_cil::metadata::Universe;
use lumen_cil::Runtime;
use lumen_common::limits::InterruptHandle;

const STOP_WITHIN: Duration = Duration::from_millis(1000);

fn build(src: &str) -> Option<PathBuf> {
    dotnet::build("cil-interrupt", src)
}

/// A loop whose body calls a spinning method inside `try` / `catch (Exception)` / `finally`:
/// handlers that would swallow an ordinary exception and keep looping.
const LOOP: &str = r#"
using System;
class T {
  static long Spin() { long i = 0; while (true) { i++; } }
  static void Main() {
    Console.WriteLine("start");
    while (true) {
      try { Spin(); }
      catch (Exception e) { Console.WriteLine("caught " + e.GetType().Name); }
      finally { Console.WriteLine("finally"); }
    }
  }
}
"#;

const RECURSION: &str = r#"
using System;
class T {
  static long Fib(int n) { return n < 2 ? n : Fib(n - 1) + Fib(n - 2); }
  static void Main() {
    Console.WriteLine("start");
    try { Console.WriteLine(Fib(60)); }
    catch (Exception) { Console.WriteLine("caught"); }
  }
}
"#;

/// Runs `dll` in-process on its own thread, interrupts it once it has printed `start` and run a
/// little longer, and returns the exit status, the output and how long the program took to stop
/// once interrupted.
fn interrupted_run(dll: &Path) -> (i32, String, Duration) {
    let dll = dll.to_path_buf();
    let out = Arc::new(Mutex::new(String::new()));
    let sink = out.clone();
    let (tx, rx) = mpsc::channel::<InterruptHandle>();
    let worker = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut rt = Runtime::new(Universe::new());
            rt.err_output = Box::new(|_| {});
            rt.capture_output(Box::new(move |s| sink.lock().unwrap().push_str(s)));
            let handle = InterruptHandle::new();
            rt.set_interrupt(handle.clone());
            tx.send(handle).unwrap();
            rt.run_assembly(&dll)
        })
        .unwrap();
    let handle = rx.recv().unwrap();
    let ready = Instant::now() + Duration::from_secs(60);
    while !out.lock().unwrap().contains("start") && !worker.is_finished() && Instant::now() < ready {
        std::thread::sleep(Duration::from_millis(5));
    }
    std::thread::sleep(Duration::from_millis(150));
    let sent = Instant::now();
    handle.interrupt();
    let code = worker.join().unwrap();
    let took = sent.elapsed();
    let text = out.lock().unwrap().replace("\r\n", "\n");
    (code, text, took)
}

fn assert_stops(src: &str) {
    let Some(dll) = build(src) else { return };
    let (code, out, took) = interrupted_run(&dll);
    assert!(took < STOP_WITHIN, "took {took:?} to stop");
    assert_eq!((code, out.as_str()), (134, "start\n"));
}

#[test]
fn interrupt_stops_a_loop_and_no_handler_sees_it() {
    assert_stops(LOOP);
}

#[test]
fn interrupt_stops_recursion_without_loops() {
    assert_stops(RECURSION);
}

struct Run {
    code: Option<i32>,
    stdout: String,
    stderr: String,
    time: Duration,
}

/// Runs the `lumen-cil` binary with `args` (and `LUMEN_TIMEOUT_MS` set to `env_ms`, else unset);
/// a run that outlives a minute is killed and fails the test.
fn run_cli(args: &[&str], env_ms: Option<&str>) -> Run {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lumen-cil"));
    c.args(args).stdout(Stdio::piped()).stderr(Stdio::piped());
    match env_ms {
        Some(ms) => c.env("LUMEN_TIMEOUT_MS", ms),
        None => c.env_remove("LUMEN_TIMEOUT_MS"),
    };
    let start = Instant::now();
    let mut child = c.spawn().expect("spawn lumen-cil");
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > Duration::from_secs(60) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("lumen-cil {args:?} did not stop");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => panic!("wait for lumen-cil: {e}"),
        }
    }
    let time = start.elapsed();
    let out = child.wait_with_output().expect("lumen-cil output");
    Run {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        stderr: String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
        time,
    }
}

fn assert_times_out(r: &Run) {
    assert_eq!(r.code, Some(124), "stdout: {}\nstderr: {}", r.stdout, r.stderr);
    assert_eq!(r.stdout, "start\n");
    assert!(r.stderr.contains("lumen-cil: script timed out after 300 ms"), "{}", r.stderr);
    assert!(!r.stderr.contains("Unhandled exception"), "{}", r.stderr);
}

#[test]
fn timeout_option_stops_the_program_with_status_124() {
    for src in [LOOP, RECURSION] {
        let Some(dll) = build(src) else { return };
        let r = run_cli(&["--timeout=300", dll.to_str().unwrap()], None);
        assert_times_out(&r);
    }
}

#[test]
fn timeout_comes_from_the_environment_without_the_option() {
    let Some(dll) = build(LOOP) else { return };
    let r = run_cli(&[dll.to_str().unwrap()], Some("300"));
    assert_times_out(&r);
    assert!(r.time < Duration::from_secs(30), "{:?}", r.time);
}

#[test]
fn invalid_timeout_is_a_usage_error() {
    let r = run_cli(&["--timeout=soon", "app.dll"], None);
    assert_eq!(r.code, Some(2));
    assert!(r.stderr.contains("invalid value for --timeout=soon"), "{}", r.stderr);
}
