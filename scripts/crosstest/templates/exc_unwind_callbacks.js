// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200 iters=10
'use strict';
let state = 0;
function thrower(n) { if (n === 0) throw { code: 7 }; return n; }
function bySort(n) {
  if (n === 0) thrower(0);
  const a = [2, 1];
  let r = 0;
  a.sort((x, y) => { if (r === 0) r = bySort(n - 1) + 1; return x - y; });
  return r;
}
function byMap(n) { return n === 0 ? thrower(0) : [n - 1].map(byMap)[0] + 1; }
function catchAt(n, at) {
  if (n === at) {
    try { return byMap(n); } catch (e) { state++; return -e.code; }
  }
  return catchAt(n + 1, at) + 1;
}
function finallyChain(n) {
  if (n === 0) thrower(0);
  try { return finallyChain(n - 1); } finally { state += 2; }
}
function rethrow(n) {
  if (n === 0) thrower(0);
  try { return [n - 1].map(rethrow)[0]; } catch (e) { e.code += 1; throw e; }
}
function ok(x) { return x > 0 && thrower(x) > 0; }
for (let i = 0; i < __ITERS__; i++) {
  const out = [];
  try { out.push(bySort(__N__)); } catch (e) { out.push('s' + e.code); }
  try { out.push(byMap(__N__)); } catch (e) { out.push('m' + e.code); }
  out.push(catchAt(0, __N__ >> 1));
  try { out.push(finallyChain(__N__)); } catch (e) { out.push('f' + e.code); }
  try { out.push(rethrow(__N__)); } catch (e) { out.push('r' + e.code); }
  out.push(ok(5), state);
  if (i === 0 || i === __ITERS__ - 1) console.log(out.join(' '));
}
