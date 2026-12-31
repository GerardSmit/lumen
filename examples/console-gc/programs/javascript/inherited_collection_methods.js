// Methods of maps and sets found over and over at one place, while the program gives them other ones and takes them away.
const show = (...parts) => console.log(...parts);
const outcome = (make) => { try { return make(); } catch (e) { return e instanceof TypeError ? "refused" : "failed"; } };

const read = (on, key) => on.get(key);
const write = (on, key, value) => on.set(key, value);
const has = (on, key) => on.has(key);
const drop = (on, key) => on.delete(key);
const add = (on, value) => on.add(value);
const size = (on) => on.sizeOf();
const keys = [{ n: 1 }, { n: 2 }, { n: 3 }];

// Only `set` of these is the program's own.
class Counted extends Map {
  constructor() { super(); this.writes = 0; }
  set(key, value) { this.writes++; return super.set(key, value); }
  sizeOf() { return this.size; }
}
class Plain extends Map { sizeOf() { return -this.size; } }
class Loud extends Set { add(value) { return super.add(value).also(value); } also(value) { this.last = value; return this; } sizeOf() { return this.size; } }

const maps = [new Counted(), new Plain(), new Map(), new WeakMap()];
let sum = 0;
for (let round = 0; round < 60; round++) {
  const on = maps[round % maps.length], key = keys[round % 3];
  if (write(on, key, round) !== on) show("wrong result in round", round);
  sum += read(on, key) + (has(on, key) ? 1 : 0);
  if (round % 7 === 0) sum += drop(on, key) ? 100 : 1000;
}
show(sum, maps[0].writes, size(maps[0]), size(maps[1]), read(maps[3], keys[0]), has(maps[3], {}));
show(outcome(() => write(maps[3], 1, 2)), outcome(() => read(maps[3], 1)), outcome(() => size(maps[2])));

const loud = new Loud(), weak = new WeakSet();
for (let round = 0; round < 20; round++) { add(loud, round % 4); add(weak, keys[round % 3]); }
show(size(loud), loud.last, has(loud, 3), has(loud, 4), has(weak, keys[1]), drop(weak, keys[1]), has(weak, keys[1]));

// One instance has its own.
const alone = new Counted();
write(alone, "a", 1);
alone.get = (key) => "own " + key;
show(read(alone, "a"), read(maps[1], keys[1]));
delete alone.get;
show(read(alone, "a"));
alone.sizeOf = () => "own size";
show(size(alone), delete alone.sizeOf, size(alone));

// An entry is no method.
write(alone, "get", "entry");
write(alone, "sizeOf", "entry");
show(read(alone, "get"), size(alone));

// The class gets one between two calls, a getter gives one, and it goes again.
const plain = maps[1];
write(plain, "k", "v");
for (let round = 0; round < 6; round++) {
  if (round === 2) Plain.prototype.get = function (key) { return "class " + super_get.call(this, key); };
  if (round === 3) Object.defineProperty(Plain.prototype, "get", { get() { return (key) => "getter " + key; }, configurable: true });
  if (round === 4) delete Plain.prototype.get;
  if (round === 5) Plain.prototype.sizeOf = () => "replaced";
  show(round, read(plain, "k"), size(plain));
}
function super_get(key) { return [...this].filter((entry) => entry[0] === key).map((entry) => entry[1]).join(); }

// So does what all maps inherit from.
const plainGet = Map.prototype.get;
const plainHas = Map.prototype.has;
for (let round = 0; round < 4; round++) {
  if (round === 1) Map.prototype.get = function (key) { return "all " + plainGet.call(this, key); };
  if (round === 2) Map.prototype.has = () => "maybe";
  if (round === 3) { Map.prototype.get = plainGet; Map.prototype.has = plainHas; }
  show(round, read(plain, "k"), has(plain, "k"), read(alone, "a"), has(alone, "b"), has(loud, 1));
}

// Another parent.
Object.setPrototypeOf(plain, Counted.prototype);
plain.writes = 0;
write(plain, "k", "w");
show(read(plain, "k"), size(plain), plain.writes);
Object.setPrototypeOf(plain, null);
show(outcome(() => read(plain, "k")), outcome(() => size(plain)));
const listed = [3, 4], bare = new Set([1]);
Object.setPrototypeOf(listed, Object.create(null));
Object.setPrototypeOf(bare, null);
show(outcome(() => listed.join()), typeof listed.push, listed.length, outcome(() => has(bare, 1)), Set.prototype.has.call(bare, 1));
Object.setPrototypeOf(bare, Set.prototype);
show(has(bare, 1));

// A map that is the parent of another one, with a field from before or from later.
const parent = new Map(), child = new Map();
Object.setPrototypeOf(child, parent);
for (let round = 0; round < 6; round++) {
  write(child, "k", round);
  if (round === 2) parent.get = () => "parent's";
  if (round === 4) delete parent.get;
  show(round, read(child, "k"), has(child, "k"));
}
class Static { static of() {} }
Object.setPrototypeOf(Static, null);
show(typeof Static.of, typeof Static.call, Static.name, Static.length);
