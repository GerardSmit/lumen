const out = [], log = (...a) => out.push(a.join(' '));
class Record {
  constructor(name, value) { this.value = value; this.name = name; }
}
class Forward extends Record {}
class Replace {
  constructor(name, value) { return {name: name + '*', value: {id: value.id + 10}}; }
}
let leaked;
class Broken {
  constructor(name, value) { this.name = name; leaked = this; throw value; }
}
function create(i) { return new Forward('n' + i, {id: i}); }
function use(i) {
  const {name, value} = create(i);
  return name + '/' + value.id;
}
function change(next) {
  const held = create(7);
  Object.setPrototypeOf(Forward, next);
  log(held instanceof Forward, held.name, held.value.id, use(4));
}
for (let i = 0; i < 80; ++i) use(i);
log(use(3), Object.keys(create(1)).join(','));
change(Replace);
change(Record);
log(use(5));
Object.setPrototypeOf(Forward, Broken);
try { use(8); } catch (e) { log(e.id, leaked.name, leaked instanceof Forward); }
Object.setPrototypeOf(Forward, Record);
log(use(6), leaked.name);
class Empty {
  constructor() { this.x = 'empty'; }
}
class Child extends Empty {}
log(new Child().x);
class Collect {
  constructor(...a) { this.items = a; }
}
class Many extends Collect {}
log(new Many('a', 'b', 'c').items.join('-'));
console.log(out.join('\n'));
