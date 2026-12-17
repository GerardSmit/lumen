function counter(start, step) {
  let n = start;
  return {
    next() { n += step; return n; },
    peek: () => n,
    reset(v) { n = v; },
  };
}

const a = counter(10, 3);
const b = counter(0, 5);
a.next(); a.next(); b.next();
console.log(a.peek(), b.peek());
a.reset(100);
console.log(a.next(), b.next(), a.peek());

const fns = [];
for (let i = 0; i < 4; i++) fns.push(() => i * i);
console.log(fns.map((f) => f()).join(','));

var late = [];
for (var j = 0; j < 3; j++) late.push(() => j);
console.log(late.map((f) => f()).join(','));

const curry = (f) => (x) => (y) => (z) => f(x, y, z);
console.log(curry((x, y, z) => x * 100 + y * 10 + z)(1)(2)(3));

function memoize(f) {
  const cache = new Map();
  let calls = 0;
  const wrapped = (n) => {
    if (!cache.has(n)) { calls++; cache.set(n, f(n)); }
    return cache.get(n);
  };
  wrapped.calls = () => calls;
  return wrapped;
}
const fib = memoize((n) => (n < 2 ? n : fib(n - 1) + fib(n - 2)));
console.log(fib(30), fib.calls());

function makeAdders() {
  const out = {};
  for (const k of ['one', 'two', 'three']) {
    let total = 0;
    out[k] = (v) => (total += v);
  }
  return out;
}
const adders = makeAdders();
adders.one(1); adders.one(2); adders.two(10);
console.log(adders.one(0), adders.two(0), adders.three(0));
