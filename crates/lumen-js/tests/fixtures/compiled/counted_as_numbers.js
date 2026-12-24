// arithmetic and order on values that are no numbers, with every other kind before
const vals = [1, -0, 0.5, NaN, 1e300, '5', ' 7 ', '', 'x', '-0', '0x10', '1e3', 'Infinity', true, false, null, undefined, 3n, Symbol.iterator, { valueOf() { return 6; } }, [4], [1, 2], () => 1];
const ops = { add: (a, b) => a + b, sub: (a, b) => a - b, mul: (a, b) => a * b, div: (a, b) => a / b, mod: (a, b) => a % b, pow: (a, b) => a ** b, and: (a, b) => a & b, shl: (a, b) => a << b, ushr: (a, b) => a >>> b, or: a => a | 0, not: a => ~a, neg: a => -a, plus: a => +a, addk: a => a + 1, kadd: a => 1 + a, subk: a => a - 1, mulk: a => a * 2, divk: a => a / 4,
  inc: a => { const b = a++; return typeof b + String(b) + a; }, dec: a => { const b = a--; return typeof b + String(b) + a; }, pre: a => ++a, field: a => { const o = { v: a }; o.v += 1; o.v *= 2; return o.v; }, list: a => { const l = [a]; l[0] -= 1; return l[0]; }, max: a => Math.max(a, 1), abs: a => Math.abs(a), imul: (a, b) => Math.imul(a, b), lt: (a, b) => a < b, ge: (a, b) => a >= b, eq: (a, b) => a == b, minus0: a => { let p = a; p += -0; p |= -(p | 0); return p; } };
const show = v => typeof v === 'number' && Object.is(v, -0) ? '-0' : typeof v + String(v);
let last = '';
for (let k = 0; k < 250; k++) {
  let out = [];
  for (const [name, f] of Object.entries(ops)) for (const a of vals) for (const b of f.length > 1 ? vals : [0]) { let r; try { r = show(f(a, b)); } catch (e) { r = e.name; } out.push(name + ' ' + r); }
  let h = 0; for (const c of out.join('\n')) h = h * 31 + c.charCodeAt(0) | 0; if (h !== last) { console.log(k + ' ' + h); last = h; }
}
