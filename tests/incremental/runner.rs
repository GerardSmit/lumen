//! Shared integration-test driver. The cases are data, so a language
//! adapter only needs to choose a grammar and describe its public trees.

use lumen_common::incremental::{Change, Document, InvalidEdit, Language, Scope, Unit};
use lumen_common::json::{parse, Value};
use std::collections::BTreeSet;
use std::fmt::Debug;
use std::ops::Range;
use std::path::Path;

// Keep the test names selectable by Cargo, including when a single
// frontend supplies more than one grammar.
macro_rules! cases {
    ($lang:ident, $run:ident $(, $arg:expr)*) => {
        mod $lang {
            fn run(group: &str) {
                super::$run(group $(, $arg)*);
            }

            #[test]
            fn edits() { run("edits"); }
            #[test]
            fn boundaries() { run("boundaries"); }
            #[test]
            fn sequences() { run("sequences"); }
            #[test]
            fn statements() { run("statements"); }
            #[test]
            fn expressions() { run("expressions"); }
            #[test]
            fn sweep() { run("sweep"); }
        }
    };
}

pub(crate) use cases;

fn list(v: &Value) -> &[Value] {
    let Value::Arr(items) = v else { panic!("expected an array, got {v:?}") };
    items
}

fn fields(v: &Value, allowed: &[&str]) {
    let Value::Obj(items) = v else { panic!("expected an object, got {v:?}") };
    let mut keys = BTreeSet::new();
    for (name, _) in items {
        assert!(allowed.contains(&name.as_str()), "unknown field {name}");
        assert!(keys.insert(name), "duplicate field {name}");
    }
}

fn string<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).map(|s| s.as_str().unwrap_or_else(|| panic!("{key} must be a string")))
}

fn required<'a>(v: &'a Value, key: &str) -> &'a str {
    string(v, key).unwrap_or_else(|| panic!("missing {key}"))
}

fn number(v: &Value, key: &str) -> usize {
    let Some(Value::Num(n)) = v.get(key) else { panic!("expected integer {key}") };
    assert!((0.0..=u32::MAX as f64).contains(n) && n.fract() == 0.0, "bad {key}: {n}");
    *n as usize
}

fn range(step: &Value, text: &str) -> Range<usize> {
    if let Some(find) = string(step, "find") {
        assert!(!find.is_empty(), "use start and end for insertions");
        assert!(step.get("start").is_none() && step.get("end").is_none(), "choose one range syntax");
        let mut matches = text.match_indices(find);
        let at = if step.get("occurrence").is_some() {
            let n = number(step, "occurrence");
            assert!(n > 0, "occurrence is one-based");
            matches.nth(n - 1)
        } else {
            let first = matches.next();
            assert!(matches.next().is_none(), "ambiguous find {find:?}, specify occurrence");
            first
        };
        let (start, _) = at.unwrap_or_else(|| panic!("could not find {find:?} in {text:?}"));
        start..start + find.len()
    } else {
        assert!(step.get("occurrence").is_none(), "occurrence requires find");
        number(step, "start")..number(step, "end")
    }
}

fn observe<L: Language>(
    doc: &Document<L>,
    describe: &impl Fn(&L::Tree) -> String,
) -> (Option<String>, Vec<(String, Range<usize>, String)>)
where
    L::Error: Debug,
{
    let error = doc.error().map(|e| format!("{e:?}"));
    if error.is_some() {
        assert!(doc.units().is_empty(), "invalid document published stale units");
    }
    let mut end = 0;
    let mut declarations = Vec::new();
    for u in doc.units() {
        let span = u.span();
        assert!(
            end <= span.start && !span.is_empty() && doc.text().get(span.clone()).is_some(),
            "overlapping or invalid unit range {span:?}"
        );
        end = span.end;
        declarations.push((u.name().to_owned(), span, describe(u.tree())));
    }
    (error, declarations)
}

