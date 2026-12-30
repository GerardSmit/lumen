//! How long Lumen takes for the generated programs, compared with the reference. Both run the same
//! text, which calls the program repeatedly and times itself.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::reference::{self, Ran, Reference, Scratch};
use super::{check, child, gen, usage, Flavor, Options};

const TIME_LIMIT: Duration = Duration::from_secs(20);
const DEFAULT_JOBS: usize = 2;
const LISTED: usize = 25;
const DETAILED: usize = 10;

fn timed(src: &str) -> String {
    format!(
        "local __report, __clock, __format = print, os.clock, string.format
local print = function() end
local function __program(...)
{src}
end
__program()
local __n = 1
while true do
  local __start = __clock()
  for __i = 1, __n do __program() end
  local __spent = __clock() - __start
  if __spent >= 0.03 then
    __report(__format(\"@T %.9e\", __spent / __n))
    break
  end
  __n = __n * 2
end
"
    )
}

/// The child's side: compile and run the timed program in `file` and report `@T seconds` and
/// `@C microseconds per KB`, or `@E message`.
pub fn time_file(flavor: Flavor, file: &str) {
    let src = std::fs::read_to_string(file).unwrap_or_else(|e| usage(&format!("{file}: {e}")));
    let mut compile = f64::INFINITY;
    for _ in 0..3 {
        let mut rt = check::runtime(flavor);
        let start = Instant::now();
        if let Err(e) = rt.compile_proto(src.as_bytes(), "=test") {
            return println!("@E {}", e.message().replace('\n', " "));
        }
        compile = compile.min(start.elapsed().as_secs_f64());
    }
    let mut rt = check::runtime(flavor);
    let printed = Rc::new(RefCell::new(Vec::new()));
    let sink = printed.clone();
    rt.output = Box::new(move |b| sink.borrow_mut().extend_from_slice(b));
    let result = rt
        .load(src.as_bytes(), "=test")
        .and_then(|main| rt.run_main(main, &[]));
    if let Err(e) = result {
        return println!("@E {}", e.message().replace('\n', " "));
    }
    let output = String::from_utf8_lossy(&printed.borrow()).into_owned();
    match field(&output, "@T ") {
        Some(seconds) => println!("@T {seconds:e}\n@C {:e}", compile * 1e6 / (src.len() as f64 / 1024.0)),
        None => println!("@E no time was printed"),
    }
}

/// The number behind the last `tag` in `output`.
fn field(output: &str, tag: &str) -> Option<f64> {
    let rest = &output[output.rfind(tag)? + tag.len()..];
    rest.split_whitespace().next()?.parse().ok().filter(|x: &f64| x.is_finite() && *x > 0.0)
}

/// Lumen's seconds per run and compile time per KB.
fn time_lumen(flavor: Flavor, text: &str) -> Result<(f64, f64), String> {
    let tmp = child::tmp_file(flavor);
    let run = std::fs::write(&tmp, text).and_then(|()| {
        let mut command = Command::new(std::env::current_exe()?);
        command.args(["--lang", flavor.name(), "--time"]).arg(&tmp);
        reference::capture(command, TIME_LIMIT)
    });
    let _ = std::fs::remove_file(&tmp);
    match run {
        Ok(Ran::Done(c)) => match (field(&c.stdout, "@T "), field(&c.stdout, "@C ")) {
            (Some(t), Some(compile)) => Ok((t, compile)),
            _ => {
                let said = c.stdout.lines().chain(c.stderr.lines()).next().unwrap_or_default();
                Err(format!("{}: {said}", c.status))
            }
        },
        Ok(Ran::TooSlow) => Err("too slow".into()),
        Err(e) => Err(e.to_string()),
    }
}

fn time_reference(reference: &Reference, scratch: &Scratch, text: &str) -> Option<f64> {
    match reference.run(scratch, text) {
        Ok(Ran::Done(c)) if c.success => field(&c.stdout, "@T "),
        _ => None,
    }
}

#[derive(Clone, Copy)]
struct Sample {
    seed: u64,
    lumen: f64,
    reference: f64,
    compile: f64,
}

impl Sample {
    fn ratio(&self) -> f64 {
        self.lumen / self.reference
    }
}

#[derive(Default)]
struct Samples {
    measured: Vec<Sample>,
    skipped: u64,
    lumen_only: Vec<(u64, String)>,
}

fn geometric_mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let (sum, n) = values.fold((0.0, 0u32), |(sum, n), v| (sum + v.ln(), n + 1));
    (n > 0).then(|| (sum / f64::from(n)).exp())
}

/// The value at the fraction `at` of the sorted `values`.
fn percentile(values: &[f64], at: f64) -> f64 {
    let i = (values.len().saturating_sub(1) as f64 * at).round() as usize;
    values.get(i).copied().unwrap_or(f64::NAN)
}

/// The constructs that the body of a program uses.
fn constructs(flavor: Flavor, src: &str) -> BTreeSet<&'static str> {
    const PLAIN: [&str; 14] = [
        "coroutine.", "pcall", "error(", "string.format", "setmetatable", "table.insert", "table.sort",
        "table.concat", "string.gsub", "string.find", "math.", "select(", "goto ", "repeat",
    ];
    let body: Vec<&str> = src.lines().skip(gen::head_lines(flavor)).collect();
    let mut found = BTreeSet::new();
    for line in &body {
        found.extend(PLAIN.into_iter().filter(|c| line.contains(c)));
        if line.contains("for ") && line.contains(" in ") {
            found.insert("for ... in");
        }
        if line.contains("...") {
            found.insert("...");
        }
        if line.replace("...", "").contains("..") {
            found.insert("..");
        }
        if line.contains("function(") {
            found.insert("closures");
        }
    }
    found
}

