const a = [1, 2, 3];
const b = [0, ...a, 4, ...[5, 6]];
console.log(b.join(','));

const o1 = { x: 1, y: 2 };
const o2 = { ...o1, y: 20, z: 30 };
console.log(JSON.stringify(o2));
console.log(JSON.stringify({ ...o2, ...{ x: 'first' } }));

function sum(...nums) { return nums.reduce((s, v) => s + v, 0); }
console.log(sum(), sum(1), sum(...a, ...b));

function head(first, ...tail) { return first + '/' + tail.length; }
console.log(head('a'), head('a', 'b', 'c'));

console.log(Math.max(...a), Math.min(...b, -1));

const text = [...'héllo'];
console.log(text.length, text.join('.'));

class Point { constructor(x, y) { this.x = x; this.y = y; } }
const coords = [3, 4];
const pt = new Point(...coords);
console.log(pt.x + pt.y);

const merged = [...new Set([...a, ...a, 7])];
console.log(merged.join(','));

const clone = [...a];
clone.push(99);
console.log(a.length, clone.length);

function apply(fn, ...args) { return fn(...args); }
console.log(apply((x, y, z) => x + y + z, ...[1, 2], 3));
