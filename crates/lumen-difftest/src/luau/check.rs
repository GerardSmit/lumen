//! One program: Lumen's modes and the reference, and how their outputs are compared.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::rc::Rc;

use lumen_common::image::saved::StateError;
use lumen_common::limits::{TickBudget, WhenSpent};
use lumen_luau::{Progress, Runtime, Script, Value};

use super::reference::{self, Ran, Reference, Scratch};
use super::{accepted::accepted, calls, gen, syntax, Flavor};

pub const TICKS: u64 = 20_000_000;
const MOST_REFILLS: u64 = 200_000;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Programs,
    Calls,
    Syntax,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Programs => "programs",
            Kind::Calls => "calls",
            Kind::Syntax => "syntax",
        }
    }

    pub fn parse(name: &str) -> Option<Kind> {
        [Kind::Programs, Kind::Calls, Kind::Syntax].into_iter().find(|k| k.name() == name)
    }

    /// The kind of `seed` when all kinds are run.
    pub fn of_seed(seed: u64) -> Kind {
        match seed % 10 {
            0..=5 => Kind::Programs,
            6..=8 => Kind::Calls,
            _ => Kind::Syntax,
        }
    }

    pub fn of_source(src: &str) -> Kind {
        let first = src.lines().next().unwrap_or_default();
        first
            .split_whitespace()
            .find_map(|w| w.strip_prefix("kind="))
            .and_then(Kind::parse)
            .unwrap_or(Kind::Programs)
    }

    pub fn generate(self, flavor: Flavor, seed: u64) -> String {
        match self {
            Kind::Programs => gen::generate(flavor, seed),
            Kind::Calls => calls::generate(flavor, seed),
            Kind::Syntax => syntax::generate(flavor, seed),
        }
    }
}

/// What a line program's case did.
#[derive(Clone, Debug, Default)]
pub struct Case {
    pub number: u64,
    pub label: String,
    pub lumen: String,
    pub other: String,
}

#[derive(Clone, Debug)]
pub struct Failure {
    /// `COMPILE`, `GENERATOR`, `DIFF mode/mode`, `CALL mode/mode`, `SYNTAX mode/mode`, `HANG` or
    /// `CRASH`.
    pub kind: String,
    pub message: String,
    pub case: Option<Case>,
}

impl Failure {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Failure {
        Failure {
            kind: kind.into(),
            message: message.into(),
            case: None,
        }
    }

    /// What makes two failures the same one.
    pub fn key(&self) -> String {
        match &self.case {
            Some(c) => {
                let errs = |s: &str| s.starts_with("error:") || s.starts_with("compile error") || s.starts_with("missing");
                let shape = match (errs(&c.lumen), errs(&c.other)) {
                    (false, false) => "both ok",
                    (true, false) => "only the first errs",
                    (false, true) => "only the second errs",
                    (true, true) => "both err differently",
                };
                format!("{} {} ({shape})", self.kind, plain_words(&c.label))
            }
            None => format!("{} {}", self.kind, plain_words(self.message.lines().next().unwrap_or_default())),
        }
    }

    pub fn reproduced_by(&self, other: &Failure) -> bool {
        match self.kind.starts_with("DIFF") || self.case.is_some() {
            true => self.kind == other.kind && self.message.contains("[!! ") == other.message.contains("[!! "),
            false => self.key() == other.key(),
        }
    }
}

#[derive(Debug)]
pub enum Verdict {
    /// All modes ran to the end and agree.
    Finished,
    /// All modes raised an error and agree.
    Raised,
    /// The plain run spent its ticks.
    Skipped,
    /// The reference did not end in time.
    SlowReference,
    Failed(Vec<Failure>),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Plain,
    Native,
    Sliced,
    /// As sliced, and between turns it is saved to go on in another runtime.
    Moved,
    Opaque,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::Plain => "plain",
            Mode::Native => "native",
            Mode::Sliced => "sliced",
            Mode::Moved => "moved",
            Mode::Opaque => "opaque",
        }
    }

    fn in_turns(self) -> bool {
        matches!(self, Mode::Sliced | Mode::Moved)
    }
}

