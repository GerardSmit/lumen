//! Compiled code takes variables, properties of known objects and scopes for given that nothing
//! changed so far. Each of these changes one behind its back, in every way there is.

#[path = "support/tiers.rs"]
mod tiers;
use tiers::check;

/// `read()` is hot before and after each of `changes`: what it gives then.
fn changed(setup: &str, read: &str, changes: &[&str], expected: &str) {
    let steps: String = changes.iter().map(|c| format!("{c}; out.push(hot());")).collect();
    check(
        &format!(
            "{setup}
             {read}
             const out = [];
             function hot() {{ let last; for (let i = 0; i < 4000; i++) last = read(i); return String(last); }}
             out.push(hot()); {steps}
             out.join()"
        ),
        expected,
    );
}

#[test]
fn a_method_of_a_shared_object() {
    changed(
        "const tools = { one() { return 1; } }; const other = tools; const key = ['o', 'n', 'e'].join('');",
        "function read() { return tools.one(); }",
        &[
            "tools.one = () => 2",
            "other[key] = () => 3",
            "Object.defineProperty(tools, 'one', { value: () => 4, configurable: true })",
            "Object.defineProperty(tools, 'one', { get: () => () => 5, configurable: true })",
            "delete tools.one; Object.prototype.one = () => 6",
            "Object.assign(tools, { one: () => 7 })",
            "Reflect.set(tools, key, () => 8)",
            "delete Object.prototype.one",
        ],
        "1,2,3,4,5,6,7,8,8",
    );
}

#[test]
fn a_value_that_code_writes() {
    changed(
        "const state = { n: 1, text: 'a' }; function set(v) { state.n = v; } function add() { state.n += 1; }",
        "function read() { return state.n + state.text; }",
        &[
            "set(2)",
            "for (let i = 0; i < 4000; i++) set(i)",
            "for (let i = 0; i < 4000; i++) add()",
            "state.text = 'b'",
            "state['te' + 'xt'] = 'c'",
            "Object.freeze(state); set(9)",
        ],
        "1a,2a,3999a,7999a,7999b,7999c,7999c",
    );
}

#[test]
fn what_code_reads_it_also_writes() {
    check(
        "const count = { n: 0, f: null };
         function step(k) { const before = count.n; count.n = before + k; return count.n - before; }
         function swap(f) { const old = count.f; count.f = f; return old; }
         let s = 0;
         for (let i = 0; i < 5000; i++) s += step(i & 3);
         let kept = 0;
         for (let i = 0; i < 5000; i++) { const g = () => i; const old = swap(g); if (old && old() === i - 1) kept++; }
         [s, count.n, kept].join()",
        "7500,7500,4999",
    );
}

#[test]
fn getters_on_different_prototypes_keep_their_receiver_and_effects() {
    check(
        r#"
        class A {
            constructor(n) { this.n = n; this.reads = 0; }
            get value() { this.reads++; return this.n + 1; }
        }
        class B extends A {
            get value() { this.reads++; return this.n * 3; }
        }
        function read(o) { return o.value; }
        function plus(o) { return o.value + o.n; }
        const a = new A(3), b = new B(5);
        let total = 0;
        for (let k = 0; k < 1000; ++k) {
            const o = k & 1 ? a : b;
            total += read(o) + plus(o);
        }
        const out = [total, a.reads, b.reads];
        Object.defineProperty(B.prototype, "value", { get() { this.reads++; return this.n - 2; } });
        out.push(read(b), plus(a));
        Object.setPrototypeOf(a, B.prototype);
        out.push(plus(a));
        Object.defineProperty(b, "value", { get() { this.reads++; throw "own"; } });
        try { read(b); } catch (e) { out.push(e); }
        Object.defineProperty(a, "value", { value: 17 });
        out.push(read(a), a.reads, b.reads);
        out.join("|")
        "#,
        "23000|1000|1000|3|7|4|own|17|1002|1002",
    );
}

#[test]
fn a_getter_can_fail_a_guard_after_a_write_or_change_its_closure() {
    check(
        include_str!("fixtures/iteration/getters.js"),
        "27000|3000|9|bad|4!|14|24|self|17|24|3003|proxy",
    );
}

#[test]
fn a_method_that_is_inherited() {
    changed(
        "class A { name() { return 'A'; } } class B extends A {} class C extends B {} const c = new C, d = new C;",
        "function read(i) { return (i & 1 ? c : d).name(); }",
        &[
            "B.prototype.name = () => 'B'",
            "C.prototype.name = () => 'C'",
            "delete C.prototype.name",
            "delete B.prototype.name",
            "A.prototype.name = () => 'A2'",
            "Object.setPrototypeOf(C.prototype, { name: () => 'other' })",
            "d.name = () => 'd'; c.name = () => 'own'",
        ],
        "A,B,C,B,A,A2,other,own",
    );
}

#[test]
fn what_a_known_object_inherits() {
    changed(
        "const base = { kind: 'base' }; const mid = Object.create(base); const top = Object.create(mid);",
        "function read() { return top.kind + top.missing; }",
        &[
            "mid.kind = 'mid'",
            "base.missing = 1",
            "Object.setPrototypeOf(top, base)",
            "top.kind = 'top'",
            "Object.setPrototypeOf(base, { missing: 2 }); delete base.missing",
            "delete top.kind; delete base.kind",
            "Object.prototype.kind = 'all'",
            "delete Object.prototype.kind",
        ],
        "baseundefined,midundefined,mid1,base1,top1,top2,NaN,all2,NaN",
    );
}

