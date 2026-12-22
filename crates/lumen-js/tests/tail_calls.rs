//! Calls in tail position of strict code: a chain of any length takes a bounded stack, whichever
//! tier runs each of its functions, and what the functions give, throw and see stays the same.

#[path = "support/mode.rs"]
mod mode;
use lumen_js::Completion;
use mode::Mode;

const MODES: &[Mode] = &[
    Mode::Interp,
    Mode::Bytecode,
    #[cfg(feature = "jit")]
    Mode::Hot,
    #[cfg(feature = "jit")]
    Mode::Eager,
];

/// Those that run bytecode. An ordinary call takes the tree walker so much of the stack in a debug
/// build that a few dozen do not fit a test thread.
fn bytecode() -> &'static [Mode] {
    &MODES[1..]
}

fn check_at(depth: Option<u32>, modes: &[Mode], source: &str) {
    for mode in modes {
        let mut engine = mode.engine(0);
        if let Some(depth) = depth {
            engine.set_max_depth(depth);
        }
        let script = format!(
            "'use strict';\nfunction assert(x) {{ if (!x) throw new Error('assertion'); }}\n{source}\n'passed'"
        );
        match engine.eval(&script, false).unwrap() {
            Completion::Value(v) => assert_eq!(v, "passed", "{mode:?}"),
            Completion::Throw { name, message } => panic!("{mode:?}: {name}: {message}"),
        }
    }
}

fn check(source: &str) {
    check_at(None, MODES, source);
}

const CHAINS: &str = r#"
    function count(n, a) { return n === 0 ? a : count(n - 1, a + 1); }
    function even(n) { return n === 0 ? true : odd(n - 1); }
    function odd(n) { return n === 0 ? false : even(n - 1); }
    function pick(n) { switch (n) { case 0: return 'done'; default: return pick(n - 1); } }
    function logical(n) { return n > 0 && logical(n - 1); }
    function comma(n) { return n === 0 ? 'done' : (0, comma(n - 1)); }
    function caught(n) { try { throw n; } catch { return n === 0 ? 'done' : caught(n - 1); } }
    function finished(n) { let m = n; try { if (n === 0) return 'done'; } finally { m--; } return finished(m); }
    function grow(n, s) { return n === 0 ? s.length : grow(n - 1, s + 'x'); }
    function arity(n, ...rest) { return n === 0 ? rest.length : arity(n - 1, 1, 2, n); }
    class Machine {
        constructor() { this.steps = 0; }
        step(n) { this.steps++; return n === 0 ? this : this.next(n - 1); }
        next(n) { return this.step(n); }
    }
"#;

#[test]
fn chains_of_any_length_run_in_a_bounded_stack() {
    check(&format!(
        r#"{CHAINS}
        const N = 20000;
        assert(count(N, 0) === N);
        assert(even(N) === true && even(N + 1) === false);
        assert(pick(N) === 'done' && logical(N) === false && comma(N) === 'done');
        assert(caught(N) === 'done' && finished(N) === 'done');
        assert(grow(N, '') === N && arity(N) === 3);
        assert(new Machine().step(N).steps === N + 1);
    "#
    ));
}

#[test]
fn chains_run_in_a_bounded_stack_under_a_low_depth_limit() {
    for depth in [16, 40, 400] {
        check_at(Some(depth), bytecode(), &format!(
            r#"{CHAINS}
            for (let i = 0; i < 3; i++) assert(count(3000, 0) === 3000 && even(3001) === false);
            assert(new Machine().step(3000).steps === 3001);
        "#
        ));
    }
}

#[test]
fn chains_nest_in_other_calls_and_other_calls_in_them() {
    check_at(
        None,
        bytecode(),
        r#"
        function count(n, a) { return n === 0 ? a : count(n - 1, a + 1); }
        function deep(n) { if (n === 0) return 0; const r = hop(n - 1); return r + 1; }
        function hop(n) { return deep(n); }
        function each(n) { return n === 0 ? 1 : [n - 1].map(x => each(x))[0]; }
        class Node { constructor(n) { this.v = n === 0 ? 7 : Node.make(n - 1); } static make(n) { return new Node(n).v; } }
        const lazy = { get value() { return count(500, 0); } };
        function* numbers() { for (let i = 0; i < 50; i++) yield count(i * 10, 0); }
        assert(deep(300) === 300);
        let sum = 0;
        for (let i = 0; i < 100; i++) sum += deep(i) + lazy.value;
        assert(sum === 4950 + 50000);
        assert(each(5) === 1 && Node.make(60) === 7);
        sum = 0;
        for (const v of numbers()) sum += v;
        assert(sum === 12250);
        const bound = (function (n) { return n === 0 ? 'done' : bound(n - 1); }).bind(null);
        assert(bound(5) === 'done');
        const proxied = new Proxy(function (n) { return n === 0 ? 'done' : proxied(n - 1); }, {});
        assert(proxied(5) === 'done');
        function through(n) { return n === 0 ? 'done' : through.call(null, n - 1); }
        assert(through(20000) === 'done');
        function pushed(list, n) { return list.push(n); }
        const list = [];
        for (let i = 0; i < 300; i++) assert(pushed(list, i) === i + 1);
    "#,
    );
}

