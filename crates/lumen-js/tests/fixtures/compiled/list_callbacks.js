// list methods with a function, while that function, the list or the method itself changes
const put = (...a) => console.log(a.join(' '));
const show = list => { let s = ''; for (let i = 0; i < list.length; i++) s += (i in list ? list[i] : '_') + ';'; return s; };
const visited = (list, change) => { const seen = []; list.forEach((x, i) => { seen.push(x); change(list, i); }); return seen.join(); };
function ages(list) { return list.map(function (x) { return x + this.add; }, { add: 10 }).join(); }
function firstOver(list, n) { return list.find(x => x > n); }
function caught(list) { const seen = []; try { list.forEach(x => { if (x === 2) throw new Error('two'); seen.push(x); }); } catch (e) { return e.message + seen.join(); } return 'none'; }
function mapped(entries) { const seen = []; entries.forEach((v, k, all) => { seen.push(k + '=' + v + (all === entries)); if (v === 1) { entries.delete('b'); entries.set('d', 4); } }); return seen.join(); }
function run() {
  put(visited([1, 2, 3], l => l.push(9)), visited([1, 2, 3], l => { l.length = 1; }), visited([1, 2, 3], (l, i) => { l[i + 1] = 7; }));
  put(show([1, , 3].map(x => x * 2)), show([1, , 3].filter(() => true)), [1, , 3].every(x => x > 0), [1, , 3].findIndex(x => x === undefined));
  put(firstOver([1, 5, 3], 2), firstOver([1], 2), firstOver(new Uint8Array([1, 5, 3]), 2), firstOver({ find: f => f(8) }, 2));
  put(Array.prototype.map.call({ length: 2, 0: 'a', 1: 'b' }, x => x + x).join(), ages([1, 2]), caught([1, 2, 3]), caught([1, 3]));
  put([1, 2, 3].reduce((a, x) => a - x), [1, 2, 3].reduceRight((a, x) => a - x), [].reduce((a, x) => a + x, 'none'), [[1, 2], 3].flatMap(x => x).join());
  try { [].reduce((a, x) => a + x); } catch (e) { put(e.name); }
  put(mapped(new Map([['a', 1], ['b', 2], ['c', 3]])), Array.from({ length: 3 }, (_, i) => i * i).join(), Array.from({ length: 2.5 }, (_, i) => i).join());
  const members = []; new Set(['x', 'y']).forEach((v, k) => members.push(v + k)); put(members.join());
}
run();
const find = Array.prototype.find; Array.prototype.find = () => 'replaced'; put(firstOver([1, 5, 3], 2)); Array.prototype.find = find;
Array.prototype[1] = 'proto'; put([1, , 3].map(x => x + 1).join()); delete Array.prototype[1];
const iterate = Map.prototype[Symbol.iterator]; Map.prototype[Symbol.iterator] = function* () { yield ['own', 0]; }; put(mapped(new Map([['a', 5]]))); Map.prototype[Symbol.iterator] = iterate;
