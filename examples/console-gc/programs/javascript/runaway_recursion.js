function caught(run) {
  try { run(); return 'finished'; } catch (e) { return e.name + ' ' + (e instanceof RangeError); }
}
const depth = (n) => (n === 0 ? 0 : 1 + depth(n - 1));
console.log(depth(200));

function direct(n) { return 1 + direct(n + 1); }
console.log('direct', caught(() => direct(0)));

function callback(n) { return [n].map((x) => callback(x + 1))[0] + 1; }
console.log('callback', caught(() => callback(0)));

function compare(n) { [2, 1].sort((a, b) => { compare(n + 1); return a - b; }); return n; }
console.log('compare', caught(() => compare(0)));

class Endless { get next() { return new Endless().next + 1; } }
console.log('getter', caught(() => new Endless().next));

function text(n) { return `${{ toString() { return text(n + 1); } }}`; }
console.log('text', caught(() => text(0)));

function wide(n) {
  const a = n * 1.5, b = n * 2.5, c = n * 3.5, d = n * 4.5, e = n * 5.5, f = n * 6.5, g = n * 7.5, h = n * 8.5;
  const i = a + b, j = c + d, k = e + f, l = g + h, m = i * j, o = k * l;
  const rest = wide(n + 1);
  return rest + a + b + c + d + e + f + g + h + i + j + k + l + m + o;
}
console.log('wide', caught(() => wide(1)));
console.log(depth(200), [3, 1, 2].sort().join());
