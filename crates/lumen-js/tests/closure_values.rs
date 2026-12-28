//! What closures see of the variables around them, on every engine tier.

#[path = "support/tiers.rs"]
mod tiers;

/// What all programs start with.
const SHARED: &str = r#"const run = (f, n = 300) => { let r; for (let i = 0; i < n; i++) r = f(i % 3); return r; };
const all = (...fs) => fs.map(f => { try { return String(run(f)); } catch (e) { return e.name; } }).join('\n');
const call = fs => fs.map(f => f()).join();
"#;

fn check(program: &str, expected: &str) {
    tiers::check(&[SHARED, program].concat(), expected);
}

/// Closures of a loop's rounds hold the variable of their round, whatever part of the loop makes them.
#[test]
fn rounds_of_loops_have_variables_of_their_own() {
    check(
        "all(
           () => { const fs = []; for (let i = 0; i < 4; i++) fs.push(() => i); return call(fs); },
           () => { const fs = []; for (let i = 0; i < 4; i++) { fs.push(() => i); i += 1; } return call(fs); },
           () => { const fs = []; for (let i = 0; i < 4; i++) { fs.push(() => i++); } call(fs); return call(fs); },
           () => { const fs = []; for (let i = 0, f = () => i; i < 4; i++) fs.push(f); return call(fs); },
           () => { const fs = []; for (let i = 0; fs.push(() => i), i < 4; i++) ; return call(fs); },
           () => { const fs = []; for (let i = 0; i < 4; fs.push(() => i), i++) ; return call(fs); },
           () => { const fs = []; for (let i = 0; i < 4; i++, fs.push(() => i)) ; return call(fs); },
           () => { const fs = []; for (let i = 0, step = () => { i += 2; return i; }; i < 4 && fs.length < 5; i++) { fs.push(step); fs.push(() => i); step(); } return call(fs); },
           () => { const fs = []; for (let i = 0; i < 6; i++) { if (i % 2) continue; fs.push(() => i); if (i === 4) break; } return call(fs); },
           () => { const fs = []; for (var i = 0; i < 4; i++) fs.push(() => i); return call(fs); },
           () => { const fs = []; for (const k of [3, 4, 5]) fs.push(() => k); return call(fs); },
           () => { const fs = []; for (const k in { a: 1, b: 2 }) fs.push(() => k); return call(fs); },
           () => { const fs = []; for (let k of [3, 4, 5]) { fs.push(() => k); k *= 2; } return call(fs); },
           () => { const fs = []; let k; for (k of [3, 4, 5]) fs.push(() => k); return call(fs); },
           () => { const fs = []; for (let [a, b = () => a] of [[1], [2], [3]]) { fs.push(b); } return call(fs); },
           () => { const fs = []; let i = 0; while (i < 3) { const j = i * 2; fs.push(() => i + ':' + j); i++; } return call(fs); },
           () => { const fs = []; let i = 0; do { let j = i; fs.push(() => i + ':' + j); j += 10; i++; } while (i < 3); return call(fs); },
           () => { const fs = []; let last; for (let i = 0; i < 3; i++) { last = i; fs.push(() => last); } return call(fs); },
           () => { const fs = []; for (let i = 0; i < 3; i++) { let x; if (i) x = i; fs.push(() => x); } return call(fs); },
           () => { const fs = []; for (let i = 0; i < 2; i++) for (let j = 0; j < 2; j++) fs.push(() => i + '' + j); return call(fs); },
           () => { const fs = []; outer: for (let i = 0; i < 3; i++) { for (let j = 0; j < 3; j++) { if (j === 1) continue outer; fs.push(() => i + '' + j); } } return call(fs); },
         )",
        "0,1,2,3\n1,3\n1,2,3,4\n0,0,0,0\n0,1,2,3,4\n1,2,3,4\n1,2,3,4\n8,0,10,1,12,2\n0,2,4\n4,4,4,4\n3,4,5\na,b\n6,8,10\n5,5,5\n1,2,3\n3:0,3:2,3:4\n3:10,3:11,3:12\n2,2,2\n,1,2\n00,01,10,11\n00,10,20",
    );
}

