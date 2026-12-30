//! The child processes and what they report: `@S seed` when a program starts, `@M stage` for what
//! it does now, `@C number` for a case line printed, `@F kind message [label number lumen other]`
//! for each failure and `@V verdict` at the program's end. Fields are separated by tabs.

use std::io::{BufRead, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use lumen_os::child::{kill_group, new_group};

use super::check::{Case, Failure, Verdict};
use super::reference::{self, Reference, Scratch};
use super::Flavor;

pub const HANG_AFTER: Duration = Duration::from_secs(20);
/// What the parent waits beyond the reference's own limit.
const REFERENCE_GRACE: Duration = Duration::from_secs(5);

/// What every child is started with.
#[derive(Clone, Debug)]
pub struct Setup {
    pub flavor: Flavor,
    pub reference: Option<Reference>,
}

impl Setup {
    fn command(&self) -> std::io::Result<Command> {
        let mut command = Command::new(std::env::current_exe()?);
        command.args(["--lang", self.flavor.name()]);
        match &self.reference {
            Some(r) => {
                command.arg("--reference").arg(&r.path);
                command.args(["--reference-args", &r.args]);
                command.args(["--reference-timeout", &r.timeout.as_secs().to_string()]);
            }
            None => {
                command.arg("--no-reference");
            }
        }
        Ok(command)
    }
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c => out.push(c),
        }
    }
    out
}

fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => out.push(match chars.next() {
                Some('t') => '\t',
                Some('n') => '\n',
                Some('r') => '\r',
                other => other.unwrap_or('\\'),
            }),
            c => out.push(c),
        }
    }
    out
}

/// Report a program's verdict on the output.
pub fn emit(verdict: &Verdict) {
    let word = match verdict {
        Verdict::Finished => "finished",
        Verdict::Raised => "raised",
        Verdict::Skipped => "skipped",
        Verdict::SlowReference => "slow",
        Verdict::Failed(failures) => {
            for f in failures {
                let mut line = format!("@F {}\t{}", escape(&f.kind), escape(&f.message));
                if let Some(c) = &f.case {
                    for field in [&c.label, &c.number.to_string(), &c.lumen, &c.other] {
                        line.push('\t');
                        line.push_str(&escape(field));
                    }
                }
                println!("{line}");
            }
            "failed"
        }
    };
    println!("@V {word}");
}

fn parse_failure(text: &str) -> Failure {
    let mut fields = text.split('\t').map(unescape);
    let mut next = || fields.next();
    let mut failure = Failure::new(next().unwrap_or_default(), next().unwrap_or_default());
    failure.case = next().map(|label| Case {
        label,
        number: next().and_then(|n| n.parse().ok()).unwrap_or(0),
        lumen: next().unwrap_or_default(),
        other: next().unwrap_or_default(),
    });
    failure
}

/// The `HANG` or `CRASH` of a child; its case number is the last one that was printed.
fn lost(kind: &str, message: String, last_case: u64) -> Verdict {
    let mut failure = Failure::new(kind, message.clone());
    failure.case = Some(Case {
        number: last_case,
        label: String::new(),
        lumen: format!("missing: {kind} {message}"),
        other: String::new(),
    });
    Verdict::Failed(vec![failure])
}

