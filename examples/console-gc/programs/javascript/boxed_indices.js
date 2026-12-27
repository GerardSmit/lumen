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
