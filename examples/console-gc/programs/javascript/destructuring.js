const user = { id: 7, name: 'ada', tags: ['x', 'y', 'z'], address: { city: 'London', geo: { lat: 51.5, lon: -0.12 } } };

const { id, name: who, tags: [firstTag, , thirdTag], address: { city, geo: { lat } }, missing = 'dflt' } = user;
console.log(id, who, firstTag, thirdTag, city, lat, missing);

const { id: _drop, ...rest } = user;
console.log(Object.keys(rest).join(','));

const [p, q = 10, ...others] = [1, undefined, 3, 4, 5];
console.log(p, q, others.join('-'));

let m = 1, n = 2;
[m, n] = [n, m];
console.log(m, n);

function area({ w = 1, h = w * 2 } = {}) { return w * h; }
console.log(area(), area({ w: 3 }), area({ w: 2, h: 5 }));

function pair([a, b] = [0, 0], ...more) { return a + b + more.length; }
console.log(pair(), pair([1, 2]), pair([1, 2], 9, 9));

const entries = [['a', 1], ['b', 2]];
for (const [key, value] of entries) console.log(key + '=' + value);

const swapAndSum = ([x, y]) => ({ sum: x + y, swapped: [y, x] });
const { sum, swapped: [s0, s1] } = swapAndSum([3, 4]);
console.log(sum, s0, s1);

const key = 'dyn';
const { [key]: dynamic = 'none' } = { dyn: 42 };
console.log(dynamic);
