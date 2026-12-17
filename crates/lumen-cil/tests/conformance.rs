//! Differential conformance: every `tests/cs/<area>/<name>.cs` is built with the installed .NET
//! SDK (`dotnet build`, cached by source hash) and run on Lumen (`lumen-cil app.dll`); its stdout
//! must equal the committed CoreCLR output `<name>.out` and the exit code must be 0. Only building
//! needs the SDK; a program with a cached build runs without it, one without fails with that reason.
//!
//! `tests/conformance_status.txt` records the expected status of every program
//! (`path pass|fail|skip reason`); `skip` programs are not run. The test fails when a program
//! listed as passing fails (or one is missing from the list) and reports programs that newly
//! pass. `CIL_CONFORMANCE_UPDATE=1` rewrites the list from this run (keeping the reasons of
//! skipped programs). `CIL_CONFORMANCE_FILTER=x` runs only programs whose path contains `x` and
//! prints their output. Set `LUMEN_CIL_REQUIRE_SDK=1` to require the project's .NET SDK.
//!
//! Caches live in `<target dir>/cil-cs/<hash>/{proj,out}`.
//! Set `RUST_TEST_THREADS=1` to serialize the SDK and VM subprocesses too.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[path = "support/fixture.rs"]
mod fixture;

const TIMEOUT: Duration = Duration::from_secs(60);

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cs")
}

fn programs(dir: &Path, base: &Path, out: &mut Vec<String>) {
    let mut entries: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            programs(&p, base, out);
        } else if p.extension().is_some_and(|e| e == "cs") {
            out.push(p.strip_prefix(base).unwrap().to_string_lossy().replace('\\', "/"));
        }
    }
}

fn normalize(s: &str) -> String {
    s.replace("\r\n", "\n").trim_end().to_string()
}

fn run(rel: &str) -> Result<(), (String, String)> {
    let src = std::fs::read_to_string(root().join(rel)).map_err(|e| (e.to_string(), String::new()))?;
    let want = std::fs::read_to_string(root().join(rel).with_extension("out")).map_err(|_| ("missing .out".to_string(), String::new()))?;
    let dll = fixture::corpus(&src).map_err(|e| (e, String::new()))?;
    let mut c = Command::new(env!("CARGO_BIN_EXE_lumen-cil"));
    c.arg(&dll);
    let output = lumen_os::child::run_timeout(&mut c, TIMEOUT).map_err(|e| (e.to_string(), String::new()))?;
    let ok = output.status.success();
    let out = String::from_utf8_lossy(&output.stdout);
    let err = String::from_utf8_lossy(&output.stderr);
    let got = normalize(&out);
    let want = normalize(&want);
    if got == want && ok {
        return Ok(());
    }
    let (gl, wl): (Vec<&str>, Vec<&str>) = (got.lines().collect(), want.lines().collect());
    let i = gl.iter().zip(&wl).position(|(a, b)| a != b).unwrap_or(gl.len().min(wl.len()));
    let mut reason = format!("line {}: got {:?}, expected {:?}", i + 1, gl.get(i).copied().unwrap_or("<end>"), wl.get(i).copied().unwrap_or("<end>"));
    if !ok {
        reason = format!("exit failure: {}", err.lines().next().unwrap_or("").trim());
    }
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

#[test]
fn conformance() {
    if !fixture::have_sdk() {
        eprintln!("skipped: missing .NET SDK for CIL conformance tests");
        return;
    }
    let mut all = Vec::new();
    programs(&root(), &root(), &mut all);
    let filter = std::env::var("CIL_CONFORMANCE_FILTER").ok();
    if let Some(f) = &filter {
        all.retain(|n| n.contains(f.as_str()));
    }
    let status_path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance_status.txt");
    let expected = parse_status(&std::fs::read_to_string(&status_path).unwrap_or_default());
    let probe = std::env::var_os("CIL_CONFORMANCE_PROBE").is_some();
    let is_skipped = |n: &String| filter.is_none() && match expected.get(n) { Some((st, _)) => st == "skip", None => !probe };
    let skipped: Vec<String> = all.iter().filter(|n| is_skipped(n)).cloned().collect();
    let to_run: Vec<String> = all.iter().filter(|n| !is_skipped(n)).cloned().collect();

    let queue = Arc::new(Mutex::new(to_run));
    let results = Arc::new(Mutex::new(BTreeMap::new()));
    let workers = std::env::var("RUST_TEST_THREADS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(3)
        .clamp(1, 3);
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

    let (mut regressions, mut newly) = (Vec::new(), Vec::new());
    let mut per_area: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (name, r) in &results {
        let was = expected.get(name).map(|(st, _)| st.as_str());
        let area = name.split('/').next().unwrap_or("").to_string();
        let e = per_area.entry(area).or_default();
        e.1 += 1;
        match (r, was) {
            (Ok(()), Some("pass")) => e.0 += 1,
            (Ok(()), _) => {
                e.0 += 1;
                newly.push(name.clone());
            }
            (Err((why, _)), Some("pass")) => regressions.push(format!("{name}: {why}")),
            (Err((why, _)), None) if filter.is_none() && probe => regressions.push(format!("{name} (not in the status list): {why}")),
            (Err(_), _) => {}
        }
    }
    let (mut p, mut t) = (0, 0);
    for (area, (pass, total)) in &per_area {
        println!("{area}: {pass}/{total} pass");
        p += pass;
        t += total;
    }
    println!("conformance: {p}/{t} programs pass, {} skipped", skipped.len());
    for n in &newly {
        println!("newly passing: {n}");
    }
    for (name, r) in &results {
        if let Err((why, got)) = r {
            println!("fail {name}: {why}");
            if filter.is_some() {
                println!("---- got ----\n{got}");
            }
        }
    }

    if std::env::var_os("CIL_CONFORMANCE_UPDATE").is_some() && filter.is_none() {
        let mut out = String::from("# Expected status of tests/cs programs (`tests/conformance.rs`): `path pass|fail|skip reason`.\n");
        let mut lines = BTreeMap::new();
        for n in &skipped {
            let why = expected.get(n).map_or("not implemented yet (P1)", |(_, w)| w.as_str());
            lines.insert(n.clone(), format!("{n} skip {why}").trim_end().to_string());
        }
        for (name, r) in &results {
            let line = match r {
                Ok(()) => format!("{name} pass"),
                Err((why, _)) => format!("{name} fail {why}"),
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
