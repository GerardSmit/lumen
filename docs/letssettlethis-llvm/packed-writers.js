// A failed final access must start the fallback from the original bytes.
// Double publication would be visible here, including across overlapping views.
function bump(a, n, k) {
  for (let i = 0; i < n; ++i) a[0] = a[0] + 1;
  a[k] = a[0] + a[k];
  return a[0];
}
function raise(a, b, k) {
  a[1] = a[1] + 1;
  b[0] = b[0] + 2;
  a[1] = a[1] + a[k];
  return b[0];
}
function paint(grid, bound, alpha) {
  for (let i = 0; i < bound; ++i) {
    const n = Math.min(20, alpha * (i + 1));
    if (grid[i] < n) grid[i] = n;
  }
}
const results = [];
const a = new Uint8Array([5, 6, 7, 8]);
const b = a.subarray(1);
for (let i = 0; i < 32; ++i) results.push(bump(a, 2, i % 4));
for (const n of [0, 1, 3, 127, 128, 129, 301]) {
  const x = new Uint8Array([13, 1]);
  results.push(bump(x, n, 5), x[0]);
}
for (const k of [1, 2, 0, 6, 3, 1, 0, 4]) results.push(raise(a, b, k));
const doubles = new Float64Array([0.25, 3.75]);
for (let i = 0; i < 16; ++i) results.push(bump(doubles, 2, i % 5));
const f = new Float32Array([0, 1, 0, 0]);
for (let i = 0; i < 16; ++i) paint(f, 4 + (i % 2), i * 0.75);
const j = { 0: 1, get 2() { results.push("getter"); throw 42; } };
try { bump(j, 2, 2); } catch (e) { results.push(e, j[0]); }
console.log(JSON.stringify([results, Array.from(a), Array.from(f)]));
