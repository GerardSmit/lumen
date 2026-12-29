// Rest patterns over every kind of source, against a plain walk with the iterator protocol.
const out = [];
const show = (v) => typeof v === 'symbol' ? 'sym' : JSON.stringify(v, (k, x) => x === undefined ? 'undef' : x);
function plain(source, skip) {
  const it = source[Symbol.iterator](); const first = [];
  for (let i = 0; i < skip; i++) { const s = it.next(); first.push(s.done ? undefined : s.value); }
  const rest = []; for (;;) { const s = it.next(); if (s.done) break; rest.push(s.value); }
  return [first, rest];
}
const three = [
  (s) => { const [...r] = s; return [[], r]; },
  (s) => { const [a, ...r] = s; return [[a], r]; },
  (s) => { const [a, , b, ...r] = s; return [[a, b], r]; },
];
function* gen(n) { for (let i = 0; i < n; i++) yield i * 2; }
class Bag { constructor(n) { this.n = n; } *[Symbol.iterator]() { yield* gen(this.n); } }
const range = (n) => Array.from({ length: n }, (_, i) => i);
const makers = {
  list: (n) => range(n),
  objects: (n) => range(n).map((i) => ({ i })),
  texts: (n) => range(n).map((i) => 't' + i),
  text: (n) => 'aé€😀z'.repeat(n).slice(0, n),
  set: (n) => new Set(range(n)),
  map: (n) => new Map(range(n).map((i) => [i, 'v' + i])),
  entries: (n) => range(n).entries(),
  keys: (n) => range(n).keys(),
  values: (n) => range(n).values(),
  mapkeys: (n) => new Map(range(n).map((i) => [i, i])).keys(),
  gen: (n) => gen(n),
  bag: (n) => new Bag(n),
  typed: (n) => new Uint8Array(range(n)),
  floats: (n) => Float64Array.from(range(n), (x) => x / 2),
  holes: (n) => { const l = range(n); if (n > 2) delete l[n - 1]; if (n > 5) delete l[4]; return l; },
};
for (const [name, make] of Object.entries(makers)) {
  for (const n of [0, 1, 2, 3, 5, 12, 40, 700]) {
    for (let skip = 0; skip < 3; skip++) {
      const [first, rest] = three[skip](make(n));
      const [f, r] = plain(make(n), [0, 1, 3][skip]);
      if (skip === 2) f.splice(1, 1);
      if (show(first) !== show(f) || show(rest) !== show(r) || rest.length !== r.length) out.push(`${name} ${n} ${skip}: ${show(rest).slice(0, 60)} / ${show(r).slice(0, 60)}`);
      rest.push('end'); rest[0] = 'start';
      if (rest.length > 1 && (rest[0] !== 'start' || rest[rest.length - 1] !== 'end')) out.push('write ' + name);
    }
  }
}
console.log('differences ' + out.length + ' ' + out.slice(0, 5).join(' | '));

// The rest is a list of its own.
{
  const base = range(600).map((i) => ({ i })); const [a, b, ...r] = base;
  r[0] = 'x'; base[5] = 'y'; r.push(1); base.length = 10;
  console.log(a.i + ' ' + b.i + ' ' + r.length + ' ' + r[0] + ' ' + r[3].i + ' ' + r[597].i + ' ' + base[2].i + ' ' + base[5]);
}
// Defaults and nested patterns read the source while it changes.
{
  const l = [1, undefined, 3, 4, 5];
  const [a, b = (l.push(6), l[3] = 'n', 'd'), ...r] = l;
  console.log(show([a, b, r]));
}
{
  const l = [[1, 2, 3, 4], [5, 6, 7]];
  const [[a, ...b], [c, ...d], ...e] = l;
  console.log(show([a, b, c, d, e]));
}
// Into an existing list, a field and a nested pattern.
{
  const o = {}; let x, y;
  [x, ...o.rest] = [1, 2, 3]; [x, ...[y, ...o.more]] = [4, 5, 6, 7];
  console.log(show([x, y, o]));
}
// Errors and closing.
{
  let closed = 0;
  const it = { [Symbol.iterator]() { let n = 0; return { next() { if (n === 3) throw new Error('stop'); return { value: n++, done: false }; }, return() { closed++; return {}; } }; } };
  try { const [a, ...r] = it; console.log(show(r)); } catch (e) { console.log(e.message + ' ' + closed); }
  try { const [a, ...r] = 5; console.log(show(r)); } catch (e) { console.log(e.constructor.name); }
  try { const [a, ...r] = null; console.log(show(r)); } catch (e) { console.log(e.constructor.name); }
}
// A changed step is asked for every element.
{
  const proto = Object.getPrototypeOf([][Symbol.iterator]()); const old = proto.next; let n = 0;
  proto.next = function () { n++; return old.call(this); };
  const [a, ...r] = [1, 2, 3, 4];
  proto.next = old;
  console.log(show(r) + ' ' + n);
  const own = Array.prototype[Symbol.iterator];
  Array.prototype[Symbol.iterator] = function* () { for (let i = this.length; i--;) yield this[i]; };
  const [b, ...q] = [1, 2, 3, 4];
  Array.prototype[Symbol.iterator] = own;
  console.log(b + show(q));
}
// In a loop, where the registers are used again.
{
  let s = 0;
  for (let i = 0; i < 3000; i++) { const [a, ...r] = i % 3 ? [i, i + 1, i + 2] : new Set([i, 1]); const [...c] = r; s += a + r.length * c[0]; }
  console.log(String(s));
}
