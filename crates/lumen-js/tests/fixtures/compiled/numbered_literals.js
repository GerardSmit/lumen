function lit(i) { return { 1: i, 0: 'z', x: i + 1, '01': 5, '4294967295': 6, 4294967294: 7, 1.5: 8, '-0': 9, '': 10 }; }
function twice(i) { return { 1: i, x: 2, 1: i + 1, 'x': 3 }; }
function named(i) { return { 1: function () { return i; }, 2: () => i, get 3() { return i; }, 3.5: class { } }; }
function computed(k, i) { return { [k]: i, [k + 1]: i * 2, 7: 1 }; }
var last, out = [];
for (var i = 0; i < 3000; i++) { last = [lit(i), twice(i), named(i), computed(i & 7, i)]; }
out.push(JSON.stringify(last[0]), Object.keys(last[0]).join('|'), JSON.stringify(last[1]), last[2][1].name, last[2][2].name, last[2][3], last[2][3.5].name, last[2][1](), last[2][2](), JSON.stringify(last[3]));
out.push(JSON.stringify(Object.getOwnPropertyDescriptor(last[0], 1)));
Object.defineProperty(Object.prototype, 5, { set: function () { out.push('no'); }, configurable: true });
for (var i = 0; i < 300; i++) last = { 5: i, a: 1 };
out.push(last[5], last.hasOwnProperty(5)); delete Object.prototype[5];
class F { 0 = 1; 1 = this[0] + 1; x = 3; 'y z' = 4; }
for (var i = 0; i < 3000; i++) last = new F(); out.push(JSON.stringify(last));
class A extends Array { static get [Symbol.species]() { return Object; } }
var a = A.from([1, 2, 3]); out.push(JSON.stringify(a.map(x => x * 2)), JSON.stringify(a.slice(1)));
var p = new Proxy({}, { defineProperty: function (t, k, d) { out.push(String(k) + JSON.stringify(d)); return Reflect.defineProperty(t, k, d); } });
class B { constructor() { return p; } } class C extends B { 2 = 'f'; } new C();
var fr = Object.freeze({}); class D { constructor() { return fr; } } class G extends D { 2 = 'f'; } try { new G(); } catch (e) { out.push(e.constructor.name); }
var rows = []; for (var i = 0; i < 300; i++) { var o = { 0: i, 1: [i], 2: 'c' + i, length: 3 }; rows.push(Array.prototype.slice.call(o).length + Array.from(o)[2]); } out.push(rows[299]);
console.log(out.join('\n'));