fn measure(o: &Options, reference: &Reference, scratch: &Scratch, seed: u64, all: &Mutex<Samples>) {
    let text = timed(&gen::generate(o.flavor, seed));
    let theirs = time_reference(reference, scratch, &text);
    let mine = theirs.map(|r| (r, time_lumen(o.flavor, &text)));
    let Ok(mut all) = all.lock() else { return };
    match mine {
        Some((reference, Ok((lumen, compile)))) => all.measured.push(Sample {
            seed,
            lumen,
            reference,
            compile,
        }),
        Some((_, Err(e))) => all.lumen_only.push((seed, e)),
        None => all.skipped += 1,
    }
}

pub fn run(o: &Options) {
    let Some(reference) = &o.reference else {
        usage("--speed needs a reference (--reference PATH)");
    };
    let scratch = || Scratch::new(o.flavor).unwrap_or_else(|e| usage(&format!("cannot make a temporary directory: {e}")));
    let jobs = o.jobs.unwrap_or(DEFAULT_JOBS);
    let deadline = o.deadline();
    let next = AtomicU64::new(0);
    let all = Mutex::new(Samples::default());
    std::thread::scope(|scope| {
        for _ in 0..jobs {
            scope.spawn(|| {
                let scratch = scratch();
                while deadline.is_none_or(|d| Instant::now() < d) {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    if at >= o.count {
                        break;
                    }
                    measure(o, reference, &scratch, o.seed.wrapping_add(at), &all);
                    if (at + 1) % 100 == 0 {
                        println!("{} programs timed", at + 1);
                    }
                }
            });
        }
    });
    let Ok(all) = all.into_inner() else { return };
    println!(
        "{} programs measured, {} skipped (the reference fails or is too slow), {} fail only in Lumen",
        all.measured.len(),
        all.skipped,
        all.lumen_only.len()
    );
    for (seed, what) in all.lumen_only.iter().take(LISTED) {
        println!("  only Lumen: seed {seed}: {what}");
    }
    if all.measured.is_empty() {
        return;
    }
    let mut ratios: Vec<f64> = all.measured.iter().map(Sample::ratio).collect();
    ratios.sort_by(f64::total_cmp);
    println!(
        "Lumen time / reference time: median {:.2}, 10th percentile {:.2}, 90th {:.2}, geometric mean {:.2}",
        percentile(&ratios, 0.5),
        percentile(&ratios, 0.1),
        percentile(&ratios, 0.9),
        geometric_mean(ratios.iter().copied()).unwrap_or(f64::NAN)
    );
    let mut compile: Vec<f64> = all.measured.iter().map(|s| s.compile).collect();
    compile.sort_by(f64::total_cmp);
    println!(
        "Lumen compile time, microseconds per KB: median {:.1}, 90th percentile {:.1}",
        percentile(&compile, 0.5),
        percentile(&compile, 0.9)
    );

    let mut worst = all.measured.clone();
    worst.sort_by(|a, b| b.ratio().total_cmp(&a.ratio()));
    worst.truncate(LISTED);
    println!("confirming the {} slowest", worst.len());
    let confirm = scratch();
    for sample in &mut worst {
        let text = timed(&gen::generate(o.flavor, sample.seed));
        for _ in 0..3 {
            if let Some(t) = time_reference(reference, &confirm, &text) {
                sample.reference = sample.reference.min(t);
            }
            if let Ok((t, _)) = time_lumen(o.flavor, &text) {
                sample.lumen = sample.lumen.min(t);
            }
        }
    }
    worst.sort_by(|a, b| b.ratio().total_cmp(&a.ratio()));
    let ext = reference::extension(o.flavor);
    if let Err(e) = std::fs::create_dir_all(&o.corpus) {
        eprintln!("cannot make {}: {e}", o.corpus.display());
    }
    println!("slowest relative to the reference (seconds per run):");
    for (i, s) in worst.iter().enumerate() {
        let src = gen::generate(o.flavor, s.seed);
        let path = o.corpus.join(format!("slow-{}.{ext}", s.seed));
        if let Err(e) = std::fs::write(&path, timed(&src)) {
            eprintln!("cannot save {}: {e}", path.display());
        }
        println!(
            "  seed {:>6}: Lumen {:.3e}, reference {:.3e}, ratio {:.2}",
            s.seed,
            s.lumen,
            s.reference,
            s.ratio()
        );
        if i < DETAILED {
            let used: Vec<&str> = constructs(o.flavor, &src).into_iter().collect();
            println!("      uses: {}", used.join("  "));
        }
    }

    let used: Vec<(f64, BTreeSet<&str>)> = all
        .measured
        .iter()
        .map(|s| (s.ratio(), constructs(o.flavor, &gen::generate(o.flavor, s.seed))))
        .collect();
    let names: BTreeSet<&str> = used.iter().flat_map(|(_, c)| c.iter().copied()).collect();
    let mut table: Vec<(f64, String)> = names
        .into_iter()
        .map(|name| {
            let side = |has: bool| {
                let values: Vec<f64> = used.iter().filter(|(_, c)| c.contains(name) == has).map(|(r, _)| *r).collect();
                (values.len(), geometric_mean(values.into_iter()))
            };
            let ((with, a), (without, b)) = (side(true), side(false));
            let show = |m: Option<f64>| m.map_or("-".to_string(), |m| format!("{m:.2}"));
            let slower = match (a, b) {
                (Some(a), Some(b)) => a / b,
                _ => 1.0,
            };
            let line = format!("  {name:<14} with {:>6} ({with}), without {:>6} ({without})", show(a), show(b));
            (slower, line)
        })
        .collect();
    table.sort_by(|a, b| b.0.total_cmp(&a.0));
    println!("geometric mean ratio of the programs with and without a construct:");
    for (_, line) in table {
        println!("{line}");
    }
}
