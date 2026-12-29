// What the program puts on the built-in prototypes takes over assignments to objects that lack the name.
"use strict";
const lines = [], seen = [];
const show = (name, f) => { let v; try { v = f(); } catch (e) { v = e.constructor.name; } lines.push(name + " " + String(v) + " [" + seen.join() + "]"); seen.length = 0; };
const setter = (on, name, tag) => Object.defineProperty(on, name, { set(v) { seen.push(tag + v); }, get() { return tag; }, configurable: true });
class P { constructor(z) { this.z = z; } }
const plain = (v) => { const o = {}; o.z = v; return o.z; };
const literal = (v) => ({ z: v }).z;
const loop = (n) => { let s = 0; for (let i = 0; i < n; i++) { const o = { a: i }; o.z = i; s += typeof o.z === "number" ? o.z : 1000; } return s; };
const list = (v) => { const l = [1, 2]; l.z = v; return l.z; };
const map = (v) => { const m = new Map([[1, 2]]); m.z = v; return m.z; };
const set = (v) => { const m = new Set([1]); m.z = v; return m.z; };
const fn = (v) => { const f = () => 1; f.z = v; return typeof f.z; };
const klass = (v) => { class K {} K.z = v; return K.z; };
const none = (v) => { const o = Object.create(null); o.z = v; return o.z; };
const chained = (v) => { const o = Object.create({ other: 1 }); o.z = v; return o.z; };
const indexed = (v, k) => { const o = {}; o[k] = v; return o[k]; };
const made = (v) => new P(v).z;
const all = { plain, literal, loop: () => loop(10), list, map, set, fn, klass, none, chained, indexed: (v) => indexed(v, "z"), made };
const every = (title) => { for (const [name, f] of Object.entries(all)) show(title + " " + name, () => f(5)); };
for (let i = 0; i < 200; i++) for (const f of Object.values(all)) f(i);
every("before");
setter(Object.prototype, "z", "O"); every("objects");
setter(Array.prototype, "z", "A"); setter(Map.prototype, "z", "M"); setter(Function.prototype, "z", "F"); every("kinds");
delete Object.prototype.z; every("kinds alone");
delete Array.prototype.z; delete Map.prototype.z; delete Function.prototype.z; every("after");
// A value there is shadowed.
Object.prototype.z = "shared"; every("value");
delete Object.prototype.z;
// One without a setter refuses, as one that is read only does.
Object.defineProperty(Object.prototype, "z", { get() { return "only"; }, configurable: true }); every("getter");
delete Object.prototype.z;
Object.defineProperty(Object.prototype, "z", { value: "fixed", configurable: true }); every("fixed");
delete Object.prototype.z; every("gone");
// While a loop runs.
const during = (n) => { let s = ""; for (let i = 0; i < n; i++) { if (i === 3) setter(Object.prototype, "w", "W"); if (i === 6) delete Object.prototype.w; const o = {}; o.w = i; s += o.w; } return s; };
for (let i = 0; i < 200; i++) during(3);
show("during", () => during(9)); show("again", () => during(9));
// Reflection.
setter(Object.prototype, "z", "R"); show("Reflect.set", () => Reflect.set({}, "z", 1)); show("Object.assign", () => Object.keys(Object.assign({}, { z: 1 })).length);
show("spread", () => ({ ...{ z: 4 } }).z); show("in", () => "z" in {}); show("own", () => Object.hasOwn({}, "z"));
delete Object.prototype.z;
Object.defineProperty(Object.prototype, "z", { get() { return "only"; }, configurable: true });
show("Reflect.set refused", () => Reflect.set({}, "z", 1)); show("Reflect.set refused for one with a prototype", () => Reflect.set(new P2(), "z", 1));
class P2 {}
delete Object.prototype.z; show("Reflect.set allowed", () => Reflect.set({}, "z", 1));
// The receiver of a setter is the function, the list or the promise itself.
let target;
for (const on of [Object.prototype, Function.prototype, Promise.prototype, Array.prototype]) Object.defineProperty(on, "me", { set(v) { seen.push(this === target, typeof this, v); }, configurable: true });
for (const on of [() => 1, [1], Promise.resolve(1), class {}, new Map(), {}]) { target = on; show("receiver", () => { on.me = 1; return Object.keys(on).length; }); }
for (const on of [Object.prototype, Function.prototype, Promise.prototype, Array.prototype]) delete on.me;
console.log(lines.join("\n"));
