//! Functions, and the cells of the variables they share, are the same whatever makes them: the
//! interpreter, the engine for compiled code, or compiled code itself.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

/// `make(i)` is called often. What `tell` gives of each result that it makes, when all agree.
fn made(make: &str, tell: &str, expected: &str) {
    check(
        &format!(
            "{make}
             {tell}
             const seen = new Set();
             function many(n) {{ for (let i = 0; i < n; i++) seen.add(tell(make(i), i)); }}
             for (let r = 0; r < 40; r++) many(300);
             [...seen].join(' | ')"
        ),
        expected,
    );
}

const PARTS: &str = "function tell(f) {
    const proto = Object.getPrototypeOf(f);
    const own = Object.getOwnPropertyNames(f).join('+');
    return [f.name, f.length, own, proto === Function.prototype, proto.constructor.name, typeof f].join();
}";

#[test]
fn each_kind_has_its_properties_and_prototype() {
    let sloppy = "length+name+arguments+caller+prototype";
    for (make, expected) in [
        ("function make(i) { return function inner(a, b) { return i; }; }", format!("inner,2,{sloppy},true,Function,function")),
        ("function make(i) { return function (a) { return i; }; }", format!(",1,{sloppy},true,Function,function")),
        ("function make(i) { const got = function () { return i; }; return got; }", format!("got,0,{sloppy},true,Function,function")),
        ("function make(i) { return function inner(a) { 'use strict'; return i; }; }", "inner,1,length+name+prototype,true,Function,function".into()),
        ("function make(i) { const got = (a, b = 1, c) => i; return got; }", "got,1,length+name,true,Function,function".into()),
        ("function make(i) { return { inner() { return i; } }.inner; }", "inner,0,length+name,true,Function,function".into()),
        ("function make(i) { return async function inner() { return i; }; }", "inner,0,length+name,false,AsyncFunction,function".into()),
        ("function make(i) { const got = async (a) => i; return got; }", "got,1,length+name,false,AsyncFunction,function".into()),
        ("function make(i) { return function* inner() { yield i; }; }", "inner,0,length+name+prototype,false,GeneratorFunction,function".into()),
    ] {
        made(make, PARTS, &expected);
    }
}

#[test]
fn what_is_written_to_one_is_not_seen_in_the_others() {
    made(
        "function make(i) { const f = function inner() { return i; }; if (i % 3 == 0) { f.x = i; f.prototype.y = i; } return f; }",
        "function tell(f, i) {
            const own = i % 3 == 0;
            const there = new f();
            return [f.x === (own ? i : undefined), there.y === (own ? i : undefined), there.constructor === f, f() === i].join();
        }",
        "true,true,true,true",
    );
}

#[test]
fn captured_values_of_every_kind() {
    made(
        "const list = [undefined, null, true, -0, NaN, 1.5, 7n, 'text', Symbol.iterator, [1], { a: 1 }, make];
         function make(i) { const v = list[i % list.length], w = i; return () => [v, w]; }",
        "function tell(f, i) { const [v, w] = f(); return Object.is(v, list[i % list.length]) && w === i; }",
        "true",
    );
}

#[test]
fn more_captured_values_than_fit_beside_a_function() {
    let names: Vec<String> = (0..40).map(|k| format!("v{k}")).collect();
    let lets: String = names.iter().enumerate().map(|(k, n)| format!("const {n} = i + {k};")).collect();
    made(
        &format!("function make(i) {{ {lets} return () => {}; }}", names.join(" + ")),
        "function tell(f, i) { return f() - 40 * i; }",
        "780",
    );
}

#[test]
fn functions_of_one_scope_share_its_variables() {
    made(
        "function make(i) {
            let n = i, last = null;
            const add = (k) => { n += k; last = { n }; };
            const read = () => n;
            const after = () => last && last.n;
            add(1); add(2);
            return { add, read, after };
        }",
        "function tell(f, i) { const at = f.read() - i; f.add(4); return [at, f.read() - i, f.after() - i].join(); }",
        "3,7,7",
    );
}

#[test]
fn functions_that_call_themselves_and_each_other() {
    made(
        "function make(i) {
            function down(n) { return n == 0 ? i : down(n - 1); }
            const even = (n) => n == 0 ? i : odd(n - 1);
            const odd = (n) => n == 0 ? -i : even(n - 1);
            return [down, even, odd];
        }",
        "function tell([down, even, odd], i) { return down(5) === i && even(4) === i && odd(4) === -i && even(3) === -i; }",
        "true",
    );
}

#[test]
fn a_function_made_by_a_function_that_was_made() {
    made(
        "function make(i) { let n = 0; return () => { n++; return () => { n++; return n * 10 + i; }; }; }",
        "function tell(f, i) { const a = f(), b = f(); return [a(), b(), a()].map((x) => x - i).join(); }",
        "30,40,50",
    );
}

#[test]
fn scopes_that_code_can_name_at_run_time() {
    made(
        "const outer = { hidden: 5 };
         const make = new Function('i', 'with (this.outer ?? { hidden: 5 }) { return function inner(text) { return eval(text); }; }');",
        "function tell(f, i) { return [f('hidden'), f('i') === i, f('typeof inner')].join(); }",
        "5,true,function",
    );
}
