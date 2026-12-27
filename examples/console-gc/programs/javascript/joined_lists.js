// Lists that are put together of others, and constructors that get their arguments out of lists.
const out = []; const say = (...a) => console.log(a.map((x) => typeof x === 'object' ? JSON.stringify(x) : String(x)).join(' '));
function* gen(n) { for (let i = 0; i < n; i++) { out.push('g' + i); yield i; } }
class A { constructor(...x) { this.x = x; this.n = arguments.length; this.t = new.target.name; } }
class B extends A { constructor(...r) { super(...r); this.own = r.length; } }
class C extends A { constructor(a, ...r) { super(a, ...r, ...gen(2), a); } }
class P { constructor(a, b, c) { this.a = a; this.b = b; this.c = c; if (a === 'other') return { other: b }; } }
class Q extends P { constructor(...r) { super(...r); this.q = this.c; } }
class R extends P { constructor(a) { super(a, ...[2, 3], 4, 5); } }
class S1 extends P { constructor(a) { super(...[a], ...[a + 1]); } }
class M extends Map { constructor(...r) { super(...r); } }
class L extends Array { constructor(...r) { super(...r); this.tag = 'l'; } }
function Old(a, b) { this.a = a; this.b = b; this.n = arguments.length; }
class O extends Old { constructor(...r) { super(...r); } }
function run(k) {
  const x3 = [1, k, 3], holes = [1, , 3];
  say([...x3, k], [k, ...x3], [...x3, ...x3], [...x3], [k, ...x3, 2, ...x3, 3], [...'héy', ...new Set([1, 1, 2]), ...new Map([[1, 2]])]);
  say([...holes, 1].map((x) => x === undefined ? 'u' : x), 1 in [...holes], [, ...x3].length, 0 in [, ...x3]);
  say(new B(1, 2, k), new C(9), new C(9, 8, 7), new B());
  say(new Q(1, 2, 3), new Q(1), new Q(1, 2, 3, 4), new Q('other', k), new R(k), new S1(k));
  say([...new M([[1, 2], [3, 4]])], new L(1, 2, 3).length, new L(1, 2, 3).tag, new O(1, k), new O(1, 2, 3));
  say(new P(...x3), new P(...x3, 9), new P(...holes), new P(...[]), new Old(...x3));
  let y = [1]; y = [...y, y.length, ...y]; say(y);
  let z = [1, 2]; const w = [...z, z.push(9), ...z]; say(w, z);
  try { say([...x3, ...null]); } catch (e) { say(e instanceof TypeError); }
  try { say([...x3, (() => { throw new Error('mid'); })(), ...gen(3)]); } catch (e) { say(e.message); }
  let v = 'before'; try { v = [...gen(2), ...{}]; } catch (e) { say(v, e instanceof TypeError); }
  const inner = [[1, 2], [3]]; const copy = [...inner]; copy[0].push(7); say(inner, copy.length, copy !== inner);
  say([...x3, k].length, [...x3].length === 3 ? 'yes' : 'no', [1, 2, k].length, Math.max(...[1, k, 2]));
}
for (let k = 0; k < 3; k++) run(k);
say(out.join(''));
const it = Array.prototype[Symbol.iterator];
Array.prototype[Symbol.iterator] = function () { const n = this.length; let i = 0; const me = this; return { next() { return i < n ? { value: me[n - 1 - i++], done: false } : { value: undefined, done: true }; } }; };
run(5);
Array.prototype[Symbol.iterator] = it;
run(6);
