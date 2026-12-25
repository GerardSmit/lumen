//! What compiled code knows of a loop holds for every way into it: from the start, behind a `yield`,
//! and with registers that an iteration before it cleared.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::{check, engines, run};

#[test]
fn a_counter_goes_on_behind_a_yield() {
    check(
        r#"
        const show = (v) => v ? "~" : 1;
        function* f(n) {
            let s = "", u = 3.5, v = n;
            u = yield u;
            v = [n];
            for (let j = 0; j < 5; j++) {
                try { v = yield 0; } catch (e) { } finally { s += show(v) + "."; }
            }
            try {
                u = yield u;
                try { try { v = yield a[n].v; } finally { } } finally { }
            } catch (e) { s += 1 + show(); }
        }
        const all = (f) => { let r = "", g = f(1); for (let t = 0; t < 7; t++) r += g.next(t).value + " "; return r; };
        const seen = new Set();
        for (let i = 0; i < 700; i++) seen.add(all(f));
        [...seen].join("|")
        "#,
        "3.5 0 0 0 0 0 1 ",
    );
}

#[test]
fn a_cleared_variable_is_no_object() {
    for (test, given) in [
        (r#"typeof u === "object""#, "i"),
        (r#"typeof u === "object""#, "i % 3 ? i : { x: 1 }"),
        (r#"typeof u === "function""#, "i % 3 ? i + 0.5 : f"),
        ("u != null && u[0]", "i % 3 ? 1 : 'ab'"),
    ] {
        let source = format!(
            r#"
            function f(u, n) {{
                let s = 0;
                for (let j = 0; j < n % 4; j++) {{
                    if ({test}) s++;
                    u = undefined;
                }}
                return s;
            }}
            let all = 0;
            for (let i = 0; i < 3000; i++) all += f({given}, i);
            String(all)
            "#
        );
        let expected = (0..3000).filter(|i| i % 4 != 0 && i % 3 == 0).count() * usize::from(given != "i");
        check(&source, &expected.to_string());
    }
}

/// Objects that a loop makes, keeps and compares, also where one takes the memory of the last.
#[test]
fn objects_of_a_loop_keep_their_identity() {
    for source in [
        include_str!("fixtures/object_identity/ways.js"),
        include_str!("fixtures/object_identity/carried.js"),
        include_str!("fixtures/object_identity/reused.js"),
    ] {
        let mut results = engines().map(|(name, mut engine)| (name, run(&mut engine, source)));
        let (_, expected) = results.next().unwrap();
        for (name, result) in results {
            assert_eq!(result, expected, "{name}");
        }
    }
}
