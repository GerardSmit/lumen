function* protectedValues(trace) {
    try { yield 2; yield 4; yield 8; }
    finally { trace.push("close"); }
}
function leave(how, where, trace) {
    let i = 0;
    for (const v of protectedValues(trace)) {
        trace.push(v);
        if (++i === where) {
            if (how === 1) break;
            if (how === 2) return "return";
            if (how === 3) throw "throw";
            continue;
        }
    }
    return "end";
}
for (let round = 0; round < 100; ++round) {
    for (let how = 0; how <= 3; ++how) for (let k = 1; k <= 3; ++k) {
        const trace = [];
        let result;
        try { result = leave(how, k, trace); } catch (e) { result = e; }
        const expected = [2, 4, 8].slice(0, how === 0 ? 3 : k);
        expected.push("close");
        if (result !== ["end", "end", "return", "throw"][how] || trace.join() !== expected.join()) throw trace;
    }
}

function* digits(n) { for (let k = 1; k <= n; k++) yield k; }
function nested(n) {
    let total = 0;
    for (const a of digits(n)) for (const b of digits(a)) total += b;
    return total;
}
function* tree(n) {
    if (n) for (const x of tree(n - 1)) yield x + n;
    yield n;
}
function* outer(n) { for (const x of digits(n)) yield* digits(x); }
function* captures(n) {
    let x = n;
    const f = () => ++x;
    yield f;
    yield f;
}
function* fromArgs() { yield arguments[1]; }
let saved;
function store(n) {
    const iter = digits(n);
    let s = 0;
    for (const x of iter) { s += x; if (x === 2) saved = iter; }
    return s;
}
for (let k = 0; k < 300; ++k) {
    if (nested(4) !== 20 || store(4) !== 10 || !saved.next().done) throw "alias";
}
const [a, b] = captures(10);
const out = [[...tree(3)], [...outer(3)], a(), b(), fromArgs(3, 7).next().value];
function* failedInside(n) { yield n; throw new Error("inside"); }
try { for (const x of failedInside(4)) out.push(x); }
catch (e) { out.push(e.message, e.stack.includes("failedInside")); }
out.join("|")
