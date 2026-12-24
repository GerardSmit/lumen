// objects in arithmetic, comparisons and texts, and what changes their conversion
const log = []; let calls = [];
const objects = {
  plain: () => ({ a: 1 }), list: () => [1, 2], one: () => [7], empty: () => [], day: () => new Date(86400000), bad: () => new Date(NaN),
  valued: () => ({ valueOf() { calls.push('v'); return 5; }, toString() { calls.push('s'); return '6'; } }),
  text: () => ({ toString() { calls.push('s'); return 'abc'; } }), both: () => ({ valueOf: () => ({}), toString: () => ({}) }),
  own: () => ({ [Symbol.toPrimitive](h) { calls.push(h); return h === 'number' ? 3 : h; } }), gives: () => ({ [Symbol.toPrimitive]() { return {}; } }),
  none: () => ({ [Symbol.toPrimitive]: null, valueOf: 1, toString() { return 'n'; } }), wrong: () => ({ [Symbol.toPrimitive]: 1 }),
  bare: () => Object.create(null), dated: () => { const d = new Date(5); d.valueOf = () => 9; return d; }, texted: () => { const d = new Date(5); d.toString = () => 'day'; return d; },
  other: () => { const d = new Date(5); d[Symbol.for('x')] = 1; return Object.defineProperty(d, Symbol.toPrimitive, { value: () => 77 }); },
  got: () => ({ get valueOf() { calls.push('get'); return () => 8; } }), proxy: () => new Proxy({ valueOf: () => 4 }, { get(t, k) { calls.push(String(k)); return Reflect.get(t, k); } }),
  fake: () => Object.create(Date.prototype), sub: () => new (class extends Date { valueOf() { return 11; } })(3), number: () => Object(2), string: () => Object('st'), fn: () => function f() { }, big: () => Object(5n), sym: () => Object(Symbol('q')),
};
const ops = { minus: x => x - 1, from: x => 100 - x, plus: x => x + 1, join: x => 'j' + x, neg: x => -x, pos: x => +x, less: x => x < 50, more: x => x >= 'b', loose: x => x == 5, text: x => `${x}`, key: x => ({ 7: 'k', abc: 'l' })[x], or: x => x | 0, twice: x => x * x, up: x => { x++; return x; }, str: x => String(x), num: x => Number(x) };
const show = v => typeof v + ':' + (Object.is(v, -0) ? '-0' : typeof v === 'object' ? 'o' : String(v).replace(/\(.*\)$/, '').replace(/\d\d:\d\d.*$/, ''));
function round() { log.length = 0; for (const n in objects) for (const o in ops) { calls = []; let r; try { r = show(ops[o](objects[n]())); } catch (e) { r = e.name; } log.push(n + ' ' + o + ' ' + r + ' ' + calls); } return log.join('\n'); }
const days = Array.from({ length: 9 }, (_, i) => new Date(i * 7919 % 13)); function spans() { let s = 0; for (const a of days) for (const b of days) s += (a - b) * (a - b) + (a < b); return s; }
const sum = t => { let h = 0; for (let i = 0; i < t.length; i++) h = h * 31 + t.charCodeAt(i) | 0; return h; };
let last = ''; const steps = { 60: () => { Date.prototype.valueOf = function () { return 1000; }; }, 90: () => { delete Date.prototype.valueOf; }, 120: () => { Object.prototype.valueOf = function () { return 21; }; }, 150: () => { delete Object.prototype.valueOf; }, 170: () => { Object.prototype[Symbol.toPrimitive] = () => 31; }, 200: () => { delete Object.prototype[Symbol.toPrimitive]; delete Date.prototype[Symbol.toPrimitive]; } };
for (let k = 0; k < 260; k++) { if (steps[k]) steps[k](); const now = round() + '\n' + spans(); if (now !== last) { console.log(k + ' ' + now.split('\n').length + ' ' + sum(now)); last = now; } }
const steps_of = [() => Number(Object(5n)), () => { let x = Object(5n); x++; return x; }, () => { let x = Object(5n); return --x; }, () => { let x = { valueOf() { return 7n; } }; return x++; }, () => { let x = { a: Object(5n) }; x.a++; return x.a; }];
for (let k = 0; k < 200; k++) { const s = steps_of.map(f => typeof f() + f()).join(); if (k % 199 === 0) console.log(s); }
