// crosstest-stress: depths=1,8,50,95,96,97,100,120,128,200 iters=10
'use strict';
let seen = 0;
function finite(v) { return Number.isFinite(v) && v >= 0; }
function viaValueOf(n) {
  if (n === 0) return finite(3) ? 1 : 0;
  const o = { valueOf() { seen++; return viaValueOf(n - 1) + 1; } };
  return +o;
}
function viaToString(n) {
  if (n === 0) return 'x';
  const o = { toString() { return viaToString(n - 1) + 'y'; } };
  return `${o}`;
}
function viaGetter(n) {
  if (n === 0) return 0;
  const o = { get v() { return viaGetter(n - 1) + 1; } };
  return o.v;
}
function viaProxy(n) {
  if (n === 0) return 0;
  const p = new Proxy({}, { get(t, k) { return k === 'v' ? viaProxy(n - 1) + 1 : undefined; } });
  return p.v;
}
function viaIterator(n) {
  if (n === 0) return [0];
  const it = { [Symbol.iterator]() { let done = false; return { next() { if (done) return { done: true }; done = true; return { value: viaIterator(n - 1)[0] + 1, done: false }; } }; } };
  return [...it];
}
function viaJson(n) {
  if (n === 0) return 0;
  return JSON.parse('{"a":1}', (k, v) => (k === 'a' ? viaJson(n - 1) + v : v)).a;
}
class Node {
  constructor(n) { this.n = n; }
  get depth() { return this.n === 0 ? 0 : new Node(this.n - 1).depth + 1; }
  static make(n) { return n === 0 ? finite(n) && new Node(0) : Node.make(n - 1); }
}
for (let i = 0; i < __ITERS__; i++) {
  const r = [viaValueOf(__N__), viaToString(__N__).length, viaGetter(__N__), viaProxy(__N__), viaIterator(__N__)[0], viaJson(__N__), new Node(__N__).depth, Node.make(__N__).n];
  if (i === 0 || i === __ITERS__ - 1) console.log(r.join(' '), seen > 0);
}
