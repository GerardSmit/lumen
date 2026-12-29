// An object that calls a method of its parent, while the parent is replaced and taken away.
const child = { __proto__: { say() { return 'base' + this.v; } }, v: 1, say() { return super.say() + '!'; } };
function said(n) { let t = 0; for (let i = 0; i < n; i++) t += child.say().length; return t; }
const show = f => { try { console.log(String(f())); } catch (e) { console.log(e.constructor.name); } };
show(() => said(5));
Object.setPrototypeOf(child, { say: () => 'x' }); show(() => said(5));
Object.setPrototypeOf(child, null); show(() => said(5));
Object.setPrototypeOf(child, { say: () => 'yy' }); show(() => said(5));

// Iterators whose steps are no objects.
const steps = (answer, n = 0) => ({ [Symbol.iterator]() { return { next() { if (n++ > 5) throw new RangeError('endless'); return answer; }, return() { console.log('closed'); return {}; } }; } });
function* through(it) { yield* it; }
for (const answer of [1, 'text', undefined, null, true, 7n, Symbol.iterator]) {
  show(() => { for (const x of steps(answer)) console.log(x); });
  show(() => { const [a, b] = steps(answer); return a + b; });
  show(() => [...steps(answer)].length);
  show(() => new Set(steps(answer)).size);
  show(() => { for (const x of through(steps(answer))) console.log(x); });
}
show(() => { let n = 0; for (const x of { [Symbol.iterator]() { return { next: () => ({ value: n, done: n++ > 3 }) }; } }) n += x; return n; });
show(() => { for (const x of { [Symbol.iterator]() { return { next: () => [] }; } }) return x; });
