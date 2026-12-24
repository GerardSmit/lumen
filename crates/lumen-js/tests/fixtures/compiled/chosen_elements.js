const out=[]; const log=(...a)=>out.push(a.map(String).join(' '));
function run(f, n) { let k = 0; for (let i = 0; i < n; i++) { const v = f(i); k = (k * 7 + (typeof v === 'number' ? v : String(v).length)) | 0; } return k; }
const O = { toString() { return 'object'; } };
const cases = [
  i => [i, i + 1, i + 2][i % 3], i => ['a', 'bcd', 'ef'][i % 3], i => [i, 'xyz', null, true][i & 3], i => [i, i * 2][i & 3], i => [i, i * 2][(i & 1) - 0.5],
  i => [O, { a: i }, [i, 2]][i % 3], i => [[1, i], [2, i, 3]][i & 1].length, i => [i][-0], i => [i, 5][-(i & 1)], i => [1.5, i + 0.25, -i][i % 3],
  i => { const l = [i, i + 1, i + 2]; let s = 0; for (let k = 0; k < l.length; k++) s += l[k] * k; return s; },
  i => { const l = ['p' + i, 'q', 'r' + i]; let s = ''; for (let k = 2; k >= 0; k--) s += l[k]; return s; },
  i => { const l = [i, i + 1]; const v = l[i & 1]; l[i & 1] = 'long text'; return l[i & 1] + v + l[1 - (i & 1)]; },
  i => { const l = [i, O]; const w = l[i & 1]; l.push(w); return l.length + String(l[2]).length; },
  i => [1, 2, 3, 4, 5, 6, 7, 8, i][i % 9], i => [1, 2, 3, 4, 5, i][i % 6], i => [i, 1]['01'], i => [i, 1][String(i & 1)], i => [i, i][i % 2 ? 'length' : 0], i => [,i][i & 1],
];
for (let r = 0; r < 3; r++) cases.forEach((f, n) => log(n, run(f, 1200)));
function pick(n, ...xs) { return xs[n % xs.length]; }
log(run(i => pick(i, 'a', 'bb', 'ccc'), 3000), run(i => pick(i), 1000), run(i => pick(i, i), 1000), run(i => pick(i, O, 4), 1000));
function hold(i) { const l = [{ v: i }, { v: i + 1 }]; const a = l[i & 1]; l[i & 1] = null; return a.v + (l[1 - (i & 1)]).v; } log(run(hold, 3000));
Object.prototype[7] = 'inherited'; log(run(i => [i, 2][i & 7], 2000)); delete Object.prototype[7];
console.log(out.join('\n'));