/// A closure sees what its variable gets after it was created, and only that variable.
#[test]
fn values_given_before_and_after_a_closure() {
    check(
        "all(
           () => { let x = 1; const f = () => x; x = 2; return f(); },
           () => { let x = 1; x = 2; const f = () => x; return f(); },
           () => { let x = 1; const f = () => x; const a = f(); x = 5; return a + ',' + f(); },
           () => { let x = 1; const f = () => x, g = () => { x++; }; g(); g(); return f() + ',' + x; },
           () => { let x; const f = () => x; x = 7; return f(); },
           () => { let x; x = 7; const f = () => x; return f(); },
           () => { var f = () => x; var a = f(); var x = 3; return a + ',' + f(); },
           () => { const a = g(); let y = 4; function g() { return typeof y2; } var y2 = 5; return a + ',' + g() + y; },
           n => { let x = 1; if (n) x = 2; const f = () => x; return f() + (n ? 0 : 1); },
           n => { let x = 1; const f = () => x; if (n) x = 2; return f(); },
           () => { let a = 1, b = 2; const f = () => a + ',' + b; [a, b] = [b, a]; return f(); },
           () => { let a = 1, b = 2; [a, b] = [b, a]; const f = () => a + ',' + b; return f(); },
           () => { let a = 1; const f = () => a; ({ a } = { a: 9 }); return f(); },
           () => { let a = 1; const f = () => a; a += 4; a **= 2; a ||= 3; a &&= a + 1; a ??= 0; return f(); },
           () => { let a = 1; const f = () => a; for (a of [4, 5]) ; for (a in { q: 1 }) ; return f(); },
           () => { let s = ''; let t = 1; const f = () => { s += t; }; f(); t = 2; f(); return s; },
           () => { let x = 1; const o = { get x() { return x; }, set x(v) { x = v; } }; o.x = 5; const a = x; x = 6; return a + ',' + o.x; },
           () => { let x = 0; const f = () => (() => (() => x)())(); x = 3; return f(); },
           () => { let x = 0; const f = () => { const g = () => x; x = 4; return g(); }; return f() + ',' + x; },
           a => { const f = () => a; a = 10; return f(); },
           a => { const f = () => a; return f(); },
           (a, b = () => a) => { a = 10; return b(); },
           (a, b = () => a, c = () => { a = 20; }) => { c(); return b() + ',' + a; },
           (a, b = () => a) => { var a = 10; return b() + ',' + a; },
         )",
        "2\n2\n1,5\n3,3\n7\n7\nundefined,3\nundefined,number4\n2\n2\n2,1\n2,1\n9\n26\nq\n12\n5,6\n3\n4,4\n10\n2\n10\n20,20\n2,10",
    );
}

