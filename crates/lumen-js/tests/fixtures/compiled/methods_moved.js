const say = (...all) => console.log(all.join(' '));
const l = [1, 2];
const u = new Uint8Array([10, 11, 200]);
say(Array.prototype.map.call(u, b => b.toString(16)).join('|'), Array.isArray([].filter.call(u, x => x > 10)), Array.isArray(u.map(x => x)), u.map === [].map);
say(Array.isArray(Array.prototype.slice.call(u)), [].concat.call(u, 1).length, Array.prototype.join.call(u, '-'));
const m = new Map([[1, 2], [3, 4]]); m.map = Array.prototype.map; say(JSON.stringify(m.map(x => x)));
const o = {}; [].push.call(o, 5, 6); say(JSON.stringify(o), [].pop.call(o), JSON.stringify(o));
const e = {}; say([].pop.call(e), JSON.stringify(e));
try { say(['a'].map(String.prototype.toUpperCase)); } catch (x) { say(x.name); }
try { String({ toString: String.prototype.trim }); } catch (x) { say(x.name); }
Array.prototype.last = 1; const push = Array.prototype.push; Array.prototype.push = push; l.push(3); say(l.length, [].push === push, Array.prototype.map === [].map);
const others = new Set([1, 2]);
say([...{ [Symbol.iterator]: () => Set.prototype[Symbol.iterator].call(others) }].join());
const bytes = new Uint8Array([1, 2]); bytes.m = [].map; say(JSON.stringify(bytes.m(x => x * 200)));
say([...Set.prototype.values.call(others)].join(), [...Map.prototype.entries.call(new Map([[1, 2]]))].join());
