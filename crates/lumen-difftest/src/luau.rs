//! The Luau and Lua fuzzer. Three kinds of generated programs are run
//!
//! * plain, under a tick budget,
//! * with native code for every function (`native_all`),
//! * in small slices of ticks, pausing and resuming,
//! * in their opaque form, which hides constants and types from the optimizer (whole programs),
//! * by the real Luau or Lua, if one is given,
//!
//! and all must print the same. Whole programs (`gen`) are minimized when they fail; line programs
//! (`calls`, `syntax`) print one line per independent case, and each differing case is a failure
//! of its own, grouped by what it tests.
//!
//! See the crate's README for the options.

mod accepted;
mod calls;
mod check;
mod child;
mod coverage;
pub mod flavor;
mod gen;
mod minimize;
mod reference;
mod speed;
mod syntax;
mod tokens;

pub use flavor::Flavor;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

use crate::common::corpus_files;
use crate::ALLOC;
use check::{case_of_line, Case, Checker, Failure, Kind, Mode, Verdict};
use child::{check_in_child, Setup, HANG_AFTER};
use reference::{Ran, Reference, Scratch};

const SEEDS_PER_CHILD: u64 = 500;
pub const CHILD_CAP: usize = 2 << 30;

pub struct Options {
    pub flavor: Flavor,
    pub seed: u64,
    pub count: u64,
    pub corpus: PathBuf,
    /// `None`: the mode's own default.
    pub jobs: Option<usize>,
    /// `None`: all kinds.
    pub kind: Option<Kind>,
    pub reference: Option<Reference>,
    pub max_failures: usize,
    pub seconds: Option<u64>,
}

impl Options {
    fn jobs(&self) -> usize {
        self.jobs
            .unwrap_or_else(|| std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).max(1)))
    }

    fn kind_of(&self, seed: u64) -> Kind {
        self.kind.unwrap_or_else(|| Kind::of_seed(seed))
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.seconds.and_then(|s| Instant::now().checked_add(Duration::from_secs(s)))
    }

    fn setup(&self) -> Setup {
        Setup {
            flavor: self.flavor,
            reference: self.reference.clone(),
        }
    }

    fn checker(&self) -> Checker {
        let reference = self.reference.clone().map(|r| match Scratch::new(self.flavor) {
            Ok(scratch) => (r, scratch),
            Err(e) => usage(&format!("cannot make a temporary directory: {e}")),
        });
        Checker {
            flavor: self.flavor,
            reference,
        }
    }
}

/// Check `src` as the program of `seed` and report on the output.
fn report(checker: &Checker, seed: u64, src: &str) {
    println!("@S {seed}");
    let verdict = checker.check(src, |stage| println!("@M {stage}"));
    child::emit(&verdict);
}

#[derive(Default)]
struct Tally {
    finished: u64,
    raised: u64,
    skipped: u64,
    slow: u64,
    failed: u64,
    generator: u64,
}

impl Tally {
    fn total(&self) -> u64 {
        self.finished + self.raised + self.skipped + self.slow + self.failed + self.generator
    }

    fn line(&self) -> String {
        format!(
            "{} programs: {} finished, {} raised an error, {} skipped (budget), {} skipped (reference too slow), \
             {} failed, {} generator mistakes",
            self.total(),
            self.finished,
            self.raised,
            self.skipped,
            self.slow,
            self.failed,
            self.generator
        )
    }
}

/// The failures that have one key: the one with the shortest case is kept.
struct Group {
    count: u64,
    seed: u64,
    kind: Kind,
    failure: Failure,
    /// The source line of the case, for line programs.
    line: Option<String>,
}

#[derive(Default)]
struct Found {
    groups: Vec<Group>,
    by_key: HashMap<String, usize>,
}

impl Found {
    fn add(&mut self, o: &Options, seed: u64, kind: Kind, failures: Vec<Failure>) {
        let mut source = None;
        for mut failure in failures {
            let mut line = None;
            match failure.case.take() {
                Some(case) if kind != Kind::Programs && failure.kind != "GENERATOR" => {
                    let src = source.get_or_insert_with(|| {
                        std::panic::catch_unwind(|| kind.generate(o.flavor, seed)).unwrap_or_default()
                    });
                    line = resolve(src, &mut failure, case);
                }
                _ => {}
            }
            let key = failure.key();
            match self.by_key.get(&key) {
                Some(&at) => {
                    let group = &mut self.groups[at];
                    group.count += 1;
                    let shorter = |a: &Option<String>, b: &Option<String>| matches!((a, b), (Some(a), Some(b)) if a.len() < b.len());
                    if shorter(&line, &group.line) {
                        (group.seed, group.failure, group.line) = (seed, failure, line);
                    }
                }
                None if self.groups.len() < o.max_failures => {
                    let at = line.as_deref().unwrap_or(&failure.message);
                    eprintln!("FAILURE at seed {seed}: {} {}", failure.kind, shortened(at));
                    self.by_key.insert(key, self.groups.len());
                    self.groups.push(Group {
                        count: 1,
                        seed,
                        kind,
                        failure,
                        line,
                    });
                }
                None => {}
            }
        }
    }
}

