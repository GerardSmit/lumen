// Fields stored, read and copied under names that are only known when the program runs.
const names = ["a", "b", "c", "x", "y", "length", "0", "7", "é"];
const show = o => JSON.stringify(o) + " " + Object.keys(o).join() + " " + Object.getOwnPropertyNames(o).length;
const attempt = (name, f) => { try { console.log(name + " " + f()); } catch (e) { console.log(name + " " + e.name); } };
function count(words) { const o = {}; for (const w of words) o[w] = (o[w] || 0) + 1; return o; }
function put(o, k, v) { o[k] = v; return o[k]; }
function get(o, k) { return o[k]; }

for (let round = 0; round < 40; round++) {
  count(["a", "b", "a"]); count(["b", "a"]); put({ a: 1 }, "b", round); put({ a: 1, b: 2 }, "a", round);
  get({ a: 1 }, "a"); get({ b: 1 }, "a");
}
console.log(show(count(["a", "b", "a", "c", "x", "y", "c"])));
console.log(show(count(["b", "a", "b"])));
for (const k of names) {
  attempt("put " + k, () => { const o = {}; const r = put(o, k, 5); return typeof r + " " + (k in o) + " " + Object.keys(o).join(); });
  attempt("get " + k, () => typeof get({ a: 1 }, k) + " " + typeof get([1, 2], k) + " " + typeof get("text", k));
}

// Setters and getters of prototypes and of the object itself.
const log = [];
const proto = { set a(v) { log.push("set a " + v); }, get b() { log.push("get b"); return 7; } };
function heir() { return Object.create(proto); }
for (let i = 0; i < 30; i++) { const o = heir(); put(o, "a", i); get(o, "b"); put(o, "c", i); }
console.log(log.length, log.slice(-2).join(), show(heir()));
attempt("no setter", () => { "use strict"; const o = heir(); o[names[1]] = 1; return Object.keys(o).length; });
const own = { get a() { return "got"; }, set a(v) { this.kept = v; } };
for (let i = 0; i < 30; i++) put(own, "a", i);
console.log(own.kept, get(own, "a"), Object.keys(own).join());

// A setter that comes when stores of the name are known already.
class Base {}
class Late extends Base {}
const made = [];
for (let i = 0; i < 40; i++) { const o = new Late(); put(o, "x", i); made.push(o.x); }
Object.defineProperty(Base.prototype, "x", { set(v) { this.y = v * 2; }, get() { return -1; }, configurable: true });
for (let i = 0; i < 40; i++) { const o = new Late(); put(o, "x", i); made.push(get(o, "x") + ":" + o.y); }
delete Base.prototype.x;
for (let i = 0; i < 3; i++) { const o = new Late(); made.push(put(o, "x", i)); }
console.log(made.slice(38).join());
Base.prototype.c = "from base";
console.log(get(new Late(), "c"), get(made, "c"));
Base.prototype.c = "changed";
console.log(get(new Late(), "c"));
delete Base.prototype.c;
console.log(get(new Late(), "c"));

// Objects that take no more fields.
const strictPut = function (o, k, v) { "use strict"; o[k] = v; return o[k]; };
for (let i = 0; i < 30; i++) strictPut({ a: 1 }, "b", i);
attempt("frozen new", () => strictPut(Object.freeze({ a: 1 }), "b", 2));
attempt("frozen old", () => strictPut(Object.freeze({ a: 1 }), "a", 2));
attempt("sealed new", () => strictPut(Object.seal({ a: 1 }), "b", 2));
attempt("sealed old", () => strictPut(Object.seal({ a: 1 }), "a", 2));
attempt("closed new", () => strictPut(Object.preventExtensions({ a: 1 }), "b", 2));
attempt("read-only", () => strictPut(Object.defineProperty({}, "a", { value: 1 }), "a", 2));
console.log(put(Object.freeze({ a: 1 }), "a", 2), put(Object.freeze({ a: 1 }), "b", 2));

// Objects without a prototype, functions, classes, lists, maps and wrappers.
const bare = Object.create(null);
for (const k of ["a", "b", "a", "toString"]) put(bare, k, (get(bare, k) || 0) + 1);
console.log(Object.keys(bare).join(), bare.toString, get(bare, "constructor"));
function f() {}
for (const k of ["a", "b", "a"]) put(f, k, k + k);
console.log(Object.keys(f).join(), f.a, get(f, "b"));
class C { static a = 1; }
for (let i = 0; i < 20; i++) put(C, "a", get(C, "a") + 1);
console.log(C.a);
const list = [1, 2, 3];
put(list, "a", 9); put(list, "length", 1);
console.log(list.length, list.a, Object.keys(list).join());
const map = new Map([["a", 1]]);
console.log(get(map, "size"), get(map, "a"), put(map, "a", 3), map.get("a"));

// Many names lead from shapes to a dictionary, and deletes from it.
const wide = {};
for (let i = 0; i < 200; i++) wide["n" + i] = i;
for (const k of names) put(wide, k, k);
console.log(Object.keys(wide).length, get(wide, "a"), get(wide, "n150"), get(wide, "missing"));
delete wide.a;
console.log(get(wide, "a"), put(wide, "a", 1), Object.keys(wide).pop());
const cut = { a: 1, b: 2, c: 3 };
delete cut.b;
console.log(get(cut, "b"), put(cut, "b", 4), Object.keys(cut).join());

// Names made at run time spell the same fields as the names of the program.
const joined = ["l", "e", "f", "t"].join("");
const sides = { left: 1 };
console.log(get(sides, joined), put(sides, joined, 2), sides.left, put({}, joined, 3));
const sym = Symbol("s");
const keyed = { [sym]: 1, a: 2 };
console.log(get(keyed, sym), put(keyed, sym, 5), keyed[sym], Object.keys(keyed).join());

// A value that is the object itself, and values that are objects let go of.
const self = {};
put(self, "a", self); put(self, "b", { c: 1 }); put(self, "b", self);
console.log(self.a === self, self.b === self.a.b, Object.keys(self).join());
let held = 0;
for (let i = 0; i < 1000; i++) { const o = {}; for (const k of ["a", "b"]) o[k] = [i]; o[names[i % 2]] = { a: i }; held += get(o, names[i % 2]).a; }
console.log(held);
