'use strict';
const lines = [];
const say = (...parts) => lines.push(parts.map(String).join(' '));
const kind = f => { try { return 'gives ' + f(); } catch (e) { return e.constructor.name; } };

class Counter {
  #count = 0;
  #step;
  static #made = 0;
  static last = null;
  constructor(step) { this.#step = step; Counter.#made++; Counter.last = this; }
  get #twice() { return this.#count * 2; }
  set #twice(v) { this.#count = v / 2; }
  #bump(by) { this.#count += by; return this; }
  add() { return this.#bump(this.#step); }
  get value() { return this.#count; }
  double() { this.#twice = this.#twice * 2; return this.#twice; }
  clear() { this.#count = undefined; return this.#count === undefined; }
  static made() { return Counter.#made; }
  static has(o) { return #count in o; }
  static brand(o) { return #bump in o; }
  static read(o) { return o.#count; }
  static write(o, v) { o.#count = v; return o.#count; }
  static call(o) { return o.#bump(1).value; }
  static both(o) { return o.#twice; }
}

const a = new Counter(2), b = new Counter(5);
for (let i = 0; i < 100; i++) { a.add(); b.add(); }
say(a.value, b.value, a.double(), Counter.made(), Counter.last === b);
say(Counter.has(a), Counter.has({}), Counter.brand(b), Counter.brand(Counter), kind(() => Counter.has(1)), kind(() => Counter.has(undefined)));
for (const other of [{}, Object.create(a), [1], () => 1, 'text', 5, undefined, null, new Proxy(a, {}), new Map([[1, 2]])]) {
  say(kind(() => Counter.read(other)), kind(() => Counter.write(other, 1)), kind(() => Counter.call(other)), kind(() => Counter.both(other)));
}
Object.freeze(a);
say(Counter.write(a, 7), a.add().value, Object.isFrozen(a), a.clear(), Counter.read(a));
a.add;
say(Object.keys(a), Object.getOwnPropertyNames(a), Reflect.ownKeys(b).length, JSON.stringify(b), Object.getOwnPropertySymbols(b).length);
say(Object.keys({ ...b }), Counter.has({ ...b }), Counter.has(Object.assign({}, b)), Object.entries(Object.getOwnPropertyDescriptors(b)).length);
say(Object.getOwnPropertyNames(Counter), Reflect.ownKeys(Counter.prototype));
let seen = 0;
for (const k in b) seen++;
say(seen, b.hasOwnProperty('#count'), '#count' in b);

// Names are those of one evaluation of the class.
const make = Base => class extends Base {
  #tag = 'tag';
  tag() { return this.#tag; }
  static of(o) { return o.#tag; }
  static has(o) { return #tag in o; }
};
const One = make(Object), Two = make(Object), Both = make(One);
const one = new One(), two = new Two(), both = new Both();
say(one.tag(), two.tag(), kind(() => One.of(two)), kind(() => Two.of(one)), One.of(both), Both.of(both), Both.has(one), One.has(both));
say(Reflect.ownKeys(both), Object.getOwnPropertyNames(one));

// A constructor can give any object the members, once.
class Give { constructor(o) { return o; } }
class Stamp extends Give {
  #mark = 'mark';
  #ask() { return this.#mark; }
  static get(o) { return o.#mark + o.#ask(); }
}
for (const target of [{ x: 1 }, [1, 2], function f() {}, new Map(), Object.create(null), new Proxy({}, {})]) {
  new Stamp(target);
  say(Stamp.get(target), kind(() => new Stamp(target)), Object.keys(target));
}

// An inner class reads what the outer one declares, and shadows it.
class Outer {
  #x = 1;
  #y = 2;
  static Inner = class {
    #x = 10;
    sum(outer) { return this.#x + outer.#y; }
    wrong(outer) { return outer.#x; }
  };
  has(o) { return [#x in o, #y in o]; }
}
const outer = new Outer(), inner = new Outer.Inner();
say(inner.sum(outer), kind(() => inner.sum(inner)), kind(() => inner.wrong(outer)), outer.has(outer), outer.has(inner));

// Reads, stores and additions meet objects of many shapes.
class Many {
  #v = 1;
  constructor(n) { for (let i = 0; i < n % 7; i++) this['p' + i] = i; if (n % 3 === 0) delete this.p1; }
  step(n) { this.#v += n; return this.#v; }
  static sum(list) { let s = 0; for (const m of list) s += m.#v; return s; }
}
const many = Array.from({ length: 50 }, (_, i) => new Many(i));
for (let round = 0; round < 20; round++) for (const m of many) m.step(round);
say(Many.sum(many), kind(() => Many.sum([...many, {}])), Object.keys(many[6]));

// A derived class has its own fields beside those of its parent.
class Base { #a = [1]; get a() { return this.#a; } set a(v) { this.#a = v; } }
class Derived extends Base { #a = { deep: 'own' }; get own() { return this.#a.deep; } join() { return this.own + this.a.length; } }
const d = new Derived();
d.a = [...d.a, 2, 3];
say(d.join(), Object.keys(d));

// Fields that hold functions, and one before its initializer ran.
class Calls {
  #early = kind(() => this.#late);
  #late = 3;
  #f = function () { return this instanceof Calls; };
  #g = x => x + this.#late;
  run() { return [this.#early, this.#f(), this.#g(4), (0, this.#g)(1)]; }
}
say(new Calls().run());
for (const line of lines) console.log(line);