/// What a variable gets later reaches a closure only when control gets there from where it was created.
#[test]
fn ways_that_lead_on_from_a_closure() {
    check(
        "all(
           () => { let i = 0, f; while (true) { let v; if (i > 2) { f = () => v; v = i; return f(); } v = i; i++; } },
           () => { let i = 0, v; for (;;) { if (i++ > 3) { const f = () => v; return f(); } v = i; } },
           () => { let i = 0, v; const fs = []; for (;;) { v = i; if (i++ > 3) return call(fs); fs.push(() => v); } },
           () => { let v = 0; const fs = []; for (let i = 0; i < 4; i++) { if (i === 2) { fs.push(() => v); continue; } v += i; } return call(fs) + v; },
           () => { let v = 0; const fs = []; for (let i = 0; i < 4; i++) { if (i === 2) { fs.push(() => v); break; } v += i; } v += 10; return call(fs); },
           () => { let v = 0, f; out: for (let i = 0; ; i++) { for (let j = 0; ; j++) { v++; if (j === 2) { f = () => v; continue out; } if (i === 2) break out; } } return f() + ',' + v; },
           () => { let v = 0, f; out: { f = () => v; if (v === 0) break out; v = 5; } return f(); },
           () => { let v = 0, f; out: { f = () => v; if (v === 0) break out; v = 5; } v = 7; return f(); },
           () => { let v = 1, f; try { f = () => v; throw 0; } catch { v = 2; } return f(); },
           () => { let v = 1, f; try { v = 3; throw 0; } catch { f = () => v; } return f(); },
           () => { let v = 1, f; try { f = () => v; } finally { v = 2; } return f(); },
           () => { let v = 1; const get = () => { try { return () => v; } finally { v = 2; } }; return get()(); },
           () => { let v = 1, f; for (let i = 0; i < 2; i++) { try { if (i) { f = () => v; continue; } } finally { v += 10; } v++; } return f(); },
           () => { let v = 1, f; for (let i = 0; i < 3; i++) { try { if (i === 1) { f = () => v; break; } } finally { v += 10; } v++; } return f() + ',' + v; },
           n => { let v = 1, f; switch (n) { case 0: f = () => v; case 1: v = 2; break; default: f = () => v; } return f ? f() : 'none'; },
           n => { let v = 1, f; switch (n) { case 0: f = () => v; break; case 1: v = 2; default: f = () => v; } return f(); },
           n => { let v = 1; const f = n ? () => v : (v = 2, () => v + 1); if (n > 1) return f(); v = 9; return f(); },
           n => { let v = 1; const f = n && (() => v); if (!f) { v = 5; return v; } return f(); },
           () => { let v = 1, f; do { f = () => v; if (v > 3) break; v++; } while (true); return f(); },
           () => { let v = 1, f; for (const k of [1, 2, 3]) { if (k === 3) { f = () => v; break; } v = k; } return f(); },
           () => { let v = 1; const fs = []; for (const k in { a: 1, b: 2, c: 3 }) { fs.push(() => v); if (k === 'b') break; v = k; } return call(fs); },
           () => { function* g() { let v = 1; for (;;) { const f = () => v; const s = yield f; if (s) return f(); v++; } } const i = g(), a = i.next().value; i.next(); return a() + ',' + i.next(1).value; },
           () => { let v = 1, f; { f = () => v; { let v = 5; v++; } } return f(); },
           () => { var v = 1; const f = () => v; for (var v of [7, 8]) ; return f(); },
           () => { let v = 1; class A { static x = () => v; static { v = 2; } y = () => v; } v = 3; return A.x() + ',' + new A().y(); },
           () => { let v = 1; const f = () => v; (() => { v = 4; })(); return f(); },
           () => { let v = 1; const later = []; later.push(() => { v = 4; }); const f = () => v; later[0](); return f(); },
         )",
        "3\n4\n4,4,4,4\n44\n11\n7,7\n0\n7\n2\n3\n2\n2\n22\n22,22\n1\n1\n1\n1\n4\n2\na,a\n2,2\n1\n8\n3,3\n4\n4",
    );
}

