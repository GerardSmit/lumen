class A { foo() { return class { tag() { return 'made by A'; } }; } get k() { return 'key'; } static make() { return class { tag() { return 'static A'; } }; } }
class B extends A {
  m() { class C extends (super.foo()) { [super.k]() { return super.tag(); } } return new C(); }
  static m() { class C extends (super.make()) { tag() { return super.tag() + '!'; } } return new C(); }
  arrow() { class D extends (() => super.foo())() { x = 1; } return new D(); }
}
const c = new B().m();
console.log(c.tag()); console.log(c.key()); console.log(B.m().tag()); console.log(new B().arrow().tag());
class F extends A { y = 2; static z = new F().y; constructor() { const f = () => super(); f(); } }
console.log(F.z);
class G extends A { [(() => { try { return typeof new G(); } catch (e) { return e.name; } })()] = 4; }
console.log(Object.keys(new G()).join());
let K; class H extends A { static [(K = () => 5, 'a')] = K(); b = K(); constructor(t) { if (t) { super(); } else { super(); } } }
console.log(new H(1).b + H.a);
class P extends (class { constructor() { return { own: 1 }; } }) { q = 3; }
console.log(JSON.stringify(new P()));
class Q extends A { #p = 5; #m() { return this.#p; } r() { return this.#m(); } static has(o) { return #p in o; } }
console.log([new Q().r(), Q.has(new Q()), Q.has({})].join());
class A2 { get k() { return 'key'; } static get s() { return 'skey'; } }
class B2 extends A2 {
  get k() { return 'own'; } static get s() { return 'sown'; }
  m() { return class { [super.k]() { return 1; } static [super.k + '2'] = 2; get [super.k + '3']() { return 3; } [super.k + '4'] = 4; }; }
  static m() { return class extends A2 { [super.s]() { return 1; } [(() => super.s + '2')()]() { return super.k; } }; }
}
const M2 = new B2().m(), N2 = B2.m();
console.log(Object.getOwnPropertyNames(M2.prototype).join() + ' ' + M2.key2 + ' ' + new M2().key3 + ' ' + new M2().key4 + ' ' + new M2().key());
console.log(Object.getOwnPropertyNames(N2.prototype).join() + ' ' + new N2().skey2());
