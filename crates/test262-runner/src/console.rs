//! Extract complete sets of simple numeric assertions from real Test262 files.
//! This is an AOT operator test, not a Test262 conformance result. The host
//! parses the source but never computes the operator under test. The console
//! calls Lumen's compiled operator with the file's inputs and checks its result.
//! A file with even one unsupported statement is skipped as a whole.

use crate::Frontmatter;
use lumen_common::json::json_string;
use lumen_js::bench_api::{parse_script, ArrayElem, Expr, Stmt};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::io;
use std::path::Path;

#[derive(Clone, Debug, PartialEq)]
struct Check {
    op: &'static str,
    reciprocal: bool,
    left: f64,
    right: f64,
    expected: f64,
    strict: bool,
}

fn inner(mut expr: &Expr) -> &Expr {
    while let Expr::Paren(e) = expr {
        expr = e;
    }
    expr
}

fn literal(expr: &Expr) -> Option<f64> {
    Some(match inner(expr) {
        Expr::Num(n) => *n,
        Expr::Ident(n) if n == "Infinity" => f64::INFINITY,
        Expr::Ident(n) if n == "NaN" => f64::NAN,
        e if member(e, "Number", "NEGATIVE_INFINITY") => f64::NEG_INFINITY,
        e if member(e, "Number", "POSITIVE_INFINITY") => f64::INFINITY,
        e if member(e, "Number", "NaN") => f64::NAN,
        e if member(e, "Number", "MAX_VALUE") => f64::MAX,
        e if member(e, "Number", "MIN_VALUE") => f64::from_bits(1),
        Expr::Unary { op: "-", arg } => -literal(arg)?,
        Expr::Unary { op: "+", arg } => literal(arg)?,
        _ => return None,
    })
}

fn throws(stmt: &Stmt) -> bool {
    match stmt {
        Stmt::Block(list) if list.len() == 1 => throws(&list[0]),
        Stmt::Throw(Expr::New { callee, .. }) => {
            matches!(inner(callee), Expr::Ident(n) if n == "Test262Error")
        }
        _ => false,
    }
}

fn member(expr: &Expr, name: &str, key: &str) -> bool {
    matches!(inner(expr), Expr::Member { obj, prop, optional: false }
        if prop == key && matches!(inner(obj), Expr::Ident(s) if s == name))
}

fn assertion(stmt: &Stmt) -> Option<Check> {
    let (actual, expected, strict) = match stmt {
        Stmt::If {
            test,
            cons,
            alt: None,
        } if throws(cons) => {
            let Expr::Binary {
                op: "!==" | "!=",
                left,
                right,
            } = inner(test)
            else {
                return None;
            };
            (inner(left), inner(right), true)
        }
        Stmt::Expr(Expr::Call {
            callee,
            args,
            optional: false,
            ..
        }) if member(callee, "assert", "sameValue") => match args.as_slice() {
            [ArrayElem::Item(a), ArrayElem::Item(b)]
            | [ArrayElem::Item(a), ArrayElem::Item(b), ArrayElem::Item(Expr::Str(_))] => {
                (inner(a), inner(b), false)
            }
            _ => return None,
        },
        _ => return None,
    };
    // Standard isNaN on an already numeric result can be checked directly
    // by the guest's SameValue comparator. Never coerce a non-number here.
    let nan_test = matches!(actual, Expr::Call { .. });
    let actual = if let Expr::Call {
        callee,
        args,
        optional: false,
        ..
    } = actual
    {
        let [ArrayElem::Item(value)] = args.as_slice() else {
            return None;
        };
        if !matches!(inner(callee), Expr::Ident(n) if n == "isNaN")
            || !matches!(expected, Expr::Bool(true))
        {
            return None;
        }
        inner(value)
    } else {
        actual
    };
    // These are two separate operations in the source. Keep the reciprocal
    // in the compiled expression so that it observes the sign of a zero.
    let (actual, reciprocal) = match actual {
        Expr::Binary {
            op: "/",
            left,
            right,
        } if literal(left) == Some(1.) && matches!(inner(right), Expr::Binary { .. }) => {
            (inner(right), true)
        }
        _ => (actual, false),
    };
    let (op, left, right) = match actual {
        Expr::Binary { op, left, right } => (*op, literal(left)?, literal(right)?),
        Expr::Unary { op: "-", arg } => ("neg", literal(arg)?, 0.0),
        Expr::Unary { op: "!", arg } => ("!", literal(arg)?, 0.0),
        _ => return None,
    };
    let expected = match (op, expected) {
        ("<" | "<=" | ">" | ">=" | "===" | "!==" | "==" | "!=" | "!", Expr::Bool(b))
            if !nan_test && !reciprocal =>
        {
            u8::from(*b) as f64
        }
        ("+" | "-" | "*" | "/" | "<<" | ">>" | ">>>" | "&" | "|" | "^" | "neg", e) => {
            if nan_test {
                f64::NAN
            } else {
                literal(e)?
            }
        }
        _ => return None,
    };
    let strict = strict && !nan_test;
    Some(Check {
        op,
        reciprocal,
        left,
        right,
        expected,
        strict,
    })
}

