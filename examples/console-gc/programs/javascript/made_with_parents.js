// Objects made with `Object.create`, over and over, so that one place in the program makes them in different ways.
const show = (...parts) => console.log(...parts);

class Shape { constructor(name) { this.name = name; } area() { return 0; } get label() { return this.name + ":" + this.area(); } }
const square = { side: 3, area() { return this.side * this.side; } };
const make = (parent) => Object.create(parent);

const parents = [square, Shape.prototype, null, Object.prototype, square, [1, 2], null];
const seen = [];
for (let round = 0; round < 40; round++) {
  const parent = parents[round % parents.length];
  const on = make(parent);
  if (Object.getPrototypeOf(on) !== parent) show("wrong parent in round", round);
  on.name = "n" + round;
  on.side = round;
  seen.push(on);
}
show(seen[0].area(), seen[1].label, seen[1] instanceof Shape, "toString" in seen[2], "toString" in seen[3]);
show(seen[7].area(), Object.keys(seen[2]).join(), JSON.stringify(seen[9]), typeof seen[2].hasOwnProperty);
show(seen.filter((on) => Object.getPrototypeOf(on) === null).length, seen.filter((on) => on instanceof Object).length);

for (const wrong of [undefined, 1, "text", true]) {
  try { make(wrong); show("made from", wrong); } catch (e) { show(e instanceof TypeError); }
}

// One without a parent gets one, and loses it again.
const bare = make(null);
bare.x = 1;
show(bare.area === undefined, Object.setPrototypeOf(bare, square).side, bare.area(), bare.x);
show(Object.getPrototypeOf(Object.setPrototypeOf(bare, null)), bare.area, bare.x, "valueOf" in bare);

// A dictionary that grows past the fields it was made for.
const words = make(null);
for (const word of "a b c a constructor toString a b __proto__ c d e f g h i".split(" ")) words[word] = (words[word] || 0) + 1;
show(Object.keys(words).join(), words.a, words.constructor, words.__proto__);
delete words.a;
show("a" in words, Object.entries(words).length);

// A chain of them that goes at once, with parents that nothing else holds.
let last = make(null);
for (let i = 0; i < 3000; i++) { last = make(last); if (i % 300 === 0) last["at" + i] = i; }
let sum = 0;
for (const key in last) sum += last[key];
show(sum, last.at0, last.missing, "at300" in last, last instanceof Shape, square.isPrototypeOf(last));
last.at0 = 5;
show(last.at0, Object.keys(last).length);
last = null;

// One that takes the place of its own parent, which nothing else holds.
function deeper(count) {
  let on = { depth: 0 };
  for (let i = 1; i <= count; i++) { on = Object.create(on); on["of" + i] = i; }
  return on;
}
show(deeper(300).of7, deeper(300).depth, Object.getPrototypeOf(deeper(2)).of1);

// Descriptors of several forms at one place, with fields in another order, inherited ones and extra ones.
const define = (on, name, how) => Object.defineProperty(on, name, how);
const forms = [
  { value: 1, enumerable: true },
  { enumerable: false, value: 2, writable: true, configurable: true },
  { get() { return 3; }, enumerable: true, extra: 9 },
  Object.create({ value: 4, enumerable: true }),
  Object.assign(Object.create(null), { value: 5, configurable: true }),
  { value: undefined, enumerable: true },
];
for (let round = 0; round < 3; round++) {
  const on = make(round === 1 ? null : square);
  forms.forEach((how, i) => define(on, "p" + i, how));
  show(Object.keys(on).join(), on.p0, on.p1, on.p2, on.p3, on.p4, on.p5);
  show(JSON.stringify(Object.getOwnPropertyDescriptors(on)));
}
try { define({}, "x", { value: 1, get() {} }); } catch (e) { show(e instanceof TypeError); }
Object.prototype.enumerable = true;
show(Object.keys(define({}, "hidden", { value: 1 })).join());
delete Object.prototype.enumerable;
show(Object.keys(define({}, "hidden", { value: 1 })).length);