fn expected<L: Language>(doc: &Document<L>, status: &str, data: &Value)
where
    L::Error: Debug,
{
    match status {
        "ok" => assert!(doc.error().is_none(), "unexpected error {:?}", doc.error()),
        "error" => assert!(doc.error().is_some(), "expected a syntax error in {:?}", doc.text()),
        _ => panic!("unknown status {status:?}"),
    }
    if let Some(names) = data.get("units") {
        let wanted = list(names).iter().map(|n| n.as_str().expect("unit name")).collect::<Vec<_>>();
        let got = doc.units().iter().map(Unit::name).collect::<Vec<_>>();
        assert_eq!(got, wanted, "unit names");
    }
}

// Keep the last valid handles across a temporary parse error. On repair
// the runner can verify reuse of the original siblings by pointer identity.
fn check_change<T>(
    path: &str,
    step: &Value,
    change: Change,
    units: &[Unit<T>],
    previous: &[Unit<T>],
    before: &str,
    text: &str,
    valid: bool,
) {
    let actual = match change.scope {
        Scope::Unit(i) => {
            assert!(valid && i < units.len(), "{path}: missing changed unit {i}");
            assert_eq!(units.len(), previous.len(), "{path}: local parse changed the unit count");
            assert_eq!(change.reused, units.len() - 1, "{path}: reuse count");
            assert_eq!(change.reparsed_bytes, units[i].span().len(), "{path}: local byte count");
            for (j, (new, old)) in units.iter().zip(previous).enumerate() {
                assert_eq!(new.name(), old.name(), "{path}: changed binding {j}");
                assert_eq!(new.same_tree(old), i != j, "{path}: tree identity at {j}, edited {i}");
                if j != i {
                    assert_eq!(&text[new.span()], &before[old.span()], "{path}: changed sibling {j}");
                }
            }
            "unit"
        }
        Scope::File => {
            assert_eq!(change.reparsed_bytes, text.len(), "{path}: file byte count");
            assert_eq!(change.reused, 0, "{path}: full parse reuse count");
            "file"
        }
        Scope::Unchanged => {
            assert_eq!(change.reparsed_bytes, 0, "{path}: no-op byte count");
            assert_eq!(change.reused, units.len(), "{path}: no-op reuse count");
            if valid {
                assert_eq!(previous.len(), units.len());
                assert!(
                    units.iter().zip(previous).all(|(a, b)| a.same_tree(b)),
                    "{path}: no-op replaced a tree"
                );
            }
            "unchanged"
        }
    };
    let scope = string(step, "scope");
    let want = if path == "snapshot" { string(step, "snapshot_scope").or(scope) } else { scope };
    if let Some(want) = want {
        assert_eq!(actual, want, "{path}: wrong scope");
    }
    if let Some(name) = string(step, "target") {
        let Scope::Unit(index) = change.scope else { panic!("{path}: expected local change to {name:?}") };
        assert_eq!(units[index].name(), name, "{path}: changed unit");
    }
    if step.get("reused").is_some() {
        assert_eq!(change.reused, number(step, "reused"), "{path}: expected reuse");
    }
}

// Keep independent range and snapshot histories, including through errors.
// Only the third parser starts over on every revision.
struct Revisions<L: Language> {
    text: String,
    saved: String,
    exact: Document<L>,
    snapshot: Document<L>,
    previous: Vec<Unit<L::Tree>>,
    other: Vec<Unit<L::Tree>>,
}

