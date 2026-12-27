class Pair {
    constructor(a, b) { this.a = a; this.b = b; this.reads = 0; }
    get total() { this.reads++; return this.a + this.b; }
}
function read(object) {
    try { return object.total; }
    catch (e) { return e; }
}
function change(object, getter) {
    Object.defineProperty(object, "total", { configurable: true, get: getter });
}
function offset(n) { return function() { return this.a + n; }; }
const pair = new Pair(4, 5);
let warm = 0;
for (let i = 0; i < 3000; ++i) warm += read(pair);
const answer = [warm, pair.reads];
for (let i = 0; i < 8; ++i) {
    if (i === 1) pair.b = { valueOf() { throw "bad"; } };
    if (i === 2) pair.b = "!";
    if (i === 3) change(Pair.prototype, offset(10));
    if (i === 4) change(Pair.prototype, offset(20));
    if (i === 5) change(pair, function() { return this; });
    if (i === 6) Object.defineProperty(pair, "total", { value: 17 });
    if (i === 7) delete pair.total;
    const value = read(pair);
    answer.push(value === pair ? "self" : value);
}
answer.push(pair.reads);
const other = new Proxy(pair, { get(t, k) { return k === "total" ? "proxy" : 0; } });
answer.push(read(other));
answer.join("|")
