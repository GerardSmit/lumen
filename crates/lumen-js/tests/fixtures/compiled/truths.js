// The truth of a register after it was written anew, and a counter that is kept as an integer.
const out = [];
const num = v => v;
function either(p) { p &= num; return num(p <= p && p || 5); }
function both(p) { p &= num; return num(p <= p && p); }
function first(p) { p &= num; return num(p <= p); }
function other(p, q) { p |= 0; const less = p < q; return num(less && p || q); }
for (const f of [either, both, first, other]) {
  const seen = [];
  for (let i = 0; i < 400; i++) { const v = f(i & 1 ? 1 : undefined, 3); if (!seen.includes(v)) seen.push(v); }
  out.push(seen.join());
}
function last(n, wanted) { var k; for (let i = 0; i < n; i++) { if (wanted) { k = i | 0; num(k != i); } } return k; }
for (let i = 0; i < 400; i++) last(i & 7, i & 1);
out.push(last(9, 1), last(9, 0));
console.log(out.join('\n'));
