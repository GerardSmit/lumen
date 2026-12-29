// Fields copied from one object to another, and the walks over the names of objects that they rest on.
const show = o => JSON.stringify(o) + " [" + Object.keys(o).join() + "]";
const attempt = (name, f) => { try { console.log(name + " " + f()); } catch (e) { console.log(name + " " + e.name); } };
const merge = (...parts) => Object.assign({}, ...parts);
const over = (target, ...parts) => Object.assign(target, ...parts);
const walked = o => { const out = []; for (const k in o) out.push(k); return out.join(); };
const three = { a: 1, b: 2, c: 3 };
for (let i = 0; i < 40; i++) { merge(three, { d: i }); over({ a: 0, z: 1 }, three); over({}, three); walked(three); const { a, ...rest } = three; }
console.log(show(merge(three, { d: 4 })), show(over({ c: 9, z: 1 }, three)), show(merge()));
{ const { b, ...rest } = three; console.log(b, show(rest)); }
{ const { a, b, c, ...rest } = three; console.log(show(rest)); }
{ const { zz, ...rest } = three; console.log(zz, show(rest)); }

// Setters on the target, its prototype and the prototype of all objects.
const log = [];
console.log(show(over({ set a(v) { log.push("own " + v); } }, three)), log.join());
class Point { set b(v) { log.push("class " + v); } get b() { return 5; } }
const point = over(new Point(), three);
console.log(show(point), log.join(), point.b);
Object.defineProperty(Object.prototype, "c", { set(v) { log.push("all " + v); }, configurable: true });
console.log(show(merge(three)), show({ ...three }), log.join());
delete Object.prototype.c;
console.log(show(merge(three)));

// Getters in the source, and sources that change while they are read.
const source = { get a() { log.push("read"); this.d = 8; return 1; }, b: 2, e: 3 };
console.log(show(merge(source)), show(source));
const shrinking = { a: 1, b: 2, c: 3 };
console.log(show(over({ set a(v) { delete shrinking.b; } }, shrinking)));
const changing = { a: 1, b: 2, c: 3 };
console.log(show(over({ set a(v) { changing.c = "new"; changing.d = 1; } }, changing)));

// Targets that take no fields.
attempt("frozen", () => show(over(Object.freeze({ a: 1 }), { a: 2 })));
attempt("frozen new", () => show(over(Object.freeze({}), { a: 2 })));
attempt("sealed", () => show(over(Object.seal({ a: 1 }), { a: 2 })));
attempt("sealed new", () => show(over(Object.seal({ a: 1 }), { a: 2, b: 3 })));
attempt("closed", () => show(over(Object.preventExtensions({ a: 1 }), { b: 3 })));
attempt("read-only", () => show(over(Object.defineProperty({}, "b", { value: 1, enumerable: true }), three)));
const half = {};
attempt("read-only half way", () => show(over(Object.defineProperty(half, "b", { value: 1 }), three)));
console.log(show(half));

// Unusual sources and targets.
const same = { a: 1, b: { c: 2 } };
console.log(over(same, same) === same, show(same));
console.log(show(merge(null, undefined, 5, true, "hi", [7, 8], { 1: "x" })));
const s = Symbol("s");
console.log(merge({ [s]: 1, a: 2 })[s], Object.getOwnPropertySymbols(merge({ [s]: 1 })).length);
console.log(show(merge(Object.defineProperty({ a: 1 }, "hidden", { value: 2 }))));
console.log(show(over([1, 2, 3], { 1: 9, a: 4 })), show(over(function () {}, { a: 1 })));
const bare = Object.assign(Object.create(null), three);
console.log(show(bare), Object.getPrototypeOf(bare), show(merge(bare)));
class Shape { constructor(o) { this.kind = "shape"; Object.assign(this, o); } area() { return this.w * this.h; } }
const shape = new Shape({ w: 2, h: 3 });
console.log(show(shape), shape.area(), show(merge(shape)), shape instanceof Shape);
const wide = {};
for (let i = 0; i < 100; i++) wide["n" + i] = i;
console.log(Object.keys(merge(wide, three)).length, merge(wide).n99, Object.keys(merge(three, wide))[3]);
delete wide.n5;
console.log(Object.keys(merge(wide)).length, "n5" in merge(wide));
console.log(show(over({}, { toString: 1, constructor: 2, valueOf: 3 })));

// Walks over names, with prototypes that have some, hide some and get some.
console.log(walked(three), walked(shape), walked(bare), walked([5, 6]), walked("ab"), walked(null) + "|");
class Leaf extends Shape {}
console.log(walked(new Leaf({ w: 1 })));
Shape.prototype.extra = 1;
console.log(walked(new Leaf({ w: 1 })), walked(shape));
Object.defineProperty(Leaf.prototype, "extra", { value: 2, enumerable: false, configurable: true });
console.log(walked(new Leaf({ w: 1 })), walked(shape));
delete Shape.prototype.extra;
Object.prototype.everywhere = 1;
console.log(walked(three), walked({}), walked(bare), walked(shape));
delete Object.prototype.everywhere;
console.log(walked(three), walked({}) + "|");
let deep = { bottom: 1 };
for (let i = 0; i < 12; i++) deep = Object.create(deep);
deep.top = 1;
console.log(walked(deep));
const going = { a: 1, b: 2, c: 3, d: 4 };
const seen = [];
for (const k in going) { seen.push(k); if (k === "a") { delete going.c; going.e = 5; } }
console.log(seen.join());
const parent = { p: 1, q: 2 };
const child = Object.create(parent, { own: { value: 1, enumerable: true } });
const met = [];
for (const k in child) { met.push(k); delete parent.q; }
console.log(met.join());

// Membership of names that are only known when the program runs.
const has = (o, k) => k in o;
for (let i = 0; i < 40; i++) { has(three, "a"); has(three, "zz"); has(shape, "area"); has([1], "length"); }
const keys = ["a", "zz", "area", "w", "toString", "length", "0", "size", ["a"].join(), ["ar", "ea"].join(""), s, 0, 1];
for (const o of [three, shape, bare, [1], new Map(), { [s]: 1, 0: 1 }, function () {}]) console.log(keys.map(k => +has(o, k)).join(""));
delete Shape.prototype.area;
three.zz = 1;
console.log(has(shape, "area"), has(three, "zz"), has(three, ["z", "z"].join("")));
attempt("in number", () => has(5, "a"));
attempt("in text", () => has("abc", "length"));

// Pairs to objects and back.
const pairs = o => Object.fromEntries(Object.entries(o).map(([k, v]) => [k, v + 1]));
for (let i = 0; i < 40; i++) pairs(three);
console.log(show(pairs(three)), show(Object.fromEntries(new Map([["a", 1], [2, "b"]]))), show(Object.fromEntries([["a", 1], ["a", 2], ["__proto__", 3]])));
attempt("pair", () => show(Object.fromEntries([5])));
attempt("no list", () => show(Object.fromEntries(5)));
