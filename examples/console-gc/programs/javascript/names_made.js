// Fields under symbols and under names that only exist as the program runs.
const say = (...all) => console.log(all.map(String).join(" "));
const times = 3;

const a = Symbol("a"), again = Symbol("a"), shared = Symbol.for("shared");
for (let i = 0; i < times; i++) {
    const o = { [a]: 1, plain: 2, [shared]: 3 };
    o[again] = 4;
    o[a] += 10;
    o["a"] = 5;
    say(o[a], o[again], o.a, o[Symbol.for("shared")], a in o, Symbol("a") in o, Object.keys(o).join());
    say(Object.getOwnPropertySymbols(o).length, Reflect.ownKeys(o).map(String).join(), JSON.stringify(o));
    const copy = { ...o, [a]: 0 };
    say(copy[a], copy[again], copy[shared], copy.a, Object.assign({}, o)[again]);
    delete o[a];
    say(o[a], a in o, o[again], Object.getOwnPropertySymbols(o).length);
    o[a] = 6;
    say(Reflect.ownKeys(o).map(String).join());
}

class Counter {
    constructor() { this.count = 0; }
    [a](by) { return this.count += by; }
    get [shared]() { return "count " + this.count; }
    set [shared](to) { this.count = to; }
}
class Twice extends Counter { [a](by) { return super[a](by * 2); } }
for (const c of [new Counter(), new Twice(), new Counter()]) {
    c[a](1);
    say(c[a](2), c[shared]);
    c[shared] = 40;
    say(c[shared], a in c, Object.hasOwn(c, a));
    c[a] = () => "own";
    say(c[a](1));
}
const kept = Object.freeze({ [a]: 1 });
try { "use strict"; kept[a] = 2; } catch (e) { say(e.name); }
say(kept[a]);
const under = Object.create({ [a]: "inherited" });
say(under[a], (under[a] = "own", under[a]), Object.getPrototypeOf(under)[a]);

const name = (word, i) => word + i;
for (let i = 0; i < times; i++) {
    const o = {};
    for (let k = 0; k < 5; k++) o[name("made", k)] = k;
    o.made7 = "written";
    o[name("made", 2)] = "changed";
    say(Object.keys(o).join(), Object.values(o).join(), JSON.stringify({ ...o }));
    delete o[name("made", 1)];
    o[name("made", 1)] = "last";
    let seen = "";
    for (const k in o) seen += k + "=" + o[k] + ";";
    say(seen, name("made", 9) in o, o[name("made", 9)]);
    const mixed = {};
    for (const k of ["b", 10, "2", name("made", 0), "01", "-1", 3, a]) mixed[k] = String(k);
    say(JSON.stringify(mixed), Object.keys(Object.assign({}, mixed)).join());
}

// More of both than there is room for.
const many = {}, symbols = [];
for (let i = 0; i < 3000; i++) {
    many[name("many", i)] = i;
    symbols.push(Symbol(i));
    many[symbols[i]] = -i;
}
let sum = 0;
for (let i = 0; i < 3000; i++) sum += many[name("many", i)] + many[symbols[i]] + (i % 2 ? 1 : 0);
say(sum, Object.keys(many).length, Object.getOwnPropertySymbols(many).length, many.many2999, many[symbols[2999]]);
for (const from of [0, 2990]) {
    const few = {};
    for (let i = from; i < from + 4; i++) { few[name("many", i)] = i; few[symbols[i]] = i; }
    say(JSON.stringify(few), JSON.stringify({ ...few }), few[symbols[from + 1]], Object.getOwnPropertySymbols({ ...few }).length);
}
const wide = {};
wide[name("w", "x".repeat(100))] = 1;
wide[name("é", "ü漢")] = 2;
wide[name("", "")] = 3;
wide[name("\u{1F600}", 1)] = 4;
say(JSON.stringify(wide), wide["éü漢"], wide[""]);

// What writing asks of objects whose names nothing knew.
const record = i => { const r = { id: i }; r[name("n", "y".repeat(80) + i)] = [i, { deep: name("d", i) }]; r.end = undefined; return r; };
const records = [record(1), record(2)];
say(JSON.stringify(records).length, JSON.stringify(records, null, 1).split("\n").length);
records[0].toJSON = k => "key " + k;
records[1][name("n", "y".repeat(80) + 2)][1].toJSON = function () { records[1].later = "seen"; records[1].id = 0; return this.deep; };
records[1].later = "unseen";
say(JSON.stringify(records).replaceAll("y", ""));
say(JSON.stringify(records[1], (k, v) => typeof v === "number" ? v + 1 : v).replaceAll("y", ""));
Object.prototype.toJSON = function () { return Object.keys(this).length; };
say(JSON.stringify([record(3), many]));
delete Object.prototype.toJSON;
say(JSON.stringify(record(3)).replaceAll("y", ""));
const guarded = record(4);
Object.defineProperty(guarded, "quiet", { value: 1 });
Object.defineProperty(guarded, "read", { get() { return Object.keys(this).length; }, enumerable: true });
say(JSON.stringify(guarded).replaceAll("y", ""));

