const m = new Map();
m.set('one', 1).set('two', 2).set('three', 3);
m.set('two', 22);
console.log(m.size, m.get('two'), m.has('four'), m.get('four'));
console.log([...m.keys()].join(','), [...m.values()].join(','));
console.log([...m].map(([k, v]) => k + v).join(' '));
m.delete('one');
console.log(m.size);
let acc = '';
m.forEach((v, k) => { acc += k + ':' + v + ';'; });
console.log(acc);

const byLength = new Map();
for (const w of ['pear', 'fig', 'plum', 'kiwi', 'date', 'lime']) {
  const k = w.length;
  if (!byLength.has(k)) byLength.set(k, []);
  byLength.get(k).push(w);
}
for (const [len, words] of byLength) console.log(len, words.join('+'));

const s = new Set([3, 1, 3, 2, 1]);
console.log(s.size, [...s].join(','));
s.add(5).add(1);
console.log(s.has(5), s.has(9), s.size);
s.delete(3);
console.log([...s].join(','));

const evens = new Set([2, 4, 6, 8]);
const small = new Set([1, 2, 3, 4]);
const both = [...small].filter((x) => evens.has(x));
const either = new Set([...small, ...evens]);
console.log(both.join(','), either.size);

const keyed = new Map([[1, 'num'], ['1', 'str'], [true, 'bool']]);
console.log(keyed.get(1), keyed.get('1'), keyed.get(true), keyed.size);
