var out = [];
function add(a, b) { return a + b; }
function grow(n, f) { var r = ""; for (var i = 0; i < n; i++) r = add(r, f(i)); return r; }
function hash(s) { var h = 0; for (var i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0; return s.length + "/" + h; }
var hex = "0123456789abcdef", emoji = "\u{1F600}", hi = "\uD83D", lo = "\uDE00";
for (var r = 0; r < 300; r++) var a = grow(300, i => hex[i & 15]);
out.push(hash(a), a.slice(250));
out.push(hash(grow(1000, i => i % 7 ? "x" : emoji)), hash(grow(400, i => i & 1 ? lo : hi)), hash(grow(401, i => i & 1 ? lo : hi)));
for (var n of [30, 63, 64, 65, 128, 255, 256, 257, 700]) { var p = "p".repeat(n), q = add(p + hi, lo + p), w = add(p, p); out.push(hash(q), q.codePointAt(n), w === p + p, w.length, add("", p) === p, add(p, "") === p); }
var o = {}; for (var i = 0; i < 100; i++) o[add("k".repeat(70), String(i))] = i; out.push(Object.keys(o).length, o["k".repeat(70) + "42"]);
try { var big = "z".repeat(2 ** 28); for (var i = 0; i < 4; i++) big = add(big, big); out.push("long " + (big.length > 0)); } catch (e) { out.push(e.name); }
console.log(out.join("\n"));
