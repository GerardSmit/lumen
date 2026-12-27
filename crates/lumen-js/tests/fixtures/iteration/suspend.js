function collect() {
    if (typeof $262 !== "undefined") $262.gc();
    else if (typeof gc === "function") gc();
}
function* both(n) {
    const saved = { n };
    try {
        for (let k = 0; k < n; k++) {
            const x = yield k;
            if (x !== undefined) yield x + saved.n;
        }
    } finally { yield saved.n; }
    return -1;
}
let warm = 0;
for (let i = 0; i < 500; ++i) for (const x of both(8)) warm += x;
const out = [warm];
function step(g, method, v) {
    try {
        const r = g[method](v);
        out.push((r.done ? "end" : "") + r.value);
    } catch (e) { out.push("threw " + e); }
    collect();
}
const a = both(5), b = both(2);
step(a, "next");
step(b, "next");
step(a, "next", 7);
step(b, "next", "x");
step(a, "next");
step(b, "throw", "B");
step(a, "return", "A");
step(b, "next");
step(a, "next");
function* reenter() {
    yield 1;
    try { selfIter.next(); } catch (e) { yield e.name; }
    return 3;
}
const selfIter = reenter();
step(selfIter, "next");
step(selfIter, "next");
step(selfIter, "next");
out.join("|")
