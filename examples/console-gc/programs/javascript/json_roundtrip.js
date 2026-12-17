const doc = {
  name: 'lumen',
  version: 3,
  ratio: 0.5,
  tags: ['a', 'b'],
  nested: { ok: true, none: null, list: [1, [2, 3], { deep: 'x' }] },
  text: 'line1\nline2 "quoted" \\ slash',
};
const s = JSON.stringify(doc);
console.log(s);
const back = JSON.parse(s);
console.log(back.nested.list[1][1], back.nested.list[2].deep, back.text.length, back.nested.none);
console.log(JSON.stringify(back) === s);

console.log(JSON.stringify([1, 'two', null, true]));
console.log(JSON.stringify({ a: [], b: {} }));
console.log(JSON.stringify({ a: 1, b: [1, 2] }, null, 2));
console.log(JSON.stringify('a"b'), JSON.stringify(12), JSON.stringify(null));

const revived = JSON.parse('{"a":1,"b":{"c":2}}', (k, v) => (typeof v === 'number' ? v * 10 : v));
console.log(revived.a, revived.b.c);

try {
  JSON.parse('{"broken": ');
  console.log('no error');
} catch (e) {
  console.log('parse failed');
}

const parsed = JSON.parse('[10, 20, {"k": [30]}]');
console.log(parsed.length, parsed[2].k[0], Array.isArray(parsed));
