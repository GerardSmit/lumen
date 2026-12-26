const out = [], show = (...a) => { out.push(a.map(String).join(' ')); };
const shapes = [{ a: 1 }, { b: 2, a: 2 }, { c: 1, a: 3 }, { d: 1, a: 4 }, { e: 1, a: 5 }, { f: 1, a: 6, load: 7 }, { g: 1, a: 7 }, { load: { w: 5 }, a: 8 }];
function weigh(p) { const { a, load, none } = p; return a * 2 + (load === undefined ? 0 : typeof load === 'number' ? load : load.w) + (none ? 100 : 0) + (p.stack?.contact ?? 1); }
function total(n) { let s = 0; for (let i = 0; i < n; i++) s += weigh(shapes[i % 8]); return s; }
show(total(8000));
Object.prototype.none = 1; show(total(8)); delete Object.prototype.none; show(total(8000));
shapes[2].none = true; show(total(8));
Object.defineProperty(shapes[0], 'load', { get() { return 10; } }); show(total(8));
// What a field held is still in use when it is replaced, also as its last owner.
function swap(o, next) { const old = o.held; o.held = next; return old.id + o.held.id; }
const box = { held: { id: 1 } }; let t = 0; for (let i = 0; i < 3000; i++) t += swap(box, { id: i }); show(t, box.held.id);
function bump(o, d) { o.n = o.n + d; o.m = o.n * 2; return o.m - o.n; }
const c = { n: 0, m: 0 }; t = 0; for (let i = 0; i < 1000; i++) t += bump(c, 1); show(t, c.n, c.m);
c.n = 'x'; show(bump(c, 1), c.n); c.n = 5; show(bump(c, 1));
const z = Object.freeze({ n: 1, m: 1 }); let r; try { r = bump(z, 1); } catch { r = 0; } show(r, z.n);
function halves(x, y) { return { x: x / 2, y: y * 2 }; }
t = 0; for (let i = 0; i < 3000; i++) { const { x, y } = halves(i, 1); t += x + y; } show(t, JSON.stringify(halves(4, 1)));
function pick(c, o) { return { first: c ? o : null, second: o, third: 'x' + c }; }
t = 0; for (let i = 0; i < 3000; i++) { const p = pick(i % 2 === 0, box); p.extra = i; t += p.second.held.id; } show(t, Object.keys(pick(true, box)), ({ a: 1, a: 2 }).a);
// Copies of records of many shapes, with fields that these have or lack.
const poses = [{ sheet: 'a', frame: 1 }, { frame: 2, sheet: 'b', flip: true }, { hand: 3, sheet: 'c' }, { sheet: 'd', x: 1, y: 2, frame: 4 }, { k: 0, sheet: 'e' }];
function turn(p, i) { return { ...p, flip: false, frame: i, load: p }; }
t = 0; for (let i = 0; i < 3000; i++) { const p = poses[i % 5], q = turn(p, i); t += q.frame + Object.keys(q).length + (q.load === p ? 0 : 1000); }
show(t, JSON.stringify(turn(poses[2], 7)), poses[1].flip, poses[1].frame);
function copied(p) { return JSON.stringify({ ...p, z: 1 }); }
for (let i = 0; i < 50; i++) copied(poses[0]);
const odd = { sheet: 's' }; Object.defineProperty(odd, 'seen', { value: 1, enumerable: false });
show(copied(poses[0]), copied(odd), copied({ get sheet() { return 'g'; } }), copied([4, 5]), copied({ 2: 'n', a: 1 }), copied(null), copied('hi'), copied(Object.freeze({ a: 1 })));
Object.defineProperty(Object.prototype, 'z', { set() { out.push('set'); }, configurable: true }); show(copied(poses[0])); delete Object.prototype.z;
// An element that lives across a loop is no number because nothing nearby says otherwise.
const rows = [{ n: 1 }, { n: 2 }, null, 4];
function around(k, m) { const row = rows[k]; let s = 0; for (let i = 0; i < m; i++) s += i % 3; return row && row.n ? s + row.n : s; }
show(around(0, 10), around(1, 10), around(2, 10), around(3, 10), around(9, 10));
console.log(out.join('\n'));
