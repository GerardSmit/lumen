const box = new String('x\u{1f642}');
box.tag = 5;
box[0] = 'y';
box.length = 1;
const keys = [];
for (const k in box) keys.push(k);
const d = Object.getOwnPropertyDescriptor(box, '1');
console.log([keys.join(), Object.keys(box).join(), box.length, box[0], Object.hasOwn(box, 2)].join('|'));
console.log([d.value.charCodeAt(0), box[2].charCodeAt(0), d.enumerable, d.writable, d.configurable].join('|'));
console.log([Reflect.deleteProperty(box, '0'), Reflect.deleteProperty(box, 'length'),
  Reflect.defineProperty(box, '0', { value: 'x' }), Reflect.defineProperty(box, '0', { value: 'z' }),
  Reflect.deleteProperty(box, 'tag'), box[0]].join('|'));
const pair = new String('ab');
pair.note = 'x';
pair[6] = 6;
pair['01'] = 'extra';
pair[3] = 'three';
const spread = { ...pair }, assigned = Object.assign({}, pair);
console.log([Object.getOwnPropertyNames(pair), Object.values(pair), Object.entries(pair).length,
  Object.keys(spread), assigned[1], 'length' in spread].join('|'));
const child = Object.create(pair);
child[0] = 'wrong';
const length = Object.getOwnPropertyDescriptor(pair, 'length');
console.log([child[0], Object.hasOwn(child, 0), '1' in child, length.value, length.enumerable,
  length.writable, length.configurable, Reflect.set(pair, 'length', 8), Reflect.set(pair, '1', 'b')].join('|'));
console.log([Reflect.defineProperty(pair, '0', { get() { return 'a'; } }),
  Reflect.defineProperty(pair, 'length', { enumerable: true }),
  Reflect.defineProperty(pair, 'length', { value: 2 })].join('|'));
Object.seal(pair);
console.log([Object.isSealed(pair), Object.isFrozen(pair), Reflect.set(pair, 'note', 'y'), pair.note].join('|'));
const fixed = Object.preventExtensions(new String('ok'));
console.log([Object.isFrozen(fixed), Object.isSealed(fixed), Reflect.defineProperty(fixed, '0', { value: 'o' }),
  Reflect.defineProperty(fixed, 'newKey', { value: 1 }), Object.keys(Object.freeze(pair))].join('|'));