impl<L: Language> Revisions<L>
where
    L::Error: Debug,
{
    fn new(case: &Value, make: &impl Fn() -> L, describe: &impl Fn(&L::Tree) -> String) -> Self {
        let source = required(case, "source");
        let exact = Document::new(make(), source);
        let snapshot = Document::new(make(), source);
        expected(&exact, string(case, "initial").unwrap_or("ok"), case);
        assert_eq!(observe(&exact, describe), observe(&snapshot, describe));
        Self {
            text: source.to_owned(),
            saved: source.to_owned(),
            previous: exact.units().to_vec(),
            other: snapshot.units().to_vec(),
            exact,
            snapshot,
        }
    }

    fn reject(&mut self, at: Range<usize>, replace: &str, describe: &impl Fn(&L::Tree) -> String) {
        assert!(self.text.get(at.clone()).is_none(), "valid byte range {at:?}");
        let old = self.exact.units().to_vec();
        assert_eq!(self.exact.edit(at, replace), Err(InvalidEdit));
        assert_eq!(self.exact.text(), self.text);
        assert_eq!(observe(&self.exact, describe), observe(&self.snapshot, describe));
        assert!(
            old.iter().zip(self.exact.units()).all(|(a, b)| a.same_tree(b)),
            "invalid range replaced syntax"
        );
    }

    fn apply(
        &mut self,
        at: Range<usize>,
        replace: &str,
        step: &Value,
        make: &impl Fn() -> L,
        describe: &impl Fn(&L::Tree) -> String,
    ) {
        let noop = self.text.get(at.clone()).expect("invalid UTF-8 byte range") == replace;
        self.text.replace_range(at.clone(), replace);
        let delta = self.exact.edit(at.clone(), replace).expect("range should be valid");
        let update = self.snapshot.update(&self.text);
        let fresh = Document::new(make(), self.text.as_str());
        if let Some(status) = string(step, "status") {
            expected(&fresh, status, step);
        }
        let full = observe(&fresh, describe);
        for (path, doc, change, old) in [
            ("range", &self.exact, delta, &mut self.previous),
            ("snapshot", &self.snapshot, update, &mut self.other),
        ] {
            assert_eq!(doc.text(), self.text, "{path}: wrong text");
            assert_eq!(
                observe(doc, describe), full,
                "{path}: differs from fresh parse after {at:?} -> {replace:?} ({change:?}) in {:?}",
                self.text
            );
            assert_eq!(change.scope == Scope::Unchanged, noop, "{path}: no-op detection");
            check_change(path, step, change, doc.units(), old, &self.saved, &self.text, doc.error().is_none());
            if doc.error().is_none() {
                *old = doc.units().to_vec();
            }
        }
        if fresh.error().is_none() {
            self.saved.clone_from(&self.text);
        }
    }
}

fn replay<L: Language>(
    case: &Value,
    make: impl Fn() -> L,
    describe: &impl Fn(&L::Tree) -> String,
    current: &mut usize,
) -> usize
where
    L::Error: Debug,
{
    let mut docs = Revisions::new(case, &make, describe);
    let steps = list(case.get("steps").expect("missing steps"));
    assert!(!steps.is_empty(), "empty case");
    for (i, step) in steps.iter().enumerate() {
        *current = i + 1;
        let status = required(step, "status");
        let replace = required(step, "replace");
        if status == "invalid" {
            fields(step, &["start", "end", "replace", "status"]);
            docs.reject(range(step, &docs.text), replace, describe);
        } else {
            fields(
                step,
                &[
                    "find", "occurrence", "start", "end", "replace", "status",
                    "scope", "snapshot_scope", "target", "reused", "units",
                ],
            );
            docs.apply(range(step, &docs.text), replace, step, &make, describe);
        }
    }
    steps.len()
}

// Try the same small alphabet at every UTF-8 boundary of every
// seed. Undo immediately on the same document, even after a syntax error.
// Unlike the handwritten sequences, a fresh parse decides validity here.
fn sweep<L: Language>(
    case: &Value,
    make: impl Fn() -> L,
    describe: &impl Fn(&L::Tree) -> String,
    current: &mut usize,
) -> usize
where
    L::Error: Debug,
{
    let source = required(case, "source");
    let mut docs = Revisions::new(case, &make, describe);
    for range in [source.len() + 1..source.len() + 1, 0..usize::MAX, source.len() + 1..source.len()] {
        *current += 1;
        docs.reject(range, "x", describe);
    }
    for start in 0..=source.len() {
        if !source.is_char_boundary(start) {
            for range in [start..start, 0..start, start..source.len()] {
                *current += 1;
                docs.reject(range, "x", describe);
            }
            continue;
        }
        let mut pair = |end: usize, replace: &str| {
            *current += 1;
            docs.apply(start..end, replace, &Value::Null, &make, describe);
            *current += 1;
            docs.apply(start..start + replace.len(), &source[start..end], &Value::Null, &make, describe);
            assert_eq!(docs.text, source, "undo failed at {start}");
        };
        for insert in [" ", "\n", "x", "'", "(", "}", ";", "/", "𐐀"] {
            pair(start, insert);
        }
        if let Some(ch) = source[start..].chars().next() {
            let end = start + ch.len_utf8();
            pair(end, "");
            pair(end, "a");
        }
    }
    *current
}

