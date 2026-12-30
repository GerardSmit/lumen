// Calls that need no frame of their own: numbers in texts, bound functions, and patterns looked for in texts.
const log = [];
const show = (...all) => log.push(all.map(v => v === undefined ? "undefined" : Object.is(v, -0) ? "-0" : JSON.stringify(v)).join(" "));

const texts = ["42", "0042", "123456789012345", "98765432109876543", "3.25", "-8", "-0", "0x1f", "0b11", " 19 ", "\u00a07", "12px", "", " ", "abc", "1e3",
  ".5", "5.", "+4", "--4", "Infinity", "-Infinity", "NaN", "1_000", "\u0665", "7\u00e9"];
for (const s of texts) show(s, Number(s), +s, parseFloat(s), ...[undefined, 0, 2, 8, 10, 16, 36, 37, 1, -1].map(r => parseInt(s, r)));
const spelled = { toString() { log.push("toString"); return "0x10"; }, valueOf() { log.push("valueOf"); return "21"; } };
show(Number(spelled), parseInt(spelled), parseFloat(spelled), +spelled);
for (const v of [null, undefined, true, 12.75, -0, [], [5], ["6", 7], {}]) show(Number(v), parseInt(v), parseFloat(v));
try { Number(Symbol("s")); } catch (e) { show(e.name); }
let sum = 0;
for (let i = 0; i < 500; i++) { const s = String(i * 1.5); sum += Number(s) + parseInt(s, 10) + parseFloat(s) + +s; }
show(sum);

class Point {
  constructor(x) { this.x = x; }
  add(a, b = 10, ...rest) { return [this.x, a, b, rest.length, arguments.length].join(); }
  get() { return this.x; }
}
const p = new Point(3), q = new Point(4);
const add = p.add.bind(p), first = p.add.bind(q, 1), both = p.add.bind(q, 1, 2, 3), again = add.bind(q, 9);
for (let i = 0; i < 3; i++) show(add(1), add(1, 2), add(1, 2, 3, 4), first(), first(5), first(5, 6), both(), both(7), again(), again(8), p.get.bind(q)());
q.x = 40;
show(first(), [1, 2].map(first), [3, 1, 2].sort(((a, b) => a - b).bind(null)), [1, 2].map(p.add, q));
q.add = add;
show(q.add(5), q.add.call(q, 6), q.add.name, p.get.bind(q).length);
const plain = function (a, b) { return typeof this + a + b; }.bind(undefined, "x");
show(plain("y"), plain());
const arrow = ((a, b) => a + b).bind({}, 5);
show(arrow(6), Reflect.apply(arrow, null, [7]));
function Made(a, b) { this.sum = a + b; }
const MadeFive = Made.bind({ sum: 1 }, 5);
show(new MadeFive(6), new MadeFive(6) instanceof Made);
const failing = function (n) { if (n === 0) throw new Error("bound " + this.x); return failing2(n - 1); }.bind(p);
const failing2 = failing;
try { failing(5); } catch (e) { show(e.message); }
function* steps(a, b) { yield this.x; yield a; yield b; }
show([...steps.bind(p, 1)(2)]);
const deep = function (n) { return n ? deep(n - 1) + this.x : 0; }.bind(p);
show(deep(200));

const word = /w(o)r(?<last>.)?/, each = /a/g, here = /b/y;
const answers = [];
for (const s of ["a word", "wor", "none", "", "w\u00e9 wor\u00e9", "\u{1f600}word"]) {
  const m = word.exec(s);
  answers.push(word.test(s), m && [...m, m.index, m.input, m.groups.last, m.length]);
}
show(answers);
for (let i = 0; i < 5; i++) show(each.test("banana"), each.lastIndex, here.test("abb"), here.lastIndex);
each.lastIndex = 4;
show(each.exec("banana").index, each.exec("banana"), each.lastIndex);
here.lastIndex = 1;
show(here.exec("abb").index, here.lastIndex);
show(/undefined/.test(), /null/.test(null), /^12$/.test(12), /5/.exec([4, 5]).index, /\[object/.test({}));
const seen = { toString() { log.push("read"); return "word"; } };
show(word.test(seen), word.exec(seen)[1]);
const others = [{ test: s => "own " + s, exec: s => [s] }, new (class { test(s) { return s.length; } exec(s) { return s; } })(), word];
for (const o of others) show(o.test("word"), o.exec("word"));
try { [null, word][0].test("a"); } catch (e) { show(e.name); }
let count = 0;
for (let i = 0; i < 300; i++) { if (/(\d)\1/.test(String(i))) count++; }
show(count);
console.log(log.join("\n"));