#[test]
fn errors_leave_a_chain_and_later_chains_start_afresh() {
    check(
        r#"
        function count(n, a) { return n === 0 ? a : count(n - 1, a + 1); }
        function fail(n) { if (n === 0) throw new Error('deep'); return fail(n - 1); }
        function missing(n) { return n === 0 ? undefined(1) : missing(n - 1); }
        function message(f, n) { try { f(n); } catch (e) { return e.message; } }
        for (let i = 0; i < 250; i++) {
            assert(message(fail, i) === 'deep');
            assert(message(missing, i).length > 0);
            assert(count(i, 0) === i);
        }
        assert(message(fail, 5000) === 'deep' && count(5000, 0) === 5000);
        function forever() { return forever() + 1; }
        let name;
        try { forever(); } catch (e) { name = e.constructor.name; }
        assert(name === 'RangeError' && count(5000, 0) === 5000);
    "#,
    );
}

#[test]
fn a_replaced_frame_keeps_receivers_and_constructed_instances() {
    check_at(
        None,
        bytecode(),
        r#"
        function self() { return this; }
        function target() { return new.target; }
        const o = { self, f(n) { return n === 0 ? this.self() : this.f(n - 1); } };
        assert(o.f(1000) === o);
        function bare(n) { return n === 0 ? self() : bare(n - 1); }
        assert(bare(1000) === undefined);
        function give(v, n) { return n === 0 ? v : give(v, n - 1); }
        function Plain(n) { this.n = n; return give(n, 300); }
        function Other(n) { this.n = n; return give(o, 300); }
        function Seen() { this.seen = target(); return give(1, 200); }
        for (let i = 0; i < 300; i++) {
            assert(new Plain(i).n === i && new Other(i) === o && new Seen().seen === undefined);
        }
        function Chain(n) { this.n = n; return build(n); }
        function build(n) { return n === 0 ? 0 : new Chain(n - 1); }
        assert(new Chain(200).n === 0);
    "#,
    );
}

/// The callee has no bytecode when a callback of a native gets to it: on its first call, or ever.
#[test]
fn a_callback_ends_in_a_call_of_a_function_without_bytecode() {
    let source = r#"
        const make = [
            () => new Function('n', 'list.push(n); return n + 1;'),
            () => new Function('n', 'eval(""); list.push(n); return n + 1;'),
            () => (0, eval)('(function (n) { list.push(n); return n + 1; })'),
            () => (0, eval)('(function (n) { with ({}) list.push(n); return n + 1; })'),
        ];
        globalThis.list = [];
        for (const fresh of make) {
            const run = (walk, result, seen) => {
                list.length = 0;
                assert(String(walk(fresh())) === result);
                assert(String(list) === seen);
            };
            run((f) => [1, 2, 3].every(function (n) { return f(n); }), 'true', '1,2,3');
            run((f) => [1, 2, 3].map(function (n) { return f(n); }), '2,3,4', '1,2,3');
            run((f) => [1, 2, 3].reduce(function (_, n) { return f(n); }, 0), '4', '1,2,3');
            run((f) => [1, 2, 3].reduceRight(function (_, n) { return f(n); }, 0), '2', '3,2,1');
            run((f) => Array.prototype.every.call([1, 2, 3], function (n) { return f(n); }), 'true', '1,2,3');
            run((f) => Array.prototype.every.call(new Uint8Array([1, 2]), function (n) { return f(n); }), 'true', '1,2');
            run((f) => Array.from([1, 2, 3], function (n) { return f(n); }), '2,3,4', '1,2,3');
            run((f) => 'abc'.replace(/./g, function (c) { return f(c); }), 'a1b1c1', 'a,b,c');
            run((f) => { const o = { get x() { return f(1); } }; return o.x + o.x; }, '4', '1,1');
            run((f) => { const o = { valueOf() { return f(1); } }; return o + 1; }, '3', '1');
            run((f) => [5].map(function (n) { return [n].map(function (n) { return f(n); }); }), '6', '5');
        }
    "#;
    check(source);
    for mode in MODES {
        let script = format!("'use strict';\nfunction assert(x) {{ if (!x) throw new Error('assertion'); }}\n{source}");
        let done = mode.engine(50).eval(&script, false).unwrap();
        assert!(!matches!(done, Completion::Throw { .. }), "{mode:?} once warm");
    }
}

#[test]
fn chains_go_through_functions_without_bytecode_and_below_waiting_frames() {
    check_at(
        None,
        bytecode(),
        r#"
        function odd(n, by, tag) { return n <= 0 ? 'odd' + tag : even(n - by, by, tag); }
        function even(n, by, tag) { eval(''); return n <= 0 ? 'even' + tag : odd(n - by, by, tag); }
        assert(odd(20001, 1, 'a') === 'evena' && even(20001, 1, 'b') === 'oddb');
        function step(n) { return n === 0 ? odd(3001, 1, 'c') : step(n - 1); }
        function wait(n) { const r = n === 0 ? step(50) : wait(n - 1); return r + n; }
        assert(wait(9) === 'evenc0123456789');
        assert([1, 2].map(n => even(n * 3001, 1, n)).join() === 'odd1,even2');
        function outer(n) { try { return 1 + inner(n); } catch (e) { throw e + 1; } }
        function inner(n) { if (n === 0) throw 0; return outer(n - 1); }
        let thrown;
        try { outer(500); } catch (e) { thrown = e; }
        assert(thrown === 501);
    "#,
    );
}

#[test]
fn chains_end_in_generators_and_asynchronous_functions() {
    check(
        r#"
        function step(n) { return n === 0 ? 'done' : step(n - 1); }
        function* each() { for (let i = 0; i < 3; i++) yield step(i * 500); }
        async function later(n) { eval(''); return n; }
        function start(n) { return n === 0 ? each() : start(n - 1); }
        function soon(n) { return n === 0 ? later(n) : soon(n - 1); }
        assert([...each()].join() === 'done,done,done');
        assert([...start(3)].length === 3 && soon(3) instanceof Promise);
    "#,
    );
}