// Insert a complete statement at one indented marker, preserving indentation
// on every subsequent line for languages that use it as syntax.
fn wrap(template: &str, body: &str) -> String {
    let (before, after) = template.split_once("$body").expect("missing $body");
    assert!(!after.contains("$body"), "duplicate $body");
    let indent = before.rsplit('\n').next().unwrap();
    assert!(indent.trim().is_empty(), "$body needs its own line");
    let inner = body.replace('\n', &format!("\n{indent}"));
    format!("{before}{inner}{after}")
}

fn expand(case: &Value) -> Vec<Value> {
    let Some(nest) = case.get("nest") else { return vec![case.clone()] };
    fields(nest, &["statement", "if", "else", "for", "while"]);
    let mut contexts = vec![(String::new(), required(nest, "statement").to_owned())];
    for depth in (1..=3).rev() {
        let mut next = Vec::new();
        for kind in ["if", "else", "for", "while"] {
            let template = required(nest, kind).replace("$depth", &depth.to_string());
            for (suffix, body) in &contexts {
                next.push((format!(" {kind}{suffix}"), wrap(&template, body)));
            }
        }
        contexts = next;
    }
    contexts.into_iter().map(|(suffix, body)| {
        let Value::Obj(mut data) = case.clone() else { unreachable!() };
        data.retain(|(k, _)| k != "nest");
        for (k, v) in &mut data {
            match k.as_str() {
                "name" => *v = Value::Str(format!("{}{suffix}", required(case, k))),
                "source" => *v = Value::Str(wrap(required(case, k), &body)),
                _ => {}
            }
        }
        Value::Obj(data)
    }).collect()
}

pub fn suite<L: Language>(
    language: &str,
    group: &str,
    grammar: impl Fn(Option<&str>) -> L,
    describe: impl Fn(&L::Tree) -> String,
) where
    L::Error: Debug,
{
    let mut total = 0;
    let mut count = 0;
    let mut failures = Vec::new();
    let groups = ["edits", "boundaries", "sequences", "statements", "expressions"];
    assert!(group == "sweep" || groups.contains(&group), "unknown suite {group:?}");
    for data_group in groups {
        if group != "sweep" && group != data_group {
            continue;
        }
        let file = format!("{language}/{data_group}.json");
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/incremental").join(&file);
        let data = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let values = parse(&data).unwrap_or_else(|e| panic!("{file}: {e:?}"));
        let cases: Vec<_> = list(&values).iter().flat_map(expand).collect();
        assert!(!cases.is_empty(), "{file}: empty suite");
        let mut names = BTreeSet::new();
        count += cases.len();
        for case in &cases {
            fields(case, &["name", "mode", "source", "initial", "units", "steps", "covers"]);
            let name = required(case, "name");
            assert!(!name.trim().is_empty() && names.insert(name), "{file}: duplicate or empty name {name:?}");
            if let Some(labels) = case.get("covers") {
                let mut tags = BTreeSet::new();
                for label in list(labels) {
                    let tag = label.as_str().expect("coverage label");
                    assert!(!tag.trim().is_empty() && tags.insert(tag), "{file} {name:?}: bad label {tag:?}");
                }
                assert!(!tags.is_empty(), "{file} {name:?}: missing coverage");
            } else {
                assert!(
                    !matches!(data_group, "statements" | "expressions"),
                    "{file} {name:?}: name the features exercised by these edits"
                );
            }
            let mut step = 0;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let make = || grammar(string(case, "mode"));
                if group == "sweep" {
                    sweep(case, make, &describe, &mut step)
                } else {
                    replay(case, make, &describe, &mut step)
                }
            }));
            match result {
                Ok(steps) => total += steps,
                Err(e) => {
                    let why = e
                        .downcast_ref::<String>()
                        .map(String::as_str)
                        .or_else(|| e.downcast_ref::<&str>().copied())
                        .unwrap_or("panic");
                    failures.push(format!("{file} {name:?}, step {step}: {why}"));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{} case failures\n{}", failures.len(), failures.join("\n"));
    println!("{language}/{group}: {count} cases, {total} steps");
}