/// A function that calls itself through a variable gets what the variable holds then.
#[test]
fn functions_that_use_the_name_they_have() {
    check(
        "all(
           () => { const fact = n => n < 2 ? 1 : n * fact(n - 1); return fact(10); },
           () => { let fact = n => n < 2 ? 1 : n * fact(n - 1); return fact(10); },
           () => { let f = n => n < 2 ? 'a' : f(n - 1) + n; const g = f; f = n => 'other' + n; return g(3) + ',' + f(3); },
           () => { function f(n) { return n ? f(n - 1) + n : 0; } return f(20); },
           () => { function f(n) { return n ? f(n - 1) + n : 0; } const g = f; f = () => 100; return g(5) + ',' + f(5); },
           () => { function f(n) { return n ? f(n - 1) + n : 0; } const g = f; { f = () => 100; } return g(5); },
           () => { function even(n) { return n ? odd(n - 1) : true; } function odd(n) { return n ? even(n - 1) : false; } return even(10) + ',' + odd(10); },
           () => { const even = n => n ? odd(n - 1) : true, odd = n => n ? even(n - 1) : false; return even(10) + ',' + even(7); },
           () => { var f = function g(n) { return n ? g(n - 1) + 1 : 0; }; return f(9); },
           () => { var f = function g(n) { g = 5; return typeof g; }; return f(9); },
           () => { 'use strict'; var f = function g(n) { try { g = 5; } catch (e) { return e.constructor.name + typeof g; } }; return f(9); },
           () => { var f = function g(n) { var g = 5; return typeof g; }; return f(9); },
           () => { var f = function g(g) { return g; }; return f(9); },
           () => { var f = function g(n) { return () => n ? g(n - 1)() + 1 : 0; }; return f(4)(); },
           () => { const f = n => [n, n && (() => f(n - 1))()].join('-'); return f(3); },
           () => { const f = n => { const h = () => k => k ? h()(k - 1) + n : 0; return h()(3); }; return f(2); },
           () => { const f = function () { return f === this.f; }; return ({ f }).f(); },
           () => { const f = function (n) { return arguments.callee === f && (n ? f(n - 1) : true); }; return f(3); },
           () => { let f = function () { return f; }; return f() === f; },
           () => { const walk = t => t ? walk(t.l) + t.v + walk(t.r) : ''; return walk({ l: { v: 'a' }, v: 'b', r: { l: { v: 'c' }, v: 'd' } }); },
           () => { const fs = []; for (let i = 0; i < 3; i++) { const f = n => n ? f(n - 1) + i : 0; fs.push(() => f(3)); } return call(fs); },
           () => { const fs = []; let f; for (let i = 0; i < 3; i++) { f = n => n ? f(n - 1) + i : 0; const g = f; fs.push(() => g(2)); } return call(fs); },
           () => { const fs = []; for (var i = 0; i < 3; i++) { var f = n => n ? f(n - 1) + i : 0; fs.push(f); } return fs.map(f => f(2)).join(); },
           () => { const f = async n => n ? await f(n - 1) : 1; return typeof f(3).then; },
           () => { const g = function* (n) { if (n) yield* g(n - 1); yield n; }; return [...g(3)].join(); },
           () => { function* g(n) { if (n) yield* g(n - 1); yield g.name + n; } return [...g(2)].join(); },
           () => { const o = { m() { const f = k => k ? f(k - 1) : this.v; return f(3); }, v: 8 }; return o.m(); },
           () => { const f = (n, g = () => f.length) => g(); return f(1); },
           () => { let n = 0; const f = () => { if (++n < 5) f(); return n; }; return f(); },
           () => { const f = n => { if (n > 60) return 0; return 1 + f(n + 1); }; return f(0); },
           () => { let f; f = n => n ? f(n - 1) : 'end'; const g = f; f = null; try { return g(1); } catch (e) { return e.constructor.name; } },
           () => { const f = new Function('n', 'return n'); return f(3); },
         )",
        "3628800\n3628800\nother23,other3\n210\n105,100\n105\ntrue,false\ntrue,false\n9\nfunction\nTypeErrorfunction\nnumber\n9\n4\n3-2-1-0-0\n6\ntrue\ntrue\ntrue\nabcd\n0,3,6\n2,3,4\n6,6,6\nfunction\n0,1,2,3\ng0,g1,g2\n8\n1\n5\n61\nTypeError\n3",
    );
}

