// Sums of many texts and numbers, whose parts are made by calls and used more than once.
function line(name, n, x) {
  const half = n / 2 | 0;
  return name + ' ' + n + '\t' + (x / (half * n)).toFixed(3) + '\t' + n;
}
function parts(a, b) { return 'a ' + a + 't' + b.toFixed(1) + 't' + a + 'u' + String(b) + 'v' + b + a; }
function numbers(a, b) { return a + b + ' ' + a + b + '|' + (a + b) + '|' + a.toFixed(0) + b; }
for (const n of [8, 100]) {
  const half = 8000 / n | 0;
  console.log('a ' + n + '\t' + (3 / (half * n) * 1e6).toFixed(0) + '\t' + n);
  console.log(line('text', n, 7));
  console.log(parts(n, half));
  console.log(numbers(n, half));
}
const shown = [];
const noisy = name => ({ toString() { shown.push(name); return name; } });
for (const n of [1, 2]) {
  const a = noisy('a' + n), b = noisy('b' + n);
  console.log('<' + a + '\t' + (n / 4).toFixed(2) + '\t' + b + '\t' + a + n);
}
console.log(shown.join());
