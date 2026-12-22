// When an iterator is closed: by who stops early, never after it ended or failed itself.
let closed = 0;
const make = (next) => ({ [Symbol.iterator]() { return { next, return() { closed++; return {}; } }; } });
const failing = make(() => { throw new Error('next'); });
const endless = make(() => ({ done: false, value: 1 }));
const log = [];
const run = (f) => { closed = 0; try { f(); log.push('ok' + closed); } catch (e) { log.push(e.message + closed); } };
let x, y;
run(() => { [x] = failing; });
run(() => { const [a, b] = failing; });
run(() => { for (const v of failing) {} });
run(() => { [...x] = failing; });
run(() => { for ([x] of [failing]) {} });
run(() => { new Map(failing); });
run(() => { const [a] = endless; });
run(() => { const [] = endless; });
run(() => { const [a = 1, b] = make(() => ({ done: true })); });
run(() => { const [a = (() => { throw new Error('default'); })()] = make(() => ({ done: false })); });
run(() => { const [a, b] = make(() => ({ get done() { throw new Error('done'); } })); });
run(() => { for (const v of endless) break; });
run(() => { for (const v of endless) throw new Error('body'); });
console.log(log.join());

const pairs = { *[Symbol.iterator]() { yield ['a', 1]; yield ['b', 2]; } };
let sum = 0;
for ([x, y] of pairs) sum += y;
for ({ length: x } of ['one', 'three']) sum += x;
console.log(new Map(pairs).get('b'), new Set(pairs).size, x, y, sum);

let spelled = '';
for (const i in 'abc') spelled = 'abc'[i] + spelled;
console.log(spelled, 'abc'['1'], 'abc'['01'], 'abc'['3'], 'abc'['length']);

let given = 0;
const counting = { [Symbol.iterator]() { return { next: () => ({ done: given === 3, value: given++ }), return() { closed++; return {}; } }; } };
const taken = (f) => { given = closed = 0; return `${f()}:${given}:${closed}`; };
console.log(
  taken(() => { const [a, b] = counting; return a + b; }),
  taken(() => { const [a, , c] = counting; return a + c; }),
  taken(() => { const [a, b, c, d] = counting; return [a, b, c, d]; }),
  taken(() => { let [...all] = counting; return all; }),
);
