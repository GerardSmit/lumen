// What everyday code does: array methods, closures, spread, destructuring, maps and sets,
// generators, classes with private fields, getters, exceptions, a store with listeners.
const people = Array.from({ length: 3000 }, (_, i) => ({ id: i, age: (i * 37) % 90, city: 'c' + (i % 23), score: ((i * 7919) % 1000) / 10, tags: new Set([i % 3, i % 5]) }));
let out = 0;
for (let r = 0; r < 25; r++) {
  const adults = people.filter((p) => p.age >= 18 && !p.tags.has(4));
  const by = new Map();
  for (const { city, score } of adults) { const g = by.get(city); if (g) g.push(score); else by.set(city, [score]); }
  const rows = [...by].map(([city, s]) => ({ city, mean: s.reduce((x, y) => x + y, 0) / s.length, top: Math.max(...s) })).sort((x, y) => y.mean - x.mean);
  out += rows[r % rows.length].mean + rows.findIndex((x) => x.city === 'c7') + adults.some((p) => p.age === 89 && p.score > 99);
}
class Store {
  #state; #listeners = new Set(); #version = 0;
  constructor(state) { this.#state = state; }
  get state() { return this.#state; }
  get version() { return this.#version; }
  subscribe(f) { this.#listeners.add(f); return () => this.#listeners.delete(f); }
  update(change) { this.#state = { ...this.#state, ...change(this.#state) }; this.#version++; for (const f of this.#listeners) f(this.#state, this.#version); }
}
const store = new Store({ count: 0, items: [], open: false });
let seen = 0;
const off = store.subscribe((s, v) => { seen += s.count + (v % 2); });
store.subscribe((s) => { if (s.items.length > 50) seen--; });
for (let i = 0; i < 9000; i++) store.update((s) => (i % 3 === 0 ? { count: s.count + 1 } : i % 3 === 1 ? { items: s.items.length > 60 ? [] : [...s.items, i] } : { open: !s.open }));
off();
function* walk(node) { yield node.value; for (const c of node.children) yield* walk(c); }
const grow = (depth, value) => ({ value, children: depth === 0 ? [] : [grow(depth - 1, value * 2), grow(depth - 1, value * 2 + 1)] });
let walked = 0;
for (let i = 0; i < 6; i++) for (const v of walk(grow(9, 1))) walked += v % 17;
const memo = new Map();
const lcs = (x, y) => { const key = x + '|' + y; if (memo.has(key)) return memo.get(key); const r = !x || !y ? 0 : x[0] === y[0] ? 1 + lcs(x.slice(1), y.slice(1)) : Math.max(lcs(x.slice(1), y), lcs(x, y.slice(1))); memo.set(key, r); return r; };
const common = lcs('the quick brown fox jumps over', 'a lazy dog sleeps under the box');
let caught = 0;
for (let i = 0; i < 6000; i++) { try { if (i % 3 === 0) throw new RangeError('bad ' + i); caught += i % 2; } catch (e) { caught += e.message.length; } finally { caught++; } }
const pipe = (...fs) => (x) => fs.reduce((v, f) => f(v), x);
const add = (n) => (x) => x + n;
const go = pipe(add(1), (x) => x * 2, add(-3), (x) => x % 1009);
let piped = 0;
for (let i = 0; i < 60000; i++) piped += go(i);
const matrix = Object.fromEntries(Array.from({ length: 200 }, (_, i) => ['k' + i, i]));
let keyed = 0;
for (let r = 0; r < 60; r++) { for (const k in matrix) keyed += matrix[k]; for (const [k, v] of Object.entries(matrix)) keyed += k.length * v; delete matrix['k' + r]; matrix['n' + r] = r; }
(async () => {
  let t = 0;
  const wait = async (n) => { await null; return n; };
  for (let i = 0; i < 4000; i++) t += await wait(i % 7);
  const all = await Promise.all(Array.from({ length: 500 }, (_, i) => wait(i)));
  console.log('modern', out.toFixed(4), seen, walked, common, caught, piped, keyed, t + all.length);
})();
