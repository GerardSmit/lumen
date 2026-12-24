const out = [], log = (...a) => out.push(a.map(String).join(' '));
class A { constructor() { this.v = 0; this.n = 0; } get len() { return this.v; } set len(x) { this.v = x; this.n++; } set only(x) { this.v += x; } set odd(x) { if (x === 777) throw new RangeError('at ' + this.n); this.v = x; }
  set list(x) { this.l = [x, this.l && this.l[0]]; } set deep(x) { this.len = x + 1; this.only = 2; } }
class B extends A { constructor() { super(); this.z = 1; } } class C extends B { } class D extends C { set len(x) { super.len = x * 2; } get len() { return super.len; } }
const objs = [new A, new B, new C, new D];
function one(o, n) { let k = 0; for (let i = 0; i < n; i++) { o.len = i; k += o.len; } return k; }
for (const o of objs) for (let j = 0; j < 4; j++) log(one(o, 3000), o.n);
function mixed(n) { let k = 0; for (let i = 0; i < n; i++) { const o = objs[i & 3]; o.len = i; k += o.len; o.only = 1; k += o.v; } return k; }
for (let j = 0; j < 4; j++) log(mixed(4000));
function deep(o, n) { for (let i = 0; i < n; i++) o.deep = i; return o.v + '/' + o.n; }
for (let j = 0; j < 3; j++) log(deep(objs[j], 4000));
function throws(o, n) { let c = 0; for (let i = 0; i < n; i++) { try { o.odd = i; } catch (e) { c += e.message.length + i; } } return c; }
for (let j = 0; j < 4; j++) log(throws(objs[1], 2000));
function lists(o, n) { let k = 0; for (let i = 0; i < n; i++) { o.list = { i }; k += o.l[0].i + (o.l[1] ? o.l[1].i : 0); } return k; }
for (let j = 0; j < 4; j++) log(lists(objs[0], 2000));
function valued(o, n) { let k = 0; for (let i = 0; i < n; i++) k += (o.len = i * 2) + (o.only = 3); return k; }
for (let j = 0; j < 4; j++) log(valued(objs[2], 2000), objs[2].v);
// The setter changes while the loop runs.
function swap(o, n) { for (let i = 0; i < n; i++) { if (i === n - 50) Object.defineProperty(A.prototype, 'len', { set(x) { this.v = -x; }, get() { return this.v; }, configurable: true }); o.len = i; } return o.v; }
log(swap(objs[0], 5000)); log(one(objs[1], 100));
// An own property, a frozen receiver, no setter, a text and a value that takes over.
function own(o, n) { let c = 0; for (let i = 0; i < n; i++) { if (i === n - 5) Object.defineProperty(o, 'len', { value: 5, writable: true, configurable: true }); o.len = i; } return o.len + ' ' + o.v; }
log(own(new A, 3000));
const g = { get x() { return 1; } }; function none(n) { 'use strict'; let c = 0; for (let i = 0; i < n; i++) { try { g.x = i; } catch (e) { c++; } } return c; } log(none(500)); function sloppy(n) { for (let i = 0; i < n; i++) g.x = i; return g.x; } log(sloppy(500));
class S { static set name(v) { S.seen = v; } } class T extends S { } function st(n) { for (let i = 0; i < n; i++) { S.name = i; } T.name = 'q'; return S.seen + T.name; } try { log(st(500)); } catch (e) { log(e.name); }
Object.defineProperty(Number.prototype, 'tag', { set(v) { 'use strict'; out.last = typeof this + v; }, configurable: true }); function prim(n) { for (let i = 0; i < n; i++) (5).tag = i; return out.last; } log(prim(500));
const arr = [1, 2]; Object.defineProperty(Array.prototype, 'tail', { set(v) { this[this.length] = v; }, configurable: true }); function ar(n) { const a = [1]; for (let i = 0; i < n; i++) a.tail = i; return a.length + ' ' + a[n]; } log(ar(3000));
function env() { let hidden = 0; const o = { set h(v) { hidden += v; }, get h() { return hidden; } }; for (let i = 0; i < 3000; i++) o.h = i; return o.h + hidden; } log(env()); log(env());
function err() { const o = { set a(v) { null.x; } }; for (let i = 0; i < 300; i++) { try { o.a = i; } catch (e) { if (i > 298) return e.stack.split('\n').length > 1; } } } log(err());
function* gen(o) { for (let i = 0; i < 300; i++) { o.only = i; yield o.v; } } let gs = 0; const go = new B; for (const v of gen(go)) gs += v; log(gs);
console.log(out.join('\n'));
