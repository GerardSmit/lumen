// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200,500 iters=5
'use strict';
const made = [];
function mk(n) {
  let c = n;
  const inc = () => { c = (c * 3 + 1) % 1009; return c; };
  const get = () => c > 0 && c < 2000;
  made.push(inc);
  if (n === 0) return [inc, get];
  const r = mk(n - 1);
  c += r[0]();
  return [() => r[0]() + inc(), () => r[1]() && get()];
}
function counterAt(n) {
  if (n === 0) { let k = 0; return () => ++k; }
  const f = counterAt(n - 1);
  f();
  return f;
}
for (let i = 0; i < __ITERS__; i++) {
  made.length = 0;
  const [f, ok] = mk(__N__);
  let s = 0;
  for (let j = 0; j < 20; j++) s = (s + f()) % 1000003;
  let t = 0;
  for (const m of made) t = (t * 7 + m()) % 1000003;
  const c = counterAt(__N__);
  if (i === 0 || i === __ITERS__ - 1) console.log(s, t, ok(), c(), c());
}
