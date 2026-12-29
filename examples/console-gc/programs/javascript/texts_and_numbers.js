const out = [];
const show = t => { let s = ""; for (let i = 0; i < t.length; i++) s += t.charCodeAt(i).toString(16) + " "; return t.length + ":" + s; };
const numbers = [0, -0, 1, -1, 1.5, 1e21, 1e-7, NaN, Infinity, -Infinity, 123456789012, 0.1 + 0.2, 4294967295, -2147483648, 5e-324, 1.7976931348623157e308];
for (const n of numbers) { out.push(`<${n}>`, "a" + n, n + "b", `${n}${n}`, `${n}`); }
const hi = "\ud83d", lo = "\ude00";
let seam = hi; seam += lo; out.push(show(seam), show(hi + lo), show(`${hi}${lo}x`), show(`x${hi}` + `${lo}y`));
let long = "0123456789".repeat(9); long += hi; long += lo; long += 5; out.push(show(long));
let t = "ab"; for (let i = 0; i < 9; i++) t += t; out.push(t.length, t.slice(0, 5), t.slice(-3));
let self = "é"; for (let i = 0; i < 7; i++) self += `${self}${i}${self}`; out.push(self.length, show(self.slice(0, 12)));
let mixed = ""; for (let i = 0; i < 40; i++) { mixed += "n" + i; if (i % 7 === 0) mixed += "ü€"; if (i % 11 === 0) mixed += "\ud83d\ude00"; } out.push(show(mixed));
const shared = "start" + numbers.length; let one = shared, two = shared; one += "1"; two += "22"; out.push(shared, one, two);
function join(a, b, c) { return a + ":" + b + ";" + c; }
out.push(join(1, 2, 3), join("x", null, undefined), join(true, [1, 2], { toString() { return "O"; } }), join(1n, 2.5, "z"));
let steps = []; const loud = { toString() { steps.push("s"); return "T"; }, valueOf() { steps.push("v"); return 7; } };
out.push(`${loud}` + loud, `${1}${loud}${2}`, steps.join(""));
for (const f of [s => `${s}`, s => `x${s}y`, s => "x" + s, s => String(s)]) { try { out.push(f(Symbol("q"))); } catch (e) { out.push(e.name); } }
let grow = ""; for (let i = 0; i < 3000; i++) grow += i + ","; let h = 0; for (let i = 0; i < grow.length; i++) h = (h * 31 + grow.charCodeAt(i)) | 0; out.push(grow.length, h);
let kept = []; let g = ""; for (let i = 0; i < 60; i++) { g += i; kept.push(g); } out.push(kept.join("|").length, kept[3], kept[59].length);
const m = {}; for (let i = 0; i < 20; i++) m[`k${i % 5}`] = (m["k" + (i % 5)] ?? 0) + i; out.push(JSON.stringify(m));
out.push("" + "", `${""}${""}`.length, "a" + "" + "b", "" + 5, 5 + "", ("x" + 5).length);
for (const line of out) console.log(String(line));
