const lines = [];
const say = f => { try { lines.push(String(f())); } catch (e) { lines.push(e.name + ': ' + e.message); } };
const ask = (v, C) => v instanceof C;

class A { constructor(x) { this.x = x; } }
class B extends A { constructor(x) { super(x); this.y = x; } }
class C extends B {}
function F() { this.z = 1; }
function G() {}
G.prototype = Object.create(F.prototype);
class L extends Array {}
class M extends Error {}
class N extends Map {}

// Each pair is asked more than once, by values of all kinds.
const values = [new A(1), new B(1), new C(1), new F(), new G(), {}, [], new L(), new M('m'), new TypeError('t'), new N(), new Map(),
  Object.create(null), Object.create(new A(1)), () => 1, A, /x/, new Date(0), 1, 'x', null, undefined, true];
const classes = [A, B, C, F, G, L, M, N, Object, Array, Map, Set, Function, Error, TypeError, RegExp, Date];
for (let round = 0; round < 3; round++) {
  let row = '';
  for (const v of values) { for (const K of classes) row += ask(v, K) ? 1 : 0; row += ' '; }
  lines.push(row);
}

// What changes a prototype changes the answers.
const g = new G(), old = F.prototype;
say(() => [ask(g, F), ask(new F(), F)]);
F.prototype = {};
say(() => [ask(g, F), ask(new F(), F)]);
F.prototype = old;
say(() => [ask(g, F), ask(new F(), F)]);
const b = new B(2);
Object.setPrototypeOf(b, A.prototype);
say(() => [ask(b, A), ask(b, B), ask(new B(2), B)]);
Object.setPrototypeOf(B.prototype, null);
say(() => [ask(new C(2), A), ask(new C(2), B), ask(new C(2), Object)]);
Object.setPrototypeOf(B.prototype, A.prototype);
say(() => [ask(new C(2), A), ask(new C(2), B), ask(new C(2), Object)]);

function K() {}
const p = { a: 1 }, q = { b: 2 };
K.prototype = p;
const o = Object.create(p);
say(() => [ask(o, K), ask(o, K)]);
K.prototype = q;
say(() => ask(o, K));
Object.setPrototypeOf(p, q);
say(() => ask(o, K));

// A bound function stands for what it calls, and a class can answer itself.
const bound = A.bind(null);
say(() => [ask(b, bound), ask({}, bound), ask(b, bound)]);
class Even { static [Symbol.hasInstance](n) { return n % 2 === 0; } }
class Odd extends Even {}
const own = { [Symbol.hasInstance]: v => v === 5 };
for (let i = 4; i < 7; i++) say(() => [ask(i, Even), ask(i, Odd), ask(i, own)]);
say(() => ask(new Even(), Even));

// The right side must be a function with an object as its prototype.
say(() => ask(b, {}));
say(() => ask(5, {}));
say(() => ask(b, 5));
say(() => ask(b, null));
say(() => ask(b, () => 1));
say(() => ask(5, () => 1));
F.prototype = 3;
say(() => ask(g, F));
say(() => [typeof Function, ask(Function, Function), ask(Function, Object)]);
console.log(lines.join('\n'));
