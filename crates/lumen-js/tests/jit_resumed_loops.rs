//! What compiled code knows of a loop holds for every way into it: from the start, behind a `yield`,
//! and with registers that an iteration before it cleared.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::{check, engines, run};

#[test]
fn private_generators_resume_at_the_last_yield_on_a_guard_exit() {
    check(include_str!("fixtures/iteration/private.js"), "41|false|41|false|17|true|3|6|5|10|5|16|6");
}

#[test]
fn a_called_loop_can_change_producer_or_leave_at_either_side_of_the_loop() {
    check(
        r#"
        function* ascending(n) { for (let k = 1; k <= n; ++k) yield k; }
        function* descending(n) { for (let k = n; k > 0; --k) yield -k; }
        function consume(f, n, base, scale) {
            let total = base;
            for (const x of f(n)) total += x;
            return total * scale + 1;
        }
        function outer(f, n, scale) { return consume(f, n, 3, scale) + 7; }
        let warm = 0;
        for (let k = 0; k < 800; ++k) warm += outer(ascending, 4, 2);
        const out = [warm, outer(ascending, 0, 2)];
        let reads = 0;
        const scale = { valueOf() { ++reads; return 3; } };
        out.push(outer(ascending, 4, scale), reads);
        let checks = 0;
        const limit = { valueOf() {
            if (++checks === 3) throw new Error("limit");
            return 4;
        } };
        try { outer(ascending, limit, 2); }
        catch (e) { out.push(e.message, checks, e.stack.includes("ascending")); }
        let calls = 0;
        function other(n) { ++calls; return [n, n - 1]; }
        out.push(outer(descending, 4, 2), outer(other, 4, 2), calls, outer(ascending, 2, 2));
        out.join("|")
        "#,
        "27200|14|47|1|limit|3|true|-6|28|1|20",
    );
}

#[test]
fn closing_escaping_and_nested_generators_keep_their_own_frames() {
    check(include_str!("fixtures/iteration/private_exits.js"), "6,6,5,3|1,1,2,1,2,3|11|12|7|4|inside|true");
}

#[test]
fn close_can_publish_the_frame_on_each_abrupt_exit() {
    check(
        r#"
        let saved, closes = 0;
        function* range(n) {
            for (let k = 1; k <= n; ++k) yield k;
            return 29;
        }
        range.prototype.return = function() { ++closes; saved = this; return {}; };
        function consume(n, stop, how) {
            let total = 0;
            for (const x of range(n)) {
                total += x;
                if (x === stop) {
                    if (how === 1) break;
                    if (how === 2) return total;
                    if (how === 3) throw total;
                    continue;
                }
            }
            return total;
        }
        for (let round = 0; round < 200; ++round) {
            for (let how = 0; how < 4; ++how) for (let k = 1; k <= 3; ++k) {
                saved = null;
                let result, threw = false;
                try { result = consume(3, k, how); }
                catch (err) { result = err; threw = true; }
                if (threw !== (how === 3) || result !== (how ? k * (k + 1) / 2 : 6)) throw "exit";
                if (!how) {
                    if (saved !== null) throw "continue";
                } else {
                    const r = saved.next();
                    if (r.done !== (k === 3) || r.value !== (k === 3 ? 29 : k + 1)) throw "resume";
                }
            }
        }
        String(closes)
        "#,
        "1800",
    );
}

