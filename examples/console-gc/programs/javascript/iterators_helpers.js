function* naturals() { let n = 1; while (true) yield n++; }
function* take(it, n) { let i = 0; for (const x of it) { if (i++ >= n) return; yield x; } }
console.log([...take(naturals(), 5)].join(','));
const evens = naturals().filter((x) => x % 2 === 0).map((x) => x * x).take(4).toArray();
console.log(evens.join(','));
console.log(naturals().drop(3).take(2).toArray().join(','));
console.log(naturals().take(5).reduce((a, b) => a + b, 0), naturals().take(3).some((x) => x === 2));
function* inner() { const got = yield 'a'; console.log('got', got); return 'done'; }
function* outer() { const r = yield* inner(); console.log('r', r); yield 'b'; }
const g = outer();
console.log(g.next().value, g.next('hello').value, g.next().done);
const iterable = { from: 1, to: 4, [Symbol.iterator]() { let c = this.from, t = this.to; return { next: () => (c <= t ? { value: c++, done: false } : { value: undefined, done: true }) }; } };
console.log(Array.from(iterable).join(','), Math.max(...iterable));
const [first, , third, ...restItems] = iterable;
console.log(first, third, restItems.join(','));
const es = Object.entries({ a: 1, b: 2 }).map(([k, v]) => k + v);
console.log(es.join(','));
const closed = [];
function* guarded() { try { yield 1; yield 2; } finally { closed.push('closed'); } }
for (const v of guarded()) { if (v === 1) break; }
console.log(closed.join(','));
console.log([...[10, 20].entries()].map((e) => e.join(':')).join(','));
