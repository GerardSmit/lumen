const show = Object.prototype.toString;
function* gen() {} async function af() {} async function* ag() {}
const list = [undefined, null, 1, 'a', true, 2n, Symbol('x'), [], {}, () => 1, class {}, gen, af, new Map(), new Set(), new WeakMap(), new WeakSet(), /a/, new Date(0), new Error('x'), new TypeError('y'),
  Promise.resolve(), new Uint8Array(2), new Float64Array(1), new ArrayBuffer(3), new DataView(new ArrayBuffer(3)), gen(), ag(), [].values(), new Map().keys(), new Set().values(), 'a'[Symbol.iterator](), 'a'.matchAll(/a/g), 
  Object(1), Object('s'), Object(true), new Proxy({}, {}), { [Symbol.toStringTag]: 'Mine' }, { [Symbol.toStringTag]: 5 }, new (class A { get [Symbol.toStringTag]() { return 'Got'; } })(), Object.create(null), new (class M extends Map {})(), new (class E extends Error {})(),
  { getTime() { return 5; } }, { message: 'm', name: 'n' }, new WeakRef({})];
for (let i = 0; i < list.length; i++) {
  let a, b; try { a = show.call(list[i]); } catch (e) { a = e.name + e.message; }
  try { const t = list[i] === undefined || list[i] === null ? '-' : list[i][Symbol.toStringTag]; b = typeof t + ':' + String(t); } catch (e) { b = e.name + e.message; }
  console.log(i + ' ' + a + ' ' + b);
}
