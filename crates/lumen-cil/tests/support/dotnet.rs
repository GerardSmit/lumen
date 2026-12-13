//! C# programs for tests and benchmarks: built with the installed .NET SDK and `Prog.csproj`
//! (cached by source hash under `<target dir>/<cache>/<hash>/`), run on the `lumen-cil` binary
//! with a chosen `LUMEN_VM_JIT` mode.

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn target_dir() -> PathBuf {
    let exe = std::env::current_exe().expect("test exe");
    exe.ancestors().nth(3).expect("target dir").to_path_buf()
}

fn hash(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// The `app.dll` of program `src`, or `None` without a cached build and a working SDK.
pub fn build(cache: &str, src: &str) -> Option<PathBuf> {
    let csproj = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/Prog.csproj")).ok()?;
    let dir = target_dir().join(cache).join(hash(&format!("{src}\0{csproj}")));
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
    c.arg(dll).stdout(Stdio::piped()).stderr(Stdio::piped());
    match jit {
        Some(mode) => c.env("LUMEN_VM_JIT", mode),
        None => c.env_remove("LUMEN_VM_JIT"),
    };
    let start = Instant::now();
    let mut child = c.spawn().expect("spawn lumen-cil");
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Run { code: -2, stdout: String::new(), stderr: format!("timeout after {}s", timeout.as_secs()), time: start.elapsed() };
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            Err(e) => panic!("wait for lumen-cil: {e}"),
        }
    }
    let time = start.elapsed();
    let out = child.wait_with_output().expect("lumen-cil output");
    Run {
        code: out.status.code().unwrap_or(-1),
        stdout: String::from_utf8_lossy(&out.stdout).replace("\r\n", "\n"),
        stderr: String::from_utf8_lossy(&out.stderr).replace("\r\n", "\n"),
        time,
    }
}
