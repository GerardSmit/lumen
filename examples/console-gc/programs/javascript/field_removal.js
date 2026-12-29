// Objects that lose fields, in every place and while something goes over them.
function make(n) { return { id: n, orders: [n], stock: { a: n }, name: 'n' + n, last: n * 2 }; }
function show(o) { return Object.keys(o).join() + ' ' + JSON.stringify(o); }
function total(list) {
  let sum = 0;
  for (let i = 0; i < list.length; i++) sum += list[i].id + list[i].last + (list[i].orders ? list[i].orders.length : 100);
  return sum;
}

const all = [];
for (let i = 0; i < 12; i++) all.push(make(i));
console.log(total(all));
for (let i = 0; i < 12; i += 2) delete all[i].orders;
console.log(total(all));
console.log(show(all[0]) + ' ' + show(all[1]));
all[0].orders = [7, 8];
console.log(show(all[0]) + ' ' + total(all));
for (const o of all) { delete o.id; o.id = 5; }
console.log(show(all[0]) + ' ' + show(all[1]) + ' ' + total(all));
delete all[3].last;
delete all[3].id;
console.log(show(all[3]) + ' ' + ('last' in all[3]) + ' ' + all[3].last + ' ' + total(all.slice(4)));

const none = { only: 1 };
console.log([delete none.only, delete none.missing, show(none)].join());
none.a = 1; none.b = 2;
console.log(show(none));

// What was visited is not visited again, and what is gone not at all.
function during(change) {
  const o = { a: 1, b: 2, c: 3, d: 4, e: 5 };
  const seen = [];
  for (const k in o) { seen.push(k + o[k]); change(o, k); }
  return seen.join() + ' | ' + Object.keys(o).join();
}
console.log(during((o, k) => { delete o[k]; }));
console.log(during((o, k) => { if (k === 'b') delete o.a; }));
console.log(during((o, k) => { if (k === 'b') { delete o.a; delete o.d; } }));
console.log(during((o, k) => { if (k === 'c') { delete o.a; delete o.b; delete o.c; } }));
console.log(during((o, k) => { if (k === 'a') delete o.e; }));
console.log(during((o, k) => { if (k === 'c') { delete o.d; Object.defineProperty(o, 'e', { get() { return 'got'; }, enumerable: true, configurable: true }); } }));

// Entries that were read before.
const pairs = Object.entries(make(1));
console.log(pairs.length + ' ' + pairs[1][0]);

class Base { constructor(n) { this.x = n; this.y = n + 1; this.z = n + 2; } sum() { return this.x + this.y + this.z; } }
const made = [new Base(1), new Base(2), new Base(3)];
delete made[1].y;
console.log(made.map(b => b.sum()).join() + ' ' + show(made[1]) + ' ' + (made[1] instanceof Base));
Base.prototype.y = 50;
console.log(made.map(b => b.sum()).join());
delete Base.prototype.y;
console.log(made.map(b => b.sum()).join());

const proto = { p: 1, q: 2, r: 3 };
const child = Object.create(proto);
const read = o => o.p + ':' + o.q + ':' + o.r;
console.log(read(child));
delete proto.p;
console.log(read(child));
proto.p = 9;
console.log(read(child));

const guarded = Object.seal({ a: 1, b: 2 });
let refused = 'kept';
try { (function () { 'use strict'; delete guarded.a; })(); } catch (e) { refused = e.constructor.name; }
console.log(refused + ' ' + show(guarded));

// Names nothing had before, again and again.
const queue = {};
for (let i = 0; i < 8; i++) queue['k' + i] = i;
let sum = 0;
for (let i = 0; i < 6000; i++) { sum += queue['k' + i]; delete queue['k' + i]; queue['k' + (i + 8)] = i + 8; }
console.log(sum + ' ' + Object.keys(queue).join());
const turn = { a: 1, b: 2, c: 3 };
for (let i = 0; i < 3000; i++) { const k = 'abc'[i % 3]; const v = turn[k]; delete turn[k]; turn[k] = v + 1; }
console.log(show(turn));

const { id, ...rest } = make(4);
delete rest.stock;
console.log(id + ' ' + show(rest) + ' ' + show({ ...rest, more: 1 }) + ' ' + show(Object.assign({}, rest)));
