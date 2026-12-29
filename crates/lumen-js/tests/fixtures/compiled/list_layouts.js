// Lists as they are at first, and what they become with names, limits and long gaps, read and changed in every way.
function fill(n, make) { const a = []; for (let i = 0; i < n; i++) a[i] = make(i); return a; }
function sum(a) { let s = 0; for (const v of a) s += typeof v === 'object' && v ? v.n : v; return s; }
function byIndex(a) { let s = 0; for (let i = 0; i < a.length; i++) s += a[i].n ?? a[i]; return s; }
function first3([a, b, c]) { return `${a}/${b}/${c}`; }
function put(a, i, v) { a[i] = v; return a.length; }
function text(a) { return JSON.stringify(a) + ' ' + a.length; }

const objects = fill(40, i => ({ n: i }));
console.log(sum(objects) + ' ' + byIndex(objects));
for (let i = 0; i < 40; i++) objects[i] = { n: i * 2 };
console.log(sum(objects) + ' ' + byIndex(objects));

const numbers = fill(5, i => i + 0.5);
console.log(text(numbers) + ' ' + put(numbers, 5, 'x') + ' ' + put(numbers, 6, { n: 1 }) + ' ' + put(numbers, 9, 1) + ' ' + text(numbers));
console.log([7 in numbers, 8 in numbers, 9 in numbers].join());

const frozen = Object.freeze([1, 2, 3]);
let refused = 0;
for (const act of [() => { 'use strict'; frozen[0] = 9; }, () => frozen.push(4), () => frozen.pop(), () => { frozen[3] = 1; }]) {
  try { act(); } catch (e) { refused += e instanceof TypeError ? 1 : 100; }
}
console.log(text(frozen) + ' ' + (refused >= 2) + ' ' + first3(frozen) + ' ' + sum(frozen));

const named = [1, 2, 3];
named.label = 'n';
named.push(4);
named[4] = 5;
console.log(text(named) + ' ' + named.label + ' ' + sum(named) + ' ' + first3(named) + ' ' + Object.keys(named).join());

// Becomes another kind of list while something steps through it.
const seen = [];
const changing = [1, 2, 3, 4];
for (const v of changing) {
  seen.push(v);
  if (v === 2) changing.extra = true;
  if (v === 3) changing.push(5);
  if (v === 5) changing.length = 5;
}
console.log(seen.join() + ' ' + changing.extra);

const sealed = Object.seal([1, 2]);
try { put(sealed, 2, 3); } catch (e) { }
put(sealed, 0, 7);
console.log(text(sealed));
const closed = Object.preventExtensions([1, 2]);
try { put(closed, 2, 3); } catch (e) { }
console.log(text(closed) + ' ' + closed.pop() + ' ' + closed.length);

// A list with another prototype has the elements and takes the rest from there.
const other = Object.setPrototypeOf([1, 2, 3], { get size() { return this.length * 10; } });
console.log(other.size + ' ' + other[1] + ' ' + other.length + ' ' + (Object.getPrototypeOf([]) === Array.prototype));

const shrunk = fill(20, i => i);
shrunk.length = 3;
console.log(text(shrunk) + ' ' + put(shrunk, 3, 8) + ' ' + shrunk[19]);
shrunk.length = 0;
console.log(text(shrunk) + ' ' + shrunk.pop() + ' ' + put(shrunk, 0, 1));

// Copies that share their memory until one of the two changes.
const long = fill(200, i => i);
const copy = long.slice();
long[0] = 100;
copy[1] = 200;
console.log([long[0], long[1], copy[0], copy[1], put(copy, 200, 1), long.length, sum(long), sum(copy)].join());

const nested = fill(10, i => [i, [i, { n: i }]]);
let total = 0;
for (const [a, [b, { n }]] of nested) total += a * 100 + b * 10 + n;
console.log(total + ' ' + (nested ? true : false) + ' ' + ([] ? 1 : 0) + ' ' + typeof nested + ' ' + Array.isArray(nested[0]));

function kinds(a, i, v) { a[i] = v; return a[i]; }
const typed = new Float64Array(3), plain = { 0: 'a' }, map = [1, 2, 3];
console.log([kinds(typed, 1, 2), kinds(plain, 1, 'b'), kinds(map, 3, 'c'), kinds(map, 0, null), typed.length, plain[1], map.length].join());
console.log(({ ...[1, 2] })[1] + ' ' + Object.entries(['a', 'b']).join(';') + ' ' + (() => { let s = ''; for (const k in ['x', 'y']) s += k; return s; })());
