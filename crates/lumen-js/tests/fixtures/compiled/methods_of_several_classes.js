'use strict';
const lines = [];
const say = (...parts) => lines.push(parts.map(String).join(' '));
class P { constructor(x) { this.x = x; } value() { return this.x; } name() { return 'P' + this.x; } fail() { throw new RangeError('P' + this.x); } }
class Q { constructor(x) { this.y = 1; this.x = x; } value() { return this.x + this.y; } name() { return 'Q' + this.y; } fail() { return null.x; } }
class R extends P { value() { return super.value() * 2; } name() { return 'R' + super.name(); } }
class S extends Q { get value() { return () => this === undefined ? 0 : 1000; } }
class T { constructor(x) { this.value = () => x; this.name = function () { return 'T' + (this === undefined); }; } fail() { return this; } }
const all = [new P(1), new Q(2), new R(3), new Q(4)];
const sum = (list, n) => { let s = 0; for (let i = 0; i < n; i++) s += list[i % list.length].value(); return s; };
const names = (list, n) => { let s = ''; for (let i = 0; i < n; i++) s += list[i % list.length].name(); return s; };
say(sum(all, 1000), names(all, 9));
const more = [...all, new S(5), new T(6)];
say(sum(more, 1000), names(more, 13));
const old = Q.prototype.value;
Q.prototype.value = function () { return -this.x; };
say(sum(all, 1000), sum(more, 1000));
Q.prototype.value = old;
all[1].value = () => 7;
say(sum(all, 1000), sum(more, 1000));
delete all[1].value;
delete R.prototype.value;
say(sum(all, 1000), sum(more, 1000));
Object.setPrototypeOf(all[3], P.prototype);
say(sum(all, 1000), names(all, 5));
Object.defineProperty(P.prototype, 'value', { get() { return () => this.x * 100; }, configurable: true });
say(sum(all, 1000), sum(more, 1000));
delete P.prototype.value;
try { sum(all, 1000); } catch (e) { say(e.name); }
P.prototype.value = 5;
try { sum(all, 1000); } catch (e) { say(e.name); }
P.prototype.value = old;
say(sum(all, 1000));
let caught = '';
for (let i = 0; i < 40; i++) { try { caught += typeof more[i % 6].fail() + ' '; } catch (e) { caught += e.name + ' '; } }
say(caught);
const odd = [all[0], null, all[1], undefined, 5, 'text', [1]];
for (const o of odd) { try { say(o.value()); } catch (e) { say(e.name); } }
const visitors = { add: { visit(n) { return walk(n.a) + walk(n.b); } }, neg: { visit(n) { return -walk(n.a); } }, num: { visit(n) { return n.v; } } };
function walk(n) { return visitors[n.kind].visit(n); }
let tree = { kind: 'num', v: 1 };
for (let i = 0; i < 40; i++) tree = i % 3 ? { kind: 'add', a: tree, b: { kind: 'num', v: i } } : { kind: 'neg', a: tree };
let total = 0;
for (let i = 0; i < 200; i++) total += walk(tree);
say(total);
console.log(lines.join('\n'));
