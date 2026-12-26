const out = [], log = (...a) => out.push(a.join(' '));
const make = (n) => ({ x: n, name: 'n' + n, list: [n, n + 1] });
// Some ways out come before most of the function. What one call leaves must not show in the next one.
function work(k, o) {
  var a, b, c, d;
  if (k === 0) return o.name;
  if (k === 1) { a = o.list; return a; }
  for (const v of o.list) { if (v === k) return [v, b, c]; d = { v }; }
  const all = [k + 1, k + 2, k + 3, k + 4, k + 5, k + 6, k + 7, k + 8, k + 9, k + 10, k + 11, k + 12, k + 13, k + 14, k + 15, k + 16, k + 17, k + 18, k + 19, k + 20, k + 21, k + 22, k + 23, k + 24, k + 25, k + 26, k + 27, k + 28, k + 29, k + 30, k + 31, k + 32, k + 33, k + 34, k + 35, k + 36, k + 37, k + 38, k + 39, k + 40, k + 41, k + 42, k + 43, k + 44, k + 45, k + 46, k + 47, k + 48, k + 49, k + 50, k + 51, k + 52, k + 53, k + 54, k + 55, k + 56];
  if (k === 5) { b = all; c = o; }
  let s = 0;
  for (const v of all) s += v;
  return [s, typeof a, typeof b, typeof c, d === undefined ? 'none' : d.v].join();
}
for (let round = 0; round < 2; round++) for (const k of [0, 5, 1, 9, 3, 7]) log(work(k, make(3)));

// Small functions on objects, which share a variable that changes later.
let size = 4;
const at = (p) => p.y * size + p.x;
const has = (mask, p) => Number.isInteger(p.x) && Number.isInteger(p.y) && p.x >= 0 && p.x < size && p.y >= 0 && p.y < size && !!mask[at(p)];
const visible = (map, p) => has(map.cells, p);
const map = { cells: new Uint8Array(16).map((_, i) => (i % 3 === 0 ? 1 : 0)) };
const count = () => { let c = 0; for (let y = -1; y < 6; y++) for (let x = -1; x < 6; x++) if (visible(map, { x, y })) c++; return c; };
log(count(), visible(map, { x: 1.5, y: 0 }), visible(map, Object.create({ x: 0, y: 3 })));
let reads = 0;
log(visible(map, { get x() { reads++; return 1; }, y: 1 }), reads);
const shrink = () => { size = 3; };
shrink();
log(count());

// The same field twice, with a call in between and without one.
const twice = (o, change) => { const v = o.v; change(o); return v + o.v + o.v; };
const others = [(o) => { o.w = 2; o.v = 5; }, (o) => { delete o.v; }, () => {}];
for (let i = 0; i < 6; i++) log(twice({ v: 1 }, others[i % 3]));
console.log(out.join('\n'));
