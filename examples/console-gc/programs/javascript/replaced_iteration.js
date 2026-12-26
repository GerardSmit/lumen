// What goes over lists, texts, maps and sets can be replaced for all of them, and so can the steps of their iterators.
const put = (...parts) => { console.log(parts.join(' ')); };
function sum(list) { let n = 0; for (const x of list) n += x; return n; }
function picked(list) { let n = 0; for (const x of list) { if (x === 2) continue; n += x; } return n; }
function joined(all) { let s = ''; for (const x of all) s += x + ';'; return s; }
function pairs(map) { let s = ''; for (const [k, v] of map) s += k + '=' + v + ';'; return s; }
function given(list) { let s = ''; for (const x of list.values()) s += x + ';'; for (const [i, x] of list.entries()) s += i + ':' + x + ';'; return s; }
function first(list) { const [a, b] = list; return a + ',' + b; }
function rest(list) { const [a, ...more] = list; return a + '|' + more.join(); }
function* handed(all) { yield* all; }
const list = [1, 2, 3], map = new Map([['a', 1], ['b', 2]]), set = new Set([4, 5]), text = 'x\u{1F600}y';
class Kept extends Array { }
const kept = new Kept();
kept.push(1, 2);
function show(label) {
  put(label, sum(list), picked(list), joined(list), given(list), first(list), rest(list));
  put(label, [...list].length, new Set(list).size, Array.from(list).length, Array.from(list, (x) => x * 2).join(), Math.max(...list), joined(handed(list)));
  put(label, joined(kept), [...kept].length, sum(new Uint8Array([7, 8])), new Float64Array(list).length);
  put(label, pairs(map), joined(map.keys()), [...map].length, new Map(map).size, Array.from(map).length);
  put(label, joined(set), joined(set.entries()), [...set].length, new Set(set).size, Array.from(set).join());
  put(label, joined(text), [...text].length, Array.from(text).length, new Set(text).size);
}
let t = 0;
for (let i = 0; i < 20000; i++) t += sum(list) + picked(list) + first(list).length + pairs(map).length;
put(t);
show('before');

const kinds = [['list', Array.prototype, () => [100]], ['map', Map.prototype, () => [['z', 9]]], ['set', Set.prototype, () => [50]], ['text', String.prototype, () => ['t']]];
for (const [name, proto, make] of kinds) {
  const old = proto[Symbol.iterator], values = make();
  proto[Symbol.iterator] = function* () { for (let i = 0; i < values.length; i++) yield values[i]; };
  show(name);
  proto[Symbol.iterator] = old;
}
show('back');

const steps = [['lists', [][Symbol.iterator]()], ['maps', new Map()[Symbol.iterator]()], ['sets', new Set()[Symbol.iterator]()], ['texts', ''[Symbol.iterator]()]];
for (const [name, it] of steps) {
  const proto = Object.getPrototypeOf(it), next = proto.next;
  let calls = 0;
  proto.next = function () { calls++; return next.call(this); };
  const ours = [1, 2][Symbol.iterator]();
  ours.next();
  const all = [sum(list), pairs(map), joined(set), joined(text), first(list), [...list].length, new Set(list).size, Array.from(set).length].join(' ');
  const seen = calls;
  proto.next = next;
  put(name, all, seen);
}
{
  const proto = Object.getPrototypeOf(list[Symbol.iterator]()), next = proto.next;
  proto.next = function () { const r = next.call(this); if (!r.done && typeof r.value === 'number') r.value *= 10; return r; };
  show('tens');
  proto.next = next;
}

// A loop goes on with what it began with, and the next one does not.
function during(all, change) { let s = ''; for (const x of all) { s += x + ';'; if (change) { change(); change = undefined; } } return s; }
{
  const old = Array.prototype[Symbol.iterator], proto = Object.getPrototypeOf([][Symbol.iterator]()), next = proto.next;
  put(during(list, () => { Array.prototype[Symbol.iterator] = function* () { yield 'other'; }; }), during(list));
  Array.prototype[Symbol.iterator] = old;
  put(during(list, () => { proto.next = function () { const r = next.call(this); if (!r.done) r.value = 'n' + r.value; return r; }; }), during(list));
  put(during(list, () => { proto.next = next; }), during(list));
}

// Without one there is nothing to go over.
{
  const old = Array.prototype[Symbol.iterator], runs = [() => sum(list), () => [...list], () => first(list), () => new Set(list)];
  delete Array.prototype[Symbol.iterator];
  for (let i = 0; i < runs.length; i++) {
    try { runs[i](); put('ran'); } catch (e) { put(e instanceof TypeError); }
  }
  put(sum(set), list.map((x) => x + 1).join());
  Array.prototype[Symbol.iterator] = old;
}
list[Symbol.iterator] = function* () { yield 7; };
put(sum(list), sum([1, 2]), [...list].length, new Set(list).size, first(list));
show('own');
