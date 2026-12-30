// Methods that a program puts in the place of those of the language.
const show = (name, f) => { let r; try { r = f(); } catch (e) { r = e.name; } console.log(name + ": " + (Array.isArray(r) ? JSON.stringify(r) : String(r))); };
const s = " a ", l = [3, 1, 2], n = 255, m = new Map([[1, 2]]), set = new Set([1]);

// The same places of a program before and after.
const trimmed = (v) => v.trim();
const pushed = (v) => { let last = 0; for (let i = 0; i < 3; i++) last = v.push(i); return last; };
const gotten = (v, k) => v.get(k);
const has = (v, k) => v.has(k);
const joined = (v) => v.join("-");
const hex = (v) => v.toString(16);
const unit = (v, i) => v.charCodeAt(i);
const mapped = (v) => v.map((x) => x + 1);
const called = (f, on) => f.call(on, 1);
const applied = (f, on) => f.apply(on, [1]);
const owns = (o, k) => o.hasOwnProperty(k);
const all = (name) => {
  console.log("-- " + name);
  for (let i = 0; i < 2; i++) {
    show("trim", () => "[" + trimmed(s) + "]");
    show("push", () => pushed([]));
    show("get", () => gotten(m, 1));
    show("has", () => has(set, 1) + "," + has(m, 2));
    show("join", () => joined(l));
    show("hex", () => hex(n));
    show("unit", () => unit(s, 1));
    show("map", () => mapped(l));
    show("call", () => called(function (a) { return this.v + a; }, { v: 1 }));
    show("apply", () => applied(function (a) { return this.v + a; }, { v: 1 }));
    show("own", () => owns({ a: 1 }, "a") + "," + owns({ a: 1 }, "b") + "," + owns(l, "0"));
  }
};
all("as given");

// Another name changes nothing.
Array.prototype.last = function () { return this[this.length - 1]; };
String.prototype.shout = function () { return this.toUpperCase() + "!"; };
show("last", () => l.last());
show("shout", () => "ho".shout());
all("more names");

String.prototype.trim = function () { return "T" + this.length; };
all("trim of texts");
String.prototype.charCodeAt = function (i) { return "C" + i; };
Array.prototype.join = function (by) { return "J" + this.length + by; };
all("join of lists");
Array.prototype.push = function (v) { this[this.length] = v * 2; return this.length * 10; };
Object.defineProperty(Array.prototype, "map", { value(f) { return "M" + f(1); }, writable: true, configurable: true });
all("push and map");
Number.prototype.toString = function (radix) { return "N" + radix; };
Object.assign(Map.prototype, { get(k) { return "G" + k; } });
all("numbers and maps");
Set.prototype["ha" + "s"] = function (k) { return "H" + k; };
all("sets");
Function.prototype.call = function (on, v) { return "F" + v; };
all("call");
Object.prototype.hasOwnProperty = function (k) { return "O" + k; };
all("own names");
Function.prototype.apply = function (on, v) { return "A" + v.length; };
all("apply");

// Getters, and what is no function.
Object.defineProperty(String.prototype, "at", { get() { return () => "at " + this; }, configurable: true });
show("at", () => "xyz".at(1));
Array.prototype.indexOf = 5;
show("indexOf", () => l.indexOf(1));
Array.prototype.includes = undefined;
show("includes", () => l.includes(1));

// In the middle of a loop.
let out = "";
for (let i = 0; i < 6; i++) {
  out += [1, 2, 3].concat(i).length + "ab".indexOf("b") + ",";
  if (i === 2) Array.prototype.concat = function (v) { return { length: "c" + v }; };
  if (i === 3) String.prototype.indexOf = function (v) { return "i" + v; };
}
console.log(out);

// Lists and maps of a class of the program have what the nearest class gives them.
class Row extends Array { join() { return "row " + this.length; } }
class Book extends Map { get(k) { return "book " + super.get(k); } }
const row = new Row(); row[0] = 1; row[1] = 2;
show("row", () => row.join("+") + " " + row.pop() + " " + row.length);
Array.prototype.pop = function () { return "P"; };
show("row", () => row.join("+") + " " + row.pop() + " " + row.length);
const book = new Book(); book.set("k", 1);
show("book", () => book.get("k") + " " + book.size);

// What replaces a method can use the one before.
Array.prototype.join = function (by) { let out = ""; for (const v of this) out += v + by; return out; };
const slice = Array.prototype.slice, sort = Array.prototype.sort;
Array.prototype.slice = function (from, to) { return ["cut", ...Reflect.apply(slice, this, [from, to])]; };
show("slice", () => [1, 2, 3].slice(1).join("/"));
Array.prototype.sort = function (by) { sorts++; return Reflect.apply(sort, this, [by]); };
let sorts = 0;
show("sort", () => [3, 1, 2].sort((a, b) => a - b).join("/") + " " + sorts);
Array.prototype.slice = slice;
show("slice", () => [1, 2, 3].slice(1).join("/"));
