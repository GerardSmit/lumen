const prefix = 'abcdef'.repeat(60);
const key = prefix + 'tail';
const m = new Map([[-0, 3], [NaN, 5], [key, 7]]);
for (const k of [0, -0, 0 / 0, (prefix + 't') + 'ail']) m.set(k, m.get(k) + 1);
console.log([m.size, m.get(0), m.get(NaN), m.get(key)].join(','));
const o = { a: 10, b: 20, [key]: 30 };
o[key] = o[prefix + 'tail'] + 4;
o.a = o.a + (delete o.a, o.c = 9, 1);
console.log([o.a, o.b, o.c, o[key]].join(','));
function change() { m.delete(0); m.set('other', 17); return 1; }
m.set(-0, m.get(0) + change());
console.log([m.get(-0), m.get('other'), m.get(key)].join(','));
const set = new Set([0, NaN, 1, 2]);
const seen = [];
for (const v of set) {
  seen.push(v);
  if (v === 1) { set.delete(2); set.add(3); set.add(NaN); set.add(-0); }
}
console.log(seen.join(','));
