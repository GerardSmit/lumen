// crosstest-stress: depths=1,8,50,95,96,97,98,100,120,128,200,500,1000 iters=5
'use strict';
let g = 1;
function hot(x) { return x > 0 && (x & 1) === 0 ? true : x > 10 && hot2(x - 1); }
function hot2(x) { return x % 3 === 0 || x % 5 === 0; }
function hotInt(x, y) { return y > 0 ? hotInt2(x + y) : x - 1; }
function hotInt2(x) { return x % 97; }
function isEven(n) { return n === 0 || isOdd(n - 1); }
function isOdd(n) { return n !== 0 && isEven(n - 1); }
function cold(n, acc) {
  if (n === 0) {
    let s = 0;
    for (let i = 0; i < 50; i++) s += (hot(i) ? 1 : 0) + hotInt(i, i & 3);
    return s + acc;
  }
  const r = cold(n - 1, acc + (hot(n) ? 1 : 0));
  g = (g * 31 + r) % 1000003;
  return r;
}
function coldTernary(n) {
  if (n <= 0) return hotInt(n, 1);
  return n % 2 ? coldTernary(n - 1) : hotInt(coldTernary(n - 2), 1);
}
for (let i = 0; i < 2000; i++) { hot(i); hotInt(i, i & 1); }
for (let i = 0; i < __ITERS__; i++) {
  const r = [cold(__N__, 0), isEven(__N__), isOdd(__N__), isEven(__N__ + 1), coldTernary(__N__), g];
  if (i === 0 || i === __ITERS__ - 1) console.log(r.join(' '));
}