#[test]
fn a_variable_that_functions_share() {
    changed(
        "let shared = 1; let f = () => shared; const both = () => { shared += 10; }; const swap = g => { f = g; };",
        "function read() { return f() + '/' + shared; }",
        &["shared = 2", "both()", "swap(() => 'g')", "for (let i = 0; i < 4000; i++) both()", "f = () => shared * 2", "[shared] = [5]"],
        "1/1,2/2,12/12,g/12,g/40012,80024/40012,10/5",
    );
}

#[test]
fn a_variable_of_a_closure() {
    check(
        "function counter() {
            let n = 0, step = 1;
            return { next: () => (n += step), by: k => { step = k; }, get: () => n };
         }
         const a = counter(), b = counter();
         for (let i = 0; i < 5000; i++) a.next();
         a.by(2);
         for (let i = 0; i < 5000; i++) { a.next(); if (i % 5 === 0) b.next(); }
         b.by('x');
         for (let i = 0; i < 2; i++) b.next();
         [a.get(), b.get()].join()",
        "15000,1000xx",
    );
}

#[test]
fn a_name_of_the_global_object() {
    changed(
        "globalThis.word = 'v'; function call() { return 'c'; } const same = globalThis;",
        "function read() { return word + call(); }",
        &[
            "word = 'w'",
            "call = () => 'd'",
            "same.word = 'x'",
            "globalThis['ca' + 'll'] = () => 'e'",
            "for (let i = 0; i < 4000; i++) word = i",
            "Object.defineProperty(globalThis, 'word', { get: () => 'got', configurable: true })",
            "delete globalThis.word; Object.prototype.word = 'far'",
            "delete Object.prototype.word; globalThis.again = 1; globalThis.word = 'back'",
        ],
        "vc,wc,wd,xd,xe,3999e,gote,fare,backe",
    );
}

#[test]
fn a_name_that_comes_in_between() {
    check(
        "var where = 'global';
         function outer(text) {
            const read = () => { eval(''); return where; };
            let last;
            for (let i = 0; i < 3000; i++) last = read();
            const before = last;
            eval(text);
            for (let i = 0; i < 3000; i++) last = read();
            return before + '/' + last;
         }
         [outer(''), outer('var where = 1'), outer('')].join()",
        "global/global,global/1,global/global",
    );
}

#[test]
fn a_second_closure_of_the_same_code() {
    check(
        "function make(k) { return function add(n) { return n < 2 ? k : add(n - 1) + k; }; }
         const one = make(1);
         let s = 0;
         for (let i = 0; i < 3000; i++) s += one(4);
         const two = make(2);
         for (let i = 0; i < 3000; i++) s += two(4) + one(3);
         [s, one(5), two(5)].join()",
        "45000,5,10",
    );
}

#[test]
fn a_function_that_is_replaced_while_it_runs() {
    check(
        "const o = { f(n) { if (n === 0) { o.f = () => 'new'; return 'old'; } return o.f(n - 1); } };
         const old = o.f;
         let last;
         for (let i = 0; i < 3000; i++) { o.f = old; last = o.f(3) + o.f(3); }
         last",
        "oldnew",
    );
}

#[test]
fn a_value_that_only_running_code_has() {
    check(
        "const box = { make: () => ({ v: 1 }) };
         function drop() { box.make = null; for (let i = 0; i < 20000; i++) ({ a: { b: i } }); return 0; }
         function run(k) {
            let t = 0;
            for (let i = 0; i < k; i++) t += box.make().v;
            const kept = box.make;
            if (k === 3001) t += drop();
            return t + kept().v;
         }
         let s = 0;
         for (let i = 0; i < 20; i++) s += run(300);
         [s, run(3001)].join()",
        "6020,3002",
    );
}

#[test]
fn the_methods_of_primitives() {
    changed(
        "String.prototype.twice = function () { return this + this; };",
        "function read() { return 'ab'.twice() + (5).toFixed(1); }",
        &["String.prototype.twice = () => 'n'", "Number.prototype.toFixed = () => 'm'", "delete String.prototype.twice; Object.prototype.twice = () => 'o'"],
        "abab5.0,n5.0,nm,om",
    );
}

#[test]
fn numbers_and_other_values_in_one_place() {
    check(
        "function pick(a, i) { const v = a[i]; if (typeof v === 'number') return v * 2; return v === null ? 'null' : v; }
         function add(x, y) { return x + y; }
         const a = [1, NaN, -0, Infinity, 'text', null, undefined, true, { valueOf: () => 7 }];
         const out = [];
         for (let turn = 0; turn < 3000; turn++) for (let i = 0; i < a.length; i++) { const v = pick(a, i); if (turn === 2999) out.push(typeof v + ':' + String(1 / v === -Infinity ? '-0' : v)); }
         let sums;
         for (let turn = 0; turn < 3000; turn++) sums = [add(1, 2), add(Infinity, -Infinity), add('a', 1), add(true, 1), add(a[8], 1), add(-0, -0)];
         [out.slice(0, 8).join(), sums.map(x => Object.is(x, -0) ? '-0' : String(x)).join()].join(';')",
        "number:2,number:NaN,number:-0,number:Infinity,string:text,string:null,undefined:undefined,boolean:true;3,NaN,a1,2,8,-0",
    );
}
