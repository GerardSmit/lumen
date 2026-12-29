// Derived classes in a numeric loop, with everything that can change about them changed between and during calls.
"use strict";
const lines = [];
const show = (name, f) => { let v; try { v = String(f()); } catch (e) { v = e.constructor.name; } lines.push(name + " " + v); };
function make() {
  class Point { constructor(x, y) { this.x = x; this.y = y; } plus(o) { return new Point(this.x + o.x, this.y + o.y); } }
  class Point3 extends Point { constructor(x, y, z) { super(x, y); this.z = z; } plus(o) { return new Point3(this.x + o.x, this.y + o.y, this.z + (o.z ?? 0)); } }
  const f = (n) => { let p = new Point(0, 0); for (let i = 0; i < n; i++) p = p.plus(i & 1 ? new Point(i, 1) : new Point3(1, i, 2)); return p.x + p.y; };
  const g = (n) => { let p = new Point3(0, 0, 0); for (let i = 0; i < n; i++) p = p.plus(new Point3(1, i, 2)); return p.x + p.y * p.z; };
  const h = (n, out) => { let p = new Point3(0, 0, 0); for (let i = 0; i < n; i++) p = p.plus(new Point3(1, i, 2)); return out ? p : p.z; };
  return { Point, Point3, f, g, h };
}
const warm = (m) => { for (let i = 0; i < 300; i++) { m.f(20); m.g(20); m.h(20, false); } };
{
  const m = make(); warm(m);
  show("plain f", () => m.f(100)); show("plain g", () => m.g(100)); show("plain h", () => m.h(100, false));
  show("object", () => { const p = m.h(3, true); return JSON.stringify(p) + (p instanceof m.Point3) + (p instanceof m.Point) + Object.keys(p) + (p.constructor === m.Point3); });
  show("zero", () => m.h(0, true).z); show("nan", () => m.f(NaN)); show("text", () => m.f("7")); show("nothing", () => m.f());
}
{
  const m = make(); warm(m); let count = 0;
  class Other { constructor(x, y) { count++; this.x = x * 2; this.y = y; } }
  Object.setPrototypeOf(m.Point3, Other);
  show("other parent", () => m.f(10) + " " + count); show("other parent g", () => m.g(10) + " " + count);
  show("other parent object", () => { const p = m.h(2, true); return JSON.stringify(p) + (p instanceof Other); });
}
{
  const m = make(); warm(m);
  Object.setPrototypeOf(m.Point3, null);
  show("no parent f", () => m.f(10)); show("no parent g", () => m.g(10));
}
{
  const m = make(); warm(m); let seen = 0;
  Object.defineProperty(m.Point.prototype, "x", { set(v) { seen += v; }, get() { return 5; }, configurable: true });
  show("setter in the parent", () => m.f(10) + " " + seen); show("setter in the parent g", () => m.g(10) + " " + seen);
  delete m.Point.prototype.x;
  show("setter gone", () => m.f(10) + " " + seen);
}
{
  const m = make(); warm(m); let seen = 0;
  Object.defineProperty(Object.prototype, "z", { set(v) { seen += v; }, get() { return 9; }, configurable: true });
  show("setter above all", () => m.f(10) + " " + seen); show("setter above all h", () => m.h(10, false) + " " + seen);
  delete Object.prototype.z;
  show("setter above all gone", () => m.h(10, false) + " " + seen);
}
{
  const m = make(); warm(m); const old = m.Point.prototype.plus;
  m.Point.prototype.plus = function (o) { return new m.Point3(this.x - o.x, this.y, 1); };
  show("other method", () => m.f(10)); show("other method g", () => m.g(10));
  m.Point.prototype.plus = old;
  show("old method", () => m.f(10));
  delete m.Point3.prototype.plus;
  show("inherited method", () => m.g(10)); show("inherited method object", () => JSON.stringify(m.h(4, true)));
  delete m.Point.prototype.plus;
  show("no method", () => m.f(10));
}
{
  const m = make(); warm(m); const plus = m.Point3.prototype.plus; let calls = 0;
  Object.defineProperty(m.Point3.prototype, "plus", { get() { calls++; return plus; }, configurable: true });
  show("getter for the method", () => m.g(10) + " " + calls);
}
{
  // The parent is replaced while the loop runs.
  class A { constructor(x) { this.x = x; } next(i) { if (i === 5) Object.setPrototypeOf(B, C); return new B(this.x + 1, i); } }
  class C { constructor(x) { this.x = x * 10; this.c = 1; } }
  class B extends A { constructor(x, y) { super(x); this.y = y; } }
  const f = (n) => { let p = new B(0, 0); for (let i = 0; i < n; i++) p = p.next(i); return p; };
  for (let i = 0; i < 300; i++) f(4);
  show("replaced on the way", () => JSON.stringify(f(10))); show("after", () => JSON.stringify(f(3)));
}
{
  // Two classes from one place share their functions but not their parents.
  const sub = (Base) => class extends Base { constructor(x, y) { super(x); this.y = y; } sum() { return this.x + this.y; } };
  class A { constructor(x) { this.x = x; } } class B { constructor(x) { this.x = -x; } }
  const run = (T, n) => { let s = 0; for (let i = 0; i < n; i++) { const t = new T(i, 1); s += t.sum(); } return s; };
  const X = sub(A), Y = sub(B);
  for (let i = 0; i < 300; i++) run(X, 10);
  show("shared functions", () => run(X, 10) + " " + run(Y, 10) + " " + run(X, 10));
}
{
  // Three levels, and an instance of each comes to the same join.
  class A { constructor(x) { this.x = x; } get twice() { return this.x * 2; } }
  class B extends A { constructor(x, y) { super(x); this.y = y; } }
  class C extends B { constructor(x, y, z) { super(x, y); this.z = z; } get twice() { return this.x * 3; } }
  const f = (n) => { let s = 0; for (let i = 0; i < n; i++) { const p = i % 3 === 0 ? new A(i) : i % 3 === 1 ? new B(i, 1) : new C(i, 1, 2); s += p.twice; } return s; };
  const g = (n) => { let s = 0; for (let i = 0; i < n; i++) { const p = new C(i, 1, 2); s += p.x + p.y * p.z; } return s; };
  for (let i = 0; i < 300; i++) { f(10); g(10); }
  show("levels", () => f(100) + " " + g(100));
  Object.setPrototypeOf(C, A);
  show("levels less", () => f(100) + " " + g(100));
}
console.log(lines.join("\n"));
