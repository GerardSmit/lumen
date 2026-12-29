const vals = { list: [1, 2, 3], text: 'abc', num: 5, big: 5n, bool: true, map: new Map([[1, 2]]), set: new Set([1]), re: /a/g, fn: function two(a, b) {}, prom: Promise.resolve(1), typed: new Uint8Array(3), buf: new ArrayBuffer(4), date: new Date(5), err: new Error('m'), obj: { a: 1 }, cls: class A { static s() {} }, tuple: Object.freeze([1]) };
const names = ['length', 'size', 'get', 'has', 'push', 'join', 'slice', 'toFixed', 'toString', 'valueOf', 'hasOwnProperty', 'constructor', 'next', 'then', 'test', 'source', 'flags', 'name', 'call', 'apply', 'bind', 'byteLength', 'getTime', 'message', 'floor', 'PI', 'toUpperCase', 'description', 'prototype', 'nothing', 'isPrototypeOf', 'forEach', 'keys'];
for (const k in vals) {
  const v = vals[k]; let out = k;
  for (const n of names) { let r; try { r = v[n]; r = typeof r === 'function' ? 'f' : typeof r === 'object' && r !== null ? 'o' : String(r); } catch (e) { r = e.name; } if (r !== 'undefined') out += ' ' + n + '=' + r; }
  for (const n of [Symbol.iterator, Symbol.toStringTag, Symbol.asyncIterator]) { let r; try { r = v[n]; } catch (e) { r = e.name; } if (r !== undefined) out += ' ' + n.description + '=' + typeof r; }
  console.log(out);
}
let op = 'pu'; op += 'sh'; const l = [1]; l[op](2); console.log(l.length);
let up = 'toUpper'; up += 'Case'; console.log('abc'[up]());
const tag = Symbol.toStringTag, m = new Map([[tag, 5]]);
console.log(m[Symbol.toStringTag]); console.log(m[tag]); console.log(new Set()[tag]); console.log(Symbol('d').description, Symbol('d')['desc' + 'ription']);
console.log(m['si' + 'ze'], [1, 2]['len' + 'gth'], typeof m['ge' + 't'], typeof m[Symbol.iterator], typeof [][Symbol.iterator]);
const it = Symbol.iterator; console.log(typeof m[it], typeof ''[it], typeof (function* () {})()[it]);
