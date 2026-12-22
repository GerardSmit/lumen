// What a property is: a value or accessors, and whether it can be seen and changed.
const flags = (p) => p && [p.writable, p.enumerable, p.configurable].map((x) => x === undefined ? '-' : x ? 't' : 'f').join('');
const described = (o, k) => flags(Object.getOwnPropertyDescriptor(o, k));
class A { m() {} static s() {} get g() { return this.v * 2; } set g(v) { this.v = v; } }
function f(a, b = 1) {}
console.log(described(A.prototype, 'm'), described(A, 's'), described(A.prototype, 'g'), described(f, 'length'), described(f, 'name'));
console.log(described([1], 'length'), described([1], 0), described([1], 1), described({ a: undefined }, 'a'), described({}, 'toString'));

// Copying accessors keeps them accessors.
const mix = (to, from) => { for (const k of Object.getOwnPropertyNames(from)) if (k !== 'constructor') Object.defineProperty(to, k, Object.getOwnPropertyDescriptor(from, k)); return to; };
const target = mix({ v: 1 }, A.prototype);
target.g = 21;
console.log(target.v, target.g, Object.keys(target).join(), typeof target.m);
let runs = 0;
const all = Object.getOwnPropertyDescriptors({ get once() { runs++; return 1; }, two: 2 });
console.log(Object.keys(all).join(), typeof all.once.get, all.once.set, all.two.value, runs);
const cold = Object.freeze({ a: 1, get b() { return 2; } });
console.log(described(cold, 'a'), described(cold, 'b'), described(Object.seal({ c: 1 }), 'c'));
