var out = [];
function down(a, n, f) { for (var i = n; --i >= 0;) a[i] = f(i); return a; }
function num(i) { return i * 2; }
function obj(i) { return { v: i }; }
function txt(i) { return "t" + i; }
function mixed(i) { return i % 3 ? i : i % 2 ? "s" + i : { v: i }; }
function put(a, k, v) { a[k] = v; return a; }
function show(a) { var s = a.length + ":"; for (var i = 0; i < a.length; i++) s += (i in a) ? (typeof a[i] == "object" && a[i] ? "o" + a[i].v : String(a[i])) + "," : "_,"; return s; }
var last;
for (var r = 0; r < 4000; r++) for (var f of [num, obj, txt, mixed]) last = down([], 9, f);
out.push(show(down([], 9, num)), show(down([], 9, obj)), show(down([], 9, txt)), show(down([], 9, mixed)));
for (var r = 0; r < 20000; r++) { var a = put([], 5, 1); put(a, 2, r); put(a, 5, r + 1); put(a, 6, "x"); put(a, 0, a); last = a; }
out.push(last.length, last[2], last[5], last[6], last[0] === last, 1 in last, 3 in last);
var long = new Array(10); for (var i = 9; i >= 0; i -= 2) put(long, i, i); out.push(show(long));
var w = []; for (var k of [3, -1, 1.5, "2", "x", NaN, 1, 0, -0]) put(w, k, k); out.push(w.length, Object.keys(w).join());
var fr = Object.freeze(put([], 3, 1)); put(fr, 1, 9); out.push(show(fr));
var ne = Object.preventExtensions(put([], 3, 1)); put(ne, 1, 9); out.push(show(ne));
var hit = 0, own = put([], 3, 1);
Object.setPrototypeOf(own, Object.create(Array.prototype, { 1: { set(v) { hit = v; }, configurable: true } })); put(own, 1, 7); out.push(hit, show([own.length]), own.hasOwnProperty(1));
var h2 = put([], 3, 1), hit2 = 0; Object.defineProperty(Array.prototype, 1, { set(v) { hit2 = v; }, configurable: true }); put(h2, 1, 8); put(h2, 2, 5);
out.push(hit2, h2.hasOwnProperty(1), h2.hasOwnProperty(2)); delete Array.prototype[1]; put(h2, 1, 4); out.push(show(h2));
var big = put([], 100000, 1); put(big, 50, 2); out.push(big.length, big[50]);
var keep = []; for (var r = 0; r < 300; r++) { var q = down([], 40, obj); keep.push(q); if (keep.length > 20) keep.shift(); } var s = 0; for (var q of keep) for (var o of q) s += o.v; out.push(s);
console.log(out.join("\n"));
