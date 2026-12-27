const out = [], log = (...a) => out.push(a.join(' '));
class Base {
  constructor(a, b) { this.b = b; this.a = a; }
}
class More extends Base {
  constructor(a, b, c) { super(a, b); this.c = c; }
}
class Forward extends Base {}
class Fields extends Base {
  c = this.b + 1;
  owner = {id: this.a};
}
class Instead {
  constructor(a, b) { return {a: b, b: a}; }
}
class TooSoon extends Base {
  constructor(a, b) { this.a = a; super(a, b); }
}
class Throws extends Base {
  constructor(a, b) { super(a, b); leak = this; throw 'stop'; }
}
let leak;
const show = p => log(Object.keys(p).join(','), p.a, p.b, p.c, p instanceof Base);
function sum(n, change) {
  let total = 0;
  for (let i = 0; i < n; ++i) {
    if (i === 3 && change) change();
    const p = new More(i, 2, 1);
    total += p.a * 10 + p.b + p.c;
  }
  return total;
}
function forward(n) {
  let last;
  for (let i = 0; i < n; ++i) last = new Forward(i, 8);
  return last;
}
function declared(n) {
  let last;
  for (let i = 0; i < n; ++i) last = new Fields(i, 4);
  return last;
}
for (let i = 0; i < 80; ++i) {
  sum(6, null);
  forward(6);
  declared(6);
}
const old = new More(7, 3, 5);
show(old);
log(sum(6, null), sum(6, () => Object.setPrototypeOf(More, Instead)));
show(new More(7, 3, 5));
show(old);
Object.setPrototypeOf(More, Base);
log(sum(6, null));
show(forward(6));
Object.setPrototypeOf(Forward, Instead);
show(forward(6));
const kept = declared(6);
show(kept);
Object.setPrototypeOf(Fields, Instead);
const swapped = declared(6);
show(swapped);
log(kept.owner.id, swapped.owner.id, kept.owner !== swapped.owner);
try { new TooSoon(1, 2); } catch (e) { log(e.name); }
try { new Throws(7, 9); } catch (e) { log(e, leak.a, leak.b); }
console.log(out.join('\n'));
