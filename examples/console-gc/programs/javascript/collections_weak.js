const m = new Map([['a', 1], ['b', 2]]);
m.set('c', 3).delete('a');
console.log([...m.keys()].join(','), m.size, m.get('c'), m.has('a'));
const s = new Set([3, 1, 3, 2, 1]);
console.log([...s].join(','), s.has(2), s.size);
const keyObj = { id: 1 };
const wm = new WeakMap();
wm.set(keyObj, 'meta');
console.log(wm.get(keyObj), wm.has(keyObj), wm.has({}));
const ws = new WeakSet([keyObj]);
console.log(ws.has(keyObj), ws.delete(keyObj), ws.has(keyObj));
const ref = new WeakRef(keyObj);
console.log(ref.deref() === keyObj);
const groups = new Map();
for (const w of ['apple', 'avocado', 'banana', 'blueberry', 'cherry']) {
  const k = w[0];
  if (!groups.has(k)) groups.set(k, []);
  groups.get(k).push(w);
}
for (const [k, v] of groups) console.log(k, v.join('|'));
const a = new Set([1, 2, 3]), b = new Set([2, 3, 4]);
console.log([...a].filter((x) => b.has(x)).join(','));
console.log(Array.from(m, ([k, v]) => k + v).join(','));
m.forEach((v, k) => console.log(k, v));
console.log(JSON.stringify([...new Map([[1, { x: 1 }]])]));
