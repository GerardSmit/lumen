function* transform(project, values, keep) {
    for (const x of values) {
        if (keep(x)) yield project(x);
    }
}
function difference(source) {
    let n = 100;
    for (const x of source) n -= x;
    return n;
}
function run(values, start) {
    let base = start;
    let combined = 0;
    for (let k = 0; k < 4; k++) {
        combined += difference(transform(x => base + x * 3, values, x => x >= k));
        base += 2;
    }
    return combined;
}
const a = new Int16Array([3, -2, 0, 7, 1, 2]);
console.log(run(a, 2), run(a.subarray(1), 8), run(new Uint8Array(0), 0));

function consume(f, data) {
    return f(transform(x => x + 3, data, x => x > 0));
}
console.log(consume(difference, a), consume(it => it.next().value, a));
let saved;
function observe(x) { saved = x; return x * 2; }
const pending = transform(observe, a, x => x > 0);
console.log(saved === undefined, pending.next().value, saved, difference(pending), saved);

function inspect(data, level) {
    const n = data.reduce((s, x) => s * 2 + x, 3);
    const r = data.reduceRight((s, x) => s * 2 + x, -1);
    return n + r + (data.some(x => x === level) ? 5 : 6) + (data.every(x => x < level) ? 7 : 8);
}
console.log(inspect(a, 3), inspect(a, 9), inspect(new Uint8Array(0), 3));
a.some = test => test(19);
console.log(inspect(a, 19), inspect(a, 1));
const b = new Uint8Array([5, 6, 8, 10]);
let calls = 0;
console.log(b.every(x => { calls++; return x < 8; }), calls);
try { b.some(x => { if (x === 6) throw x; calls++; return false; }); }
catch (e) { console.log(e, calls); }
let first = true;
console.log(difference(transform(x => {
    if (first) { first = false; b[2] = 77; }
    return x;
}, b, x => x > 4)), b[2]);

const signed = new Int32Array([-2147483648, -9, -3, -1, 0, 3, 6, 8, 2147483647]);
console.log(signed.reduce((a, x) => a * 2 + x % -3, 7));
console.log(signed.some(x => 1 / (x % 3) < 0), signed.every(x => x % -1 === 0));
console.log(difference(transform(x => x % 4, signed, x => x % 3 !== 0)));

function sumNegativeZero(source) {
    let total = -0;
    for (const x of source) total += x;
    return total;
}
function filteredSign(data, lower) {
    return 1 / sumNegativeZero(transform(x => x - lower, data, x => x > lower));
}
console.log(filteredSign(signed, 2147483647), filteredSign(new Float64Array([-0, 0, NaN]), 0));
function scanKinds(data, p) {
    const r = data.reduceRight((s, x) => s * 3 + x % 5, 1);
    return r + difference(transform(x => x + p, data, x => x !== 0));
}
console.log(scanKinds(new Uint32Array([0xffffffff, 7, 0, 10]), 3));
console.log(scanKinds(new Float32Array([1.5, 0, -2.25]), -7));
console.log(scanKinds(new Float64Array([2.5, 0, -15.75, 4.125]), 9));
