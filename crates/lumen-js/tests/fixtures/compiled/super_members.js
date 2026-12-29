'use strict';
const lines = [];
const say = (...parts) => lines.push(parts.map(String).join(' '));
class A { m() { return this === undefined ? 'none' : this.k; } get g() { return this.k; } set s(v) { this.t = v; } }
A.prototype.data = 5;
class B extends A { k = 7; same() { return super.m === A.prototype.m; } loose() { const f = super.m; return f(); } call() { return super.m(); } get() { return super.g; } plain() { return super.data; } missing() { return super.nope; } has() { return String(super.toString === Object.prototype.toString); } set(v) { super.s = v; return this.t; } put(v) { super.own = v; return this.own; } static st() { return super.name; } }
const b = new B();
const t = f => { try { say(f()); } catch (e) { say(e.name); } };
for (const n of ['same', 'loose', 'call', 'get', 'plain', 'missing', 'has']) t(() => b[n]());
t(() => b.set(4)); t(() => b.put(5)); t(() => B.st());
Object.setPrototypeOf(B.prototype, { m() { return 'other'; }, get g() { return this.k + 1; } });
for (const n of ['same', 'loose', 'call', 'get', 'plain', 'missing', 'has']) t(() => b[n]());
Object.setPrototypeOf(B.prototype, null);
for (const n of ['same', 'loose', 'call', 'get', 'plain', 'missing', 'has']) t(() => b[n]());
const o = { __proto__: { v: 1, f() { return this.w; } }, w: 3, f() { return super.f() + super.v; } };
t(() => o.f());
const tried = f => { try { return String(f()); } catch (e) { return e.constructor.name; } };
class A1 { static m() { return super.toString === Function.prototype.toString; } static n() { return super.nothing; } p() { return super.toString === Object.prototype.toString; } q() { return super.hasOwnProperty("x"); } static call() { return typeof super.call; } }
say(tried(() => A1.m()), tried(() => A1.n()), tried(() => new A1().p()), tried(() => new A1().q()), tried(() => A1.call()));
const o1 = { m() { return super.toString(); }, k() { return super.hasOwnProperty("m"); }, none() { return super.none; } };
say(tried(() => o1.m()), tried(() => o1.k()), tried(() => o1.none()));
class N extends null { p() { return super.x; } }
say(tried(() => N.prototype.p()), tried(() => N.prototype.p.call({})));
class B1 { get v() { return "B" + this.k; } m() { return "Bm" + this.k; } }
class C extends B1 { constructor(k) { super(); this.k = k; } get v() { return super.v + "C"; } m() { return super.m() + "C"; } }
class D extends C { get v() { return super.v + "D"; } m() { return super.m() + "D"; } deep() { return super.toString.call([]); } }
const all = [new C(1), new D(2), new D(3)];
const walk = () => { let s = ""; for (let i = 0; i < 6; i++) { const it = all[i % 3]; s += it.v + it.m() + " "; } return s; };
say(walk());
Object.defineProperty(B1.prototype, "v", { get() { return "new" + this.k; }, configurable: true });
say(walk());
B1.prototype.m = function () { return "NEW" + this.k; };
say(walk());
Object.setPrototypeOf(C.prototype, { get v() { return "other" + this.k; }, m() { return "OTHER" + this.k; } });
say(walk());
Object.defineProperty(Object.getPrototypeOf(C.prototype), "v", { value: "plain", configurable: true });
say(walk());
delete Object.getPrototypeOf(C.prototype).m;
say(tried(walk));
Object.getPrototypeOf(C.prototype).m = () => "arrow";
say(walk());
say(tried(() => all[1].deep()));
const f = D.prototype.m;
say(f.call({ k: 9 }));
class S1 { static make() { return "S1" + this.name; } static get g() { return "g" + this.name; } }
class S2 extends S1 { static make() { return super.make() + "+"; } static get g() { return super.g + "+"; } }
class S3 extends S2 { static make() { return super.make() + "!"; } static get g() { return super.g + "!"; } }
{ let s = ""; for (let i = 0; i < 5; i++) s += S3.make() + S2.make() + S3.g; say(s); }
Object.setPrototypeOf(S2, { make() { return "swapped"; }, g: "field" });
{ let s = ""; for (let i = 0; i < 5; i++) s += S3.make() + S2.make() + S3.g; say(s); }
class P { constructor() { this.z = 1; } }
class Q extends P { set(v) { super.z = v; return super.z; } has() { return super.z; } }
{ const q = new Q(); say(q.has(), q.set(5), q.z); }
class Checked { set v(x) { if (x < 0) throw new RangeError('low'); this.kept = x; } get only() { return 1; } }
class Stores extends Checked { put(x) { super.v = x; return this.kept; } fixed() { super.only = 2; } fresh(x) { super.late = x; return Object.keys(this).join(); } }
{ const s = new Stores(); say(s.put(4), tried(() => s.put(-1)), tried(() => s.fixed()), s.fresh(3), 'late' in Checked.prototype); }
{ const s = Object.freeze(new Stores()); say(tried(() => s.fresh(3)), tried(() => s.put(1))); }
console.log(lines.join('\n'));
