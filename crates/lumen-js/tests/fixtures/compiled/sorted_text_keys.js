function show(a) { return a.map(x => Object.is(x, -0) ? "-0" : String(x)).join("|"); }
const a = [10, 2, -3, 100, -11, 0, -0, -9007199254740992, 20, 1, 9007199254740992];
console.log(show(a.sort()));
console.log(show([1e-7, 0.5, 0.05, 2, 11, -0, Infinity, NaN].sort()));
console.log(["\ue000", "z", "\ud800", "\ud800\udc00", "aa", "a"].sort().map(x => x.charCodeAt(0) + "/" + x.length).join("|"));
let reads = 0;
const bad = { toString() { ++reads; throw "conversion"; } };
try { [1, bad, 20].sort(); } catch (e) { console.log(e + "|" + reads); }