fn shortened(text: &str) -> String {
    match text.char_indices().nth(300) {
        Some((at, _)) => format!("{}...", &text[..at]),
        None => text.to_string(),
    }
}

/// Put `case` into `failure` with the source line it is about. A hang or crash names the last case
/// that was printed, so the one behind it failed.
fn resolve(src: &str, failure: &mut Failure, mut case: Case) -> Option<String> {
    let lost = case.label.is_empty();
    let found = src.lines().find_map(|l| {
        let (n, label) = case_of_line(l)?;
        let wanted = if lost { n > case.number } else { n == case.number };
        wanted.then(|| (n, label, l.to_string()))
    });
    let Some((number, label, line)) = found else {
        failure.case = (!lost).then_some(case);
        return None;
    };
    if lost {
        case.number = number;
        case.label = label;
    }
    failure.case = Some(case);
    Some(line)
}

fn work(o: &Options, next: &AtomicU64, stop: &AtomicBool, send: &Sender<(u64, Verdict)>) {
    let setup = o.setup();
    while !stop.load(Ordering::Relaxed) {
        let from = next.fetch_add(SEEDS_PER_CHILD, Ordering::Relaxed);
        if from >= o.count {
            break;
        }
        let end = o.seed.wrapping_add(o.count.min(from.saturating_add(SEEDS_PER_CHILD)));
        let mut at = o.seed.wrapping_add(from);
        while at != end && !stop.load(Ordering::Relaxed) {
            let mut args = Vec::new();
            if let Some(kind) = o.kind {
                args.extend(["--kind".to_string(), kind.name().to_string()]);
            }
            args.extend(["--child".to_string(), at.to_string(), end.to_string()]);
            let resume = child::drive(&setup, &args, HANG_AFTER, (at, end), stop, |s, v| {
                let _ = send.send((s, v));
            });
            at = resume.unwrap_or(end);
        }
    }
}

fn replay(o: &Options) {
    let setup = o.setup();
    let mut files = corpus_files(&o.corpus, reference::extension(o.flavor));
    files.retain(|p| !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with("slow-")));
    for p in &files {
        let src = match std::fs::read_to_string(p) {
            Ok(src) => src,
            Err(e) => usage(&format!("{}: {e}", p.display())),
        };
        if let Some(f) = check_in_child(&setup, &src, HANG_AFTER).first() {
            eprintln!("REGRESSION: corpus case {} fails again: {} {}", p.display(), f.kind, f.message);
            std::process::exit(1);
        }
    }
    if !files.is_empty() {
        println!("corpus replay: {} cases green", files.len());
    }
}

fn save(path: &Path, text: &str) {
    let written = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(path, text));
    if let Err(e) = written {
        eprintln!("cannot save {}: {e}", path.display());
    }
}

/// Write the corpus file of a group, smaller than what was generated where that keeps the failure.
fn keep(o: &Options, group: &Group, threads: usize, until: Instant) {
    let ext = reference::extension(o.flavor);
    let (seed, failure) = (group.seed, &group.failure);
    let Ok(src) = std::panic::catch_unwind(|| group.kind.generate(o.flavor, seed)) else {
        eprintln!("seed {seed}: the generator panics");
        return;
    };
    if failure.kind == "GENERATOR" {
        let path = o.corpus.join("generator").join(format!("seed-{seed}.{ext}"));
        save(&path, &src);
        eprintln!("saved {}: {}", path.display(), failure.message);
        return;
    }
    let setup = o.setup();
    if group.kind == Kind::Programs {
        let small = minimize::minimize(&setup, &src, failure, threads, until);
        let again = check_in_child(&setup, &small, HANG_AFTER);
        let small = match again.iter().any(|f| failure.reproduced_by(f)) {
            true => small,
            false => {
                eprintln!("seed {seed}: the minimized program does not fail again, keeping the whole one");
                src
            }
        };
        let path = o.corpus.join(format!("seed-{seed}.{ext}"));
        save(&path, &small);
        eprintln!("saved {} ({} lines): {} {}", path.display(), small.lines().count(), failure.kind, failure.message);
        return;
    }
    let number = failure.case.as_ref().map_or(0, |c| c.number);
    let alone = group.line.as_ref().map(|line| {
        let mut text: String = src
            .lines()
            .take_while(|l| !l.starts_with("case("))
            .flat_map(|l| [l, "\n"])
            .collect();
        text.push_str(line);
        text.push('\n');
        text
    });
    let alone = alone.filter(|text| check_in_child(&setup, text, HANG_AFTER).iter().any(|f| failure.reproduced_by(f)));
    let (path, text) = match alone {
        Some(text) => (o.corpus.join(format!("{}-seed-{seed}-case-{number}.{ext}", group.kind.name())), text),
        None => {
            eprintln!("seed {seed}: case {number} does not fail alone, keeping the whole program");
            (o.corpus.join(format!("{}-seed-{seed}-full.{ext}", group.kind.name())), src)
        }
    };
    save(&path, &text);
}

