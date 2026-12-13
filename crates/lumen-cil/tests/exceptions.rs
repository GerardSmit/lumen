//! Exception handling end to end: C# programs built with the installed .NET SDK (cached by source
//! hash under `<target dir>/cil-eh/`) run on the `lumen-cil` binary or in-process with a debugger
//! attached. Without a `dotnet` SDK and a cached build the tests do nothing.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use lumen_cil::metadata::Universe;
use lumen_cil::{Runtime, Value};
use lumen_vm::bytecode::debug::{trace, Action, Debugger, Event};
use lumen_vm::bytecode::Thread;

fn cache_root() -> PathBuf {
    let exe = std::env::current_exe().expect("test exe");
    exe.ancestors().nth(3).expect("target dir").join("cil-eh")
}

fn hash(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

fn build(src: &str) -> Option<PathBuf> {
    let csproj = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/Prog.csproj")).ok()?;
    let dir = cache_root().join(hash(&format!("{src}\0{csproj}")));
    let dll = dir.join("out/app.dll");
    if dll.exists() {
        return Some(dll);
    }
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).ok()?;
    let file = proj.join("Program.cs");
    std::fs::write(&file, src).ok()?;
    std::fs::write(proj.join("app.csproj"), csproj.replace("<OutputType>Exe</OutputType>", "<OutputType>Exe</OutputType><AssemblyName>app</AssemblyName>")).ok()?;
    let status = Command::new("dotnet")
        .args(["build", "-c", "Release", "-o"])
        .arg(dir.join("out"))
        .args(["--nologo", "-v:q"])
        .arg(format!("-p:Src={}", file.display()))
        .current_dir(&proj)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    (status.success() && dll.exists()).then_some(dll)
}

struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(dll: &Path) -> Run {
    let out = Command::new(env!("CARGO_BIN_EXE_lumen-cil")).arg(dll).output().expect("run lumen-cil");
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        stderr: String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
    }
}

const UNHANDLED: &str = r#"
using System;
class T {
  static int Zero() { return 0; }
  static void F(int n) {
    try { Console.WriteLine(n); if (n == 0) Console.WriteLine(1 / Zero()); else F(n - 1); }
    finally { Console.WriteLine(100 + n); }
  }
  static void Main() { Console.WriteLine(1); F(2); Console.WriteLine(2); }
}
"#;

#[test]
fn unhandled_exception_prints_like_coreclr_and_aborts_without_running_finally() {
    let Some(dll) = build(UNHANDLED) else { return };
    let r = run(&dll);
    assert_eq!(r.code, 134);
    assert_eq!(r.stdout, "1\n2\n1\n0\n");
    let lines: Vec<&str> = r.stderr.lines().collect();
    assert_eq!(lines[0], "Unhandled exception. System.DivideByZeroException: Attempted to divide by zero.");
    assert_eq!(&lines[1..], ["   at T.F(Int32 n)", "   at T.F(Int32 n)", "   at T.F(Int32 n)", "   at T.Main()"]);
}

const OVERFLOW: &str = r#"
using System;
class T {
  static int R(int n) { return R(n + 1) + 1; }
  static void Main() {
    Console.WriteLine(1);
    try { R(0); } catch (Exception) { Console.WriteLine(2); } finally { Console.WriteLine(3); }
  }
}
"#;

#[test]
fn stack_overflow_cannot_be_caught() {
    let Some(dll) = build(OVERFLOW) else { return };
    let r = run(&dll);
    assert_eq!(r.code, 134);
    assert_eq!(r.stdout, "1\n");
    assert!(r.stderr.starts_with("Stack overflow."), "{}", r.stderr);
}

const FAULT: &str = r#"
using System;
class T {
  static int Zero() { return 0; }
  static void Boom() { try { Console.WriteLine(1 / Zero()); } finally { Console.WriteLine(20); } }
  static void Fine() { try { Console.WriteLine(2); } finally { Console.WriteLine(30); } }
  static void Main() {
    Fine();
    try { Boom(); } catch (DivideByZeroException) { Console.WriteLine(3); }
  }
}
"#;

#[test]
fn fault_clause_runs_only_when_an_exception_unwinds() {
    let Some(dll) = build(FAULT) else { return };
    // Roslyn emits no `fault` blocks: turn the two `finally` clauses of the image (small-format
    // clause tables, flags 2) into `fault` clauses (flags 4).
    let mut bytes = std::fs::read(&dll).expect("read app.dll");
    let mut patched = 0;
    for i in 0..bytes.len().saturating_sub(6) {
        if bytes[i..i + 6] == [0x01, 0x10, 0, 0, 0x02, 0] {
            bytes[i + 4] = 0x04;
            patched += 1;
        }
    }
    assert_eq!(patched, 2);
    let dir = dll.parent().expect("out dir");
    let faulty = dir.join("fault.dll");
    std::fs::write(&faulty, bytes).expect("write fault.dll");
    std::fs::copy(dir.join("app.runtimeconfig.json"), dir.join("fault.runtimeconfig.json")).expect("runtimeconfig");
    let r = run(&faulty);
    assert_eq!((r.code, r.stdout.as_str()), (0, "2\n20\n3\n"), "{}", r.stderr);
}

const EVENTS: &str = r#"
using System;
class T {
  static int Zero() { return 0; }
  static void Main() {
    try { Console.WriteLine(1 / Zero()); } catch (DivideByZeroException) { Console.WriteLine(1); }
    try { try { Console.WriteLine(1 / Zero()); } finally { Console.WriteLine(2); } } catch (DivideByZeroException) { }
    try { throw null; } catch when (Zero() == 0) { Console.WriteLine(3); }
    try { try { Console.WriteLine(1 / Zero()); } catch (DivideByZeroException) { throw; } } catch (DivideByZeroException) { Console.WriteLine(4); }
    Console.WriteLine(1 / Zero());
  }
}
"#;

struct Recorder(Arc<Mutex<Vec<(String, bool)>>>);

impl Debugger<Runtime> for Recorder {
    fn event(&mut self, lang: &mut Runtime, _th: &mut Thread<Runtime>, ev: Event<'_, Value>) -> Action {
        if let Event::Exception { value, uncaught } = ev {
            self.0.lock().unwrap().push((lang.debug_text(value), uncaught));
        }
        Action::Continue
    }
}

#[test]
fn debugger_sees_each_throw_once_with_its_uncaught_state() {
    let Some(dll) = build(EVENTS) else { return };
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = events.clone();
    let code = std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let mut rt = Runtime::new(Universe::new());
            rt.err_output = Box::new(|_| {});
            rt.capture_output(Box::new(|_| {}));
            rt.debug.trace = trace::EXCEPTION;
            rt.debug.attach(Box::new(Recorder(seen)));
            rt.run_assembly(&dll)
        })
        .expect("spawn")
        .join()
        .expect("run");
    assert_eq!(code, 134);
    let div = "System.DivideByZeroException: Attempted to divide by zero.".to_string();
    let nre = "System.NullReferenceException: Object reference not set to an instance of an object.".to_string();
    let got = events.lock().unwrap().clone();
    assert_eq!(got, vec![(div.clone(), false), (div.clone(), false), (nre, false), (div.clone(), false), (div.clone(), false), (div, true)]);
}