fn extract(src: &str) -> Result<Vec<Check>, &'static str> {
    let meta = Frontmatter::parse(src);
    if !src.contains("/*---") || !src.contains("---*/") {
        return Err("missing Test262 metadata");
    }
    if meta.negative.is_some()
        || !meta.includes.is_empty()
        || meta
            .flags
            .iter()
            .any(|f| f != "onlyStrict" && f != "noStrict")
    {
        return Err("requires Test262 harness, mode or negative handling");
    }
    if src.len() > 256 * 1024 {
        return Err("source exceeds scalar adapter size limit");
    }
    let body = parse_script(src, meta.has_flag("onlyStrict"))
        .map_err(|_| "requires script parser diagnostics")?;
    let mut checks = vec![];
    for stmt in &body {
        if !matches!(stmt, Stmt::Empty) {
            checks.push(assertion(stmt).ok_or("outside numeric assertion subset")?);
        }
    }
    if checks.is_empty() {
        return Err("no executable assertions");
    }
    Ok(checks)
}

pub(super) fn export(args: &[String]) -> io::Result<()> {
    let [out, targets @ ..] = args else {
        return Err(io::Error::other("expected --console-cases OUT PATH ..."));
    };
    if targets.is_empty() {
        return Err(io::Error::other(
            "select at least one Test262 file or directory",
        ));
    }
    let root = crate::find_root()
        .ok_or_else(|| io::Error::other("set TEST262 to a checkout"))?
        .join("test")
        .canonicalize()?;
    let mut files = vec![];
    for path in targets {
        let path = root.join(path.trim_start_matches("test/")).canonicalize()?;
        if !path.starts_with(&root) {
            return Err(io::Error::other("case path must stay under test/"));
        }
        let before = files.len();
        crate::collect(&path, &mut files);
        if files.len() == before {
            return Err(io::Error::other(format!(
                "no test files under {}",
                path.display()
            )));
        }
    }
    files.sort();
    files.dedup();
    let mut operators = BTreeMap::new();
    let mut cases = vec![];
    let mut skipped = vec![];
    let mut total = 0;
    for file in files {
        let path = file
            .strip_prefix(&root)
            .unwrap()
            .to_string_lossy()
            .replace('\\', "/");
        let name = json_string(&format!("test262-numeric/{path}"));
        let bytes = std::fs::read(&file)?;
        let result = std::str::from_utf8(&bytes)
            .map_err(|_| "source is not UTF-8")
            .and_then(extract);
        match result {
            Ok(checks) => {
                let mut vectors = vec![];
                for c in checks {
                    let index = operators.len();
                    let id = operators.entry((c.op, c.reciprocal)).or_insert(index);
                    let relation = if c.strict { "strict" } else { "same" };
                    vectors.push(format!(
                        r#"["tc{id}",["0x{:016x}","0x{:016x}"],"0x{:016x}","{relation}"]"#,
                        c.left.to_bits(),
                        c.right.to_bits(),
                        c.expected.to_bits()
                    ));
                }
                total += vectors.len();
                cases.push(format!(
                    r#"{{"name":{name},"checks":[{}]}}"#,
                    vectors.join(",")
                ));
            }
            Err(reason) => skipped.push(format!(
                r#"{{"name":{name},"reason":{}}}"#,
                json_string(reason)
            )),
        }
    }
    // Only operators selected by the AST allowlist above appear in this source.
    // Two runtime operands prevent host-side constant folding of a case.
    let mut js = String::new();
    let mut functions = vec![];
    for ((op, reciprocal), id) in operators {
        let mut expr = match op {
            "neg" => "-a".into(),
            "!" => "!a ? 1 : 0".into(),
            "<" | "<=" | ">" | ">=" | "===" | "!==" | "==" | "!=" => format!("a {op} b ? 1 : 0"),
            _ => format!("a {op} b"),
        };
        if reciprocal {
            expr = format!("1 / ({expr})");
        }
        writeln!(js, "/**\n * @param {{number}} a\n * @param {{number}} b\n */\nexport function tc{id}(a, b) {{ return {expr}; }}").unwrap();
        functions.push(format!(
            r#""tc{id}": ["operators.js","tc{id}",["F64","F64"],"F64"]"#
        ));
    }
    let out = Path::new(out);
    std::fs::create_dir_all(out)?;
    std::fs::write(out.join("operators.js"), js)?;
    std::fs::write(
        out.join("suite.json"),
        format!(
            "{{\n  \"functions\": {{{}}},\n  \"cases\": [{}],\n  \"skipped\": [{}]\n}}\n",
            functions.join(",\n"),
            cases.join(",\n"),
            skipped.join(",\n")
        ),
    )?;
    println!(
        "Test262 numeric adapter: {} files, {total} guest assertions, {} unsupported files",
        cases.len(),
        skipped.len()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_forms_keep_signed_zero_and_the_comparison_rule() {
        let parsed = extract("/*---\n---*/\nif (2 * -0 !== 0) {throw new Test262Error('zero');}\nassert.sameValue(-0 * 2, -0);").unwrap();
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].strict && parsed[0].right.is_sign_negative());
        assert!(!parsed[1].strict && parsed[1].expected.is_sign_negative());
    }

    #[test]
    fn special_numbers_and_reciprocals_reach_the_guest() {
        let parsed = extract(
            "/*---\n---*/\n\
            if (isNaN(0 / 0) !== true) {throw new Test262Error('NaN');}\n\
            assert.sameValue(1 / (-0 + -0), Number.NEGATIVE_INFINITY);\n\
            assert.sameValue(Number.MAX_VALUE * 2, Infinity);\n\
            assert.sameValue(!NaN, true);\n\
            assert.sameValue(-Number.MIN_VALUE, -5e-324);",
        )
        .unwrap();
        assert_eq!(parsed.len(), 5);
        assert!(parsed[0].expected.is_nan() && !parsed[0].strict);
        assert_eq!((parsed[1].op, parsed[1].reciprocal), ("+", true));
        assert_eq!(parsed[1].expected, f64::NEG_INFINITY);
        assert_eq!(parsed[2].left, f64::MAX);
        assert!(parsed[3].left.is_nan());
        assert_eq!(parsed[4].left.to_bits(), 1);
    }

    #[test]
    fn rejects_partial_results_and_harness_dependencies() {
        let assertion = "assert.sameValue(1 + 1, 2);";
        for extra in [
            "eval('x')",
            "assert.sameValue(2 + 2, 4, sideEffect());",
            "if (1+1 !== 2) { doSomething(); }",
            "assert.sameValue(1/0, object.Infinity)",
            "assert.sameValue(isNaN('abc'), true)",
            "assert.sameValue(isNaN(1 + 1), false)",
            "assert.sameValue(1/(2 < 3), 1)",
        ] {
            assert!(extract(&format!("/*---\n---*/\n{assertion}\n{extra}")).is_err());
        }
        for flag in [
            "flags: [async]",
            "negative:\n  phase: runtime\n  type: Error",
            "includes: [x.js]",
        ] {
            assert!(extract(&format!("/*---\n{flag}\n---*/\n{assertion}")).is_err());
        }
    }
}
