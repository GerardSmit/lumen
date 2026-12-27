function pipeline(source) {
    return source.map((v, k) => v + k).filter(v => v % 2).flatMap(v => [v, -v]);
}
let total = 0;
for (let k = 0; k < 300; k++) {
    for (const v of pipeline([1, 2, 3].values())) total += Math.abs(v);
}
let closed = 0, log = "";
function* source() {
    try { yield 4; yield 6; yield 8; }
    finally { closed++; }
}
const [a, b] = pipeline(source());
const it = Object.create(Iterator.prototype);
let index = 0;
it.next = function () {
    this.next = () => { throw "late"; };
    const n = index++;
    return {
        get done() { log += "d"; return n === 2; },
        get value() { log += "v"; return n + 4; }
    };
};
const spread = [...it.map(x => x * 2)];
const chars = [..."A💡Z"[Symbol.iterator]().drop(1).take(1)];
let recursive = [1].values().map(() => recursive.next());
try { [...recursive]; } catch (e) { log += e.name; }
const visible = [undefined].values().map(x => x);
const first = visible.next(), end = visible.next();
[total, a, b, closed, spread, chars, log, recursive.next().done,
 first !== end, first.done, end.done, Object.keys(first)].join("|")
