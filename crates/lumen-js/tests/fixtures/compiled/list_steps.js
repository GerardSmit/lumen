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
// a hole reads as any missing element does: from what the list inherits
const through = list => { let s = ''; for (const v of list) s += v + ','; const [a, b, ...c] = list, [d, e] = list, it = list[Symbol.iterator](); it.next(); return [values(list), pairs(list), s, [...list].join(), a, b, c.join(), d, e, it.next().value, ((...x) => x.join())(...list)].join('|'); };
const holey = [4, , 6];
Array.prototype[1] = 'proto'; const inherited = through(holey); delete Array.prototype[1]; put(inherited); put(through(holey));
const grown = [4, , 6]; Object.defineProperty(Array.prototype, 1, { get() { grown.push(9); return 'got'; }, configurable: true });
const read = [...grown].join(); delete Array.prototype[1]; put(read, grown.length);
