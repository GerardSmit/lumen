//! Exception handling end to end: C# programs built with the installed .NET SDK (cached by source
//! hash under `<target dir>/cil-eh/`) run on the `lumen-cil` binary or in-process with a debugger
//! attached. Without a `dotnet` SDK and a cached build the tests do nothing.

#[path = "support/dotnet.rs"]
mod dotnet;
#[path = "support/il.rs"]
mod il;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use lumen_cil::metadata::Universe;
use lumen_cil::{Runtime, Value};
use lumen_vm::bytecode::debug::{trace, Action, Debugger, Event};
use lumen_vm::bytecode::Thread;

fn build(src: &str) -> Option<PathBuf> {
    dotnet::build("cil-eh", src)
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
    let mut patch = il::Fixture::new(&dll);
    let bytes = &mut patch.image;
    let mut patched = 0;
    for i in 0..bytes.len().saturating_sub(6) {
        if bytes[i..i + 6] == [0x01, 0x10, 0, 0, 0x02, 0] {
            bytes[i + 4] = 0x04;
            patched += 1;
        }
    }
    assert_eq!(patched, 2);
    let faulty = patch.save("fault");
    dotnet::assert_reference(&faulty);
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

#[test]
fn normal_finally_edges_stay_distinct_from_the_first_exception_handler() {
    use lumen_cil::{extops, translate::translate};
    let Some(dll) = build(r#"
using System;
using System.Runtime.CompilerServices;
class Flow {
    static int log;
    static readonly object signal = new Exception("signal");
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Single(int n) {
        try {
            if (n < 0) throw (Exception)signal;
            return n * 2;
        }
        finally { log = log * 10 + 1; }
    }
    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Pair(int n) {
        int result;
        try {
            result = Single(n);
            if (n == 0) goto Zero;
        }
        finally {
            log = log * 10 + 2;
            if (n == -2) throw new InvalidOperationException();
        }
        return result + 3;
    Zero:
        return result - 2;
    }
    static int Many(int n) {
        try {
            if (n == 1) goto One;
            if (n == 2) goto Two;
        }
        finally { log = log * 10 + 3; }
        return 17;
    One: return 23;
    Two: return 31;
    }
    static int Shared(int n) {
        try {
            if (n == 0) return 7;
            if (n == 1) return 11;
            if (n == 2) return 13;
            return n;
        }
        finally { log = log * 10 + 4; }
    }
    static int Wide(int n) {
        try {
            if (n == 0) goto A;
            if (n == 1) goto B;
            if (n == 2) goto C;
            if (n == 3) goto D;
        }
        finally { log = log * 10 + 5; }
        return 14;
    A: return 10;
    B: return 11;
    C: return 12;
    D: return 13;
    }
    static int Nested(int n) {
    Retry:
        if (n < 0) return 0;
        try {
            try {
                if (n == 0) { n += 2; goto Retry; }
                if (n == 1) return 11;
                if (n == 2) return 12;
                return 13;
            } finally { log = log * 10 + 6; }
        } finally { log = log * 10 + 7; }
    }
    static int Main() {
        for (int i = 0; i < 80; ++i) {
            log = 0;
            if (Pair(i) != (i == 0 ? -2 : 2 * i + 3) || log != 12) return 1;
            if (Many(i) != (i == 1 ? 23 : i == 2 ? 31 : 17) || log != 123) return 2;
            if (Shared(i) != (i == 0 ? 7 : i == 1 ? 11 : i == 2 ? 13 : i) || log != 1234) return 8;
            if (Wide(i) != (i < 4 ? i + 10 : 14) || log != 12345) return 9;
            log = 0;
            if (Nested(i) != (i == 1 ? 11 : i <= 2 ? 12 : 13) || log != (i == 0 ? 6767 : 67)) return 10;
        }
        log = 0;
        try { Pair(-1); return 3; }
        catch (Exception e) { if (!ReferenceEquals(signal, e) || log != 12) return 4; }
        log = 0;
        try { Pair(-2); return 5; }
        catch (InvalidOperationException) { if (log != 12) return 6; }
        // Select a catch for the initial throw even on hosts that abort
        // before unwinding an unhandled exception. The finally must
        // replace it, restart the search, and skip this catch.
        catch (Exception) { return 7; }
        return 0;
    }
}
"#) else { return };
    dotnet::assert_reference(&dll);
    let mut universe = Universe::new();
    universe.configure_for(&dll);
    let asm = universe.load_file(&dll).unwrap();
    let def = universe.find_in(asm, "", "Flow").unwrap();
    let mut rt = Runtime::new(universe);
    let ty = rt.ts.type_from_def(def).unwrap();
    for (name, direct) in [("Single", 1), ("Pair", 2), ("Many", 3), ("Shared", 1), ("Wide", 0)] {
        let m = rt.ts.ty(ty).methods.iter().copied().find(|&m| rt.ts.method(m).name == name).unwrap();
        let p = translate(&mut rt, m).unwrap();
        let exits: Vec<_> = p.insns().filter(|(_, i)| i.opcode() == extops::ENDFINALLY).map(|(_, i)| i.c()).collect();
        assert_eq!(exits, [direct], "{name}: {}", p.disassemble());
    }
    for &mode in dotnet::MODES {
        let run = dotnet::run(&dll, Some(mode), std::time::Duration::from_secs(30));
        assert_eq!(run.code, 0, "{mode}: {}{}", run.stdout, run.stderr);
    }
}