/// Run a child and give each of its programs' verdicts to `each`, with the seed. Returns the
/// seed to go on behind if the child had to be killed or died, after `each` has heard of it.
/// `end` is the seed behind the last one the child is to run.
pub fn drive(
    setup: &Setup,
    args: &[String],
    hang_after: Duration,
    (first, end): (u64, u64),
    stop: &AtomicBool,
    mut each: impl FnMut(u64, Verdict),
) -> Option<u64> {
    let spawned = setup
        .command()
        .and_then(|mut c| new_group(&mut c).args(args).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn());
    let mut child = match spawned {
        Ok(child) => child,
        Err(e) => {
            eprintln!("cannot start a child: {e}");
            std::process::exit(2);
        }
    };
    let pid = child.id();
    let (tx, rx) = mpsc::channel();
    if let Some(stdout) = child.stdout.take() {
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).split(b'\n') {
                let Ok(line) = line else { break };
                if tx.send(String::from_utf8_lossy(&line).into_owned()).is_err() {
                    break;
                }
            }
        });
    }
    let stderr = child.stderr.take();
    let errors = std::thread::spawn(move || {
        let mut tail = Vec::new();
        let mut piece = [0; 4096];
        if let Some(mut stderr) = stderr {
            while let Ok(n @ 1..) = stderr.read(&mut piece) {
                tail.extend_from_slice(&piece[..n]);
                let excess = tail.len().saturating_sub(8192);
                tail.drain(..excess);
            }
        }
        String::from_utf8_lossy(&tail).into_owned()
    });
    let reference_limit = setup.reference.as_ref().map_or(reference::TIMEOUT, |r| r.timeout);
    let mut at = first;
    let mut stage = String::from("start");
    let mut last_case = 0;
    let mut failures = Vec::new();
    let mut deadline = Instant::now() + hang_after;
    loop {
        if stop.load(Ordering::Relaxed) {
            kill_group(&mut child);
            let _ = child.wait();
            Scratch::remove_of(pid, setup.flavor);
            return None;
        }
        let left = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(left.min(Duration::from_millis(200))) {
            Ok(line) => {
                if let Some(seed) = line.strip_prefix("@S ") {
                    at = seed.parse().unwrap_or(at);
                    stage = "start".into();
                    failures.clear();
                    last_case = 0;
                    deadline = Instant::now() + hang_after;
                } else if let Some(s) = line.strip_prefix("@M ") {
                    if s == "reference" {
                        deadline = Instant::now() + reference_limit + REFERENCE_GRACE;
                    } else if stage == "reference" {
                        deadline = Instant::now() + hang_after;
                    }
                    stage = s.into();
                    last_case = 0;
                } else if let Some(n) = line.strip_prefix("@C ") {
                    last_case = n.parse().unwrap_or(last_case);
                } else if let Some(f) = line.strip_prefix("@F ") {
                    failures.push(parse_failure(f));
                } else if let Some(v) = line.strip_prefix("@V ") {
                    let verdict = match v {
                        "finished" => Verdict::Finished,
                        "raised" => Verdict::Raised,
                        "slow" => Verdict::SlowReference,
                        "failed" => Verdict::Failed(std::mem::take(&mut failures)),
                        _ => Verdict::Skipped,
                    };
                    each(at, verdict);
                    at = at.wrapping_add(1);
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    kill_group(&mut child);
                    let _ = child.wait();
                    Scratch::remove_of(pid, setup.flavor);
                    each(at, lost("HANG", format!("in {stage}"), last_case));
                    return Some(at.wrapping_add(1));
                }
            }
            Err(RecvTimeoutError::Disconnected) => {
                let status = child.wait().map(|s| s.to_string()).unwrap_or_default();
                if at == end {
                    return None;
                }
                kill_group(&mut child);
                Scratch::remove_of(pid, setup.flavor);
                let errors = errors.join().unwrap_or_default();
                let mut lines = errors.lines().filter(|l| !l.trim().is_empty());
                let said = match lines.clone().position(|l| l.contains("panicked at")) {
                    Some(i) => lines.clone().skip(i).take(2).collect::<Vec<_>>().join(" "),
                    None => lines.next_back().unwrap_or_default().to_string(),
                };
                each(at, lost("CRASH", format!("in {stage}: {status}: {said}"), last_case));
                return Some(at.wrapping_add(1));
            }
        }
    }
}

/// A file name of this process's own in the temporary directory.
pub fn tmp_file(flavor: Flavor) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("difftest-{}-{n}.{}", std::process::id(), reference::extension(flavor)))
}

/// Run one source in a child of its own and give back what is wrong with it.
pub fn check_in_child(setup: &Setup, src: &str, hang_after: Duration) -> Vec<Failure> {
    let tmp = tmp_file(setup.flavor);
    if let Err(e) = std::fs::write(&tmp, src) {
        eprintln!("cannot write {}: {e}", tmp.display());
        std::process::exit(2);
    }
    let args = ["--check".to_string(), tmp.display().to_string()];
    let mut found = Vec::new();
    drive(setup, &args, hang_after, (0, 1), &AtomicBool::new(false), |_, verdict| {
        if let Verdict::Failed(f) = verdict {
            found = f;
        }
    });
    let _ = std::fs::remove_file(&tmp);
    found
}
