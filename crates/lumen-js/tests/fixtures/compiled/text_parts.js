const out = []; const log = (n, f) => { let r; for (let i = 0; i < 400; i++) { try { r = f(i); } catch (e) { r = e.name; } } out.push(n + ' ' + r); };
const run = (f, n = 3000) => { let h = 0; for (let i = 0; i < n; i++) { const v = f(i); h = (h * 31 + (typeof v === 'number' ? v : String(v).length)) % 1e9; } return h; };
const mixed = ['é', '😀', '\ud83d', '\ude00', 'plain', '', 'x'.repeat(300)], values = [1, -0, 1.5, NaN, 1e21, -1e-7, true, false, null, undefined, 123456789012];
out.push(run(i => ('a' + i).length), run(i => `${i}/${i * 0.5}`.length), run(i => (mixed[i % 7] + mixed[(i * 3) % 7]).length), run(i => (values[i % 11] + 'z' + values[(i * 5) % 11]).length));
out.push(run(i => ('ab' + i)[2] ?? 'none'), run(i => ('ab' + i)[i % 5] === undefined ? 1 : 2), run(i => ('ab' + i).charCodeAt(2)), run(i => (mixed[i % 7] + 'q').codePointAt(0) ?? 0));
out.push(run(i => { const t = 'k' + (i % 10); return t.length + t.indexOf('5') + (t === 'k5' ? 1 : 0) + t.length; }));
out.push(run(i => { let s = ''; for (let j = 0; j < i % 40; j++) { s += j; if (s.length > 20) s = 'r' + j; } return s; }));
out.push(run(i => ('a' + i).nothing === undefined ? 1 : 0), run(i => ('a' + i).toString === String.prototype.toString ? 1 : 0));
out.push(run(i => { const t = 'a' + i; const o = { t, n: t.length }; return o.t.length + o.n; }), run(i => (i + '').length), run(i => (i / 3 + '').length));
{ const objs = [{ toString() { return 'obj'; } }, Symbol.iterator, 3n]; out.push(run(i => { try { return ('a' + objs[i % 3]).length; } catch (e) { return e.name; } })); }
Object.defineProperty(String.prototype, 'half', { get() { return this.length / 2; }, configurable: true }); out.push(run(i => ('ab' + i).half));
console.log(out.join('\n'));
