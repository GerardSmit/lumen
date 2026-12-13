//! Every vendored conformance script that Godot's parser accepts parses here, and every script
//! of `parser/errors` with a parser error is rejected with Godot's message.

use std::path::{Path, PathBuf};

fn scripts(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            scripts(&p, out);
        } else if p.extension().is_some_and(|e| e == "gd") {
            out.push(p);
        }
    }
}

#[test]
fn conformance_scripts_parse() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/conformance");
    let mut all = Vec::new();
    scripts(&root, &mut all);
    let mut bad = Vec::new();
    for p in &all {
        if std::env::var_os("PARSE_TRACE").is_some() {
            eprintln!("{}", p.display());
        }
        let src = std::fs::read_to_string(p).unwrap();
        let out = std::fs::read_to_string(p.with_extension("out")).unwrap_or_default();
        let expect_err = out.starts_with("GDTEST_PARSER_ERROR");
        let r = lumen_gdscript::parser::parse(&src);
        let name = p.strip_prefix(&root).unwrap().display().to_string();
        match (&r, expect_err) {
            (Ok(_), false) => {}
            (Err(e), true) => {
                let want = out.lines().nth(1).unwrap_or("");
                if e.msg != want {
                    bad.push(format!("{name}: message {:?}, expected {want:?}", e.msg));
                }
            }
            (Ok(_), true) => bad.push(format!("{name}: parsed, expected a parser error")),
            (Err(e), false) => bad.push(format!("{name}:{}: {}", e.line, e.msg)),
        }
    }
    if !bad.is_empty() {
        panic!("{} of {} scripts:\n{}", bad.len(), all.len(), bad.join("\n"));
    }
}

#[test]
fn parse_one() {
    if let Some(p) = std::env::var_os("PARSE_FILE") {
        let src = std::fs::read_to_string(p).unwrap();
        match lumen_gdscript::parser::parse(&src) {
            Ok(_) => eprintln!("OK"),
            Err(e) => eprintln!("{}: {}", e.line, e.msg),
        }
    }
}
