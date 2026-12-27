function cmp(a, b) { return a - b; }
for (const n of [257, 513, 255, 511]) {
    for (const prefix of [0, 1, 7, 8, 63, 128, n - 1, n]) {
        const a = Array.from({length: n}, (_, k) => k < prefix ? k : -k);
        const b = a.slice().sort(cmp);
        for (let k = 0; k < n; ++k) {
            if (b[k] !== (k < n - prefix ? k + 1 - n : k + prefix - n)) throw "order";
        }
    }
}
const zeros = Array.from({length: 257}, (_, i) => i % 2 ? -0 : 0);
zeros.sort(cmp);
console.log(zeros.every((x, i) => Object.is(x, i % 2 ? -0 : 0)));
const typed = new Float64Array(zeros);
typed.sort(cmp);
console.log(typed.every((x, i) => Object.is(x, zeros[i])));
const a = Array.from({length: 300}, (_, i) => 299 - i);
let calls = 0;
try {
    a.sort((x, y) => {
        if (++calls === 40) { a[0] = 900; throw "stop"; }
        return x - y;
    });
} catch (e) { console.log([e, calls, a[0], a[299]].join("|")); }
let changed = false;
a.sort((x, y) => {
    if (!changed) { changed = true; a.length = 1; zeros.sort(cmp); }
    return { valueOf() { return x - y; } };
});
console.log([a.length, a[0], a[298], a[299]].join("|"));
