// entries, keys and values of lists, maps and sets, in loops and elsewhere
const put = (...a) => console.log(a.join(' '));
const pairs = on => { let s = ''; for (const [k, v] of on.entries()) s += k + ':' + v + ';'; return s; };
const keys = on => { let s = ''; for (const k of on.keys()) s += k + ';'; return s; };
const values = on => { let s = ''; for (const v of on.values()) s += v + ';'; return s; };
const map = new Map([['a', 1], ['b', 2]]), set = new Set(['x', 'y']);
for (const on of [[4, , 5], [], map, set, new Uint8Array([7, 8])]) put(pairs(on), keys(on), values(on));
function changes(list) { let s = ''; for (const [i, v] of list.entries()) { s += i + '=' + v + ' '; if (i === 0) list.push(9); if (i === 1) list.length = 3; } return s; }
put(changes([1, 2, 3]));
function some(list) { const all = [...list.entries()], [p, q] = list.entries(), [k, , l] = list.keys(), [v = 'none', w = 'none'] = list.values(); return [all.length, p, q, k, l, v, w].join('|'); }
put(some([6, 7, 8]), some([6]));
function left(list) { for (const [i, v] of list.entries()) if (v > 4) return i; return -1; }
put(left([1, 5, 9]), left([1]));
function thrown(list) { let s = ''; try { for (const [i, v] of list.entries()) { if (i === 1) throw new Error('at ' + v); s += v; } } catch (e) { s += e.message; } return s; }
put(thrown([1, 2, 3]));
function kept(list) { const all = []; for (const e of list.entries()) all.push(e); return all[0] !== all[1] && Array.isArray(all[0]) ? all.join('/') : 'shared'; }
put(kept([3, 4]));
const it = [1].values(); put(it.next().value, it.next().done, it.next().done);
class Own extends Array { [Symbol.iterator]() { return this.values(); } entries() { return [['own', 0]]; } }
const own = new Own(); own.push(3, 4); put([...own].join(), pairs(own));
Array.prototype[1] = 'proto'; put(pairs([4, , 5])); delete Array.prototype[1];
const entries = Array.prototype.entries; Array.prototype.entries = function () { return [['new', this.length]]; }; put(pairs([1, 2])); Array.prototype.entries = entries;
put(pairs([1, 2]));
