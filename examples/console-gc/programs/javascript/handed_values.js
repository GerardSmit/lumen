const out = [], log = (...a) => out.push(a.join(' '));
const mid = (o, x, y) => { if (o.deep) return mid(o.deep, x + 1, y); o.n = x; return x * y - o.k; };
const run = (o, a) => { const b = a * 2; return mid(o.inner, b, b + 1) * 2 - a; };
const o = { inner: { k: 3, n: 0, deep: null } }, p = { inner: { k: 0, n: 0, deep: { k: 1, n: 0, deep: null } } };
{ let s = 0; for (let i = 0; i < 5; i++) s += run(o, i); log(s, o.inner.n); }
log(run(p, 1), p.inner.deep.n);
// The result is not always the number that it is used as.
const pick = (i, x) => i === 3 ? 'text' : i === 4 ? undefined : i === 5 ? '7' : x * i;
const doubled = (i, x) => { const v = pick(i, x * 1); return v * 2; };
log(doubled(2, 5), doubled(3, 5), doubled(4, 5), doubled(5, 5));
// A handler reads what was handed over.
const fails = (o, x) => { if (x > 3) throw new Error('t' + x); return x + o.k; };
const safe = (o, a) => { const x = a * 2; let r; try { r = fails(o.inner, x) * 2; } catch (e) { r = e.message + ':' + x + ':' + o.inner.k; } return r; };
log(safe(o, 1), safe(o, 2));
// The only other owner lets go of an argument during the call.
const holder = { v: null }, drops = (v, x) => { holder.v = null; const made = []; for (let i = 0; i < 50; i++) made.push({ k: i }); return v.k * x + made.length; };
const freed = (a) => { const x = a * 3; return drops(holder.v, x) - 1; };
{ let s = 0; for (let i = 0; i < 4; i++) { holder.v = { k: 6 }; s += freed(i); } log(s); }
// Other functions, and none, take the place of the one that was called.
let callee = (x, y) => x * y;
const calls = (n) => { const a = n * 1.5; return callee(a, a) - 1; };
{ const seen = [calls(4)]; callee = (x, y) => x + y; seen.push(calls(4)); callee = Math.max; seen.push(calls(4)); callee = {}; try { calls(4); } catch (e) { seen.push(e.name); } log(...seen); }
const defaults = (x, y = 4, ...rest) => x * y + rest.length;
const given = (a) => { const x = a * 2; return defaults(x) * 1 + defaults(x, undefined) * 1 + defaults(x, 1, 2, 3) * 1; };
log(given(1));
class Scaled { constructor() { this.k = 2; } by(x) { return x * this.k; } }
const scaled = new Scaled(), through = (a) => { const x = a + 0.5; return scaled.by(x) * 2; };
log(through(1), through(2));
const fib = (o, n) => n < 2 ? n * o.one : fib(o, n - 1) + fib(o, n - 2);
log(fib({ one: 1 }, 15));
const signed = (o, x) => x * o.z, zero = (o, a) => { const v = signed(o, a * 1); return 1 / (v * 1); };
log(zero({ z: 0 }, 1), zero({ z: 0 }, -1));
console.log(out.join('\n'));
