function t(f){ try { return String(f()); } catch (e) { return e.name; } }
const o1 = { [Symbol.toPrimitive]: 5 }, o2 = { [Symbol.toPrimitive]() { return {}; } }, o3 = { valueOf() { return {}; }, toString() { return {}; } };
const o4 = { __proto__: null }, o5 = { valueOf() { return 3; }, toString() { return 'txt'; } }, o6 = { [Symbol.toPrimitive](h) { return h; } }, o7 = { toString: null, valueOf: null };
const o8 = { valueOf() { return {}; }, toString() { return 'only'; } }, o9 = { get [Symbol.toPrimitive]() { return (h) => 'got ' + h; } };
const o10 = { [Symbol.toPrimitive]: null, valueOf() { return 9; } };
class V { valueOf() { return 12; } } const v = new V();
const l = [1, 2]; const l2 = [3]; l2.valueOf = () => 40; const fn = () => 1; fn.valueOf = () => 5; const m = new Map(); m.valueOf = () => 6;
const d = new Date(5);
const all = { o1, o2, o3, o4, o5, o6, o7, o8, o9, o10, v, l, l2, fn, m, d, re: /x/, n: Object(7), s: Object('abc'), b: Object(true), sym: { valueOf() { return Symbol('q'); } } };
for (const k in all) { const x = all[k];
  console.log(k, [t(() => x + 1), t(() => 1 + x), t(() => x + 'z'), t(() => x - 1), t(() => 2 * x), t(() => x ** 2), t(() => x | 1), t(() => x << 1), t(() => x < 10), t(() => x >= x), t(() => x == 5), t(() => -x), t(() => ~x), t(() => +x), t(() => { let y = x; y++; return y; }), t(() => `${x}`), t(() => Number(x)), t(() => ({ 3: 1, 12: 2, txt: 3, string: 4 })[x]), t(() => x + x), t(() => Math.floor(x)), t(() => 'abc'.charAt(x)), t(() => 'a' < x), t(() => { let y = 'p'; y += x; return y; }), t(() => { let y = 4; y -= x; return y; })].join(' | '));
}
const log = []; const w = (n, v) => ({ valueOf() { log.push(n); return v; } });
w('a', 1) + w('b', 2); w('c', 1) - w('d', 2); w('e', 1) < w('f', 2); w('g', 1) > w('h', 2); w('i', 1) << w('j', 2); w('k', 1) == 1; w('l', 'x') + w('m', 1);
console.log(log.join(''));
