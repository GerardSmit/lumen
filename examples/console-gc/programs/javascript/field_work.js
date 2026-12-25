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
console.log(out.join('\n'));
