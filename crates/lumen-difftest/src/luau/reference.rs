//! The real Luau and Lua programs: running them, and bringing what they print into the form
//! Lumen's output has.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::Flavor;

pub const TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_CAP: usize = 4 << 20;

pub fn extension(flavor: Flavor) -> &'static str {
    match flavor {
        Flavor::Luau => "luau",
        Flavor::Lua52 => "lua",
    }
}

#[derive(Clone, Debug)]
pub struct Reference {
    pub path: PathBuf,
    pub args: String,
    pub timeout: Duration,
}

#[derive(Debug)]
pub struct Captured {
    pub stdout: String,
    pub stderr: String,
    pub success: bool,
    /// Whether it ended by itself, and not by a signal.
    pub exited: bool,
    pub status: String,
}

#[derive(Debug)]
pub enum Ran {
    Done(Captured),
    /// Past the time limit, or printing more than is kept.
    TooSlow,
}

/// The first `OUTPUT_CAP` bytes of `from`, which is read to its end so that the writer never
/// blocks, and whether that was all of it.
fn drain(from: impl Read + Send + 'static) -> std::thread::JoinHandle<(Vec<u8>, bool)> {
    std::thread::spawn(move || {
        let mut from = from;
        let (mut kept, mut all) = (Vec::new(), true);
        let mut piece = [0; 8192];
        while let Ok(n @ 1..) = from.read(&mut piece) {
            let room = OUTPUT_CAP - kept.len();
            all &= n <= room;
            kept.extend_from_slice(&piece[..n.min(room)]);
        }
        (kept, all)
    })
}

/// Run `command` to its end or for `timeout`.
pub fn capture(mut command: Command, timeout: Duration) -> std::io::Result<Ran> {
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let mut pause = Duration::from_micros(200);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break Some(status);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(5));
    };
    let joined = |t: Option<std::thread::JoinHandle<(Vec<u8>, bool)>>| t.and_then(|t| t.join().ok()).unwrap_or_default();
    let ((out, all), (err, _)) = (joined(out), joined(err));
    Ok(match status {
        Some(status) if all => Ran::Done(Captured {
            stdout: String::from_utf8_lossy(&out).into_owned(),
            stderr: String::from_utf8_lossy(&err).into_owned(),
            success: status.success(),
            exited: status.code().is_some(),
            status: status.to_string(),
        }),
        _ => Ran::TooSlow,
    })
}

/// A directory with the file the reference is given. The file is overwritten for
/// every program.
pub struct Scratch {
    dir: PathBuf,
    name: String,
}

impl Scratch {
    pub fn dir_of(pid: u32) -> PathBuf {
        std::env::temp_dir().join(format!("difftest-ref-{pid}"))
    }

    pub fn new(flavor: Flavor) -> std::io::Result<Scratch> {
        static MADE: AtomicU32 = AtomicU32::new(0);
        let mut dir = Scratch::dir_of(std::process::id());
        if let n @ 1.. = MADE.fetch_add(1, Ordering::Relaxed) {
            dir.as_mut_os_string().push(format!("-{n}"));
        }
        std::fs::create_dir_all(&dir)?;
        Ok(Scratch {
            dir,
            name: format!("test.{}", extension(flavor)),
        })
    }

    /// Remove what a process that was killed left behind.
    pub fn remove_of(pid: u32, flavor: Flavor) {
        let dir = Scratch::dir_of(pid);
        let _ = std::fs::remove_file(dir.join(format!("test.{}", extension(flavor))));
        let _ = std::fs::remove_dir(dir);
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(self.dir.join(&self.name));
        let _ = std::fs::remove_dir(&self.dir);
    }
}

impl Reference {
    pub fn run(&self, scratch: &Scratch, src: &str) -> std::io::Result<Ran> {
        // With these, real Luau puts functions in place of their calls, which changes the lines and
        // levels of errors. Without optimization it does not reuse functions.
        let src = src
            .replace("--!native", "--!notused")
            .replace("--!optimize 2", "--!optimize 1")
            .replace("--!optimize 0", "--!optimize 1");
        let lines = src.split('\n').map(|l| if l.trim() == "@native" { "" } else { l });
        let src = lines.collect::<Vec<_>>().join("\n");
        std::fs::write(scratch.dir.join(&scratch.name), src)?;
        let mut command = Command::new(&self.path);
        command.args(self.args.split_whitespace()).arg(&scratch.name).current_dir(&scratch.dir);
        capture(command, self.timeout)
    }

    /// Whether it runs at all.
    pub fn probe(&self, flavor: Flavor) -> Result<(), String> {
        let scratch = Scratch::new(flavor).map_err(|e| e.to_string())?;
        match self.run(&scratch, "print(1)\n") {
            Ok(Ran::Done(c)) if c.stdout.trim() == "1" => Ok(()),
            Ok(other) => Err(format!("it does not run `print(1)`: {other:?}")),
            Err(e) => Err(e.to_string()),
        }
    }
}

/// `text` with the file the reference was given named `test`, and addresses as `0x?`.
pub fn normalise(text: &str) -> String {
    let mut text = text.to_string();
    for file in ["./test.luau", "test.luau", "test.lua"] {
        if text.contains(file) {
            text = text.replace(file, "test");
        }
    }
    // Which nan has a sign is up to the machine.
    text = text.replace("-nan", "nan").replace("-NAN", "NAN");
    addresses(&text)
}

/// `text` as C has to write it. The library of macOS leaves zeros at the end of some rounded numbers
/// where `%g` drops them.
pub fn unpadded(text: &str) -> String {
    let mut text = text.to_string();
    for (long, short) in [("0e+", "e+"), (".e+", "e+"), ("0E+", "E+"), (".E+", "E+")] {
        while text.contains(long) {
            text = text.replace(long, short);
        }
    }
    text
}

fn addresses(text: &str) -> String {
    const KINDS: [&str; 6] = ["table: ", "function: ", "thread: ", "userdata: ", "buffer: ", "builtin: "];
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("0x") {
        let (before, after) = (&rest[..at], &rest[at + 2..]);
        out.push_str(before);
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_hexdigit()).len();
        if digits > 0 && KINDS.iter().any(|k| out.ends_with(k)) {
            out.push_str("0x?");
            rest = &after[digits..];
        } else {
            out.push_str("0x");
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// The first line of what the reference said about the error that ended the program.
pub fn error_line(flavor: Flavor, reference: &Reference, run: &Captured) -> String {
    let first = run.stderr.lines().next().unwrap_or_default();
    let first = match flavor {
        Flavor::Luau => first,
        Flavor::Lua52 => first
            .strip_prefix(reference.path.to_string_lossy().as_ref())
            .and_then(|r| r.strip_prefix(": "))
            .unwrap_or(first),
    };
    normalise(first)
}

/// The message, if the reference could not compile the program: nothing ran, the message has a
/// position and there are no frames.
pub fn compile_error(flavor: Flavor, reference: &Reference, run: &Captured) -> Option<String> {
    if run.success || !run.stdout.is_empty() {
        return None;
    }
    let no_frames = match flavor {
        Flavor::Luau => run
            .stderr
            .split_once("stacktrace:")
            .is_some_and(|(_, frames)| frames.trim().is_empty()),
        Flavor::Lua52 => !run.stderr.contains("stack traceback:"),
    };
    let line = error_line(flavor, reference, run);
    (no_frames && line.starts_with("test:")).then_some(line)
}

pub fn absolute(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
