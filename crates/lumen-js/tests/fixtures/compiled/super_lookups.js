const out=[]; const log=(...a)=>out.push(a.map(String).join(' '));
class P { constructor(x) { this.x = x; } sum(k = 1) { return this.x + k; } get g() { return this.x * 2; } set g(v) { this.x = v; } static make(v) { return new this(v); } }
P.prototype.plain = 7;
class Q extends P { sum(k) { return super.sum(k) + 10; } get g() { return super.g + 1; } set g(v) { super.g = v + 1; } p() { return super.plain; } none() { return super.nothing; } static make(v) { const o = super.make(v); o.made = true; return o; } arrow() { const f = () => super.sum(2); return f(); } }
class R extends Q { sum(k) { return super.sum(k) + 100; } }
const obj = { __proto__: { hi() { return 'base' + this.v; } }, v: 1, hi() { return super.hi() + '!'; } };
function use(n) { let t = 0; for (let i = 0; i < n; i++) { const o = i & 1 ? new R(i) : new Q(i); o.g = i & 7; t += o.sum(i) + o.g + o.p() + (o.none() === undefined ? 1 : 0) + o.arrow() + (Q.make(i).made ? 1 : 0) + obj.hi().length; } return t; }
const run = () => log(use(1500)); run(); run();
P.prototype.plain = 8; run(); const old = P.prototype.sum; P.prototype.sum = function (k) { return -k; }; run(); P.prototype.sum = old; run();
Object.defineProperty(P.prototype, 'plain', { get() { return this.x; }, configurable: true }); run(); delete P.prototype.plain; try { run(); } catch (e) { log(e.name); }
P.prototype.nothing = 3; run(); delete P.prototype.nothing; P.prototype.plain = 1; run();
class Other { constructor(x) { this.x = x; } sum() { return 1000; } get g() { return 5; } set g(v) { this.y = v; } static make() { return { made: false }; } }
Object.setPrototypeOf(Q.prototype, Other.prototype); run(); Object.setPrototypeOf(Q, Other); run(); Object.setPrototypeOf(Q.prototype, P.prototype); Object.setPrototypeOf(Q, P); run();
Object.setPrototypeOf(obj, { hi: () => 'x' }); run(); Object.setPrototypeOf(obj, null); try { run(); } catch (e) { log(e.name); } Object.setPrototypeOf(obj, { hi: () => 'yy' });
Object.setPrototypeOf(Q.prototype, null); try { run(); } catch (e) { log(e.name); } Object.setPrototypeOf(Q.prototype, P.prototype); run();
const mix = B => class extends B { sum(k) { return super.sum(k) * 2; } }; const M1 = mix(P), M2 = mix(Q), M3 = mix(M1); let t = 0; for (let i = 0; i < 3000; i++) t += new [M1, M2, M3][i % 3](i).sum(1); log(t);
console.log(out.join('\n'));
