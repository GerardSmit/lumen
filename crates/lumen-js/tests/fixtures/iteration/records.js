function next() {
    const n = this.index++;
    if (n === this.limit) return {done: true};
    return {value: n + 1, done: false};
}
function make(limit) {
    return {index: 0, limit, next, [Symbol.iterator]() { return this; }};
}
function read(it) {
    let sum = 0;
    for (const x of it) sum += x;
    return sum;
}
// The same join outside a loop. A failed guard must keep the actual
// record and must not run a side effect of the call a second time.
function take(it, save) {
    const r = it.next();
    if (r.done) return save ? r : -1;
    if (save) return r;
    return r.value;
}
let warm = 0;
for (let i = 0; i < 1000; i++) {
    warm += read(make(4));
    const it = make(1);
    warm += take(it, false) + take(it, false);
}
const it = make(1), a = take(it, true), b = take(it, true);
const pair = make(3), [x, y] = pair;
const changed = make(3);
let calls = 0;
changed.next = function() {
    const n = calls++;
    return {
        get done() { return n === 2; },
        get value() { if (n === 2) throw "past end"; return n + 5; }
    };
};
[warm, it.index, a.value, a.done, Object.keys(a), b.done, Object.keys(b),
 x, y, pair.index, [...make(3)], read(changed), calls, read(make(0))].join("|")
