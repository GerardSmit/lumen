// What a kept construction or lookup relied on changes while a loop runs, and so do names that none relied on.
const out = [];
function P(a, b) { this.a = a; this.b = b; }
P.prototype.sum = function () { return this.a + this.b; };
let s = 0;
for (let k = 0; k < 3000; k++) {
  if (k === 1000) P.prototype.sum = function () { return this.a * 2; };
  if (k === 2000) P.prototype = { sum() { return -1; }, tag: 'new' };
  const p = new P(k, 1);
  s += p.sum();
  if (k % 1000 === 999) out.push(s, p instanceof P, p.constructor === P, Object.getPrototypeOf(p) === P.prototype, p.tag);
}
function Q(a) { if (a % 2) return { odd: a }; this.even = a; }
for (let k = 0; k < 40; k++) out.push(Object.keys(new Q(k)).join());
function R(...r) { this.n = r.length; this.t = new.target === R; }
for (let k = 0; k < 20; k++) out.push(new R(1, 2, 3).n, new R().n, new R(k).t);
function D(a, b = a + 1) { this.x = [a, b]; }
for (let k = 0; k < 20; k++) out.push(new D(k).x.join(), new D(k, 0).x.join(), new D().x.length);
function N() { if (!new.target) return 'called'; this.made = true; }
for (let k = 0; k < 20; k++) out.push(N(), new N().made);
function Z() { this.z = 1; } Z.prototype = 5;
for (let k = 0; k < 20; k++) out.push(new Z().z, typeof new Z().hasOwnProperty);
const made = []; for (let k = 0; k < 4; k++) { function C(a) { this.v = a + k; } C.prototype.k = k; made.push(C); }
for (let i = 0; i < 40; i++) for (const C of made) { const c = new C(i); out.push(c.v, c.k, c instanceof C); }
class E extends P { constructor(a) { super(a, 7); this.e = 1; } }
P.prototype.sum = function () { return this.b; };
for (let k = 0; k < 40; k++) { const e = new E(k); out.push(e.a, e.b, e.e, e instanceof P, typeof e.sum); }
function T() { throw new Error('no'); }
for (let k = 0; k < 20; k++) try { new T(); } catch (e) { out.push(e.message); }
// Fields of a class or function that lookups go through.
class A { static n = 0; static list = []; constructor() { this.id = A.n++; } get() { return this.id; } }
let g = 0;
for (let k = 0; k < 3000; k++) {
  const a = new A(); g += a.get();
  if (k === 1500) A.prototype.get = function () { return 1; };
  if (k === 2000) { A.list = [k]; A.prototype.extra = 3; }
  if (k === 2500) Object.defineProperty(A.prototype, 'extra', { get() { return this.id; }, configurable: true });
  if (k === 2800) delete A.prototype.get;
  if (k === 2800) Object.prototype.get = function () { return 1000; };
  g += a.extra ?? 0;
}
delete Object.prototype.get;
out.push(g, A.n, A.list.length);
const proto = { m() { return 1; }, count: 0 }; const child = Object.create(proto);
let h = 0;
for (let k = 0; k < 3000; k++) {
  proto.count++; h += child.m() + child.count;
  if (k === 1000) proto.m = () => 2;
  if (k === 2000) child.count = 5;
  if (k === 2500) delete child.count;
}
out.push(h);
class G { set v(x) { this.w = x * 2; } } G.seen = 0;
for (let k = 0; k < 2000; k++) {
  const o = new G(); G.seen++; o.v = k; o.u = k;
  if (k === 1000) Object.defineProperty(G.prototype, 'u', { set(x) { this.y = x; }, get() { return -5; }, configurable: true });
  if (k === 1500) Object.defineProperty(G.prototype, 'v', { value: 4, writable: true });
  h += (o.w ?? 0) + (o.y ?? 0) + o.u + (o.v ?? 0);
}
out.push(h, G.seen);
let total = 0; for (let i = 0; i < out.length; i++) for (const c of String(out[i])) total = (total * 31 + c.charCodeAt(0)) | 0;
console.log(`${out.length} ${total}`); console.log(out.slice(0, 40).join(' ')); console.log(out.slice(-90).join(' '));