// Symbols that end up nowhere, that are long, and that are the same one again.
for (let i = 0; i < 1500; i++) Symbol("gone");
const long = Symbol("l".repeat(200)), late = Symbol("late");
const last = { [long]: 1, [late]: 2, [Symbol.for("again")]: 3, late: 4 };
for (let i = 0; i < 3; i++) last[Symbol.for("again")] += last[late];
say(last[long], last[late], last[Symbol.for("again")], last.late, Symbol.keyFor(Symbol.for("again")), last[Symbol("late")]);

// A name that is no constant finds what is inherited now, not what was.
{
  const sign = Symbol("sign"), name = ["go", "to"].join(""), log = [];
  class Base { [sign]() { return 1; } goto() { return 10; } get [Symbol.for("own")]() { return this.n; } }
  class Next extends Base { constructor(n) { super(); this.n = n; } }
  const things = [new Next(1), new Next(2), new Base()], own = Symbol.for("own");
  const all = () => { let s = 0; for (let i = 0; i < 30; i++) { const t = things[i % 3]; s += t[sign]() + t[name]() + (t[own] ?? 0); } return s; };
  log.push(all(), all());
  Base.prototype[sign] = () => 2; log.push(all());
  Next.prototype[sign] = function () { return this.n * 100; }; log.push(all());
  delete Next.prototype[sign]; log.push(all());
  things[0][name] = () => 7; log.push(all());
  Object.setPrototypeOf(Next.prototype, { [sign]: () => 5, goto: () => 6 }); log.push(all());
  Object.defineProperty(Base.prototype, own, { get() { return 1000; } }); log.push(all());
  const missing = Symbol("missing"); let absent = 0;
  for (let i = 0; i < 9; i++) absent += things[i % 3][missing] === undefined ? 1 : 0;
  Object.prototype[missing] = 3; for (let i = 0; i < 9; i++) absent += things[i % 3][missing]; delete Object.prototype[missing];
  say(log.join(), absent);
}

// Stores by names made at run time, again and again to the same objects while these change.
{
  const made = (i) => "k" + (i % 7);
  const long = (i) => "a longer name number " + (i % 7);
  const fill = (on, name) => { for (let i = 0; i < 21; i++) on[name(i)] = (on[name(i)] ?? 0) + i; return on; };
  const shown = (on) => Object.entries(on).join(";");
  for (const name of [made, long]) {
    const kept = { first: 1, second: 2 };
    fill(kept, name);
    delete kept[name(3)];
    fill(kept, name);
    console.log(shown(kept));
    Object.defineProperty(kept, name(2), { set(v) { this.first = v; }, get() { return 5; }, enumerable: true, configurable: true });
    fill(kept, name);
    console.log(shown(kept), kept.first);
    Object.defineProperty(kept, name(4), { value: 40, writable: false, enumerable: true, configurable: true });
    try { fill(kept, name); } catch (e) { console.log(e.constructor.name); }
    console.log(shown(kept));
    const still = Object.freeze(fill({}, name));
    try { still[name(1)] = 0; } catch (e) { console.log(e.constructor.name); }
    console.log(shown(still));
    const shut = Object.preventExtensions(fill({}, name));
    fill(shut, name);
    try { shut["x" + name(1)] = 0; } catch (e) { console.log(e.constructor.name); }
    console.log(shown(shut));
    const parent = fill({}, name), child = Object.create(parent);
    fill(child, name);
    fill(parent, name);
    console.log(shown(parent), shown(child));
    Object.defineProperty(parent, "k9" + name(1), { set(v) { this.other = v; } });
    for (let i = 0; i < 3; i++) child["k9" + name(1)] = i;
    console.log(shown(child));
    const objects = Array.from({ length: 40 }, () => ({}));
    for (let i = 0; i < 400; i++) objects[i % 40][name(i)] = { i };
    console.log(objects.map((on) => Object.keys(on).length + ":" + on[name(6)]?.i).join());
    const kinds = fill({}, name);
    for (const value of [1, "text", null, undefined, true, 2n, [3]]) { kinds[name(1)] = value; console.log(String(kinds[name(1)])); }
  }
}
