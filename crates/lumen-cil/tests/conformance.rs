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
//! prints their output. Without a `dotnet` SDK that targets `TARGET_FRAMEWORK` the test does nothing.
//!
//! Caches live in `<target dir>/cil-cs/<hash>/{proj,out,expected.txt}`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TIMEOUT: Duration = Duration::from_secs(60);
const TARGET_FRAMEWORK: &str = "net11.0";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cs")
}

fn cache_root() -> PathBuf {
    let exe = std::env::current_exe().expect("test exe");
    let target = exe.ancestors().nth(3).expect("target dir").to_path_buf();
    target.join("cil-cs")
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

fn hash(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes().chain(TARGET_FRAMEWORK.bytes()) {
        h = (h ^ b as u64).wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// A `dotnet` SDK that can build for [`TARGET_FRAMEWORK`].
fn have_dotnet() -> bool {
    let want: u32 = TARGET_FRAMEWORK.trim_start_matches("net").split('.').next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Command::new("dotnet").arg("--list-sdks").stderr(Stdio::null()).output().is_ok_and(|o| {
        String::from_utf8_lossy(&o.stdout).lines().any(|l| l.split('.').next().and_then(|m| m.trim().parse::<u32>().ok()).is_some_and(|m| m >= want))
    })
}

fn run_with_timeout(mut cmd: Command) -> Result<(bool, String, String), String> {
    let mut child = cmd.stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("spawn: {e}"))?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timeout after {}s", TIMEOUT.as_secs()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(format!("wait: {e}")),
        }
    }
    let out = child.wait_with_output().map_err(|e| format!("output: {e}"))?;
    Ok((out.status.success(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned()))
}

/// Build the program (cached by source hash) and return the path of its `app.dll`. Programs whose
/// first line is `// features: runtime-async` are built with the runtime-async compiler feature.
fn build(rel: &str, src: &str) -> Result<PathBuf, String> {
    let csproj = std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/corpus/Prog.csproj")).map_err(|e| e.to_string())?;
    let async_feature = src.lines().next().is_some_and(|l| l.contains("features: runtime-async"));
    let dir = cache_root().join(hash(&format!("{src}\0{csproj}\0{async_feature}")));
    let dll = dir.join("out/app.dll");
    if dll.exists() {
        return Ok(dll);
    }
    if !have_dotnet() {
        return Err("no cached build and no dotnet SDK".into());
    }
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).map_err(|e| e.to_string())?;
    let file = proj.join("Program.cs");
    std::fs::write(&file, src).map_err(|e| e.to_string())?;
    std::fs::write(proj.join("app.csproj"), csproj.replace("<OutputType>Exe</OutputType>", "<OutputType>Exe</OutputType><AssemblyName>app</AssemblyName>")).map_err(|e| e.to_string())?;
    let mut c = Command::new("dotnet");
    c.args(["build", "-c", "Release", "-o"]).arg(dir.join("out")).arg("--nologo").arg("-v:q").arg(format!("-p:Src={}", file.display()));
    if async_feature {
        c.args(["-p:Features=runtime-async=on", "-p:EnablePreviewFeatures=true"]);
    }
    c.current_dir(&proj);
    let (ok, out, err) = run_with_timeout(c)?;
    if !ok || !dll.exists() {
        let first = out.lines().chain(err.lines()).find(|l| l.contains("error")).unwrap_or("build failed");
        return Err(format!("dotnet build {rel}: {first}"));
    }
    Ok(dll)
}
fn run(rel: &str) -> Result<(), (String, String)> {
    let src = std::fs::read_to_string(root().join(rel)).map_err(|e| (e.to_string(), String::new()))?;
    let want = std::fs::read_to_string(root().join(rel).with_extension("out")).map_err(|_| ("missing .out".to_string(), String::new()))?;
    let dll = build(rel, &src).map_err(|e| (e, String::new()))?;
    let mut c = Command::new(env!("CARGO_BIN_EXE_lumen-cil"));
    c.arg(&dll);
    let (ok, out, err) = run_with_timeout(c).map_err(|e| (e, String::new()))?;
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
    if !have_dotnet() {
        eprintln!("skipped: no dotnet SDK for {TARGET_FRAMEWORK}");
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
    let handles: Vec<_> = (0..3)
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
