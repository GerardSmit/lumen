const show = (...all) => console.log(all.map(String).join(' '));
function f(a, b) { return [this && this.v, a, b].join(); }
const o = { v: 1 };
function go(k) { return f.call(o, k, 2) + '|' + f.apply(o, [k, 2]) + '|' + f.call(o, ...[k, 3]) + '|' + f.apply(o) + '|' + f.call(); }
for (let i = 0; i < 3; i++) show(go(i));
f.call = function (x, k) { return 'own ' + this.name + k; };
for (let i = 0; i < 3; i++) show(go(i));
delete f.call;
for (let i = 0; i < 3; i++) show(go(i));
for (const bad of [{ call: Function.prototype.call }, {}, { call: 5 }]) for (let i = 0; i < 2; i++) { try { show(bad.call(null, i)); } catch (e) { show(e.constructor.name); } }
for (const l of [null, undefined, 5, 'ab', { length: 2, 0: 'x', 1: 'y' }, [, 1]]) for (let i = 0; i < 2; i++) { try { show(f.apply(o, l)); } catch (e) { show(e.constructor.name); } }
class C { static m(x) { return this === C ? 'static' + x : 'other' + x; } }
for (let i = 0; i < 2; i++) { try { show(C.call(null, i)); } catch (e) { show(e.constructor.name); } show(C.m.call(C, i), C.m.apply(null, [i])); }
const b = f.bind(o, 7); for (let i = 0; i < 2; i++) show(b.call({ v: 9 }, i), b.apply(null, [i]), Math.max.apply(null, [i, 5]), Math.max.call(null, i, 6));
function order(log) { return f.call((log.push('this'), o), (log.push('a'), 1), (log.push('b'), 2)); }
const log = []; for (let i = 0; i < 2; i++) order(log); show(log.join());
function kinds() { return f.apply(this, arguments); }
for (let i = 0; i < 3; i++) show(kinds.call(o, i, i + 1), kinds.apply(o, [i]), kinds());
const old = Array.prototype[Symbol.iterator]; Array.prototype[Symbol.iterator] = function* () { yield 'it'; };
for (let i = 0; i < 2; i++) show(f.apply(o, [i, 2]), f.call(o, ...[i, 2])); Array.prototype[Symbol.iterator] = old;
// Functions that forward what they get, and constructors that run another one on their object.
function area(w, h) { return this.scale * w * h; }
function forward() { return area.apply(this, arguments); }
function forwardRest(...rest) { return area.apply(this, rest); }
const shape = { scale: 2, forward, forwardRest };
function Base(a, b) { this.a = a; this.b = b; }
function Derived(a, b) { Base.call(this, a, b); this.sum = a + b; }
let total = 0;
for (let i = 0; i < 100; i++) total += shape.forward(i, 2) + shape.forwardRest(i, 3) + new Derived(i, 1).sum;
show(total);
// Functions with other properties of their own, and with an own method of that name later.
function counted(a) { return a + 1; }
counted.uses = 3;
const apply = (g, a) => g.call(null, a);
for (let i = 0; i < 3; i++) show(apply(counted, i), apply(area.bind(shape, 1), i), apply(Math.abs, -i));
counted.call = () => 'own';
for (let i = 0; i < 2; i++) show(apply(counted, i));
show(delete counted.call, 'call' in counted, apply(counted, 5), delete counted.uses, counted.uses, Object.keys(counted).length);
show(delete counted.missing, typeof counted.prototype);
