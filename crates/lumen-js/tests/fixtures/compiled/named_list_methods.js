// Methods of lists that the list itself or its prototype names, next to those of the library.
const out = [];
const put = (l, a, b) => { l.push({ a, next: l[a - 1], other: b }); return l.length; };
const plain = [];
for (let i = 0; i < 40; i++) put(plain, i, null);
out.push(plain.length, plain[39].next.a);
const own = [1, 2];
own.push = function (v) { this[0] = v.a; return 7; };
out.push(put(own, 5, null), own.join());
class Loud extends Array { push(v) { return super.push(v, v); } }
const loud = new Loud();
out.push(put(loud, 3, null), loud[1].a);
const bare = [4];
Object.setPrototypeOf(bare, { push(v) { this.last = v.a; } });
out.push(put(bare, 9, null), bare.last);
const frozen = Object.freeze([1]);
try { put(frozen, 1, null); out.push('no error'); } catch (e) { out.push(e instanceof TypeError, frozen.length); }
// The method is read before the arguments, and the arguments give the list another one.
const late = [];
const tail = (l) => { l.push = () => out.push('replaced'); return 1; };
late.push({ v: tail(late), w: late[0] });
late.push({ v: 2, w: late[0] });
out.push(late.length);
const pops = [1, 2, 3];
out.push(pops.pop(), pops.shift(), pops.length);
pops.pop = () => 'mine';
out.push(pops.pop(), pops.length);
const pick = (v) => v.slice(1);
out.push(pick([1, 2, 3]).join(), pick('abc'), pick(new Uint8Array([5, 6, 7])).join());
out.push(pick({ slice: (n) => n + 1 }));
console.log(out.join(' '));
