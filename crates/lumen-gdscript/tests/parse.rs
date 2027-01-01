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

#[test]
fn parsed_paths_keep_their_text_after_the_source_is_dropped() {
    use lumen_gdscript::ast::{ExprKind, Member};
    let parsed = {
        let src = String::from("var a = $Child\nvar b = $Root/%Child/if\nvar π = $\"a/b\"\nvar d = %Unique\n");
        lumen_gdscript::parser::parse(&src).unwrap()
    };
    let expected = [("a", "Child", false), ("b", "Root/%Child/if", false), ("π", "a/b", false), ("d", "Unique", true)];
    assert_eq!(parsed.class.members.len(), expected.len());
    for (member, expected) in parsed.class.members.iter().zip(expected) {
        let Member::Var(var) = member else { panic!("expected variable") };
        let ExprKind::GetNode { path, unique } = &var.value.as_ref().unwrap().kind else { panic!("expected node path") };
        assert_eq!((&*var.name, &**path, *unique), expected);
    }
}

#[test]
fn sibling_scopes_release_names_and_lambdas_see_their_parents() {
    use lumen_gdscript::parser::parse;
    parse("func f(a):\n\tif a:\n\t\tvar x = 1\n\telse:\n\t\tvar x = 2\nfunc g(a):\n\tvar x = a\n\tx += 2\n").unwrap();
    let err = parse("func f(a):\n\tvar closure = func(a): return a\n").err().unwrap();
    assert_eq!((err.line, err.msg.as_str()), (2, "There is already a parameter named \"a\" declared in this scope."));
    let err = parse("func f(a):\n\ta += ;\n").err().unwrap();
    assert_eq!((err.line, err.msg.as_str()), (2, "Expected an expression after \"+=\"."));
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn nested_expressions_respect_the_hosts_stack_bounds() {
    use lumen_common::stack;
    use lumen_gdscript::parser::parse;

    std::thread::Builder::new()
        .stack_size(8 << 20)
        .spawn(|| {
            let src = format!("var n = {}1{}\n", "(".repeat(80), ")".repeat(80));
            let size = 4 * 1024;
            stack::set_thread_stack_bounds(stack::stack_pointer().saturating_sub(size), size);
            let limited = parse(&src);
            stack::set_thread_stack_bounds(0, 0);
            let err = limited.err().expect("stack bound");
            assert_eq!(err.msg, "Nesting is too deep.");
            assert_eq!(err.line, 1);
            parse(&src).unwrap();
        })
        .unwrap()
        .join()
        .unwrap();
}
