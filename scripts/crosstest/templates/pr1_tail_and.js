// crosstest-stress: depths=1,8,50,95,96,97,98,100,119,120,121,128,200,500,1000 iters=20
'use strict';
let hits = 0;
let total = 0;
function finite(v) { return Number.isFinite(v) && Number.isFinite(Math.fround(v)); }
function both(a, b) { hits++; return a > 0 && finite(b); }
function pick(a) { return a > 2 ? both(a, a) : finite(a); }
function either(a) { return a < 0 || finite(a); }
function sum3(a, b, c) { return a + b + c; }
function deep(n) {
  if (n === 0) return [finite(2), finite(), finite('x'), both(1, 2), pick(3), either(-1), typeof String].join();
  const r = deep(n - 1);
  total = sum3(total, 1, 0);
  return r;
}
function deepTail(n, acc) {
  if (n === 0) return acc > 0 && finite(acc);
  return deepTail(n - 1, acc + 1);
}
function deepArrow(n) {
  const f = (x) => x > 0 && finite(x);
  if (n === 0) return f(1);
  const r = deepArrow(n - 1);
  return r && f(n);
}
function deepMixed(n) {
  if (n === 0) return pick(5) ? 1 : 0;
  const a = deepMixed(n - 1);
  const b = both(n, a) ? 2 : 3;
  return a + b;
}
for (let i = 0; i < __ITERS__; i++) {
  const s = deep(__N__);
  const t = deepTail(__N__, i);
  const u = deepArrow(__N__);
  const m = deepMixed(__N__);
  const k = sum3(i, 2, 3);
  if (i === 0 || i === __ITERS__ - 1) console.log(i, s, t, u, m, k);
}
console.log(hits, total);
