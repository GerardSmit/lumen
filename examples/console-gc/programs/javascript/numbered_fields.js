// Objects whose fields are named by numbers.
function show(o) { return Object.keys(o).join() + ' ' + JSON.stringify(Object.values(o)) + ' ' + JSON.stringify(Object.entries(o)); }

const mixed = { b: 1, 10: 2, a: 3, 2: 4, '01': 5, '-1': 6, 4294967294: 7, 4294967295: 8, 1.5: 9 };
console.log(show(mixed));
mixed[7] = 10;
mixed['3'] = 11;
mixed[12345678901] = 12;
console.log(show(mixed));
console.log([delete mixed[10], delete mixed['2'], delete mixed[99], delete mixed[1.5], delete mixed[12345678901]].join() + ' ' + show(mixed));
let walked = '';
for (const k in mixed) walked += k + '=' + mixed[k] + ';';
console.log(walked);

const byId = {};
for (let i = 0; i < 40; i++) byId[(i * 7) % 40] = { id: i };
let sum = 0;
for (const key in byId) {
  const i = Number(key);
  if (i % 3 === 0) { delete byId[i]; continue; }
  if (i % 5 === 0) byId[i] = { id: +key };
  sum += byId[i].id * i;
}
console.log(sum + ' ' + Object.keys(byId).join());
for (let i = 0; i < 40; i++) { delete byId[i]; byId[i] = i; }
console.log(Object.keys(byId).length + ' ' + Object.values(byId).reduce((a, b) => a * 3 % 1009 + b, 0));

const numbers = ['0', '7', '10', '4294967294', '4294967295', '007', '1e3', ' 12 ', '', '-0', '+5', '0x1f', '12px', '9999999999'];
console.log(numbers.map(n => Number(n)).join() + ' ' + numbers.map(n => +n).join());
console.log(numbers.map(n => n * 1).join() + ' ' + numbers.map(n => Number.isInteger(Number(n))).join());

const seen = [];
const watched = { get 5() { seen.push(5); return 'five'; }, 1: 'one', set 9(v) { seen.push(v); } };
console.log(show(watched) + ' ' + seen.join());
watched[9] = 'nine';
console.log([delete watched[5], watched[5], 5 in watched, 1 in watched, seen.join()].join());

const marked = { 3: 'c', x: 'd', [Symbol('hidden')]: 'e', 1: 'a' };
console.log(show(marked) + ' ' + Object.getOwnPropertySymbols(marked).length);
Object.defineProperty(marked, '2', { value: 'b', enumerable: false, configurable: true });
console.log(show(marked) + ' ' + marked[2] + ' ' + [delete marked[2], marked[2]].join());

class Shelf { constructor() { this[1] = 'one'; this.name = 'shelf'; this[0] = 'zero'; } }
Shelf.prototype[4] = 'inherited';
const shelf = new Shelf();
console.log(show(shelf) + ' ' + shelf[4] + ' ' + delete shelf[4] + ' ' + shelf[4]);
shelf[4] = 'own';
console.log(shelf[4] + ' ' + delete shelf[4] + ' ' + shelf[4]);

const erased = [];
const guard = new Proxy({ 1: 'a', 2: 'b' }, { deleteProperty(t, k) { erased.push(typeof k + k); return delete t[k]; } });
console.log(delete guard[1] + ' ' + erased.join() + ' ' + Object.keys(guard).join());

const sealed = Object.seal({ 1: 'a' }), frozen = Object.freeze({ 1: 'a' });
const refuse = f => { 'use strict'; try { f(); return 'done'; } catch (e) { return e.constructor.name; } };
console.log([refuse(() => { 'use strict'; delete sealed[1]; }), refuse(() => { 'use strict'; delete frozen[1]; }), refuse(() => { 'use strict'; frozen[1] = 2; }), refuse(() => { 'use strict'; sealed[1] = 'b'; }), show(sealed), show(frozen)].join(' '));
console.log(JSON.stringify(Object.assign({}, byId[3] ? { 3: 1, z: 2, 1: 3 } : {})) + ' ' + JSON.stringify({ ...{ 9: 1, z: 2, 8: 3 }, 0: 4 }));
console.log(Object.entries({ 2: 'b', 1: 'a' }).map(([k, v]) => k + v).join() + ' ' + new Map(Object.entries({ 2: 'b', 1: 'a' })).size);
