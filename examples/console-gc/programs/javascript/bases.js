// What a class can extend: functions, what binds them, null and the constructors of the library.
const show = (...all) => console.log(all.map(String).join(' '));
const failed = (f) => { try { return f(); } catch (e) { return e.name; } };
const proto = Object.getPrototypeOf;

function Animal(name) {
  this.name = name;
  this.made = new.target === undefined ? 'called' : new.target.name;
  this.early = typeof this.sound;
}
Animal.prototype.speak = function () { return this.name + ' says ' + this.sound(); };
Animal.prototype.sound = function () { return 'nothing'; };
Animal.count = 3;
Animal.create = function (name) { return new this(name); };
class Dog extends Animal {
  constructor(name) { super(name); this.tail = true; }
  sound() { return 'woof, not ' + super.sound(); }
  static create(name) { return super.create(name + '!'); }
}
const dog = new Dog('Rex');
show(dog.speak(), dog.made, dog.early, dog.tail, dog instanceof Dog, dog instanceof Animal, dog.constructor === Dog);
show(proto(Dog) === Animal, proto(Dog.prototype) === Animal.prototype, Dog.count, Object.hasOwn(Dog, 'count'), Dog.create('Bo').name);
Animal.count = 4;
Animal.late = 'yes';
Dog.count += 1;
show(Animal.count, Dog.count, Dog.late, new Animal('x').made);
class Puppy extends Dog {}
class Named extends Animal { label = this.name + '?'; }
show(new Puppy('Al').speak(), new Puppy('Al').made, Puppy.create('Cy') instanceof Puppy, Puppy.late, new Named('Di').label);

const shared = { shared: true };
function Gives(own) { this.lost = 1; return own ? shared : 5; }
class Takes extends Gives { constructor(own) { super(own); this.mark = 'm'; } }
const taken = new Takes(true), kept = new Takes(false);
show(taken === shared, shared.mark, taken instanceof Takes, kept.lost, kept.mark, kept instanceof Takes);

const Bound = Animal.bind(null, 'bound');
show(failed(() => class extends Bound {}), new Bound('no').name, new Bound() instanceof Bound, dog instanceof Bound);
Bound.prototype = Animal.prototype;
class FromBound extends Bound { sound() { return 'b'; } }
show(new FromBound('no').speak(), new FromBound() instanceof Animal);

class Nothing extends null { static make() { return Object.create(Nothing.prototype); } hi() { return 'hi'; } }
const Null = null;
class Later extends Null { static make() { return Object.create(this.prototype); } }
show(Nothing.make().hi(), proto(Nothing.prototype), proto(Later.prototype), failed(() => new Nothing()));

const Odd = function () {};
Odd.prototype = 7;
const Without = function () {};
Without.prototype = null;
class Plain extends Without {}
show(failed(() => class extends Odd {}), proto(Plain.prototype), new Plain().constructor === Plain);
show(failed(() => class extends (() => 1) {}), failed(() => class extends ({ m() {} }).m {}), failed(() => class extends undefined {}),
  failed(() => class extends 5 {}), failed(() => class extends ({}) {}), failed(() => class extends (async function () {}) {}),
  failed(() => class extends (function* () {}) {}));
show(failed(() => new (() => 1)()), failed(() => new ({ m() {} }).m()), (() => 1).prototype, ({ m() {} }).m.prototype);

const mixin = (Base) => class extends Base { mixed() { return 'mixed ' + this.constructor.name; } };
class Both extends mixin(Animal) {}
show(new Both('q').mixed(), new Both('q').name, new Both('q').made);
show(Reflect.construct(Animal, ['r'], Dog).made, Reflect.construct(Animal, ['r'], Dog).sound());

class Table extends Map {
  constructor(entries) { super(entries); this.label = 'table'; }
  get(key) { return super.get(key) ?? 'none'; }
  total() { let sum = 0; for (const v of this.values()) sum += v; return sum; }
}
const table = new Table([['a', 1], ['b', 2]]);
table.set('c', 3);
show(table.total(), table.size, table.get('a'), table.get('z'), table.label, table instanceof Map, table instanceof Table);
class Tags extends Set {
  add(tag) { return super.add(String(tag).toLowerCase()); }
}
const tags = new Tags();
tags.add('ONE').add('one').add('Two');
show([...tags], tags.size, tags.has('two'), tags instanceof Set, tags instanceof Tags);
class Failure extends Error {
  constructor(message, code) { super(message); this.name = 'Failure'; this.code = code; }
  get shown() { return this.name + ' ' + this.code + ': ' + this.message; }
}
class Deep extends Failure { constructor() { super('deep', 2); } }
try { throw new Deep(); } catch (e) { show(e.shown, e, e instanceof Deep, e instanceof Failure, e instanceof Error); }
class Stack extends Array {
  constructor(...items) { super(); for (const item of items) this.push(item); }
  peek() { return this[this.length - 1]; }
}
const stack = new Stack(1, 2, 3);
show(stack.length, stack.peek(), stack.pop(), stack.peek(), Array.isArray(stack), stack instanceof Stack, stack.join('-'));
class Bytes extends Uint8Array {
  constructor(from) { super(from); this.kind = 'bytes'; }
  sum() { let sum = 0; for (let i = 0; i < this.length; i++) sum += this[i]; return sum; }
}
const bytes = new Bytes([1, 2, 300]);
show(bytes.sum(), bytes.length, bytes.kind, bytes instanceof Uint8Array, bytes instanceof Bytes, bytes.BYTES_PER_ELEMENT);

class Job extends Promise {
  constructor(run) { super(run); this.state = 'new'; }
  named(name) { this.state = name; return this; }
}
const job = new Job((resolve) => resolve(4)).named('first');
const next = job.then((v) => v + 1);
show(job.state, job instanceof Job, job instanceof Promise, next instanceof Job, next.state);
show(new Promise(() => {}) instanceof Promise, new Promise(() => {}) instanceof Job);
(async () => {
  show(await job, await next, await new Job((_, reject) => reject('no')).catch((why) => 'caught ' + why));
})();
