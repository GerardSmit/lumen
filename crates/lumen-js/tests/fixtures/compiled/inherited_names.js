// for in over inherited names, hidden names, lists, and changes meanwhile
const log = []; const put = (...a) => log.push(a.join(' '));
const keys = o => { let s = ''; for (const k in o) s += k + ','; return s; };
function run(n) {
  const base = { a: 1, b: 2, 7: 0 }, mid = Object.create(base, { b: { value: 1, enumerable: false }, c: { value: 2, enumerable: true } }), top = Object.create(mid); top.d = 1; top.a = 2; top[3] = 1;
  put(keys(base), keys(mid), keys(top)); delete top.a; put(keys(top)); base.z = 1; put(keys(top)); Object.defineProperty(top, 'z', { value: 1, enumerable: false, configurable: true }); put(keys(top)); delete top.z; put(keys(top));
  const l = [1, , 3]; l.x = 1; put(keys(l), keys([]), keys([1, 2]), keys(new Array(3)), keys('text'), keys(null), keys(5), keys(Object('ab')));
  const sub = Object.create(l); sub.y = 1; sub[0] = 1; put(keys(sub)); const named = [1, 2]; named[70000] = 1; named[4294967295] = 2; put(keys(named)); const frozen = Object.freeze([1, 2]); put(keys(frozen));
  const h = [1, 2, 3]; Object.defineProperty(h, 1, { enumerable: false }); put(keys(h)); const big = Array.from({ length: 70 }, (_, i) => i); put(keys(big).length);
  let s = ''; const o = Object.create({ p: 1, q: 2, r: 3 }); o.k = 1; for (const k in o) { s += k; if (k === 'k') delete Object.getPrototypeOf(o).q; if (k === 'p') o.late = 1; } put(s);
  s = ''; const m = [1, 2, 3, 4]; for (const k in m) { s += k; if (k === '0') delete m[2]; if (k === '1') m.length = 3; } put(s);
  s = ''; for (const k in { a: 1, b: 2, [Symbol('s')]: 3, 2: 0, 1: 0 }) s += k; put(s); class A { #p = 1; f = 2; get g() { return 1; } } put(keys(new A), keys(class { static s = 1; }));
  put(keys(new Uint8Array(3)), keys(Object.create(new Uint8Array(2)))); put(keys(new Proxy({ a: 1, b: 2 }, { ownKeys: () => ['b', 'a'] })), keys(Object.create(new Proxy({ a: 1 }, {})))); (function () { put(keys(arguments)); })(1, 2);
  const deep = [1, 2, 3, 4, 5].reduce((p, i) => { const o = Object.create(p); o['k' + i] = i; o.same = i; return o; }, null); put(keys(deep)); if (n % 50 === 0) { Object.prototype.shown = 1; put(keys({ a: 1 }), keys([1])); delete Object.prototype.shown; Array.prototype.shown = 1; put(keys([1])); delete Array.prototype.shown; }
}
for (let i = 0; i < 300; i++) run(i);
const parts = []; let last = ''; for (const p of log) { if (p !== last) parts.push(p); last = p; } console.log(parts.length + '\n' + parts.slice(0, 60).join('\n') + '\n' + parts.slice(-60).join('\n'));
