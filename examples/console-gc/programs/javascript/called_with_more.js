// Calls that give more arguments than the function has parameters.
const log = [];
const none = () => 1;
const first = (a) => a;
const second = (a, b) => (log.length, b);
function counted(a) { return arguments.length + ":" + a; }
function listed(a) { return Array.from(arguments).join("|") + a; }
const rest = (a, ...others) => a + others.length + others.join("");
const usual = (a, b = a + 1) => a + b;
let kept = 0;
const captured = () => { kept++; return kept; };
const nothing = (a) => { log.push(typeof a); };
const throws = (a) => { throw new Error("no " + a); };
class Box {
  constructor(v) { this.v = v; }
  get() { return this.v; }
  add(n) { return this.v + n; }
  static make(v) { return new Box(v); }
}
const all = [none, first, second, counted, listed, rest, usual, captured];
function run(f, i) {
  return [f(), f(i), f(i, "b"), f(i, "b", { deep: i }), f(i, [i], [i, i], "d" + i), f("t" + i, 1.5, "u" + i, null, undefined, [])];
}
for (const f of all) {
  let last;
  for (let i = 0; i < 50; i++) last = run(f, i);
  console.log(JSON.stringify(last.map((v) => (v === undefined ? "undefined" : v))));
}
const box = new Box(4);
let sum = 0;
for (let i = 0; i < 100; i++) sum += box.get(i, [i]) + box.add(i, { i }, "x" + i) + Box.make(i, [i], i).v;
console.log(sum);
for (const name of ["get", "add"]) console.log(name, box[name](1, 2, [3]));

// The arguments left over are still made, in their order, and what was given stays as it was.
const given = { n: 1 }, order = [];
const note = (n) => { order.push(n); return given; };
console.log(first(note(1), note(2), note(3)) === given, order.join(), given.n);
nothing(1, note(4));
console.log(log.join(), order.length);
try { throws("x", [1], { a: 1 }); } catch (e) { console.log(e.message); }

// A function that takes nothing, given what only the call holds.
function drop(f, n) { let s = 0; for (let i = 0; i < n; i++) s += f([i, i + 1], "text number " + i, { i }); return s; }
console.log(drop(none, 1000), drop(captured, 10), drop(() => 0.5, 7));
const picks = [none, (a) => a.length, (a, b) => b.length, (a, b, c) => c.i, (a, b, c, d) => (d === undefined ? 1 : 0)];
let mixed = 0;
for (let i = 0; i < 500; i++) mixed += picks[i % picks.length]([i], "t" + i, { i }, ...(i % 2 ? [] : [undefined]));
console.log(mixed);
console.log([3, 1, 2].map(() => 7).join(), [3, 1, 2].filter(first).length, ["1", "2", "3"].map(Number).join());
const recursive = (n) => (n === 0 ? 0 : 1 + recursive(n - 1, n, [n]));
console.log(recursive(200, "more"));
function* steps(a) { yield a; yield arguments.length; }
console.log([...steps(1, 2, 3)].join());
