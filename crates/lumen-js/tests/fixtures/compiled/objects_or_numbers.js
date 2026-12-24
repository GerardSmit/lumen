// A variable has an object where a loop within another one did not run, and a number where it did. Nothing else
// keeps the object, which is read behind both.
function last(n, items) {
  let v = { n };
  for (let j = 0; j < 3; j++) {
    if (n % 5) for (const x of items) v = x + n;
  }
  return v;
}
function called(n, items) {
  let v = { n }, s = 0;
  for (let j = 0; j < 3; j++) {
    if (n % 5) for (const x of items) v = 5;
  }
  try { v(); } catch (e) { s = 1; }
  return typeof v === "object" ? v.n + s : v;
}
function* few(n) { for (let k = 0; k < n % 3; k++) yield k; }
const kept = [];
let sum = 0;
for (let r = 0; r < 12; r++) {
  for (let n = 0; n < 700; n++) {
    for (const f of [last, called]) {
      const v = f(n, few(n));
      // Takes the place of one that went too early.
      kept[n % 7] = { n: 1000 };
      sum += typeof v === "object" ? v.n : v;
    }
  }
}
console.log(sum);
