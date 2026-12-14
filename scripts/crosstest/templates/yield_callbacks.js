// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200 iters=10
'use strict';
let log = 0;
function* counter(n) {
  for (let i = 0; i < n; i++) {
    try { yield i; } finally { log++; }
  }
}
function* nested(n) {
  if (n === 0) { yield 1; return; }
  yield* nested(n - 1);
  yield n;
}
function* throwing(n) {
  for (let i = 0; i < n; i++) { if (i === 3) throw new Error('g' + i); yield i; }
}
function deepConsume(n) {
  if (n === 0) return Array.from(counter(5), (v) => v * 2).reduce((a, b) => a + b, 0);
  const r = deepConsume(n - 1);
  return r && [...counter(2)].length + r - 2;
}
function sortByGen(n) {
  const g = counter(1000);
  const a = [5, 3, 9, 1];
  a.sort((x, y) => { g.next(); return x - y; });
  let s = 0;
  for (const v of nested(Math.min(n, 60))) s += v;
  return a.join(',') + ':' + s;
}
function catchGen(n) {
  let s = 0;
  try { for (const v of throwing(n)) s += v; } catch (e) { s += e.message.length; }
  return s;
}
for (let i = 0; i < __ITERS__; i++) {
  const r = [deepConsume(__N__), sortByGen(__N__), catchGen(10), log > 0];
  const early = counter(10);
  for (const v of early) if (v === 2) break;
  if (i === 0 || i === __ITERS__ - 1) console.log(r.join(' '));
}
