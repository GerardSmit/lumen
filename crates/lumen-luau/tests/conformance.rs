//! Upstream's conformance scripts (`tests/conformance/*.luau`, vendored unmodified; see
//! `VENDORED.md`), each run by `lumen-luau --conformance` in its own process with the host
//! functions of upstream's runner. A script passes when it returns `"OK"`.
//!
//! `tests/conformance_status.txt` records the expected status of every script
//! (`name pass|fail|skip reason`); a script marked `skip` is not run. A script the runner reports
//! as skipped (`SKIP`: one upstream's own runner skips in this configuration, such as the
//! native-only scripts with `LUMEN_VM_JIT=off`) counts as neither passing nor failing.
//! The test fails when a script listed as passing fails (or a script
//! is missing from the list) and reports scripts that newly pass. `LUAU_CONFORMANCE_UPDATE=1`
//! rewrites the list from this run (keeping the reasons of scripts that still fail).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(180);

fn dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests")
}

/// Run one script: `Ok(true)`, `Ok(false)` when the runner skipped it, or the first line of its
/// failure.
fn run(script: &Path) -> Result<bool, String> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lumen-luau"))
        .arg("--conformance")
        .arg(script)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("spawn: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timeout after {}s", TIMEOUT.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(e) => return Err(format!("wait: {e}")),
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("output: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    if out.status.success() && stdout.trim_end() == "SKIP" {
        return Ok(false);
    }
    if out.status.success() && stdout.trim_end().ends_with("OK") {
        return Ok(true);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    let first = stderr.lines().next().unwrap_or("").trim().to_string();
    Err(if first.is_empty() {
        format!("exit status {:?}", out.status.code())
    } else {
        first
    })
}

fn parse_status(text: &str) -> BTreeMap<String, (String, String)> {
    let mut m = BTreeMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut it = line.splitn(3, ' ');
        let (Some(name), Some(st)) = (it.next(), it.next()) else { continue };
        m.insert(name.to_string(), (st.to_string(), it.next().unwrap_or("").to_string()));
    }
    m
}

#[test]
fn conformance() {
    let mut scripts: Vec<PathBuf> = std::fs::read_dir(dir().join("conformance"))
        .expect("conformance dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "luau"))
        .collect();
    scripts.sort();
    let status_path = dir().join("conformance_status.txt");
    let expected = parse_status(&std::fs::read_to_string(&status_path).unwrap_or_default());

    let is_skipped = |p: &PathBuf| {
        let name = p.file_stem().unwrap().to_string_lossy();
        expected.get(&*name).is_some_and(|(st, _)| st == "skip")
    };
    let skipped: Vec<PathBuf> = scripts.iter().filter(|p| is_skipped(p)).cloned().collect();
    scripts.retain(|p| !is_skipped(p));
    let queue = Arc::new(Mutex::new(scripts.clone()));
    let results = Arc::new(Mutex::new(BTreeMap::new()));
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let (queue, results) = (queue.clone(), results.clone());
            std::thread::spawn(move || loop {
                let Some(p) = queue.lock().unwrap().pop() else { break };
                let name = p.file_stem().unwrap().to_string_lossy().into_owned();
                let r = run(&p);
                results.lock().unwrap().insert(name, r);
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let results = results.lock().unwrap().clone();

    let mut regressions = Vec::new();
    let mut newly = Vec::new();
    let mut pass = 0;
    let mut runner_skipped = 0;
    for (name, r) in &results {
        let was = expected.get(name).map(|(st, _)| st.as_str());
        match (r, was) {
            (Ok(false), _) => runner_skipped += 1,
            (Ok(true), Some("pass")) => pass += 1,
            (Ok(true), _) => {
                pass += 1;
                newly.push(name.clone());
            }
            (Err(e), Some("pass")) => regressions.push(format!("{name}: {e}")),
            (Err(e), None) => regressions.push(format!("{name} (not in the status list): {e}")),
            (Err(_), Some(_)) => {}
        }
    }
    println!(
        "conformance: {pass}/{} scripts pass, {} skipped",
        results.len() - runner_skipped,
        skipped.len() + runner_skipped
    );
    for n in &newly {
        println!("newly passing: {n}");
    }
    for (name, r) in &results {
        if let Err(e) = r {
            println!("fail {name}: {e}");
        }
    }

    if std::env::var_os("LUAU_CONFORMANCE_UPDATE").is_some() {
        let mut out = String::from(
            "# Expected status of the vendored conformance scripts (`tests/conformance.rs`):\n\
             # `name pass|fail|skip reason`. The native-only scripts (`native`, `native_types`,\n\
             # `native_atomic_calls`) are reported skipped when the JIT is off, as upstream skips them without codegen.\n",
        );
        for p in &skipped {
            let name = p.file_stem().unwrap().to_string_lossy().into_owned();
            let why = expected.get(&name).map_or("", |(_, w)| w.as_str());
            out += &format!("{name} skip {why}\n");
        }
        for (name, r) in &results {
            match r {
                Ok(true) => out += &format!("{name} pass\n"),
                Ok(false) => {
                    let (st, why) = expected.get(name).cloned().unwrap_or_else(|| ("pass".into(), String::new()));
                    out += format!("{name} {st} {why}").trim_end();
                    out.push('\n');
                }
                Err(e) => {
                    let reason = match expected.get(name) {
                        Some((st, why)) if st == "fail" && !why.is_empty() && !why.starts_with("error:") => why.clone(),
                        _ => format!("error: {e}"),
                    };
                    out += &format!("{name} fail {reason}\n");
                }
            }
        }
        std::fs::write(&status_path, out).expect("write status list");
    }
    assert!(regressions.is_empty(), "conformance regressions:\n{}", regressions.join("\n"));
}
