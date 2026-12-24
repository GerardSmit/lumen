const out=[]; const log=(...a)=>out.push(a.join(' '));
function sum(...xs) { let s = 0; for (let i = 0; i < xs.length; i++) s += xs[i]; return s; }
function sum2() { let s = 0; for (let i = 0; i < arguments.length; i++) s += arguments[i]; return s; }
function fmt(a, ...rest) { return a + ':' + rest.length + ':' + rest.join(); }
function first(a) { return arguments.length > 1 ? arguments[1] : a; }
function keep(...xs) { return xs; } function keepA() { return arguments; }
function self() { return this.v + arguments.length; } const o = { v: 3, self, m(...r) { return this.v + r.length; } };
// Long enough not to run in place.
function big(n, ...xs) { let t = 0; for (let k = 0; k < n; k++) { t = (t * 31 + xs.length + k) | 0; if (t & 1) t ^= xs[k % xs.length] | 0; else t += k; for (let j = 0; j < 2; j++) t = (t + (xs[j] | 0) * j) | 0; } if (n > 1) return (t + big(n - 1, ...xs)) | 0; return t; }
function rec(n, a) { return n === 0 ? arguments.length : rec(n - 1, a, n) + rec(n - 1, a) % 2; }
function thrower(...xs) { if (xs[0] > 990) throw new RangeError('x' + xs.length); return xs[0]; }
function mutate() { arguments[0] = 9; return arguments[0] + arguments.length; } function strictMutate(a) { 'use strict'; arguments[0] = 9; return a + arguments[0]; } function aliased(a) { a = 5; return arguments[0]; }
function run(f, n) { let k = 0; for (let i = 0; i < n; i++) { const v = f(i); k = (k + (typeof v === 'number' ? v : String(v).length)) | 0; } return k; }
const cases = [i => sum(), i => sum(i), i => sum(i, 1), i => sum(i, 1, 2), i => sum(1, 2, 3, 4, 5, i), i => sum(1, 2, 3, 4, 5, 6, 7, 8, i), i => sum2(i), i => sum2(i, i), i => sum2(i, i, 1.5), i => fmt(i), i => fmt(i, 1), i => fmt(i, 1, 'b'), i => first(i), i => first(i, 7), i => keep(i, 2).length, i => keep(i, i)[1], i => keepA(i, 3)[1], i => o.self(i), i => o.self(), i => o.m(1, 2), i => o.m(),
  i => big(i & 3, i, 2), i => big(3, i), i => big(2, 1, 2, i), i => rec(i & 7, 1), i => mutate(i), i => mutate(), i => strictMutate(i), i => aliased(i), i => { try { return thrower(i, 1); } catch (e) { return e.message; } }, i => fmt(i, ...[1, 2, 3].slice(i & 3))];
for (let r = 0; r < 3; r++) for (const f of cases) log(run(f, 1000));
function mixed(n) { let k = 0; for (let i = 0; i < n; i++) { const f = i & 1 ? sum : sum2; k += f(i, 1) + f(i) + f(); } return k; } for (let r = 0; r < 4; r++) log(mixed(1000));
class A { constructor(...a) { this.n = a.length; } } class B extends A { constructor(...a) { super(...a, 1); this.k = a[0]; } } log(run(i => new A(i, 2).n, 1000), run(i => new B(i, 2).n + new B(i).k, 1000));
function deep(n, ...r) { return n ? deep(n - 1, ...r) + 1 : r.length; } log(deep(300, 1, 2), run(i => deep(i & 15, i), 1000));
log([1, 2, 3].map(sum).join(), [3, 1, 2].sort((...p) => p[0] - p[1]).join());
function late(...xs) { return new Error('e').stack.split('\n').length > 1 ? xs.length : -1; } log(run(i => late(i, 1), 400));
console.log(out.join('\n'));
