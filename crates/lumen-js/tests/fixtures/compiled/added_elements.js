var out = [];
function add(a, v) { a[a.length] = v; return a; }
function psh(a, v) { a.push(v); return a; }
function fill(n, v) { var a = new Array(n); for (var i = 0; i < a.length; i++) a[i] = v; return a; }
var o = { q: 1 }, vals = [null, true, false, undefined, 1, -0, NaN, "s", o, 10n, Symbol.iterator, 2.5];
for (var r = 0; r < 30000; r++) { var a = [], b = []; for (var v of vals) { add(a, v); psh(b, v); } }
var show = a => a.length + ":" + a.map(v => Object.is(v, -0) ? "-0" : typeof v + String(typeof v == "object" && v ? v.q : v)).join();
out.push(show(a), show(b), 3 in a, a[8] === o);
for (var v of vals) for (var r = 0; r < 3000; r++) var c = fill(20, v); out.push(show(c));
for (var v of vals) { var d = fill(5, v); out.push(d.length + show(d)); }
class A extends Array {} for (var r = 0; r < 5000; r++) { var e = new A(); psh(e, null); add(e, true); } out.push(show(Array.from(e)), e instanceof A);
var f = Object.freeze([1]); try { psh(f, null); } catch (x) { out.push(x.name); } add(f, true); out.push(show(f));
console.log(out.join("\n"));
