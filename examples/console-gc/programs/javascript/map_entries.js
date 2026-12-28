// What a map gives is used while the map changes.
const log = [];
const make = (n) => new Map(Array.from({ length: n }, (_, i) => [i, { id: i, tags: ["t" + i] }]));
function replaced(n) {
  const m = make(n); let s = "";
  for (let i = 0; i < n; i++) { const a = m.get(i); m.set(i, { id: -i, tags: [] }); s += a.id + a.tags[0] + m.get(i).id + ","; }
  return s;
}
function removed(n) {
  const m = make(n); let s = "";
  for (let i = 0; i < n; i += 2) { const a = m.get(i), b = m.get(i + 1); m.delete(i); m.delete(i + 1); s += a.tags.length + a.tags[0] + (b ? b.tags[0] : "none") + ","; }
  return s + m.size;
}
function cleared(n) {
  let s = "";
  for (let i = 0; i < n; i++) { const m = make(12), a = m.get(i % 14); m.clear(); s += (a?.tags[0] ?? "-") + m.size; }
  return s;
}
function same(n) {
  // The register of the map gets what the map had.
  let s = 0;
  for (let i = 0; i < n; i++) { let m = new Map([[i, { id: i, next: new Map([[i, [i, i + 1]]]) }]]); m = m.get(i); s += m.id; m = m.next.get(i); s += m[1]; }
  return s;
}
function chain(n) {
  const m = new Map(); for (let i = 0; i < 40; i++) m.set(i, { id: i, next: (i * 7 + 3) % 40 });
  let s = 0;
  for (let i = 0; i < n; i++) { let at = m.get(i % 40); for (let k = 0; k < 5; k++) at = m.get(at.next); s += at.id; }
  return s;
}
function added(n) {
  const m = new Map(); let s = 0;
  for (let i = 0; i < n; i++) { const k = i % 37, was = m.get(k); if (was === undefined) m.set(k, [i]); else { was.push(i); s += was.length; } }
  for (const [k, v] of m) s += k * v.length;
  return s;
}
function other(things, n) {
  let s = "";
  for (let i = 0; i < n; i++) { const t = things[i % things.length]; const v = t.get(i % 5); s += (typeof v === "object" && v ? v.id : v) + " "; }
  return s;
}
function changed(n) {
  const m = make(20); let s = "";
  for (let i = 0; i < n; i++) { if (i === 15) m.get = (k) => ({ id: "own" + k }); s += m.get(i).id + " "; }
  return s;
}
class Own extends Map { get(k) { return super.get(k) ?? "own" + k; } }
class Plain extends Map {}
const own = new Own([[1, { id: 1 }]]), plain = new Plain([[2, { id: 2 }], [3, 7]]);
for (let r = 0; r < 3; r++) {
  log.push(replaced(30), removed(30), cleared(30), same(50), chain(200), added(400), changed(20));
  log.push(other([make(4), own, plain, { get: (k) => k * 2 }, new Map([[1, 1.5], [2, "text"], [3, null], [4, 1n]])], 60));
}

const w = new WeakMap(), key = {}; w.set(key, 1); let hits = 0;
for (let i = 0; i < 10; i++) { if (w.get(i % 2 ? key : i) === 1) hits++; }
const f = new Map([[1, "a"], ["1", "b"], [true, "c"], [1.5, "d"], [NaN, "e"], [null, "f"], [undefined, "g"]]); let t = "";
for (const k of [1, "1", true, 1.5, NaN, null, undefined, 2, "2", false, -0, 0]) t += f.get(k) + f.has(k) + " ";
for (let i = 0; i < 4; i += 0.5) t += f.get(i) + " ";
f.set(2, "z"); t += f.get(2);
log.push(hits, t);
{
  // Integers from 2^53 on are keys of their own, as the doubles they are.
  const m = new Map(), s = new Set();
  const keys = [2 ** 53, 2 ** 53 - 1, 2 ** 60, -(2 ** 60), -(2 ** 53), 2 ** 62, 2 ** 63, 2 ** 64, -(2 ** 63), 1e18, 0, -1, 1.5, NaN, Infinity];
  for (let i = 0; i < 4; i++) for (let k = 0; k < keys.length; k++) { m.set(keys[k], k + i); s.add(keys[k]); }
  const any = JSON.parse("[" + keys.map((k) => Number.isFinite(k) ? String(k) : "null").join(",") + "]");
  const read = (map, k) => map.get(k);
  log.push(m.size, s.size);
  for (const k of keys) log.push([k, m.get(k), m.has(k), s.has(k)].join());
  for (const k of any) log.push([k, read(m, k), read({ get: (x) => x }, k), s.has(k)].join());
  let hits = 0;
  for (let n = 2 ** 53 - 4; n < 2 ** 53 + 8; n += 2) if (m.has(n)) hits++;
  for (let n = 2 ** 60; n < 2 ** 63; n *= 2) if (s.has(n)) hits++;
  log.push(hits, [...m.keys()].join(), [...s].join());
  for (const k of keys) { m.delete(k); s.delete(k); }
  log.push(m.size, s.size);
}
console.log(log.join("\n"));
