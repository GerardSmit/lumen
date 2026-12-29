const t = (n, f) => { try { console.log(n + ' ' + f()); } catch (e) { console.log(n + ' ! ' + e.message); } };
class R { constructor(v) { this.r = v; return 5; } }
class R1 extends R { a = 1; }
t('prim', () => JSON.stringify(new R1(1)));
class T { constructor() { this.name = new.target.name; } }
class T1 extends T { constructor(x) { super(); this.x = x; } }
class T2 extends T1 { }
t('target', () => JSON.stringify(new T2(1)));
class O { constructor(o) { return o; } }
class O1 extends O { extra = 7; }
t('obj', () => JSON.stringify(new O1({ i: 1 })));
class A1 extends Array { }
class A2 extends A1 { constructor(...x) { super(...x); this.n = x.length; } }
t('arr', () => JSON.stringify(new A2(1, 2, 3)));
t('arr1', () => new A2(4).length);
class E1 extends Error { constructor(m, extra) { super(m); this.extra = extra; } }
class E2 extends E1 { }
t('err', () => new E2('m', 2).message + new E2('m', 2).extra);
function mix(B) { return class extends B { constructor(...a) { super(...a); this.mixed = (this.mixed || 0) + 1; } }; }
t('mix', () => JSON.stringify(new (mix(mix(R)))(3)));
class S0 { constructor() { this.s = 1; } }
class S1 extends S0 { constructor() { try { this.x; } catch (e) { S1.err = e.constructor.name; } super(); this.t = 2; } }
class S2 extends S1 { constructor(f) { if (f) super(); } }
t('early', () => JSON.stringify(new S2(true)) + S1.err);
t('never', () => JSON.stringify(new S2(false)));
t('refl', () => JSON.stringify(Reflect.construct(T2, [1], T1)));
t('refl2', () => JSON.stringify(Reflect.construct(R1, [1], A1)));
t('proto', () => { R1.prototype.__proto__ = R.prototype; return 1; });
t('setp', () => { Object.setPrototypeOf(R1, class Other { constructor(v) { this.other = v; } }); return JSON.stringify(new R1(1)); });
t('setf', () => { Object.setPrototypeOf(R1, function Plain(v) { this.plain = v; }); return JSON.stringify(new R1(1)); });
class D1 extends Date { }
t('date', () => new D1(5).getTime());
class N { constructor() { this.name = new.target.name; } }
class N1 extends N { constructor(x) { super(); this.x = x; } }
class N2 extends N1 { }
class X { }
t('a', () => Reflect.construct(N, [1], X).name);
t('b', () => Reflect.construct(N1, [1], X).name);
t('c', () => Reflect.construct(N2, [1], X).name);
class N3 extends N1 { constructor(...a) { super(...a); } }
t('d', () => Reflect.construct(N3, [1], X).name);
class N4 extends N1 { constructor(a) { super(a); this.nt = new.target.name; } }
t('e', () => Reflect.construct(N4, [1], X).nt + Reflect.construct(N4, [1], X).name);
t('f', () => Object.getPrototypeOf(Reflect.construct(N4, [1], X)) === X.prototype);
t('g', () => Object.getPrototypeOf(Reflect.construct(N2, [1], X)) === X.prototype);
