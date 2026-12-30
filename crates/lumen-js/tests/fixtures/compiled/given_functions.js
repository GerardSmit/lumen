// functions given to methods of lists, maps and sets: what they get as `this`, what they throw, and who is asked
const log = []; const put = (...a) => log.push(a.map((x) => Array.isArray(x) ? '[' + x.map((y) => String(y)).join() + ']' : String(x)).join(' '));
const each = ['forEach', 'map', 'filter', 'flatMap', 'some', 'every', 'find', 'findIndex', 'findLast', 'findLastIndex'];
class Counter {
  constructor() { this.n = 0; this.base = 10; }
  add(list) { list.forEach(function (x) { this.n += x; }, this); return this.n; }
  scaled(list) { return list.map((x) => x * this.base); }
  over(list) { return list.filter(function (x) { return x * 10 > this.base; }, this).length; }
  whose(list) { let own = 0; list.forEach(function () { if (this === undefined || this === globalThis) own++; }); return own; }
}
function first(list, at) { for (const x of list) { const hit = list.find((y) => { if (y === at) throw new RangeError('at ' + y); return y > x; }); if (hit) return hit; } return -1; }
function leave(list) { let s = ''; try { list.forEach((x, i) => { try { if (i === 2) throw x; s += x; } finally { s += '.'; } }); } catch (e) { s += 'caught ' + e; } return s; }
function nested(rows) { return rows.map((row, r) => row.filter((x) => x % 2).map((x) => rows[r].reduce((a, b) => a + b * x, 0))).flat().join(); }
function grouped(words) { const m = new Map(); words.forEach((w) => { const k = w.length; if (!m.has(k)) m.set(k, []); m.get(k).push(w); }); let s = ''; m.forEach((v, k) => { s += k + v.join('/') + ';'; }); return s; }
function folded(list) { try { return list.reduce((a, b) => a + b); } catch (e) { return e.name; } }
function last(list) { try { return list.reduceRight((a, b) => a + b); } catch (e) { return e.name; } }
function sorted(list) { const made = list.toSorted((a, b) => b.k - a.k); list.sort((a, b) => a.k - b.k || (a.t < b.t ? -1 : 1)); return made.map((x) => x.t).join('') + list.map((x) => x.t).join(''); }
function broken(list) { try { list.sort((a, b) => { if (a === 5 || b === 5) throw 'five'; return a - b; }); } catch (e) { return e + list.join(''); } return list.join(''); }
function made(n, f) { return Array.from({ length: n }, (_, i) => f(i)); }
function other(x) { const seen = []; try { x.forEach((v, k) => { seen.push(k, v); }); } catch (e) { return e.name; } return seen; }
let calls = 0;
const self = { map(f) { calls++; return ['own', f(1)]; }, forEach(f) { calls++; f('own', 0); }, sort: () => ['own'] };
class Sub extends Array { map(f) { calls++; return super.map(f); } }
function run(i) {
  const list = [3, 1, 2], c = new Counter();
  put(c.add(list), c.scaled(list), c.over(list), c.whose(list), leave([1, 2, 3, 4]), nested([[1, 2, 3], [4, 5], []]), grouped(['a', 'bb', 'c', 'dd', 'eee']));
  for (const at of [3, 9]) try { put(first(list, at)); } catch (e) { put(e.name, e.message); }
  for (const name of each) { const f = (x, k, all) => { put(name, x, k, all === list); return x === 2 ? [x] : 0; }; try { put(list[name](f)); } catch (e) { put(e.name); } }
  put(folded([]), folded([4]), folded(['a', , 'b']), last([]), last([1, 2, 3]), folded([, 1]), last([, ,]));
  const rows = [4, 2, 9, 4, 1, 7, 2, 8, 3, 6].map((k, n) => ({ k, t: 'abcdefghij'[n] })); put(sorted(rows), sorted(rows.slice(0, 4)));
  put(broken([3, 9, 1]), broken([3, 5, 1]), broken([9, 8, 7, 6, 5, 4, 3, 2, 1]), broken([9, 8, 7, 6, 4, 3, 2, 1, 0]));
  put(made(3, (k) => k * i), made(0, (k) => k), other(new Map([['a', 1]])), other(new Set(['s'])), other([7]), other(self), other(new Uint8Array([5])), other(null), other({}));
  put(self.map((x) => x), self.sort((a, b) => a - b), new Sub(1, 2, 3).map((x) => x + 1).length, calls);
  const frozen = Object.freeze([2, 1]); try { frozen.sort((a, b) => a - b); put('sorted'); } catch (e) { put(e.name, frozen); } put(frozen.map((x) => x + 1), frozen.toSorted((a, b) => a - b));
  const f = i % 2 ? (x) => x + 1 : undefined; try { put(list.map(f)); } catch (e) { put(e.name); }
  put([..."héllo"].map((x) => x.toUpperCase()).join(''), [1, [2, [3]]].flatMap((x) => x).length, list.map(String), list.map(Number.isInteger), ['1', '2', '3'].map(parseInt));
}
let was = ''; for (let i = 0; i < 300; i++) { log.length = 0; calls = 0; run(i); const now = log.join('\n'); if (i < 2 || i > 297 && now !== was) console.log(i + '\n' + now); was = i % 2 ? was : now;
  if (i === 250) { const old = Array.prototype.map; Array.prototype.map = function (f) { return ['replaced', ...old.call(this, f)]; }; } }
