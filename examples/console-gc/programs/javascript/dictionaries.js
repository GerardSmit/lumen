// Objects as dictionaries: names from the program, changes on the way, accessors, prototypes, freezing, order.
const show = (...a) => console.log(a.map((v) => typeof v === "object" ? JSON.stringify(v) : String(v)).join(" "));
const key = (i) => "k" + i;
function fill(n) { const o = {}; for (let i = 0; i < n; i++) o[key(i)] = i; return o; }
const get = (o, k) => o[k], set = (o, k, v) => { o[k] = v; return o[k]; };
const d = fill(30);
for (let r = 0; r < 3; r++) for (let i = 0; i < 32; i++) { const k = key(i); if (get(d, k) !== (i < 30 ? i + r : undefined)) show("wrong", r, i, get(d, k)); if (i < 30) set(d, k, i + r + 1); }
show(Object.values(d).join());
show(get(d, "toString") === Object.prototype.toString, get(d, "hasOwnProperty") !== undefined, get(d, "constructor") === Object);
// Names that everything inherits.
Object.prototype.k99 = "all"; show(get(d, key(99)), get(d, key(98))); delete Object.prototype.k99; show(get(d, key(99)));
Object.defineProperty(Object.prototype, "k98", { get() { return "getter of " + Object.keys(this).length; }, set(v) { show("set", v); }, configurable: true });
show(get(d, key(98)), set(d, key(98), 5)); delete Object.prototype.k98; show(get(d, key(98)));
// Accessors, removal, another prototype and frozen ones.
Object.defineProperty(d, "k3", { get() { return "three"; }, set(v) { show("k3 is", v); }, configurable: true, enumerable: true });
show(get(d, key(3)), set(d, key(3), 9), get(d, key(4)));
delete d.k4; show(get(d, key(4)), key(4) in d); set(d, key(4), "back"); show(get(d, key(4)), Object.keys(d).at(-1));
Object.defineProperty(d, "k5", { value: "fixed", writable: false }); show(get(d, key(5)));
try { (() => { "use strict"; d[key(5)] = 1; })(); } catch (e) { show(e.constructor.name); }
show(get(d, key(5)));
const base = { [key(200)]: "inherited" }; Object.setPrototypeOf(d, base); show(get(d, key(200)), get(d, key(6)), get(d, key(201)));
base[key(201)] = "later"; show(get(d, key(201)));
Object.freeze(d); try { (() => { "use strict"; d[key(6)] = 1; })(); } catch (e) { show(e.constructor.name); } show(get(d, key(6)));
// One as the prototype of others.
const proto = fill(10), child = Object.create(proto);
show(get(child, key(2))); set(proto, key(2), "new"); show(get(child, key(2))); child[key(2)] = "own"; show(get(child, key(2)), get(proto, key(2)));
// Objects as values: the old ones go, and one that holds the dictionary itself.
let gone = 0; const objects = fill(5);
for (let r = 0; r < 100; r++) for (let i = 0; i < 5; i++) { objects[key(i)] = { r, i, back: objects }; if (objects[key(i)].r !== r) gone++; }
show(gone, objects.k4.r, objects.k4.back === objects);
let self = fill(3); self = self[key(1)]; show(self);
let nest = { }; for (let i = 0; i < 20; i++) { nest[key(i)] = nest; } nest = nest[key(3)][key(4)]; show(Object.keys(nest).length);
// Symbols, long names, names of numbers, and holes in the order.
const s = Symbol("k1"), m = fill(12), long = "a long name that has a buffer of its own " + m.k3;
m[s] = "symbol"; m[long] = 1; m[long] += 1; m["7"] = "seven"; m[7] += "!"; show(m[s], m["a long name that has a buffer of its own " + 3], m[7], m["7"], Object.keys(m).slice(0, 2));
m[key(0)] = undefined; show(m[key(0)], key(0) in m, m[key(0)] ?? "none"); m[key(1)] = null; show(m[key(1)], m[key(1)] ?? "none");
// Many of them, and more names than are remembered.
const big = fill(3000); let sum = 0; for (let r = 0; r < 3; r++) for (let i = 0; i < 3000; i++) { big[key(i)] += r; sum += big[key(i)]; } show(sum);
const all = Array.from({ length: 200 }, (_, n) => fill(n % 7 + 1)); sum = 0; for (const o of all) for (let i = 0; i < 8; i++) sum += o[key(i)] ?? 100; show(sum);
const words = "the cat and the dog and the bird toString constructor __proto__x valueOf".split(" "), counts = {};
for (const w of words) counts[w] = (Object.hasOwn(counts, w) ? counts[w] : 0) + 1; show(counts);
const methods = fill(4); methods[key(1)] = function () { return this === methods; }; show(methods[key(1)](), methods[key(1)].call(1) === false);
methods[key(1)] = () => "other"; show(methods[key(1)](), methods.k1()); for (let i = 0; i < 3; i++) { methods[key(1)] = () => i; show(methods.k1(), methods[key(1)]()); }
