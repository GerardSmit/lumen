// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200 iters=10
'use strict';
let calls = 0;
function key(x) { calls++; return (x * 7) % 11; }
function viaSort(n) {
  if (n === 0) return 1;
  let inner = 0;
  const a = [3, 1, 2];
  a.sort((x, y) => { if (inner === 0) inner = viaSort(n - 1) + 1; return key(x) - key(y) || x - y; });
  return inner + a[0];
}
function viaMap(n) {
  if (n === 0) return 0;
  return [n - 1].map(viaMap)[0] + 1;
}
function viaReduce(n) {
  if (n === 0) return 0;
  return [1, 2].reduce((acc, v) => acc + (v === 1 ? viaReduce(n - 1) : 1), 0);
}
function viaReplace(n) {
  if (n === 0) return 'z';
  return 'ab'.replace('a', () => viaReplace(n - 1));
}
function viaFind(n) {
  if (n === 0) return 0;
  const r = [5, n - 1].find((v) => v < 5 || v === 5 && false);
  return (r === undefined ? 0 : viaFind(r)) + 1;
}
function tailAnd(x) { return x > 0 && key(x) >= 0; }
function viaFilter(n) {
  if (n === 0) return [1, 2, 3].filter(tailAnd).length;
  return [n].filter(() => true).map((v) => viaFilter(v - 1))[0] + 1;
}
for (let i = 0; i < __ITERS__; i++) {
  const r = [viaSort(__N__), viaMap(__N__), viaReduce(__N__), viaReplace(__N__).length, viaFind(__N__), viaFilter(__N__)];
  if (i === 0 || i === __ITERS__ - 1) console.log(r.join(' '));
}
console.log(calls > 0);
