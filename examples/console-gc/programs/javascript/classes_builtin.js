class Counter {
  #n = 0;
  static created = 0;
  static { Counter.label = 'ctr'; }
  constructor() { Counter.created++; }
  get value() { return this.#n; }
  set value(v) { this.#n = v; }
  inc() { this.#n++; return this; }
  static make() { return new Counter(); }
  #secret() { return 'hidden'; }
  reveal() { return this.#secret(); }
  static has(o) { return #n in o; }
}
const c = Counter.make().inc().inc();
c.value += 10;
console.log(c.value, Counter.created, Counter.label, c.reveal(), Counter.has(c), Counter.has({}));
class Stack extends Array {
  peek() { return this[this.length - 1]; }
}
const s = new Stack();
s.push(1, 2, 3);
console.log(s.length, s.peek(), s instanceof Array, s instanceof Stack);
class MyError extends Error {
  constructor(msg) { super(msg); this.name = 'MyError'; }
}
try { throw new MyError('boom'); } catch (e) { console.log(e.name, e.message, e instanceof Error, e instanceof MyError); }
class Shape { area() { return 0; } toString() { return this.constructor.name + ':' + this.area(); } }
class Sq extends Shape { constructor(s) { super(); this.s = s; } area() { return this.s ** 2; } }
class Cube extends Sq { area() { return super.area() * 6; } }
console.log(String(new Sq(3)), String(new Cube(2)));
class MyMap extends Map { sum() { let t = 0; for (const v of this.values()) t += v; return t; } }
const mm = new MyMap([['a', 1], ['b', 2]]);
console.log(mm.sum(), mm.size);
const obj = { get x() { return 5; }, set x(v) { this._x = v; }, ['k' + 1]: 'dyn' };
obj.x = 9;
console.log(obj.x, obj._x, obj.k1);
