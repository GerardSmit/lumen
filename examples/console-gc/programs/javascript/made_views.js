// Typed arrays by their constructors and by classes that extend them, steps over maps and sets that change
// meanwhile, weak maps with keys of every kind, and texts of parts that convert themselves.
const show = (...all) => console.log(all.map(String).join(' '));
const failed = (f) => { try { return f(); } catch (e) { return e.name; } };

for (const C of [Int8Array, Uint8ClampedArray, Float64Array]) {
  const a = new C(3), b = new C([1, 300, -2.5]), c = new C(b), d = new C(b.buffer, C.BYTES_PER_ELEMENT, 1);
  show(C.name, a.length, a[2], Array.from(b), c === b, Array.from(c), d.length, d[0], d.constructor === C, d instanceof C);
}
show(new Uint8Array().length, new Uint8Array('4').length, new Uint8Array(2.9).length, new Uint8Array(new Set([7, 8]))[1]);
show(failed(() => Uint8Array(2)), failed(() => new Uint8Array(-1)), failed(() => new Int16Array(new ArrayBuffer(3))),
  failed(() => new Int32Array(new ArrayBuffer(8), 2)));

class Bytes extends Uint8Array {
  constructor(from, label) { super(from); this.label = label; }
  total() { let s = 0; for (let i = 0; i < this.length; i++) s += this[i]; return s; }
}
const bytes = new Bytes([1, 2, 3], 'few');
bytes[1] = 255;
show(bytes.total(), bytes.length, bytes.label, bytes instanceof Bytes, bytes instanceof Uint8Array);
show(Reflect.construct(Uint8Array, [2], Bytes) instanceof Bytes, new Uint8Array(2) instanceof Bytes);

const map = new Map([[1, 'a'], ['two', 'b'], [3.5, 'c']]), seen = [];
for (const [k, v] of map) {
  seen.push(k + v);
  if (k === 1) { map.delete('two'); map.set('four', 'd'); }
  if (k === 'four') { map.set(1, 'z'); map.set(-0, 'e'); }
}
show(seen, map.get(1));
const set = new Set([1, 2, 3]), left = [];
for (const x of set) { left.push(typeof x + x); if (x === 2) { set.clear(); set.add(9); } }
show(left, set.size);
const many = new Map();
for (let i = 0; i < 100; i++) many.set(i, i * 2);
let sum = 0;
for (const k of many.keys()) { if (k % 3 === 0) many.delete(k); else sum += k; }
for (const v of many.values()) sum += v;
for (const x of new Set()) sum += x;
show(sum, many.size);

const weak = new WeakMap(), keys = [{}, [], () => 1, new Uint8Array(1), new Map()];
keys.forEach((k, i) => weak.set(k, i));
let found = 0;
for (let i = 0; i < 20; i++) for (const k of keys) found += weak.get(k);
show(found, weak.has([]), weak.delete(keys[1]), weak.has(keys[1]), weak.get(keys[1]));
WeakMap.prototype.get = function () { return 'mine'; };
show(weak.get(keys[0]), weak.has(keys[0]));

const log = [];
const part = (name) => ({ toString() { log.push(name); return name; } });
const text = part('p') + '/' + (log.push('then'), 1.5) + '/' + part('q') + '/' + null + undefined + true + [1, 2] + 5n;
show(text, log);
const both = { valueOf() { return 7; }, toString() { return 'no'; } };
show('' + both + '!', both + '-' + both, failed(() => 'a' + Symbol('x') + 'b'));
