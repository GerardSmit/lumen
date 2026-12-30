import { clamp, sum_by, first_where, ratio } from 'folds';
import * as all from 'folds';
// The same natives where a compiler cannot know which they are.
const native = [clamp, sum_by, first_where, ratio].map(f => (...a) => f.apply(null, a));
const show = v => typeof v + ':' + (Object.is(v, -0) ? '-0' : String(v));
const outcome = f => { try { return show(f()); } catch (e) { return e.name + ': ' + e.message; } };
const odd = [0, -0, 1, -1, 1.5, NaN, Infinity, -Infinity, 2147483647, 2147483648, -2147483649, 4294967295, 4294967296, 1e300, '3', 'x', '', null, undefined, true, false, {}, [], [7], { valueOf() { return 4; } }, 10n, Symbol.iterator];
let checked = 0, bad = 0;
const same = (name, a, b) => { checked++; if (a !== b) { bad++; if (bad < 20) console.log('differs ' + name + ' | ' + a + ' | ' + b); } };
for (const a of odd) for (const b of odd) {
  same('clamp1', outcome(() => clamp(a, b, 5)), outcome(() => native[0](a, b, 5)));
  same('clamp2', outcome(() => clamp(2, a, b)), outcome(() => native[0](2, a, b)));
  same('ratio', outcome(() => ratio(a, b, false)), outcome(() => native[3](a, b, false)));
  same('ratio2', outcome(() => all.ratio(3, a, b)), outcome(() => native[3](3, a, b)));
  // Small ranges only.
  const few = v => typeof v !== 'number' || Math.abs(v) < 100 || !Number.isInteger(v) || Math.abs(v) > 4294967295;
  if (few(a)) {
    same('sum1', outcome(() => sum_by(a, b)), outcome(() => native[1](a, b)));
    same('sum2', outcome(() => sum_by(a, () => b)), outcome(() => native[1](a, () => b)));
    if (few(b)) same('first', outcome(() => first_where(a, b, i => i > 3)), outcome(() => native[2](a, b, i => i > 3)));
  }
  same('truth', outcome(() => first_where(0, 4, i => i > 1 ? a : b)), outcome(() => native[2](0, 4, i => i > 1 ? a : b)));
}
same('few', outcome(() => clamp(1)), outcome(() => native[0](1)));
same('more', outcome(() => clamp(1, 2, 3, 4)), outcome(() => native[0](1, 2, 3, 4)));
same('thrown', outcome(() => sum_by(3, i => { if (i === 1) throw new RangeError('stop ' + i); return i; })), outcome(() => native[1](3, i => { if (i === 1) throw new RangeError('stop ' + i); return i; })));
let order = '';
sum_by(3, i => { order += i; return i; });
console.log(order, checked, bad);
const object = { clamp: (a, b, c) => 'mine ' + a + b + c };
console.log(object.clamp(1, 2, 3), all.clamp(9, 2, 3));
const N = 3000000;
function bench(name, f) { let best = 1e9, r; for (let k = 0; k < 5; k++) { const t = performance.now(); r = f(); best = Math.min(best, performance.now() - t); } console.log(name, (best * 1e6 / N).toFixed(1), r); }
bench('clamp', () => { let s = 0; for (let i = 0; i < N; i++) s += clamp(i, 10, 1000); return s; });
bench('sum_by', () => sum_by(N, i => i * 0.5));
bench('sum_by short', () => { let s = 0; for (let i = 0; i < N; i += 3) s += sum_by(3, k => k + i); return s; });
bench('first_where', () => first_where(0, N, i => i === N - 1));
