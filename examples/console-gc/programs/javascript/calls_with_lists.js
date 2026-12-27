// Calls that take arguments out of lists: what they see, in which order, and what can go wrong.
const print = s => console.log(s);
const log = [];
const t = (name, f) => { let r; try { r = JSON.stringify(f(), (k, v) => v === undefined ? 'undef' : typeof v === 'number' && !Number.isFinite(v) ? String(v) : v); } catch (e) { r = 'throws ' + e.constructor.name; } print(name + ': ' + r + (log.length ? ' [' + log.splice(0).join(',') + ']' : '')); };
const say = (n, v) => { log.push(n); return v; };
function all(...r) { return r; }
function three(a, b, c) { return [a, b, c, arguments.length]; }
function defs(a = 'A', b = say('b', 'B'), c = a + b) { return [a, b, c]; }
function strictThis() { 'use strict'; return [typeof this, arguments.length]; }
const o = { k: 5, m(...r) { return [this.k, r]; }, two(a, b) { return [this.k, a, b]; }, get g() { log.push('get'); return this.m; } };
class P { constructor(a, b) { this.a = a; this.b = b; this.n = arguments.length; } static make(...r) { return new this(...r); } }
class Q extends P { constructor(...r) { super(...r); this.q = r.length; } }
class R extends P { }
class G extends P { constructor(a, ...r) { super(...r, a); } }
function* gen(n) { for (let i = 0; i < n; i++) { log.push('y' + i); yield i; } }
function run() {
  const x3 = [1, 2, 3], none = [], holes = [1, , 3], big = Array.from({ length: 300 }, (_, i) => i);
  t('three', () => three(...x3)); t('empty', () => three(...none)); t('more', () => three(...x3, 4)); t('mixed', () => three(0, ...x3, ...none, 9));
  t('all', () => all(0, ...x3, 'm', ...x3, 9)); t('holes', () => all(...holes)); t('holes2', () => three(...holes));
  t('defs', () => defs(...[undefined, 2])); t('defs0', () => defs(...none)); t('defs3', () => defs(...x3));
  t('this', () => strictThis(...x3)); t('method', () => o.m(...x3)); t('two', () => o.two(...x3)); t('getter', () => o.g(...x3, say('late', 1)));
  t('new', () => new P(...x3)); t('newq', () => new Q(...x3)); t('newr', () => new R(...x3, 4)); t('newg', () => new G(...x3)); t('static', () => Q.make(...x3));
  t('gen', () => all(say('first', 0), ...gen(3), say('then', 1), ...gen(2)));
  t('order', () => all(...[say('a', 1)], say('b', 2), ...[say('c', 3)]));
  t('later', () => { const y = [1, 2]; return all(...y, y.push(7), ...y); });
  t('laterOne', () => { let v = 1; return all(v, ...x3, v = 5, v); });
  t('cond', () => all(...x3, x3.length > 2 ? 'y' : 'n', ...x3)); t('logic', () => all(...x3, none[0] || 'd', x3 && 'e', none ?? 'f'));
  t('nested', () => all(...x3, ...all(...x3, ...all(0, ...x3))));
  t('text', () => all(...'a\u{1F600}b')); t('set', () => all(...new Set([3, 3, 4]))); t('map', () => all(...new Map([[1, 2], [3, 4]])));
  t('typed', () => all(...new Uint8Array([7, 8, 300]))); t('args', () => (function () { return all(...arguments); })(4, 5));
  t('big', () => { let s = 0; for (const v of all(...big, ...big)) s += v; return [s, Math.max(...big), Math.min(...big, -5), String.fromCharCode(...big.slice(65, 75))]; });
  t('push', () => { const l = [0]; const n = l.push(...x3, ...x3); return [n, l]; }); t('pushself', () => { const l = [1, 2]; l.push(...l); return l; });
  t('pushself2', () => { const l = [1, 2]; l.push(0, ...l, 9); return l; }); t('unshift', () => { const l = [0]; l.unshift(...x3); return l; });
  t('splice', () => { const l = [0, 1, 2, 3]; return [l.splice(1, 2, ...x3), l]; }); t('concat', () => [0].concat(...[[1], [2, 3]]));
  t('max', () => [Math.max(...x3), Math.max(...none), Math.max(...holes), Math.max(...['5', 3]), Math.hypot(...[3, 4]), Math.max(1, ...x3, 8)]);
  t('date', () => new Date(...[2020, 1, 3]).getFullYear()); t('array', () => [new Array(...[3]).length, new Array(...x3)]); t('u8', () => Array.from(new Uint8Array(...[[1, 2]])));
  t('bound', () => three.bind(null, 'x')(...x3)); t('boundnew', () => new (P.bind(null, 'x'))(...x3)); t('call', () => three.call(null, ...x3)); t('apply', () => three.apply(null, [...x3, 4]));
  t('optional', () => [o.nothing?.(...x3), o.m?.(...x3)]); t('regex', () => new RegExp(...['a+', 'g']).flags); t('error', () => new RangeError(...['m']).message);
  t('notiterable', () => all(say('x', 1), ...5)); t('undefined', () => all(...undefined)); t('notfunction', () => o.nothing(...x3)); t('notfunction2', () => (void 0)(...[say('evaluated', 1)]));
  t('notconstructor', () => new (() => 1)(...x3)); t('throws', () => all(...x3, (() => { throw new TypeError('no'); })(), say('never', 1)));
  const closing = { [Symbol.iterator]() { let n = 0; return { next() { if (n++ > 1) throw new RangeError('stop'); return { value: n, done: false }; }, return() { log.push('closed'); return {}; } }; } };
  t('iterator throws', () => all(...closing)); t('number', () => Number(...['12', 3]));
  t('kw', () => { const f = (a, { b } = {}, ...c) => [a, b, c]; return f(...[1, { b: 2 }, 3, 4]); });
  t('many', () => all(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31, 32, 33, 34, ...x3, 35));
  t('gap', () => all(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, ...x3, 19));
  t('destructure', () => { let p, q; const r = all(...x3, [p, q] = [8, 9], ...x3); return [p, q, r]; });
}
for (let i = 0; i < 3; i++) run();
t('changed later', () => { const y = [1, 2, 3]; const f = (...r) => r.length; const r = []; for (let i = 0; i < 4; i++) { r.push(f(...y)); if (i === 1) y[Symbol.iterator] = function* () { yield 1; }; } return r; });
const kept = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function* () { log.push('own'); for (let i = this.length - 1; i >= 0; i--) yield this[i]; };
t('replaced', () => three(0, ...[1, 2], 5)); t('replaced new', () => new P(...[1, 2])); t('replaced push', () => { const l = []; l.push(...[1, 2]); return l.length + l[0]; }); t('replaced max', () => Math.max(...[1, 2]));
Array.prototype[Symbol.iterator] = kept;
async function waits() { const f = async (...r) => r; const v = all(1, ...[2, 3], await f(4), ...(await f(5, 6))); print('await: ' + JSON.stringify(v)); }
waits();
function* yields() { return all(...[1, 2], yield 'one', ...(yield 'two')); }
{ const g = yields(); print('yield: ' + JSON.stringify([g.next(), g.next('a'), g.next(['b', 'c'])])); }
