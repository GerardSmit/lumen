// Literals whose names and values never lie in memory before the object is there, and lists that grow in loops.
const out = [];
const say = (...parts) => out.push(parts.map(p => typeof p === 'string' ? p : JSON.stringify(p) ?? String(p)).join(' '));

function graph(n) {
    const nodes = [];
    for (let i = 0; i < n; i++) nodes.push({ i, next: null, back: null });
    for (let i = 0; i < n; i++) { nodes[i].next = nodes[(i + 1) % n]; nodes[i].back = nodes[(i + n - 1) % n]; }
    let sum = 0;
    for (let i = 0, at = nodes[0]; i < 3 * n; i++) { sum += at.i * (i % 7); at = i % 5 ? at.next : at.back; }
    return sum;
}
function chain(n) {
    let head = null;
    for (let i = 0; i < n; i++) head = { value: i, next: head };
    let sum = 0;
    for (let at = head; at; at = at.next) sum = (sum * 3 + at.value) % 1000003;
    return sum;
}
function mixed(n, text) {
    const all = [];
    let last = undefined;
    for (let i = 0; i < n; i++) {
        const half = i / 2, odd = i % 2 === 1;
        last = { half, odd, text, joined: text + i, last: i % 3 ? last?.half : last, none: undefined, zero: -0, big: 2 ** 40 + i };
        all.push(last);
    }
    const end = all[all.length - 1];
    return [all.length, end.half, end.odd, end.text, end.joined, typeof end.last, 'none' in end, Object.is(end.zero, -0), end.big, Object.keys(end).join()];
}
function pairs(n) {
    const seen = [];
    let a = 1, b = [0];
    for (let i = 0; i < n; i++) {
        const pair = [a, b, i, `t${i}`];
        [a, b] = [i, [pair.length, b.length]];
        seen.push(pair);
    }
    return seen.reduce((sum, [x, y, z, t]) => sum + x + y[0] + z + t.length, 0);
}
class Point {
    constructor(x, y, of) { this.x = x; this.y = y; this.of = of; }
    get size() { return this.x * this.y; }
}
class Tagged extends Point {
    tag = 'tagged';
    constructor(x, y) { super(x, y, null); this.last = Tagged.last; Tagged.last = null; }
    static last = null;
}
function points(n) {
    const list = [];
    let last = null;
    for (let i = 0; i < n; i++) {
        last = new Point(i, i + 0.5, last);
        const tagged = new Tagged(i, last);
        Tagged.last = tagged;
        list.push(last, tagged);
    }
    return [list.length, list[2 * n - 2].size, list[2 * n - 1].y === last, list[2 * n - 1].last === list[2 * n - 3],
        list[0] instanceof Point, list[1] instanceof Tagged, Object.keys(list[1]).join()];
}
function shapes(n) {
    // The same place makes objects of the same names in another order, or with a name twice.
    let sum = 0;
    for (let i = 0; i < n; i++) {
        const o = i % 3 === 0 ? { a: i, b: 1 } : i % 3 === 1 ? { b: i, a: 2 } : { a: 5, b: 6, a: i };
        sum += o.a * 2 + o.b + Object.keys(o).length;
    }
    return sum;
}
function aliased(n) {
    const list = [], same = list;
    let read = 0;
    for (let i = 0; i < n; i++) {
        list.push(i);
        same.push(list[i]);
        read += list.length + same[same.length - 1];
    }
    return [read, list.length, same === list];
}
function doubled(times) {
    const list = [{ n: 1 }, { n: 2 }, { n: 3 }];
    for (let t = 0; t < times; t++) for (let i = 0, end = list.length; i < end; i++) list.push(list[i]);
    let sum = 0;
    for (let i = 0; i < list.length; i++) sum += list[i].n;
    return [list.length, sum, list[0] === list[3 << times - 1]];
}
function copied(n) {
    const long = [];
    for (let i = 0; i < n; i++) long.push({ i });
    const part = long.slice(10), whole = [...long];
    for (let i = 0; i < 5; i++) { part.push({ i }); whole.push(part[i]); long.push(i); }
    return [part.length, whole.length, long.length, part[n - 10].i, whole[n].i, long[n], long[10] === part[0]];
}
function closed(freeze) {
    const list = freeze([1, 2]);
    try {
        for (let i = 0; i < 4; i++) list.push(i);
    } catch (e) { return [e instanceof TypeError, list.length]; }
    return [false, list.length];
}
function itself() {
    const list = [];
    for (let i = 0; i < 40; i++) list.push(i % 2 ? list : i);
    return [list.length, list[1] === list, list[39][38]];
}
function protos(n) {
    const base = { hello() { return this.x + 1; } };
    let sum = 0;
    for (let i = 0; i < n; i++) sum += { __proto__: base, x: i }.hello();
    return sum;
}

for (const n of [1, 3, 100, 1000]) {
    say('graph', n, graph(n));
    say('chain', n, chain(n));
    say('mixed', n, mixed(n, 'text'));
    say('pairs', n, pairs(n));
    say('points', n, points(n));
    say('shapes', n, shapes(n));
    say('aliased', n, aliased(n));
    say('protos', n, protos(n));
}
say('doubled', doubled(8));
say('copied', copied(200));
say('closed', closed(Object.freeze), closed(x => x));
say('itself', itself());
Object.defineProperty(Object.prototype, 'back', { set() { throw new Error('a literal stores nothing'); }, configurable: true });
say('setter', graph(20) > 0 ? 'fine' : 'none');
delete Object.prototype.back;
console.log(out.join('\n'));
