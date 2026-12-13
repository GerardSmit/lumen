//! Godot's GDScript test scripts (`tests/conformance/{parser,analyzer,runtime}/**.gd`, vendored
//! unmodified; see `VENDORED.md`), each run by `lumen-gdscript --godot-test` in its own process
//! as Godot's test runner runs it. A script passes when the output equals its `.out` file.
//!
//! `tests/conformance_status.txt` records the expected status of every script
//! (`path pass|fail|skip reason`); a script marked `skip` is not run. The test fails when a
//! script listed as passing fails (or a script is missing from the list) and reports scripts
//! that newly pass. `GDSCRIPT_CONFORMANCE_UPDATE=1` rewrites the list from this run (keeping
//! the reasons of scripts that still fail and of skipped ones). `GDSCRIPT_CONFORMANCE_FILTER=x`
//! runs only scripts whose path contains `x` and prints their diffs.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(30);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance")
}

fn scripts(dir: &Path, base: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            scripts(&p, base, out);
        } else if p.extension().is_some_and(|e| e == "gd") && p.with_extension("out").exists() {
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n").trim_end().to_string()
}

/// Run one script: `Ok(())` when its output matches, else a short reason and the full output.
fn run(rel: &str) -> Result<(), (String, String)> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_lumen-gdscript"))
        .arg("--godot-test")
        .arg(root())
        .arg(rel)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| (format!("spawn: {e}"), String::new()))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err((format!("timeout after {}s", TIMEOUT.as_secs()), String::new()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err((format!("wait: {e}"), String::new())),
        }
    }
    let out = child.wait_with_output().map_err(|e| (format!("output: {e}"), String::new()))?;
    let got = normalize(&String::from_utf8_lossy(&out.stdout));
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let first = stderr.lines().find(|l| l.contains("panicked") || !l.trim().is_empty()).unwrap_or("").trim().to_string();
        return Err((format!("crash: {first}"), got));
    }
    let want = normalize(&std::fs::read_to_string(root().join(rel).with_extension("out")).unwrap_or_default());
    if got == want {
        return Ok(());
    }
    let (gl, wl): (Vec<&str>, Vec<&str>) = (got.lines().collect(), want.lines().collect());
    let i = gl.iter().zip(&wl).position(|(a, b)| a != b).unwrap_or(gl.len().min(wl.len()));
    let reason = format!("line {}: got {:?}, expected {:?}", i + 1, gl.get(i).copied().unwrap_or("<end>"), wl.get(i).copied().unwrap_or("<end>"));
    Err((reason, got))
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

fn category(name: &str) -> String {
    let mut it = name.split('/');
    format!("{}/{}", it.next().unwrap_or(""), it.next().unwrap_or(""))
}

#[test]
fn conformance() {
    let mut all = Vec::new();
    scripts(&root(), &root(), &mut all);
    let filter = std::env::var("GDSCRIPT_CONFORMANCE_FILTER").ok();
    if let Some(f) = &filter {
        all.retain(|n| n.contains(f.as_str()));
    }
    let status_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance_status.txt");
    let expected = parse_status(&std::fs::read_to_string(&status_path).unwrap_or_default());
    let is_skipped = |n: &String| filter.is_none() && expected.get(n).is_some_and(|(st, _)| st == "skip");
    let skipped: Vec<String> = all.iter().filter(|n| is_skipped(n)).cloned().collect();
    let to_run: Vec<String> = all.iter().filter(|n| !is_skipped(n)).cloned().collect();

    let queue = Arc::new(Mutex::new(to_run.clone()));
    let results = Arc::new(Mutex::new(BTreeMap::new()));
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let handles: Vec<_> = (0..workers)
        .map(|_| {
            let (queue, results) = (queue.clone(), results.clone());
            std::thread::spawn(move || loop {
                let Some(n) = queue.lock().unwrap().pop() else { break };
                let r = run(&n);
                results.lock().unwrap().insert(n, r);
            })
        })
        .collect();
    for h in handles {
        h.join().unwrap();
    }
    let results = results.lock().unwrap().clone();

    let mut regressions = Vec::new();
    let mut newly = Vec::new();
    let mut per_cat: BTreeMap<String, (usize, usize, usize)> = BTreeMap::new();
    for n in &skipped {
        per_cat.entry(category(n)).or_default().2 += 1;
    }
    for (name, r) in &results {
        let was = expected.get(name).map(|(st, _)| st.as_str());
        let e = per_cat.entry(category(name)).or_default();
        e.1 += 1;
        match (r, was) {
            (Ok(()), Some("pass")) => e.0 += 1,
            (Ok(()), _) => {
                e.0 += 1;
                newly.push(name.clone());
            }
            (Err((why, _)), Some("pass")) => regressions.push(format!("{name}: {why}")),
            (Err((why, _)), None) if filter.is_none() => regressions.push(format!("{name} (not in the status list): {why}")),
            (Err(_), _) => {}
        }
    }
    let (mut p, mut r, mut s) = (0, 0, 0);
    for (cat, (pass, run, skip)) in &per_cat {
        println!("{cat}: {pass}/{run} pass, {skip} skipped");
        p += pass;
        r += run;
        s += skip;
    }
    println!("conformance: {p}/{r} scripts pass, {s} skipped");
    for n in &newly {
        println!("newly passing: {n}");
    }
    for (name, r) in &results {
        if let Err((why, got)) = r {
            println!("fail {name}: {why}");
            if filter.is_some() {
                println!("---- got ----\n{got}\n---- expected ----\n{}\n", normalize(&std::fs::read_to_string(root().join(name).with_extension("out")).unwrap_or_default()));
            }
        }
    }

    if std::env::var_os("GDSCRIPT_CONFORMANCE_UPDATE").is_some() && filter.is_none() {
        let mut out = String::from(
            "# Expected status of the vendored Godot test scripts (`tests/conformance.rs`):\n\
             # `path pass|fail|skip reason`.\n",
        );
        let mut lines = BTreeMap::new();
        for n in &skipped {
            let why = expected.get(n).map_or("", |(_, w)| w.as_str());
            lines.insert(n.clone(), format!("{n} skip {why}").trim_end().to_string());
        }
        for (name, r) in &results {
            let line = match r {
                Ok(()) => format!("{name} pass"),
                Err((why, _)) => {
                    let reason = match expected.get(name) {
                        Some((st, w)) if st == "fail" && !w.is_empty() && !w.starts_with("got:") => w.clone(),
                        _ => format!("got: {why}"),
                    };
                    format!("{name} fail {reason}")
                }
            };
            lines.insert(name.clone(), line);
        }
        for l in lines.values() {
            out += l;
            out.push('\n');
        }
        std::fs::write(&status_path, out).expect("write status list");
    }
    assert!(regressions.is_empty(), "conformance regressions:\n{}", regressions.join("\n"));
}
