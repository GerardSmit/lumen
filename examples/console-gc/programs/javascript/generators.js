function* range(from, to, step = 1) {
  for (let i = from; i < to; i += step) yield i;
}

function* take(it, n) {
  let i = 0;
  for (const v of it) {
    if (i++ >= n) return;
    yield v;
  }
}

function* naturals() {
  let n = 0;
  while (true) yield n++;
}

function* inner() {
  const got = yield 'a';
  yield 'b' + got;
  return 'done';
}

function* outer() {
  const r = yield* inner();
  yield r;
  yield* [1, 2];
}

console.log([...range(0, 10, 3)].join(','));
console.log([...take(naturals(), 5)].join(','));

const g = outer();
console.log(g.next().value, g.next('!').value, g.next().value, g.next().value, g.next().value, g.next().done);

const fibs = (function* () {
  let [a, b] = [0, 1];
  for (;;) { yield a; [a, b] = [b, a + b]; }
})();
const firstTen = [];
for (const f of fibs) { if (firstTen.length === 10) break; firstTen.push(f); }
console.log(firstTen.join(' '));

let log = [];
function* guarded() {
  try {
    yield 1;
    yield 2;
  } finally {
    log.push('cleanup');
  }
}
for (const v of guarded()) { log.push(v); if (v === 1) break; }
console.log(log.join(','));

const obj = {
  items: ['x', 'y', 'z'],
  *[Symbol.iterator]() { yield* this.items; },
};
console.log([...obj].join(''));