#[derive(Debug)]
pub struct Outcome {
    pub output: String,
    /// The returned values, or the error that ended the program.
    pub end: Result<String, String>,
    pub spent: bool,
    pub used: u64,
    /// How often it went on in another runtime.
    pub moves: usize,
}

/// `text` without digits and without what stands between quotes.
fn plain_words(text: &str) -> String {
    unquoted(text).chars().filter(|c| !c.is_ascii_digit()).collect()
}

/// `text` without what stands between quotes.
fn unquoted(text: &str) -> String {
    let mut out = String::new();
    let mut quote = None;
    for c in text.chars() {
        match quote {
            Some(q) if c == q => {
                quote = None;
                out.push(c);
            }
            Some(_) if c != '\n' => {}
            _ => {
                if c == '\'' || c == '"' {
                    quote = Some(c);
                }
                out.push(c);
            }
        }
    }
    out
}

/// The length of the `LINE: ` that `after`, the text behind `test:`, starts with.
fn position_len(after: &str) -> Option<usize> {
    let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    (digits > 0 && after[digits..].starts_with(": ")).then_some(digits + 2)
}

/// `text` without the `test:LINE: ` positions.
pub fn unpositioned(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(at) = rest.find("test:") {
        out.push_str(&rest[..at]);
        let after = &rest[at + 5..];
        match position_len(after) {
            Some(n) => rest = &after[n..],
            None => {
                out.push_str("test:");
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

/// `text` with every stretch from `open` to `close` replaced by what `with` makes of its inside.
fn replace_marked(text: &str, open: &str, close: &str, with: impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(start) = rest.find(open) {
        let inside = &rest[start + open.len()..];
        let Some(len) = inside.find(close) else { break };
        out.push_str(&rest[..start]);
        out.push_str(&with(&inside[..len]));
        rest = &inside[len + close.len()..];
    }
    out.push_str(rest);
    out
}

/// `text` with the two limits of endless recursion as one: calls out of natives are counted anew after a
/// pause, so a script that ran in turns can reach the other limit first.
fn one_overflow(text: &str) -> String {
    const NATIVE: &str = "C stack overflow";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(NATIVE) {
        let before = &rest[..at];
        let line = before.strip_suffix(": ").map(|b| b.trim_end_matches(|c: char| c.is_ascii_digit()));
        out.push_str(line.and_then(|b| b.strip_suffix("test:")).unwrap_or(before));
        out.push_str(&NATIVE[2..]);
        rest = &rest[at + NATIVE.len()..];
    }
    out + rest
}

/// An outcome as Lumen's modes are compared. Caught errors are printed between `\x01` and
/// `\x02`; with `any_error`, one error is as good as another.
fn comparable(o: &Outcome, any_error: bool) -> String {
    let message = |m: &str| if any_error { "error".to_string() } else { m.to_string() };
    let output = reference::normalise(&o.output);
    let text = replace_marked(&output, "\u{1}", "\u{2}", |m| format!("caught: {}", message(m)));
    match &o.end {
        Ok(values) => format!("{text}=> {}", reference::normalise(values)),
        Err(e) => format!("{text}!! {}", message(&reference::normalise(e))),
    }
}

pub fn difference(a: &str, b: &str) -> String {
    let (mut left, mut right) = (a.lines(), b.lines());
    loop {
        match (left.next(), right.next()) {
            (Some(x), Some(y)) if x == y => {}
            (None, None) => return "the line ends differ".into(),
            (x, y) => {
                let short = |l: Option<&str>| l.unwrap_or("<nothing>").chars().take(100).collect::<String>();
                return format!("[{}] against [{}]", short(x), short(y));
            }
        }
    }
}

/// The lines of `theirs`, those that C wrote with needless zeros as in `mine`.
fn without_padding(mine: &str, theirs: &str) -> String {
    let mut out = String::with_capacity(theirs.len());
    let mut own = mine.split_inclusive('\n');
    for line in theirs.split_inclusive('\n') {
        let own = own.next().unwrap_or_default();
        out.push_str(if own == reference::unpadded(line) { own } else { line });
    }
    out
}

/// Lumen's plain run and the reference's, each in the form in which they must be equal.
fn against_reference(flavor: Flavor, lumen: &Outcome, stdout: &str, error: Option<&str>) -> (String, String) {
    let form = |text: &str| {
        let text = reference::normalise(text);
        match flavor {
            Flavor::Luau => text,
            Flavor::Lua52 => replace_marked(&text, "\u{1}", "\u{2}", |_| "error".into()),
        }
    };
    let mine = lumen.end.as_ref().err().map(|e| {
        let e = reference::normalise(e);
        e.lines().next().unwrap_or_default().to_string()
    });
    // Lua words its errors its own way, and Luau's program says nothing for a value that is no
    // string.
    let messages = flavor == Flavor::Luau && error.is_some_and(|e| !e.is_empty());
    let end = |e: Option<&str>| match e {
        Some(m) if messages => format!("!! {m}"),
        Some(_) => "!! error".into(),
        None => "=> ended".into(),
    };
    let (mine, theirs) = (
        format!("{}{}", form(&lumen.output), end(mine.as_deref())),
        format!("{}{}", form(stdout), end(error)),
    );
    let theirs = without_padding(&mine, &theirs);
    (mine, theirs)
}

/// A case's outcome as two runs of it are compared. The programs mark the messages the engine
/// made, and print their own without position for Lua.
fn case_outcome(flavor: Flavor, outcome: &str) -> String {
    let text = reference::normalise(outcome);
    match flavor {
        Flavor::Luau => text,
        Flavor::Lua52 => replace_marked(&text, "\u{1}", "\u{2}", |_| "error".into()),
    }
}

/// The printed cases, by number: label and outcome.
fn cases(output: &str) -> (BTreeMap<u64, (&str, &str)>, Vec<&str>) {
    let mut cases = BTreeMap::new();
    let mut other = Vec::new();
    for line in output.lines() {
        let mut fields = line.splitn(3, '\t');
        match (fields.next().and_then(|n| n.parse().ok()), fields.next(), fields.next()) {
            (Some(n), Some(label), Some(outcome)) => {
                // A case that is printed twice went on where it had been before.
                if cases.insert(n, (label, outcome)).is_some() {
                    other.push(line);
                }
            }
            _ => other.push(line),
        }
    }
    (cases, other)
}

/// The number and label of the case that a source line is.
pub fn case_of_line(line: &str) -> Option<(u64, String)> {
    let rest = line.strip_prefix("case(")?;
    let (number, rest) = rest.split_once(',')?;
    let rest = rest.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some((number.trim().parse().ok()?, rest[..end].to_string()))
}

/// What one side of a comparison did: its output and how it ended, if not well.
struct Side<'a> {
    output: &'a str,
    error: Option<String>,
}

/// `src` is given when the second side is the reference, from which some things may differ.
fn compare_cases(flavor: Flavor, kind: &str, src: Option<&str>, first: Side, second: Side) -> Vec<Failure> {
    let (a, a_other) = cases(first.output);
    let (b, b_other) = cases(second.output);
    let mut numbers: Vec<u64> = a.keys().chain(b.keys()).copied().collect();
    numbers.sort_unstable();
    numbers.dedup();
    let missing = |error: &Option<String>| format!("missing: {}", error.as_deref().unwrap_or("the line was not printed"));
    let failure = |number, label: &str, lumen: String, other: String| Failure {
        kind: kind.to_string(),
        message: difference(&lumen, &other),
        case: Some(Case {
            number,
            label: label.to_string(),
            lumen,
            other,
        }),
    };
    let mut found = Vec::new();
    let (mut a_ended, mut b_ended) = (false, false);
    for n in numbers {
        match (a.get(&n), b.get(&n)) {
            (Some(&(label, x)), Some(&(other_label, y))) => {
                let same = label == other_label && case_outcome(flavor, x) == case_outcome(flavor, y);
                let may_differ = || {
                    let line = src.and_then(|s| s.lines().find(|l| case_of_line(l).is_some_and(|(of, _)| of == n)));
                    line.is_some_and(|line| accepted(flavor, label, line, x, y))
                };
                if !same && !may_differ() {
                    found.push(failure(n, label, reference::normalise(x), reference::normalise(y)));
                }
            }
            (Some(&(label, x)), None) if !b_ended => {
                b_ended = true;
                found.push(failure(n, label, reference::normalise(x), missing(&second.error)));
            }
            (None, Some(&(label, y))) if !a_ended => {
                a_ended = true;
                found.push(failure(n, label, missing(&first.error), reference::normalise(y)));
            }
            _ => {}
        }
    }
    let normal = |lines: &[&str]| lines.iter().map(|l| case_outcome(flavor, l)).collect::<Vec<_>>().join("\n");
    let (x, y) = (normal(&a_other), normal(&b_other));
    if found.is_empty() && x != y {
        found.push(failure(0, "(other output)", x, y));
    }
    found
}

fn render(v: &Value) -> String {
    match v {
        Value::Nil => "nil".into(),
        Value::Bool(b) => b.to_string(),
        Value::Num(n) if n.is_nan() => "nan".into(),
        Value::Num(n) => lumen_luau::number::num_to_string(*n),
        Value::Str(s) => String::from_utf8_lossy(s.as_bytes()).into_owned(),
        v => v.type_name().into(),
    }
}

pub fn runtime(flavor: Flavor) -> Runtime {
    let mut rt = Runtime::new();
    if flavor == Flavor::Lua52 {
        rt.open_lua();
    }
    rt
}

/// Compile `src`, running nothing.
fn compile(src: &str, flavor: Flavor) -> Result<(), String> {
    let mut rt = runtime(flavor);
    rt.compile_proto(src.as_bytes(), "=test").map(|_| ()).map_err(|e| e.message())
}

/// The paused `script` of `rt` in another runtime that `start` makes.
fn moved(rt: &mut Runtime, script: &Script, start: &impl Fn() -> Runtime) -> Result<(Script, Runtime), StateError> {
    let state = rt.save_state(&[script.thread()])?;
    let mut there = start();
    let held = there.restore_state(&state)?;
    Ok((Script::of_thread(&held[0]).ok_or("it is no script there")?, there))
}

/// Run `src`; `Err` is a compile error. With `progress`, the number of every case line printed
/// is reported on the output as `@C number`. `ticks` is about what it will take.
pub fn run(src: &str, flavor: Flavor, mode: Mode, progress: bool, ticks: u64) -> Result<Outcome, String> {
    let slice = gen::Header::parse(src).slice.max(1).max(ticks / (MOST_REFILLS / 2));
    let printed = Rc::new(RefCell::new(Vec::new()));
    let line_start = Rc::new(Cell::new(0));
    let in_turns = mode.in_turns();
    let budget = match in_turns {
        true => TickBudget::new(slice, WhenSpent::Pause),
        false => TickBudget::new(TICKS, WhenSpent::Fail),
    };
    let start = || {
        let mut rt = runtime(flavor);
        let (sink, line_start) = (printed.clone(), line_start.clone());
        rt.output = Box::new(move |b| {
            let mut all = sink.borrow_mut();
            all.extend_from_slice(b);
            if !progress {
                return;
            }
            while let Some(len) = all[line_start.get()..].iter().position(|&c| c == b'\n') {
                let line = &all[line_start.get()..line_start.get() + len];
                let digits = line.iter().take_while(|c| c.is_ascii_digit()).count();
                if digits > 0 && line.get(digits) == Some(&b'\t') {
                    println!("@C {}", String::from_utf8_lossy(&line[..digits]));
                }
                line_start.set(line_start.get() + len + 1);
            }
        });
        rt.native_all = mode == Mode::Native;
        rt.set_tick_budget(Some(budget.clone()));
        rt
    };
    // Declared first, so that it is dropped after the values that live in it.
    let mut rt = start();
    let mut moves = 0;
    let main = rt.load(src.as_bytes(), "=test").map_err(|e| e.message())?;
    // The program of real Luau runs a script as a coroutine, that of Lua on the main thread.
    let result = if in_turns || flavor == Flavor::Luau {
        let mut script = Script::new(main);
        let mut refills = 0;
        loop {
            match script.resume(&mut rt, &[]) {
                Ok(Progress::Paused) if in_turns && refills < MOST_REFILLS => {
                    refills += 1;
                    budget.refill(slice);
                    // Rarer and rarer, as it takes longer the more there is.
                    if mode == Mode::Moved && refills % (1 + refills / 16) == 0 {
                        match moved(&mut rt, &script, &start) {
                            Ok(there) => {
                                (script, rt) = there;
                                moves += 1;
                            }
                            Err(e) => break Err(format!("cannot be moved: {e}")),
                        }
                    }
                }
                Ok(Progress::Paused) => break Err("out of refills".to_string()),
                Ok(Progress::Yielded(_)) => break Err("thread yielded unexpectedly".to_string()),
                Ok(Progress::Finished(values)) => break Ok(values),
                Err(e) => break Err(e.message()),
            }
        }
    } else {
        rt.run_main(main, &[]).map_err(|e| e.message())
    };
    let end = result.map(|values| values.iter().map(render).collect::<Vec<_>>().join(", "));
    let output = String::from_utf8_lossy(&printed.borrow()).into_owned();
    Ok(Outcome {
        output,
        end,
        spent: !in_turns && budget.is_spent(),
        used: budget.used(),
        moves,
    })
}

/// What programs are checked with.
pub struct Checker {
    pub flavor: Flavor,
    pub reference: Option<(Reference, Scratch)>,
}

enum Referred {
    /// No reference.
    None,
    Slow,
    Broken(Failure),
    Ran(String, Option<String>),
}

impl Checker {
    fn refer(&self, src: &str, stage: &mut impl FnMut(&str)) -> Referred {
        let Some((reference, scratch)) = &self.reference else {
            return Referred::None;
        };
        stage("reference");
        let run = match reference.run(scratch, src) {
            Ok(Ran::Done(run)) => run,
            Ok(Ran::TooSlow) => return Referred::Slow,
            Err(e) => return Referred::Broken(Failure::new("GENERATOR", format!("the reference did not start: {e}"))),
        };
        if !run.exited {
            return Referred::Broken(Failure::new("REFERENCE", run.status));
        }
        if let Some(message) = reference::compile_error(self.flavor, reference, &run) {
            return Referred::Broken(Failure::new("GENERATOR", message));
        }
        let error = (!run.success).then(|| reference::error_line(self.flavor, reference, &run));
        Referred::Ran(run.stdout, error)
    }

    /// Check one program. `stage` hears what is about to happen.
    pub fn check(&self, src: &str, mut stage: impl FnMut(&str)) -> Verdict {
        let flavor = self.flavor;
        let kind = Kind::of_source(src);
        let lines = kind != Kind::Programs;
        let family = match kind {
            Kind::Programs => "DIFF",
            Kind::Calls => "CALL",
            Kind::Syntax => "SYNTAX",
        };
        let failed = |f| Verdict::Failed(vec![f]);
        stage("compile");
        let plain = compile(src, flavor).and_then(|()| {
            stage(Mode::Plain.name());
            run(src, flavor, Mode::Plain, lines, 0)
        });
        let plain = match plain {
            Ok(o) => o,
            Err(e) => {
                return match self.refer(src, &mut stage) {
                    Referred::Broken(f) => failed(f),
                    _ if !lines => failed(Failure::new("COMPILE", unpositioned(&e))),
                    referred => Verdict::Failed(vec![compile_case(src, family, &e, referred)]),
                }
            }
        };
        if plain.spent {
            return Verdict::Skipped;
        }
        let mut found = Vec::new();
        let mut slow = false;
        match self.refer(src, &mut stage) {
            Referred::None => {}
            Referred::Slow => slow = true,
            Referred::Broken(f) => return failed(f),
            Referred::Ran(stdout, error) => {
                if lines {
                    let mine = Side {
                        output: &plain.output,
                        error: plain.end.as_ref().err().cloned(),
                    };
                    let theirs = Side { output: &stdout, error };
                    found = compare_cases(flavor, &format!("{family} reference/plain"), Some(src), mine, theirs);
                } else {
                    let (a, b) = against_reference(flavor, &plain, &stdout, error.as_deref());
                    if a != b {
                        return failed(Failure::new("DIFF reference/plain", difference(&a, &b)));
                    }
                }
            }
        }
        let opaque = (!lines).then(|| gen::opaque(src));
        let mut modes = vec![(Mode::Native, src), (Mode::Sliced, src), (Mode::Moved, src)];
        modes.extend(opaque.as_deref().map(|o| (Mode::Opaque, o)));
        for (mode, source) in modes {
            stage(mode.name());
            let kind = format!("{family} plain/{}", mode.name());
            let other = match run(source, flavor, mode, lines, plain.used) {
                Ok(o) => o,
                Err(e) => return failed(Failure::new("COMPILE", format!("{}: {}", mode.name(), unpositioned(&e)))),
            };
            // The modes count ticks a little differently, which matters only near the budget.
            if other.spent && plain.used > TICKS / 2 {
                continue;
            }
            let in_turns = mode.in_turns();
            if lines {
                let side = |o: &Outcome| o.end.as_ref().err().map(|e| if in_turns { one_overflow(e) } else { e.clone() });
                let outputs = [&plain, &other].map(|o| if in_turns { one_overflow(&o.output) } else { o.output.clone() });
                let first = Side {
                    output: &outputs[0],
                    error: side(&plain),
                };
                let second = Side {
                    output: &outputs[1],
                    error: side(&other),
                };
                // Between Lumen's own modes even the engine's messages must be equal.
                found.extend(compare_cases(Flavor::Luau, &kind, None, first, second));
            } else {
                let any_error = mode == Mode::Opaque;
                let (mut a, mut b) = (comparable(&plain, any_error), comparable(&other, any_error));
                if in_turns {
                    (a, b) = (one_overflow(&a), one_overflow(&b));
                }
                if a != b {
                    return failed(Failure::new(kind, difference(&a, &b)));
                }
            }
        }
        match (found.is_empty(), slow, plain.end) {
            (false, ..) => Verdict::Failed(found),
            (true, true, _) => Verdict::SlowReference,
            (true, false, Ok(_)) => Verdict::Finished,
            (true, false, Err(_)) => Verdict::Raised,
        }
    }
}

/// The failure of a line program that Lumen does not compile: that of the case on the line the
/// error names, or of the first one.
fn compile_case(src: &str, family: &str, error: &str, referred: Referred) -> Failure {
    let line = error
        .strip_prefix("test:")
        .and_then(|r| r.split(':').next())
        .and_then(|n| n.parse::<usize>().ok());
    let (number, label) = line
        .and_then(|n| src.lines().nth(n.checked_sub(1)?))
        .and_then(case_of_line)
        .or_else(|| src.lines().find_map(case_of_line))
        .unwrap_or_default();
    let (mode, other) = match referred {
        Referred::Ran(..) => ("reference/plain", "compiles".to_string()),
        _ => ("plain/compile", "expected to compile".to_string()),
    };
    Failure {
        kind: format!("{family} {mode}"),
        message: unpositioned(error),
        case: Some(Case {
            number,
            label,
            lumen: format!("compile error: {error}"),
            other,
        }),
    }
}