/// What a round's pattern declares is not there before the pattern gives it, whatever the round before did.
#[test]
fn rounds_of_loops_start_with_unset_variables() {
    check(
        "all(
           () => { const r = []; try { for (const [a = b, b] of [[1, 2], [undefined, 3]]) r.push(a + b); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; try { for (const { a = b, b } of [{ a: 1, b: 2 }, { b: 3 }]) r.push(a + b); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; try { for (let [a = () => b, b] of [[1, 2], [undefined, 3]]) r.push(typeof a === 'number' ? a + b : a()); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; try { for (let { a = typeof b, b } of [{ a: 1, b: 2 }, { b: 3 }]) r.push(a + b); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; try { for (let [a, b = (a = 5, c), c] of [[1, 2, 3], [4, undefined, 6]]) r.push(a, b, c); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; try { for (const [a = b, b] in { xy: 1, z: 2 }) r.push(a + b); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; for (const i of [1, 2]) { try { r.push(x); } catch (e) { r.push(e.name); } let x = i; r.push(x); } return r.join(); },
           () => { const r = []; let i = 0; while (i++ < 2) { switch (i) { case 2: try { r.push(x); } catch (e) { r.push(e.name); } break; case 1: let x = 5; r.push(x); } } return r.join(); },
           () => { const r = []; for (const o of [[1, 2], [undefined, 3]]) { try { const [a = b, b] = o; r.push(a + b); } catch (e) { r.push(e.name); } } return r.join(); },
         )",
        "3,ReferenceError\n3,ReferenceError\n3,3\n3,ReferenceError\n1,2,3,ReferenceError\nxy,zundefined\nReferenceError,1,ReferenceError,2\n5,ReferenceError\n3,ReferenceError",
    );
}

/// What the pattern of a `catch` declares hides variables around it before it has a value.
#[test]
fn patterns_of_catches_start_with_unset_variables() {
    check(
        "all(
           () => { try { throw { b: 3 }; } catch ({ a = b, b }) { return a + b; } },
           () => { try { throw { b: 3 }; } catch ({ a = typeof b, b }) { return a + b; } },
           () => { const b = 7; try { throw { b: 3 }; } catch ({ a = b, b }) { return a + b; } },
           () => { let r = ''; for (const e of [{ a: 1, b: 2 }, { b: 3 }]) try { throw e; } catch ({ a = b, b }) { r += a + b; } return r; },
           () => { try { throw { b: 3 }; } catch ({ a = () => b, b }) { return a() + b; } },
           () => { try { throw { b: 3 }; } catch ({ a = (() => b)(), b }) { return a + b; } },
           () => { const b = 7, r = []; for (const [a = typeof b, c = b] of [[], [1]]) r.push(a, c); return r.join(); },
           () => { const b = 7, r = []; for (const { a = typeof b, b } of [{ b: 1 }]) r.push(a, b); return r.join(); },
         )",
        "ReferenceError\nReferenceError\nReferenceError\nReferenceError\n6\nReferenceError\nnumber,7,1,7\nReferenceError",
    );
}

/// Reading a variable before its declaration ran throws, from a closure too.
#[test]
fn uses_before_a_variable_is_there() {
    check(
        "all(
           () => { const f = () => x; try { f(); } catch (e) { return e.name; } let x = 1; },
           () => { const f = () => x; let r = ''; try { f(); } catch (e) { r = e.name; } let x = 1; return r + f(); },
           () => { const f = () => { x = 2; }; let r = ''; try { f(); } catch (e) { r = e.name; } let x = 1; f(); return r + x; },
           () => { try { return g(); } catch (e) { return e.name; } const y = 1; function g() { return y; } },
           () => { try { g(); } catch (e) { var r = e.name; } const y = 1; function g() { return y; } return r + g(); },
           () => { try { const x = (() => x)(); } catch (e) { return e.name; } },
           () => { const x = () => x; return typeof x(); },
           () => { const r = []; for (let i = 0; i < 3; i++) { try { r.push(f()); } catch (e) { r.push(e.name); } let v = i; function f() { return v; } r.push(f()); } return r.join(); },
           n => { switch (n) { case 0: let z = 1; case 1: try { return (() => z)() + n * 0; } catch (e) { return e.name && 1; } default: return 1; } },
           () => { const r = []; for (const n of [0, 1, 0]) { switch (n) { case 0: let z = 5; case 1: try { r.push((() => z)()); } catch (e) { r.push(e.name); } } } return r.join(); },
           () => { try { for (const x of [() => x]) x()(); return 'ok'; } catch (e) { return e.name; } },
           () => { try { for (let x = (() => x)(); ;) return 'ok'; } catch (e) { return e.name; } },
           () => { const r = []; try { for (const [a = b, b] of [[1, 2], [undefined, 3]]) r.push(a + b); } catch (e) { r.push(e.name); } return r.join(); },
           () => { const r = []; try { for (const [a = (() => b)(), b] of [[1, 2], [undefined, 3]]) r.push(a + b); } catch (e) { r.push(e.name); } return r.join(); },
           () => { try { return ((a = () => b, b = a()) => b)(); } catch (e) { return e.name; } },
           () => ((a = () => b, b = 3) => a())(),
           () => { try { class A extends (() => A)() {} } catch (e) { return e.name; } },
           () => { class A { static m() { return A.name; } } return A.m(); },
           () => { let A = class { static m() { return A; } }; const B = A; A = 3; return B.m(); },
           () => { let A = class A { static m() { return typeof A; } }; const B = A; A = 3; return B.m(); },
         )",
        "ReferenceError\nReferenceError1\nReferenceError2\nReferenceError\nReferenceError1\nReferenceError\nfunction\nReferenceError,0,ReferenceError,1,ReferenceError,2\n1\n5,ReferenceError,5\nReferenceError\nReferenceError\n3,ReferenceError\n3,ReferenceError\nReferenceError\n3\nReferenceError\nA\n3\nfunction",
    );
}

/// Functions of blocks see the variables of their block.
#[test]
fn blocks_catches_and_switches() {
    check(
        "all(
           () => { try { throw 3; } catch (e) { var f = () => e; e = 4; } return f(); },
           () => { try { throw 3; } catch (e) { return g(); function g() { return e; } } },
           () => { const fs = []; for (let i = 0; i < 3; i++) try { throw i; } catch (e) { fs.push(() => e); } return call(fs); },
           () => { const fs = []; for (let i = 0; i < 3; i++) try { throw [i, i + 1]; } catch ([a, b = () => a]) { fs.push(() => a + b); } return call(fs); },
           () => { let r = ''; const f = () => r; try { r += 1; throw 0; } catch { r += 2; } finally { r += 3; } return f(); },
           () => { let x = 0; try { x = 1; return (() => x)(); } finally { x = 2; } },
           () => { let x = 0; const f = () => x; try { x = 1; return f; } finally { x = 2; } },
           () => { { function f() { return 1; } } const a = f(); { function f() { return 2; } } return a + ',' + f(); },
           () => { const r = [typeof f]; { r.push(f()); function f() { return 1; } f = () => 2; r.push(f()); } r.push(f()); return r.join(); },
           () => { 'use strict'; const r = []; { r.push(f()); function f() { return 1; } } r.push(typeof f); return r.join(); },
           n => { switch (n) { case 5: function f() { return 1; } default: return f(); } },
           () => { let x = 1; { let x = 2; var f = () => x; x = 3; } return f() + ',' + (() => x)(); },
           () => { let f; { const a = 1; f = () => a; } { const a = 2; const g = f; f = () => g() + a; } return f(); },
           () => { let f; for (;;) { const a = 1; f = () => a; break; } return f(); },
           () => { l: { const a = 1; var f = () => a; break l; } return f(); },
         )",
        "4\n3\n0,1,2\n1,3,5\n123\n1\n() => x\n1,2\nundefined,1,2,1\n1,undefined\n1\n3,1\n3\n1\n1",
    );
}

/// Variables of generators and asynchronous functions live on between their steps.
#[test]
fn functions_that_stop_and_go_on() {
    check(
        "all(
           () => { function* g() { let x = 1; const f = () => x; yield f; x = 2; yield f; x = 3; } const i = g(), f = i.next().value, r = [f()]; i.next(); r.push(f()); i.next(); r.push(f()); return r.join(); },
           () => { function* g() { for (let i = 0; i < 3; i++) yield () => i; } return call([...g()]); },
           () => { function* g(a) { const f = () => a; a = yield f; yield f; } const i = g(1), f = i.next().value, r = [f()]; i.next(5); r.push(f()); return r.join(); },
           () => { function* g() { const f = v => { x = v; }; let x = 0; yield f; yield x; } const i = g(); i.next().value(7); return i.next().value; },
           () => { const g = function* self(n) { yield self === g; if (n) yield* self(n - 1); }; return [...g(2)].join(); },
           () => { function* g() { try { let x = 1; yield () => x; x = 5; yield () => x; } finally { return 9; } } const i = g(), a = i.next().value, b = i.next().value; return a() + ',' + b() + ',' + i.return(1).value; },
           () => { let log = ''; const f = async n => { let x = n; const g = () => x; log += g(); x++; log += g(); if (n) f(n - 1); }; f(2); return log; },
         )",
        "1,2,3\n0,1,2\n1,5\n7\ntrue,true,true\n5,5,9\n231201",
    );
}

/// `eval`, `with` and mapped `arguments` reach variables that closures use.
#[test]
fn code_that_names_variables_at_run_time() {
    check(
        "all(
           () => { let x = 1; const f = () => x; eval('x = 2'); return f(); },
           () => { let x = 1; const f = () => x; const g = s => eval(s); g('x = 3'); return f(); },
           () => { const f = n => n ? f(n - 1) + eval('n') : 0; return f(3); },
           () => { let f = n => n ? f(n - 1) + 1 : 0; const g = f; eval('f = () => 50'); return g(3); },
           () => { eval('var y = 1; function h() { return y; }'); y = 2; return h(); },
           () => { const fs = []; for (let i = 0; i < 3; i++) eval('fs.push(() => i)'); return call(fs); },
           () => { const o = { x: 1 }; let x = 0, f; with (o) { f = () => x; x = 5; } return f() + ',' + x + ',' + o.x; },
           () => { const o = { f: () => 'own' }; with (o) { var f = n => n ? f(n - 1) : 'end'; } return o.f(1) + ',' + typeof f; },
           () => (function (a) { const f = () => a; arguments[0] = 9; return f(); })(1),
           () => (function (a) { arguments[0] = 9; const f = () => a; return f(); })(1),
           () => (function (a) { const f = () => arguments[0]; a = 9; return f(); })(1),
           () => (function (a) { 'use strict'; const f = () => a; arguments[0] = 9; return f(); })(1),
           () => (function f(n) { return n ? f(n - 1) + arguments.length : 0; })(3),
         )",
        "2\n3\n6\n51\n2\n0,1,2\n5,0,5\nend,undefined\n9\n9\n9\n1\n3",
    );
}

