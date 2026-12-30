// What a program says about properties, and what values inherit from.
const log = [];
const show = (...all) => log.push(all.map(v => typeof v === "function" ? "function" : v === undefined ? "undefined" : JSON.stringify(v)).join(" "));
const told = (o, k) => { const d = Object.getOwnPropertyDescriptor(o, k); return d && [d.value, d.writable, d.enumerable, d.configurable, typeof d.get, typeof d.set]; };

const descriptors = [
  {}, { value: 1 }, { value: undefined }, { value: 1, writable: true, configurable: true }, { value: 1, enumerable: true }, { value: 1, configurable: true },
  { value: 1, writable: true, enumerable: true, configurable: true }, { enumerable: 1, configurable: "", writable: null, value: "v" },
  { get() { return 5; } }, { set(v) {} }, { get: undefined }, { get() { return 6; }, set(v) {}, enumerable: true, configurable: true },
  { other: 1, value: 2, more: 3 }, { get() { return 7; }, value: 1 }, { set: undefined, writable: false }, { get: 5 }, { set: {} },
  Object.create({ value: "inherited", enumerable: true }), Object.create(null, { value: { value: "hidden" } }), Object.assign(Object.create(null), { value: "bare" }),
  new (class { constructor() { this.value = "instance"; } get writable() { return true; } get configurable() { return true; } })(),
  { get value() { return "read"; }, enumerable: true }, Object.assign(() => 1, { value: "of a function" }), [], null, 5, "value",
];
for (const d of descriptors) for (let round = 0; round < 2; round++) {
  const o = round ? { x: "old" } : {};
  try { Object.defineProperty(o, "x", d); show(Object.keys(o), o.x, told(o, "x")); } catch (e) { show(e.name); }
}
const o = {};
for (let i = 0; i < 4; i++) {
  try { Object.defineProperty(o, "fixed", { value: i >> 1, enumerable: true }); show(o.fixed); } catch (e) { show(e.name, o.fixed); }
}
let sum = 0;
for (let i = 0; i < 200; i++) {
  const made = Object.defineProperty({ a: i }, "b", { value: i, enumerable: i % 3 === 0, writable: i % 2 === 0, configurable: true });
  if (i % 5 === 0) Object.defineProperty(made, "b", { value: made.b + 1 });
  if (i % 2 === 0) made.b++;
  sum += made.b + Object.keys(made).length;
}
show(sum);
Object.prototype.writable = Object.prototype.configurable = true;
show(told(Object.defineProperty({}, "x", { value: 1 }), "x"));
delete Object.prototype.writable; delete Object.prototype.configurable;
Object.defineProperty(Object.prototype, "enumerable", { get() { return true; }, configurable: true });
show(told(Object.defineProperty({}, "x", { value: 1 }), "x"));
delete Object.prototype.enumerable;
show(told(Object.defineProperty({}, "x", { value: 1 }), "x"));

class P { static s() {} } class Q extends P {} class L extends Array {}
const named = new Map([[Object.prototype, "Object"], [Array.prototype, "Array"], [Function.prototype, "Function"], [String.prototype, "String"], [Number.prototype, "Number"],
  [Boolean.prototype, "Boolean"], [Map.prototype, "Map"], [Set.prototype, "Set"], [Promise.prototype, "Promise"], [P.prototype, "P"], [Q.prototype, "Q"], [P, "class P"], [null, "null"]]);
const parent = v => { const p = Object.getPrototypeOf(v); return named.get(p) ?? (p === undefined ? "undefined" : "other"); };
const given = { a: 1 }, child = Object.create(given), bare = Object.create(null);
for (let round = 0; round < 3; round++) {
  show([{}, [], () => 1, P, Q, "s", 1, 1.5, true, new Map(), new Set(), Promise.resolve(), new P(), new Q(), child, bare, Object, Array, Map, Math.max,
    Object.prototype, Array.prototype, Function.prototype, P.prototype, Q.prototype, class {}].map(parent));
}
show(Object.getPrototypeOf(child) === given, Reflect.getPrototypeOf(child) === given, Reflect.getPrototypeOf([]) === Array.prototype, Object.getPrototypeOf(new L()) === L.prototype);
show(Object.getPrototypeOf(Object.create(Array)) === Array, Array.isPrototypeOf(Object.create(Array)), Object.getPrototypeOf(Object.create(Object.create(Map))) === Map);
for (const v of [null, undefined]) { try { Object.getPrototypeOf(v); } catch (e) { show(e.name); } }
show([given.isPrototypeOf(child), given.isPrototypeOf(given), Object.prototype.isPrototypeOf(child), Object.prototype.isPrototypeOf(bare), Object.prototype.isPrototypeOf(5),
  Number.prototype.isPrototypeOf(5), P.prototype.isPrototypeOf(new Q()), Q.prototype.isPrototypeOf(new P()), P.isPrototypeOf(Q), Array.prototype.isPrototypeOf([]), Function.prototype.isPrototypeOf(P)]);
const wrapped = new Proxy(child, {}), trapped = new Proxy({}, { getPrototypeOf() { return given; } });
show(Object.getPrototypeOf(wrapped) === given, Object.getPrototypeOf(trapped) === given, given.isPrototypeOf(wrapped));
const get = Object.getPrototypeOf;
show([child, [], 1].map(v => get(v) === given));

function* steps(a, b, c) { let k = 0; const x = [a, b], y = { c }; try { k += yield a; k += yield x[1] + k; const z = yield* [k, y.c]; k += yield z; } finally { log.push("end " + k); } return k; }
for (let i = 0; i < 3; i++) {
  const it = steps(i, "b", { deep: i });
  show(it.next(9), it.next(1), it.next(2), it.next(3), it.next(4), it.next(5), it.next(6));
}
const left = steps(1, 2, 3); left.next(); show(left.return("early"), left.next());
const broken = steps(1, 2, 3); broken.next(); try { broken.throw(new RangeError("in")); } catch (e) { show(e.message); }
const tree = (n) => n === 0 ? null : { l: tree(n - 1), v: n, r: tree(n - 1) };
function* walk(t) { if (t) { yield* walk(t.l); yield t.v; yield* walk(t.r); } }
show([...walk(tree(5))].join(""));
console.log(log.join("\n"));
for (const d of [{ get: 1, get set() { show("set is read"); } }, { get get() { show("get is read"); }, set: 1 }]) {
  try { Object.defineProperty({}, "x", d); } catch (e) { show(e.name); }
}
