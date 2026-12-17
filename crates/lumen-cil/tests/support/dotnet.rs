//! C# programs for tests and benchmarks: built with the installed .NET SDK and `Prog.csproj`
//! (cached under `<target dir>/cil-cs/<hash>/`), run on the `lumen-cil` binary
//! with a chosen `LUMEN_VM_JIT` mode.

#![allow(dead_code)]

use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

/// Run each supported execution mode once, even in an interpreter-only build.
pub const MODES: &[&str] = if cfg!(feature = "jit") {
    &["off", "eager", "traces"]
} else {
    &["off"]
};

/// Short checks that only compare interpreted and eagerly compiled code.
pub const ENTRY_MODES: &[&str] = if cfg!(feature = "jit") { &["off", "eager"] } else { &["off"] };

#[path = "fixture.rs"]
mod fixture;
pub use fixture::build;

/// Run a shared differential fixture on CoreCLR before comparing the
/// results of the Lumen execution modes. Cached fixtures may be used
/// without an SDK when local conformance checks are optional.
pub fn assert_reference(dll: &Path) {
    if fixture::have_sdk() {
        let reference = lumen_os::child::run_timeout(
            Command::new("dotnet").arg(dll),
            Duration::from_secs(30),
        ).unwrap_or_else(|e| panic!("run {} on CoreCLR: {e}", dll.display()));
        assert!(
            reference.status.success(),
            "CoreCLR failed for {} ({})\nstdout:\n{}\nstderr:\n{}",
            dll.display(), reference.status,
            String::from_utf8_lossy(&reference.stdout), String::from_utf8_lossy(&reference.stderr)
        );
    }
}

/// How a run ended.
pub struct Run {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub time: Duration,
}

/// Run `dll` on `lumen-cil` with `LUMEN_VM_JIT` set to `jit` (`None`: unset, the default
/// tiering); a run longer than `timeout` is killed and reported with code -2.
pub fn run(dll: &Path, jit: Option<&str>, timeout: Duration) -> Run {
    let mut c = Command::new(env!("CARGO_BIN_EXE_lumen-cil"));
    c.arg(dll);
    match jit {
        Some(mode) => c.env("LUMEN_VM_JIT", mode),
        None => c.env_remove("LUMEN_VM_JIT"),
    };
    let start = Instant::now();
    let out = match lumen_os::child::run_timeout(&mut c, timeout) {
        Ok(out) => out,
        Err(error) if error.kind() == std::io::ErrorKind::TimedOut => return Run {
            code: -2,
            stdout: String::new(),
            stderr: error.to_string(),
            time: start.elapsed(),
        },
        Err(error) => panic!("run lumen-cil: {error}"),
    };
    let time = start.elapsed();
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        stderr: String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
        time,
    }
}