/// Parts of a class run at other times than they are written in.
#[test]
fn classes_and_what_their_parts_use() {
    check(
        "all(
           () => { let n = 0; class A { [n++] = () => n; static [n++] = () => n; static { n += 10; } } return new A()[0]() + ',' + A[1](); },
           () => { let k = 'a'; class A { [k]() { return k; } } k = 'b'; return new A().a(); },
           () => { let n = 0; class A { x = n++; f = () => n; } const a = new A(), b = new A(); return a.x + ',' + b.x + ',' + a.f(); },
           () => { class A { #p = 1; get = () => this.#p; set(v) { this.#p = v; } } const a = new A(); a.set(4); return a.get(); },
           () => { class A { static #n = 0; static up() { return ++A.#n; } static f = () => A.#n; } A.up(); A.up(); return A.f(); },
           () => { class A { constructor() { this.v = 1; } } class B extends A { constructor() { const f = () => this.v; super(); this.f = f; } } return new B().f(); },
           () => { class A { constructor() { this.v = 1; } } class B extends A { constructor() { const f = () => super(); f(); this.w = (() => this.v + 1)(); } } return new B().w; },
           () => { class A { } class B extends A { constructor() { const f = () => this; try { f(); } catch (e) { var r = e.name; } super(); this.r = r + (f() === this); } } return new B().r; },
           () => { class A { m() { return 'A'; } } class B extends A { m() { return (() => super.m() + 'B')(); } } return new B().m(); },
           () => { const r = []; for (let i = 0; i < 3; i++) { class A { m() { return i; } static s = () => i; } r.push(new A().m() + A.s()); } return r.join(); },
           () => { class A { static f = n => n ? A.f(n - 1) + 1 : 0; } const B = A; return B.f(3); },
           () => { class A { fact = n => n < 2 ? 1 : n * this.fact(n - 1); } return new A().fact(5); },
           () => { let log = []; class A { static a = (log.push('a'), () => log.length); static b = (log.push('b'), 0); [(log.push('k'), 'm')]() {} } return log.join() + A.a(); },
         )",
        "12,12\nb\n0,1,2\n4\n2\n1\n2\nReferenceErrortrue\nAB\n0,2,4\n3\n120\nk,a,b3",
    );
}

/// What is captured passes through the functions between.
#[test]
fn closures_of_closures() {
    check(
        "all(
           () => { let x = 1; const f = () => () => () => x; const g = f()(); x = 2; return g(); },
           () => { const x = 1; const f = () => () => () => x; return f()()(); },
           a => { const f = b => c => a + b + c; return f(1)(2) - a; },
           () => { const add = a => b => a + b, r = []; for (let i = 0; i < 3; i++) r.push(add(i)); return r.map(f => f(10)).join(); },
           () => { const counter = () => { let n = 0; return { up: () => ++n, get: () => n }; }; const a = counter(), b = counter(); a.up(); a.up(); b.up(); return a.get() + ',' + b.get(); },
           () => { const compose = (...fs) => fs.reduce((f, g) => (...a) => f(g(...a))); return compose(x => x + 1, x => x * 2, x => x - 3)(10); },
           () => { const memo = f => { const c = new Map(); return n => c.has(n) ? c.get(n) : (c.set(n, f(n)), c.get(n)); }; const fib = memo(n => n < 2 ? n : fib(n - 1) + fib(n - 2)); return fib(40); },
           () => { const Y = f => (x => x(x))(x => f(y => x(x)(y))); return Y(f => n => n ? n * f(n - 1) : 1)(6); },
           () => { let f = () => 1; { const g = f; f = () => g() + 1; } { const g = f; f = () => g() + 1; } return f(); },
           () => { let f = () => 1; for (let i = 0; i < 5; i++) { const g = f; f = () => g() + i; } return f(); },
           () => { const o = {}; for (const k of ['a', 'b']) Object.defineProperty(o, k, { get: () => k + k }); return o.a + o.b; },
           () => { const next = (() => { let id = 0; return () => ++id; })(); next(); next(); return next(); },
         )",
        "2\n1\n3\n10,11,12\n2,1\n15\n102334155\n720\n3\n11\naabb\n3",
    );
}

/// Code made in the background for the one closure of a function is not for the next one, also where many
/// functions were at the same address before.
#[test]
fn a_second_closure_has_its_own_values() {
    let shapes = [
        ("x + k + t.n", "{n: 1}", "{n: 3}"),
        ("x + k + t.length", "[1]", "[1, 2, 3]"),
        ("x + k + t(1)", "a => a", "a => a + 2"),
    ];
    for (body, first, second) in shapes {
        let source = format!(
            "let bad = 0;
             for (let round = 0; round < 120; round++) {{
                 const make = new Function('k', 't', 'return function (x) {{ return {body} }}');
                 const one = make(1, {first});
                 for (let i = 0; i < 40000; i++) one(50);
                 const two = make(100, {second});
                 for (let i = 0; i < 20; i++) bad += two(10) !== 113;
                 bad += one(10) !== 12;
             }}
             bad"
        );
        match lumen_js::Engine::new().eval(&source, false).unwrap() {
            lumen_js::Completion::Value(bad) => assert_eq!(bad, "0", "{body}"),
            lumen_js::Completion::Throw { name, message } => panic!("{name}: {message}"),
        }
    }
}
