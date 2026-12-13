//! C# programs interpreted and under the shared JIT: each `benches/cs/<name>.cs` is built with
//! the installed .NET SDK (cached under `<target dir>/cil-bench/`) and run on the `lumen-cil`
//! binary with `LUMEN_VM_JIT=0` (interpreter), the default tiering and `eager`; the best wall
//! time of a few runs is reported per mode. The runs of a program must print the same.
//!
//! Run with `cargo bench -p lumen-cil --bench jit --profile fast` (`CIL_BENCH_FILTER=x` runs the
//! programs whose name contains `x`, `CIL_BENCH_RUNS=n` the number of runs per mode).

#[path = "../tests/support/dotnet.rs"]
mod dotnet;

use std::path::Path;
use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(300);

fn main() {
    if !std::env::args().any(|a| a == "--bench") {
        return;
    }
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("benches/cs");
    let filter = std::env::var("CIL_BENCH_FILTER").unwrap_or_default();
    let runs: usize = std::env::var("CIL_BENCH_RUNS").ok().and_then(|s| s.parse().ok()).unwrap_or(3).max(1);
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("benches/cs")
        .flatten()
        .filter_map(|e| e.file_name().to_str().and_then(|n| n.strip_suffix(".cs")).map(str::to_owned))
        .filter(|n| n.contains(&filter))
        .collect();
    names.sort();
    let modes: [(&str, Option<&str>); 3] = [("interp", Some("0")), ("jit", None), ("eager", Some("eager"))];
    println!("{:<12} {:>10} {:>10} {:>10}", "program", modes[0].0, modes[1].0, modes[2].0);
    for name in names {
        let src = std::fs::read_to_string(dir.join(format!("{name}.cs"))).expect("bench source");
        let Some(dll) = dotnet::build("cil-bench", &src) else {
            println!("{name:<12} (no .NET SDK and no cached build)");
            continue;
        };
        let mut cols = Vec::new();
        let mut first_out: Option<String> = None;
        for (mode, jit) in modes {
            let mut best: Option<Duration> = None;
            let mut failed = None;
            for _ in 0..runs {
                let r = dotnet::run(&dll, jit, TIMEOUT);
                if r.code != 0 {
                    failed = Some(format!("{mode}: exit {} {}", r.code, r.stderr.lines().next().unwrap_or("")));
                    break;
                }
                match &first_out {
                    None => first_out = Some(r.stdout.clone()),
                    Some(o) if *o != r.stdout => {
                        failed = Some(format!("{mode}: printed {:?}, expected {:?}", r.stdout.trim(), o.trim()));
                        break;
                    }
                    Some(_) => {}
                }
                best = Some(best.map_or(r.time, |b| b.min(r.time)));
            }
            match (failed, best) {
                (Some(why), _) => {
                    cols.push("failed".to_string());
                    eprintln!("{name}: {why}");
                }
                (None, Some(t)) => cols.push(format!("{:.1} ms", t.as_secs_f64() * 1000.0)),
                (None, None) => cols.push("-".to_string()),
            }
        }
        println!("{name:<12} {:>10} {:>10} {:>10}", cols[0], cols[1], cols[2]);
    }
}
