"use strict";
// Fields that the program names with texts it makes: read, written, added, taken away and enumerated.
const log = (...parts) => console.log(parts.join(" "));
const shown = (o) => Object.keys(o).map((k) => k + ":" + String(o[k])).join(",");
const made = (i) => "key" + i;

function counts() {
  const o = {};
  for (let i = 0; i < 40; i++) o[made(i % 7)] = (o[made(i % 7)] ?? 0) + i;
  log("counts", shown(o));
  delete o[made(3)];
  log("deleted", shown(o), made(3) in o, o[made(3)]);
  o[made(3)] = "back";
  log("last", shown(o));
}

function guarded() {
  const frozen = Object.freeze({ key1: 1 });
  const sealed = Object.seal({ key1: 1 });
  const closed = Object.preventExtensions({ key1: 1 });
  for (const o of [frozen, sealed, closed]) {
    for (const i of [1, 2]) {
      try { o[made(i)] = 5; log("stored", i, shown(o)); } catch (e) { log(e.constructor.name, i, shown(o)); }
    }
  }
  const locked = {};
  Object.defineProperty(locked, made(1), { value: 1, enumerable: true, writable: false, configurable: true });
  let seen = 0;
  Object.defineProperty(locked, made(2), { get() { return seen; }, set(v) { seen += v; }, enumerable: true, configurable: true });
  try { locked[made(1)] = 2; log("stored"); } catch (e) { log(e.constructor.name); }
  for (let i = 0; i < 3; i++) locked[made(2)] = 4;
  log("setter", seen, shown(locked));
  Object.defineProperty(locked, made(5), { value: 9, enumerable: false, writable: true, configurable: true });
  locked[made(5)] = 10;
  let names = "";
  for (const k in locked) names += k + ";";
  log("hidden", names, locked[made(5)], Object.hasOwn(locked, made(5)), made(5) in locked);
}

function inherited() {
  class Base { constructor() { this.own = 1; } key1() { return "method"; } get key2() { return "getter"; } }
  const o = new Base();
  log("before", o[made(1)](), o[made(2)], made(1) in o, Object.hasOwn(o, made(1)));
  o[made(1)] = () => "own";
  log("after", o[made(1)](), o.key1(), Object.hasOwn(o, made(1)));
  try { o[made(2)] = 3; log("stored"); } catch (e) { log(e.constructor.name, o[made(2)]); }
  const child = Object.create({ key3: "far", key4: "far" });
  child[made(4)] = "near";
  child[made(5)] = "near";
  let names = "";
  for (const k in child) names += k + "=" + child[k] + ";";
  log("chain", names, shown(child));
  const bare = Object.create(null);
  for (const k of ["toString", "constructor", "__proto__", "hasOwnProperty", made(1)]) { log("bare", k, k in bare, bare[k]); bare[k] = k.length; }
  log("bare", shown(bare), "toString" in bare);
}

function library() {
  const o = {};
  for (const k of ["to" + "String", "value" + "Of", "has" + "OwnProperty", "constr" + "uctor"]) {
    log(k, k in o, Object.hasOwn(o, k), typeof o[k]);
    o[k] = k.length;
    log(k, k in o, Object.hasOwn(o, k), o[k]);
  }
  log(shown(o));
}

function replaced() {
  const call = (o) => o.act(), read = (o) => o.later;
  const o = { act() { return "first"; } };
  for (let i = 0; i < 30; i++) o[made(i)] = i;
  let out = "";
  for (let i = 0; i < 4; i++) { out += call(o) + String(read(o)) + " "; if (i === 1) { o["a" + "ct"] = () => "second"; o["la" + "ter"] = "there"; } }
  log(out);
  delete o["la" + "ter"];
  log(String(read(o)), "later" in o);
}

function added() {
  const o = { key1: 1 };
  Object.defineProperty(Object.prototype, "key2", { set(v) { log("the setter of every object", v); }, get() { return "every"; }, configurable: true });
  o[made(2)] = 5;
  log("setter for all", o[made(2)], Object.hasOwn(o, made(2)), shown(o));
  const list = {};
  for (let i = 0; i < 4; i++) list[made(i)] = i;
  log(shown(list));
  delete Object.prototype.key2;
  o[made(2)] = 6;
  log("gone", o[made(2)], shown(o));
  Object.prototype.key9 = "all";
  let names = "";
  for (const k in o) names += k + ";";
  log(names, o[made(9)], made(9) in o, Object.hasOwn(o, made(9)));
  o[made(9)] = "own";
  Array.prototype.key8 = "lists";
  Object.defineProperty(Object.prototype, "key7", { value: 1, configurable: true });
  const base = { key9: "near" }, child = Object.setPrototypeOf({ own: 1 }, base);
  Object.defineProperty(child, "key8", { value: 1, enumerable: false });
  for (const on of [[7, 8], child, base, new Map(), Object.create(null), () => 1]) {
    names = "";
    for (const k in on) names += k + ";";
    log(names);
  }
  delete Array.prototype.key8;
  delete Object.prototype.key7;
  delete Object.prototype.key9;
  log(shown(o));
}

function numbers() {
  const o = {};
  for (const k of ["b", "2", "a", "1", "01", "-1", "1.5", "4294967295", "4294967294", ""]) o[k + ""] = k;
  log(Object.keys(o).join("|"), o[1], o["1"], o[-1], o[1.5]);
  const symbol = Symbol("key1");
  o[symbol] = "symbol";
  o[made(1)] = "text";
  log(o[symbol], o[made(1)], Object.keys(o).length, symbol in o, Object.hasOwn(o, symbol), made(2) in o);
  o[made(6)] = undefined;
  o[made(7)] = null;
  log(o[made(6)], o[made(7)], made(6) in o, Object.hasOwn(o, made(7)));
}

function changing() {
  const o = { a: 1, b: 2, c: 3, d: 4 };
  let names = "";
  for (const k in o) { names += k; if (k === "a") delete o.b; if (k === "c") { o.d = 5; o.e = 6; } }
  log(names, shown(o));
  names = "";
  for (const k in o) { for (const l in o) names += k + l + " "; }
  log(names);
  const same = [{ a: 1, b: 2, c: 3, d: 4 }, { a: 5, b: 6, c: 7, d: 8 }];
  let sum = 0;
  for (const s of same) for (const k in s) { sum = sum * 3 + s[k]; if (k === "b") delete s["c"]; }
  log(sum, same.map(shown).join(" "));
  const keys = Object.keys(o), entries = Object.entries(o), values = Object.values(o);
  keys.push("more"); keys[0] = "changed"; entries[0][0] = "changed"; entries[0].push(1); values.length = 1;
  log(keys, entries.join(";"), values, Object.keys(o), Object.entries(o).join(";"), Object.values(o));
  const wide = Object.fromEntries(Array.from({ length: 20 }, (_, i) => [made(i), i]));
  log(Object.keys(wide).length, Object.entries(wide).at(-1), Object.values(wide).join(""));
  const symbolic = { a: 1, [Symbol("x")]: 2, get b() { return "got"; } };
  log(Object.keys(symbolic), Object.values(symbolic), Object.entries(symbolic).join(";"));
  log(Object.keys({}).length, Object.entries({}).length, Object.keys("ab"), Object.values([3, 4]));
}

for (let round = 0; round < 3; round++) { counts(); guarded(); inherited(); library(); replaced(); added(); numbers(); changing(); }
