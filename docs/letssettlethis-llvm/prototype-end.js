// The last explicit ancestor can hide or restore Object.prototype.
// Warm the name cache on an unrelated ordinary object between changes.
const root = {}, mid = Object.create(root), leaf = Object.create(mid);
const plain = { p: 1 };
Object.prototype.marker = 31;
const out = [];
function check(x) {
  return [x.marker, x['marker'], 'marker' in x, typeof x.hasOwnProperty];
}
for (const last of [null, Object.prototype, null, {}, null]) {
  Object.setPrototypeOf(root, last);
  out.push(check(plain), check(root), check(leaf));
  mid.marker = 23;
  out.push(check(leaf));
  delete mid.marker;
  out.push(check(leaf));
}
delete Object.prototype.marker;
console.log(JSON.stringify(out));
