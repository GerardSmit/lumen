const out = [], log = (...a) => out.push(a.join(' '));
let calls = 0;
class Parent {
  constructor(owner) { this.owner = owner; }
  set again(v) { ++calls; }
}
class Child extends Parent {
  title = 'a shared long string';
  again = this.owner;
  missing;
  current = true;
}
class Other {
  constructor(owner) { return {owner: {id: -owner.id}}; }
}
function make(i) { return new Child({id: i}); }
function read(i) {
  const {title, owner, again, missing, current} = make(i);
  return [title, again === owner, owner.id, missing === undefined, current].join('/');
}
for (let i = 0; i < 80; ++i) read(i);
const kept = make(9);
log(read(2), calls, Object.keys(kept).join(','));
Object.setPrototypeOf(Child, Other);
log(read(5), calls);
Object.setPrototypeOf(Child, Parent);
log(read(7), kept.again === kept.owner, kept.again.id);
const visited = [];
let exposed;
function step(p) {
  visited.push(p.owner.id);
  if (p.owner.id === 3) { exposed = p; throw 'stop'; }
  return p.owner.id;
}
class Effects extends Parent {
  before = 1;
  value = step(this);
  after = 2;
}
for (let i = 1; i <= 4; ++i) {
  try { new Effects({id: i}); }
  catch (e) { log(e, Object.keys(exposed).join(',')); }
}
log(visited.join(','), calls);
console.log(out.join('\n'));