#[test]
fn a_collection_after_each_yield_keeps_the_captured_local() {
    for (name, mut engine) in engines() {
        run(&mut engine, r#"
            function* series(n) {
                let box = { n };
                const read = () => ++box.n;
                for (let k = 0; k < n; ++k) yield read;
            }
            const it = series(6);
            "ready"
        "#);
        for n in 7..=12 {
            assert_eq!(run(&mut engine, "String(it.next().value())"), n.to_string(), "{name}");
            engine.collect_garbage();
        }
        assert_eq!(run(&mut engine, "String(it.next().done)"), "true", "{name}");
    }
}

#[test]
fn iterator_steps_choose_the_right_path_after_warmup() {
    check(
        r#"
        let closed = 0;
        function* values(n, fail) {
            try {
                for (let k = 1; k <= n; k++) {
                    if (k === fail) throw "stop";
                    yield k;
                }
            } finally { closed++; }
        }
        function sum(it, limit) {
            let s = 0;
            try {
                for (const x of it) {
                    s += x;
                    if (s >= limit) break;
                }
            } catch (e) { return e + s; }
            return s;
        }
        let warm = 0;
        for (let k = 0; k < 500; k++) warm += sum(values(8), 100);
        closed = 0;
        const early = sum(values(9), 6), failed = sum(values(8, 4), 100);
        const g = values(2), next = g.next;
        let calls = 0;
        g.next = function() {
            calls++;
            const r = next.call(this);
            if (!r.done) r.value *= 10;
            return r;
        };
        const wrapped = sum(g, 100);
        const pairs = [1, 2, 3].values();
        const a = [4, 5];
        Object.defineProperty(a, 1, {get() { return 7; }});
        function* delegate() { yield* a; yield* values(3); }
        [warm, early, failed, wrapped, calls, sum(pairs, 100), sum(a, 100),
         sum(delegate(), 100), closed].join("|")
        "#,
        "18000|6|stop6|30|3|6|11|17|4",
    );
}

#[test]
fn a_loop_that_resumed_bodies_can_also_ask_for_results() {
    check(include_str!("fixtures/iteration/next.js"), "6000|3,5,7|dvdvdvd|9,10|3,5,7|dv!|1");
}

#[test]
fn iterator_helpers_only_publish_results_on_public_calls() {
    check(
        include_str!("fixtures/iteration/helpers.js"),
        "5400|7|-7|1|8,10|💡|dvdvdTypeError|true|true|false|true|value,done",
    );
    check(
        r#"
        const zip = Iterator.zip([[1, 2], [4, 5, 6]]);
        const flat = [...Iterator.concat(zip, [[8, 9]])];
        [flat.join(";"), zip.next().done].join("|")
        "#,
        "1,4;2,5;8,9|true",
    );
}

#[test]
fn a_construction_is_none_of_the_generators_that_it_steps_through() {
    check(
        include_str!("fixtures/iteration/constructed.js"),
        "true,true,true,true,true,true|true|true,number|true|true|1,1,1|true,true",
    );
}

#[test]
fn packed_collection_calls_keep_overflow_keys_and_live_cursors() {
    check(
        include_str!("fixtures/iteration/collections.js"),
        "5120|69|69|280|200|200|200|200|200|true|69|true|true|17|69|added|true",
    );
}

#[test]
fn membership_is_boolean_even_for_missing_and_undefined_entries() {
    check(
        r#"
        const k = {}, other = {}, wm = new WeakMap([[k, undefined]]), ws = new WeakSet([k]);
        const m = new Map([[0, undefined], [NaN, false], [k, 31]]);
        const s = new Set([NaN, -0, k]);
        function reads(x) {
            const a = m.has(x), b = s.has(x), c = wm.has(x), d = ws.has(x);
            if (typeof a !== "boolean" || typeof b !== "boolean" ||
                typeof c !== "boolean" || typeof d !== "boolean") throw "type";
            return (a ? 1 : 0) + b * 2 + c * 4 + d * 8;
        }
        let total = 0;
        for (let i = 0; i < 500; ++i) total += reads(k) + reads(other);
        const out = [total, reads(-0), reads(NaN), reads(undefined), m.get(k), m.get(NaN), m.get(0) === undefined];
        wm.delete(k); s.delete(k);
        out.push(reads(k), wm.has(other), ws.has(k));
        try { Set.prototype.has.call(m, k); } catch (e) { out.push(e.name); }
        out.join("|")
        "#,
        "7500|3|3|0|31|false|true|9|false|true|TypeError",
    );
}

#[test]
fn nested_resumes_check_the_parked_position_after_every_collection() {
    check(include_str!("fixtures/iteration/suspend.js"), "18000|0|0|12|x2|1|2|5|threw B|endA|1|TypeError|end3");
}

#[test]
fn packed_deletes_keep_live_values_and_check_the_receiver() {
    check(
        include_str!("fixtures/iteration/delete.js"),
        "10000|11|11|11|11|1|1|TypeError|late",
    );
}

#[test]
fn closing_a_loop_can_suspend_again_or_throw() {
    check(
        include_str!("fixtures/iteration/close.js"),
        concat!("6000|600|600|3|1|true|1|return3|1|true|1|body|1|true|1",
                "|close|1|true|0|close|1|true|0|body|1|true|0"),
    );
}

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

#[test]
fn iterator_results_pass_through_helpers_with_their_effects() {
    check(
        include_str!("fixtures/iteration/forwarded.js"),
        "6600|44|4|1|bad|2|1|value,done|1|false|done|true|4|3|dvdvd|3",
    );
}

#[test]
fn unlike_returns_stay_distinct_through_the_callers_tests() {
    check(
        include_str!("fixtures/iteration/records.js"),
        "10000|2|1|false|value,done|true|done|1|2|2|1,2,3|11|3|0",
    );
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

#[test]
fn loops_that_run_longer_than_between_two_looks_at_the_clock() {
    check(include_str!("fixtures/loops/long.js"), include_str!("fixtures/loops/long.txt"));
}
