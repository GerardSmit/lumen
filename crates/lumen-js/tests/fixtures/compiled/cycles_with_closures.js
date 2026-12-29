class A { constructor(x) { this.x = x; } }
class B extends A { constructor(x) { super(x); this.setup(x + 1, { k: x }); this.b = this.x; } setup(a, o) { this.a = a; this.o = o; } }
class C { constructor(x) { this.x = x; this.y = 1; this.init(); this.z = 3; } init() { this.i = this.x * 2; } }
class D extends B { constructor(x) { super(x); this.d = this.a + this.o.k; } setup(a, o) { super.setup(a, o); this.s = 's' + a; } }
class E extends A { constructor(x) { super(x); if (x % 3 == 0) register(this); this.e = x; } }
class F extends A { constructor(x) { super(x); const self = this; this.get = () => self.x; } }
class G extends A { constructor(x) { super(x); if (x % 7 == 0) throw new Error('no ' + this.x); this.g = 1; } }
class H extends A { constructor(x) { super(x); if (x & 1) return { x, other: x }; this.h = 1; } }
class M extends A { constructor(x) { super(x); this.known = new Map([[this, x]]); this.all = new Set([this]); } }
class L extends A { constructor(x) { super(x); this.list = [this, x]; } }
function P(x) { this.x = x; this.get = () => this.x; }
const seen = [];
function register(o) { if (seen.length < 5) seen.push(o); }
// Enough of them that what is garbage is collected many times.
function run(name, make, check) {
  let sum = 0, last;
  for (let i = 0; i < 30000; i++) {
    last = make(i);
    sum += check(last);
  }
  console.log(name + ' ' + sum + ' ' + Object.keys(last).join());
}
for (let turn = 0; turn < 2; turn++) {
  run('B', i => new B(i), o => o.a + o.o.k + o.b);
  run('C', i => new C(i), o => o.i + o.y + o.z);
  run('D', i => new D(i), o => o.d + o.s.length);
  run('E', i => new E(i), o => o.e);
  run('F', i => new F(i), o => o.get());
  run('G', i => { try { return new G(i); } catch (e) { return { x: e.message.length }; } }, o => o.x);
  run('H', i => new H(i), o => o.x + (o.h || 0));
  run('M', i => new M(i), o => o.known.get(o) + o.all.size);
  run('L', i => new L(i), o => o.list[0].x + o.list[1]);
  run('P', i => new P(i), o => o.get());
}
console.log(JSON.stringify(seen));
