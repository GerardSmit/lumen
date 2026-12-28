function make(k) {
  return class { constructor(a) { this.a = a; this.k = k; } get() { return this.a * k; } plus(o) { return new this.constructor(this.a + o.a); } };
}
function one(C, i) { return new C(i); }
let sum = 0, text = [];
for (let round = 0; round < 400; round++) {
  const C = make(round % 7 + 1);
  let part = 0;
  for (let i = 0; i < 20; i++) { const p = one(C, i), q = new C(1); part += p.plus(q).get() + p.get(); }
  sum += part;
  if (round % 50 === 0) text.push(part);
}
console.log(sum + " " + text.join());

function P(a) { this.a = a; }
P.prototype.get = function () { return this.a; };
let out = 0;
for (let i = 0; i < 300; i++) {
  const p = new P(i);
  out += p.get();
  if (i % 60 === 59) P.prototype = { get() { return -this.a; }, n: i };
  if (i % 60 === 30) P.prototype.get = function () { return this.a * 2; };
  if (i === 200) Object.defineProperty(P.prototype, "a", { set(v) { this.b = v; }, get() { return this.b + 1000; }, configurable: true });
}
console.log(out);

class A { constructor(x) { this.x = x; } who() { return "A" + this.x; } }
class B { constructor(x) { this.x = x; } who() { return "B" + this.x; } }
let K = A; const seen = [];
for (let i = 0; i < 40; i++) {
  const o = new K(i);
  if (i % 9 === 8) { K = K === A ? B : A; }
  if (i === 20) A.prototype.who = B.prototype.who;
  if (i === 30) globalThis.K2 = K;
  seen.push(o.who(), o instanceof K, o.constructor.name);
}
console.log(seen.join());
let made = [];
for (let i = 0; i < 200; i++) { const D = class { constructor() { this.i = i; } v() { return this.i; } }; const d = new D(), e = new D(); made.push(d.v() + e.v()); D.prototype.v = () => 1; made.push(new D().v()); }
console.log(made.join());
