function stash(n) {
    const saved = [];
    let captured;
    const current = () => captured;
    for (let i = 0; i < n; ++i) {
        const named = { x: i };
        captured = { x: i + 1 };
        saved.push(named);
        saved.push(captured);
        if (saved[2 * i] !== named || saved[2 * i + 1] !== current()) throw "owner";
    }
    saved.push(saved);
    let pair = [saved, saved[1]], item;
    [pair, item] = pair;
    return [pair === saved, pair[2 * n] === pair, item === saved[1], current().x].join(",");
}
console.log(stash(200));

class Link {
    constructor(next, value) { this.next = next; this.value = value; }
}
function replace(n) {
    let head = null;
    for (let i = 0; i < n; ++i) head = new Link(head, i);
    // Drop the only owner of the previous chain as a new one takes its place.
    head = new Link(null, n);
    return head.value;
}
console.log(replace(4096));

class Pair {
    constructor(x, y) { this.x = x; this.y = y; }
    get total() { return this.x + this.y; }
}
function until(n, stop) {
    const p = new Pair(1, 2);
    let sum = 0;
    for (let i = 0; i < n; ++i) {
        if (i === stop) return p;
        p.x = i;
        sum += p.total;
    }
    return sum;
}
for (let i = 0; i < 32; ++i) until(8, -1);
const late = until(8192, 8191);
console.log([late.x, late.y, late.total, until(4, -1)].join(","));
Object.defineProperty(Pair.prototype, "total", { get() { return this.y - this.x; } });
let calls = 0;
for (let i = 0; i < 160; ++i) calls += until(4, -1);
console.log(calls);
