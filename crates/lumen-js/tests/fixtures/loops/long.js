// Loops of more iterations than run between two looks at the clock, in functions that are only called
// through a list, so that they run their own code.
const hash = (a, n, s) => { for (let i = 0; i < n; i++) s = Math.imul(s ^ a[i], 16777619) >>> 0; return s; };
const sum = (a, n, s) => { for (let i = 0; i < n; i++) s += a[i]; return s; };
const count = (a, n, s) => { for (let i = n; i > 0; i -= 3) if (a[i - 1] > 5) s++; return s; };
const fill = (a, n, s) => { const to = new Int32Array(n); for (let i = 0; i < n; i++) to[i] = a[i] * 3 + i; for (let i = 0; i < n; i += 2) s += to[i]; return s; };
const grow = (a, n, s) => { const b = [1]; for (let i = 0; i < n; i++) { if (i === b.length) b.push(i & 7); s = (s + b[i]) | 0; } return s + b.length; };
const cut = (a, n, s) => { const b = a.slice(); for (let i = 0; i < b.length; i++) { s = (s * 31 + b[i]) | 0; if (s % 97 === 0) b.pop(); } return s + b.length; };
const list = Array.from({ length: 9001 }, (_, i) => (i * 7) % 13);
const mixed = list.map((n, i) => i === 8500 ? 0.5 : i === 8700 ? "3" : n);
const all = [hash, sum, count, fill, grow, cut];
const show = (r) => Object.is(r, -0) ? "-0" : r;
const out = [];
for (let round = 0; round < 3; round++) {
  for (const f of all) {
    for (const start of [0, 1, -0, 0.5, 2 ** 40 + 3, 2 ** 60, NaN]) {
      const r = f(list, list.length, start);
      if (round === 2) out.push(show(r));
    }
  }
}
for (const f of all) out.push(...[f(mixed, mixed.length, 1), f(list, 0, -0), f(list, 4097, 7), f(list, 9500, 7)].map(show));
out.join("|");