fn print_groups(found: &Found) {
    for g in &found.groups {
        let f = &g.failure;
        match &f.case {
            Some(c) => {
                println!("\n== {} | {} | {} times | seed {} case {}", f.kind, c.label, g.count, g.seed, c.number);
                if let Some(line) = &g.line {
                    println!("   {}", shortened(line));
                }
                println!("   lumen: {}", shortened(&c.lumen));
                println!("   other: {}", shortened(&c.other));
            }
            None => println!("\n== {} | {} times | seed {}\n   {}", f.kind, g.count, g.seed, shortened(&f.message)),
        }
    }
}

fn fuzz(o: Options) {
    if o.reference.is_none() {
        println!("no reference: comparing only Lumen's modes");
    }
    replay(&o);
    let deadline = o.deadline();
    let next = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let mut tally = Tally::default();
    let mut found = Found::default();
    let mut reported = 0;
    std::thread::scope(|scope| {
        let (send, receive) = mpsc::channel();
        for _ in 0..o.jobs() {
            let send = send.clone();
            let (o, next, stop) = (&o, &next, &stop);
            scope.spawn(move || work(o, next, stop, &send));
        }
        drop(send);
        loop {
            if deadline.is_some_and(|d| Instant::now() >= d) {
                stop.store(true, Ordering::Relaxed);
            }
            let (seed, verdict) = match receive.recv_timeout(Duration::from_millis(200)) {
                Ok(event) => event,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            match verdict {
                Verdict::Finished => tally.finished += 1,
                Verdict::Raised => tally.raised += 1,
                Verdict::Skipped => tally.skipped += 1,
                Verdict::SlowReference => tally.slow += 1,
                Verdict::Failed(failures) => {
                    match failures.iter().all(|f| f.kind == "GENERATOR") && !failures.is_empty() {
                        true => tally.generator += 1,
                        false => tally.failed += 1,
                    }
                    found.add(&o, seed, o.kind_of(seed), failures);
                    if found.groups.len() >= o.max_failures {
                        stop.store(true, Ordering::Relaxed);
                    }
                }
            }
            if tally.total() >= reported + 2000 {
                reported = tally.total();
                println!("{}", tally.line());
            }
        }
    });

    if !found.groups.is_empty() {
        eprintln!("saving {} failures to {}", found.groups.len(), o.corpus.display());
        let threads = o.jobs().min(minimize::MOST_THREADS);
        let next = AtomicUsize::new(0);
        // As long as the search itself took at most.
        let until = Instant::now() + Duration::from_secs(o.seconds.unwrap_or(600));
        std::thread::scope(|scope| {
            for _ in 0..(o.jobs() / threads).max(1) {
                scope.spawn(|| {
                    while let Some(group) = found.groups.get(next.fetch_add(1, Ordering::Relaxed)) {
                        keep(&o, group, threads, until);
                    }
                });
            }
        });
        print_groups(&found);
    }
    println!("done from seed {}: {}", o.seed, tally.line());
    if tally.failed > 0 || tally.generator > 0 {
        std::process::exit(1);
    }
}

/// Run the program of `seed` in this process and print what every mode does.
fn one(o: &Options, seed: u64) {
    let kind = o.kind_of(seed);
    let src = kind.generate(o.flavor, seed);
    println!("{}", src.lines().next().unwrap_or_default());
    let opaque = gen::opaque(&src);
    let mut modes = vec![Mode::Plain, Mode::Native, Mode::Sliced, Mode::Moved];
    if kind == Kind::Programs {
        modes.push(Mode::Opaque);
    }
    let checker = o.checker();
    for mode in modes {
        println!("--- {}", mode.name());
        let source = if mode == Mode::Opaque { &opaque } else { &src };
        match check::run(source, o.flavor, mode, false, 0) {
            Ok(r) => {
                print!("{}", r.output);
                println!("end: {:?} ({} ticks, {} moves{})", r.end, r.used, r.moves, if r.spent { ", spent" } else { "" });
            }
            Err(e) => println!("compile error: {e}"),
        }
    }
    if let Some((reference, scratch)) = &checker.reference {
        println!("--- reference");
        match reference.run(scratch, &src) {
            Ok(Ran::Done(r)) => {
                print!("{}{}", r.stdout, r.stderr);
                println!("end: {}", r.status);
            }
            Ok(Ran::TooSlow) => println!("too slow"),
            Err(e) => println!("{e}"),
        }
    }
    println!("--- verdict: {:?}", checker.check(&src, |_| {}));
}

pub fn usage(what: &str) -> ! {
    eprintln!("{what}");
    std::process::exit(2);
}

enum Action {
    Fuzz,
    Dump(u64),
    One(u64),
    Child(u64, u64),
    Check(String),
    Time(String),
    Speed,
    Coverage,
}

pub fn dispatch(flavor: Flavor, args: Vec<String>) {
    let mut o = Options {
        flavor,
        seed: 1,
        count: 1000,
        corpus: PathBuf::from(format!("difftest-corpus-{}", flavor.name())),
        jobs: None,
        kind: None,
        reference: None,
        max_failures: 40,
        seconds: None,
    };
    let variable = match flavor {
        Flavor::Luau => "LUMEN_REF_LUAU",
        Flavor::Lua52 => "LUMEN_REF_LUA52",
    };
    let mut path = std::env::var_os(variable).filter(|p| !p.is_empty()).map(PathBuf::from);
    let mut no_reference = false;
    let mut reference_args = String::new();
    let mut timeout = reference::TIMEOUT;
    let mut action = Action::Fuzz;
    let mut it = args.into_iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().unwrap_or_else(|| usage(&format!("{a} needs a value")));
        let number = |v: String| -> u64 { v.parse().unwrap_or_else(|_| usage(&format!("not a number: {v}"))) };
        match a.as_str() {
            "--seed" => o.seed = number(value()),
            "--count" => o.count = number(value()),
            "--corpus" => o.corpus = PathBuf::from(value()),
            "--jobs" => o.jobs = Some(number(value()).max(1) as usize),
            "--kind" => {
                let name = value();
                o.kind = match name.as_str() {
                    "all" => None,
                    _ => Some(Kind::parse(&name).unwrap_or_else(|| usage(&format!("unknown kind {name}")))),
                };
            }
            "--reference" => path = Some(PathBuf::from(value())),
            "--no-reference" => no_reference = true,
            "--reference-args" => reference_args = value(),
            "--reference-timeout" => timeout = Duration::from_secs(number(value())),
            "--max-failures" => o.max_failures = number(value()).max(1) as usize,
            "--seconds" => o.seconds = Some(number(value())),
            "--dump" => action = Action::Dump(number(value())),
            "--one" => action = Action::One(number(value())),
            "--check" => action = Action::Check(value()),
            "--time" => action = Action::Time(value()),
            "--speed" => action = Action::Speed,
            "--coverage" => action = Action::Coverage,
            "--child" => {
                let first = number(value());
                action = Action::Child(first, number(value()));
            }
            other => usage(&format!("unknown arg {other}")),
        }
    }
    o.reference = path.filter(|_| !no_reference).map(|p| Reference {
        path: reference::absolute(&p),
        args: reference_args,
        timeout,
    });
    if matches!(action, Action::Fuzz | Action::One(_) | Action::Speed | Action::Coverage) {
        if let Some(r) = &o.reference {
            if let Err(e) = r.probe(flavor) {
                usage(&format!("reference {}: {e}", r.path.display()));
            }
        }
    }
    match action {
        Action::Fuzz => fuzz(o),
        Action::Dump(seed) => print!("{}", o.kind_of(seed).generate(flavor, seed)),
        Action::One(seed) => one(&o, seed),
        Action::Child(first, end) => {
            ALLOC.set_cap(CHILD_CAP);
            let checker = o.checker();
            let mut seed = first;
            while seed != end {
                report(&checker, seed, &o.kind_of(seed).generate(flavor, seed));
                seed = seed.wrapping_add(1);
            }
        }
        Action::Check(file) => {
            ALLOC.set_cap(CHILD_CAP);
            let src = std::fs::read_to_string(&file).unwrap_or_else(|e| usage(&format!("{file}: {e}")));
            let first = src.lines().next().unwrap_or_default();
            if first.contains("flavor=") && gen::Header::parse(&src).flavor != flavor {
                usage(&format!("{file} is a program of the other flavor"));
            }
            report(&o.checker(), 0, &src);
        }
        Action::Time(file) => {
            ALLOC.set_cap(CHILD_CAP);
            speed::time_file(flavor, &file);
        }
        Action::Speed => speed::run(&o),
        Action::Coverage => coverage::run(&o),
    }
}
