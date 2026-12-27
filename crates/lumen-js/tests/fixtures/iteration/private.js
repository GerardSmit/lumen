// The consumer's addition can fail after any yield. Its IteratorClose
// publishes the generator, including the value a later next() sends in.
function* sequence(which, replacement) {
    let a = yield which === 0 ? replacement : 2;
    let b = yield which === 1 ? replacement : a === undefined ? 3 : a;
    yield which === 2 ? replacement : b === undefined ? 5 : b;
    return 17;
}
let closed, count = 0;
const proto = sequence.prototype;
proto.return = function () { closed = this; return {}; };
function add(which, replacement) {
    let total = 0;
    for (const x of sequence(which, replacement)) total += x;
    return total;
}
function* countTo(n) {
    for (let k = 0; k < n; ++k) yield k;
}
function sum(n) {
    let s = 0;
    for (const x of countTo(n)) s += x;
    return s;
}
const out = [];
for (let k = 0; k < 600; ++k) {
    const n = k % 24, j = k % 3;
    if (sum(n) !== n * (n - 1) / 2 || add(j, [2, 3, 5][j]) !== 10) throw "warm";
}
for (let k = 0; k < 3; ++k) {
    closed = null;
    const bad = { valueOf() { ++count; sequence.prototype = {}; throw k; } };
    try { add(k, bad); throw "missing"; } catch (e) { if (e !== k) throw e; }
    sequence.prototype = proto;
    if (Object.getPrototypeOf(closed) !== proto) throw "prototype";
    const r = closed.next(41);
    out.push(r.value, r.done);
}
out.push(count);

// A producer guard can fail after any number of steps. Repeating an
// already-consumed effect or skipping a remaining comparison changes hits.
function* limit(n) {
    for (let i = 0; i < n; i++) yield i;
}
function take(n) {
    let s = 0;
    for (const k of limit(n)) s += k;
    return s;
}
for (let k = 0; k < 500; ++k) take(8);
let hits = 0;
out.push(take({ valueOf() { hits++; return 4; } }), hits);

// A previously intrinsic protocol may change at either lookup.
const next = countTo.prototype.next;
let calls = 0;
countTo.prototype.next = function() {
    calls++;
    const r = next.call(this);
    if (!r.done) r.value++;
    return r;
};
out.push(sum(4), calls);
delete countTo.prototype.next;
Object.defineProperty(countTo.prototype, Symbol.iterator, {
    get() { ++calls; return function () { return [7, 9].values(); }; }
});
out.push(sum(4), calls);
out.join("|")
