const { a, b: { c = 5, ...others }, ...rest } = { a: 1, b: { d: 4, e: 6 }, f: 7, g: 8 };
console.log(a, c, JSON.stringify(others), JSON.stringify(rest));
const [x = 10, [y, z = 3] = [2], ...tail] = [undefined, undefined, 9, 8];
console.log(x, y, z, tail.join(','));
function f(p, q = p * 2, ...more) { return [p, q, more.length, arguments.length].join('/'); }
console.log(f(1), f(1, 2, 3, 4));
const arrow = (...args) => args.reduce((s, v) => s + v, 0);
console.log(arrow(...[1, 2], ...[3]), Math.min(...[4, 2, 8]));
const tag = (s, ...v) => s.raw.map((r, i) => r + (v[i] ?? '')).join('');
console.log(tag`a${1}b${2}c\n`);
console.log(`${1 + 1} and ${'nested ' + `${'deep'}`}`);
outer: for (let i = 0; i < 3; i++) {
  for (let j = 0; j < 3; j++) {
    if (j === 2) continue outer;
    if (i === 2) break outer;
    console.log('ij', i, j);
  }
}
const o = { a: { b: null } };
console.log(o?.a?.b?.c, o.x?.y.z, o.a.b ?? 'fallback', (o.n ||= 4), (o.n &&= 6), (o.m ??= 1));
const merged = { ...{ p: 1, q: 2 }, q: 3, ...null };
console.log(JSON.stringify(merged));
switch (typeof 1n) { case 'bigint': console.log('big'); case 'x': console.log('fall'); break; default: console.log('no'); }
let n = 0;
do { n += 2; } while (n < 5);
console.log(n, [1, 2, 3].at(-1), Object.fromEntries([['k', 1]]).k);
console.log(((a, b) => a + b).length, (function () { return typeof arguments; })());
var hoisted = typeof later;
function later() {}
console.log(hoisted);
