// loops over arguments, typed arrays and lists with holes, and what may change them meanwhile
const log = []; const put = (...a) => log.push(a.join(' '));
function args() { let s = ''; for (const x of arguments) s += x + ','; return s; }
function strict(a, b) { 'use strict'; let s = arguments.length + ':'; for (const x of arguments) { s += x + ','; a = 9; } return s; }
function sloppy(a, b) { let s = ''; for (const x of arguments) { s += x + ','; b = 'B'; } return s; }
function grows() { let s = ''; let k = 0; for (const x of arguments) { s += x + ','; if (k++ === 0) { arguments[5] = 'five'; arguments.length = 6; } } return s; }
function cut() { let s = ''; for (const x of arguments) { s += x + ','; arguments.length = 2; } return s; }
function odd() { arguments.length = 2.7; let s = ''; for (const x of arguments) s += x + ','; arguments.length = '1'; for (const x of arguments) s += x + ';'; arguments.length = -1; for (const x of arguments) s += x + '!'; return s; }
function own() { arguments[Symbol.iterator] = function* () { yield 'own'; }; return [...arguments].join() + args(...arguments); }
function gets() { Object.defineProperty(arguments, 1, { get() { return 'got'; } }); return [...arguments].join(); }
function del() { delete arguments[Symbol.iterator]; try { return [...arguments].join(); } catch (e) { return e.name; } }
function spread() { return [0, ...arguments, 9].join() + Math.max(...arguments) + arguments.length; }
function typed(t) { let s = ''; for (const x of t) s += x + ','; const [a, , c, ...r] = t; return s + [...t].length + a + c + r.length; }
function lens() { let c = 0; for (let i = 0; i < arguments.length; i++) c += arguments[i]; arguments.length = 'x'; return c + arguments.length; }
const big = new BigInt64Array([1n, 2n, 3n]);
class Sub extends Uint8Array { } class Own extends Uint8Array { *[Symbol.iterator]() { yield 'sub'; } } class Len extends Uint8Array { get length() { return 1; } }
function run() {
  put(args(), args(1), args(1, 2, 3), strict(1, 2, 3), sloppy(1, 2, 3), grows(1, 2, 3), cut(1, 2, 3, 4), odd(1, 2, 3, 4), own(1, 2), gets(1, 2, 3), del(1), spread(1, 2, 3), lens(1, 2, 3));
  [Uint8Array, Int16Array, Float64Array, Float32Array, Uint8ClampedArray, Sub, Own, Len].forEach(T => { const t = new T([1, 2, 300, 4]); try { put(T.name, typed(t)); } catch (e) { put(T.name, e.name); } });
  put(typed(big)); put(typed(new Uint8Array(0)));
  const own1 = new Uint8Array(3); own1[Symbol.iterator] = function* () { yield 7; }; put([...own1].join());
  const rab = new ArrayBuffer(8, { maxByteLength: 16 }), view = new Uint8Array(rab); let s = ''; let k = 0; for (const x of view) { s += x; if (k++ === 2) rab.resize(12); if (k === 10) rab.resize(4); } put(s, view.length);
  const fixed = new Uint8Array(rab, 0, 4); s = ''; k = 0; try { for (const x of fixed) { s += x; if (k++ === 1) rab.resize(2); } } catch (e) { s += e.name; } put(s); rab.resize(8);
  const buf = new ArrayBuffer(4), d = new Uint8Array(buf); s = ''; try { for (const x of d) { s += x; buf.transfer(); } } catch (e) { s += e.name; } put(s);
  const t = new Uint8Array([1, 2, 3, 4]); s = ''; for (const x of t) { s += x; t[3] = 9; if (x === 3) continue; } put(s); L: for (const x of t) { for (const y of t) if (y === 2) continue L; else if (x === 3) break L; else put(x, y); }
  const h = [1, , 3]; s = ''; for (const x of h) s += x; put(s); Array.prototype[1] = 'proto'; s = ''; for (const x of h) s += x; delete Array.prototype[1]; put(s);
  const g = [1, 2, 3]; Object.defineProperty(g, 1, { get() { g.length = 2; return 'g'; } }); s = ''; for (const x of g) s += x; put(s); s = ''; for (const [i, x] of h.entries()) s += i + ':' + x; for (const i of h.keys()) s += i; put(s);
  put(Array.from(t).join(), new Set(t).size, Promise.all.length, String.fromCharCode(...t).length, 1);
}
let last = ''; for (let i = 0; i < 400; i++) { log.length = 0; run(); const now = log.join('\n'); if (now !== last) console.log(i + '\n' + now); last = now; if (i === 200) Object.getPrototypeOf(Uint8Array.prototype)[Symbol.iterator] = function* () { yield 'patched'; }; if (i === 300) { const p = Object.getPrototypeOf([][Symbol.iterator]()), n = p.next; p.next = function () { const r = n.call(this); if (!r.done) r.value = 'n' + r.value; return r; }; } }
