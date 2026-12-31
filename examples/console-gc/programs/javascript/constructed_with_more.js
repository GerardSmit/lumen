// Constructions that give more arguments than the constructor has parameters, which it finds in other ways.
const show = (...parts) => console.log(...parts);

function Counted(a, b) {
  this.count = arguments.length;
  this.sum = 0;
  for (let i = 0; i < arguments.length; i++) this.sum += arguments[i];
  this.first = a;
}
class Rest { constructor(first, ...rest) { this.first = first; this.rest = rest; } }
class Longer extends Rest { constructor(...all) { super(...all, "end"); this.all = all.length; } }
class Asks { constructor() { this.name = new.target.name; this.last = arguments[arguments.length - 1]; } }
class AsksToo extends Asks {}
function Other(kind) {
  if (arguments.length === 1) return { made: kind };
  if (arguments.length === 2) return arguments[1];
  if (arguments.length === 3) return 5;
  this.kind = arguments[3];
}
class Fails { constructor(a) { if (arguments.length > 2) throw new RangeError("got " + arguments.length + " " + arguments[2].text); this.a = a; } }
class Nested { constructor(depth) { this.inner = depth > 0 ? new Nested(depth - 1, { depth }, arguments[1]) : arguments[2]; } }

for (let round = 0; round < 3; round++) {
  const word = { text: "w" + round };
  show(...[new Counted(), new Counted(1), new Counted(1, 2), new Counted(1, 2, 3), new Counted(1, 2, 3, 4, 5, 6, 7, 8, 9)].map((c) => c.count + "/" + c.sum + "/" + c.first));
  show(JSON.stringify([new Rest(), new Rest(word), new Rest(1, word), new Rest(1, word, [word], round)]));
  show(JSON.stringify([new Longer(), new Longer(1), new Longer(word, 2, 3)]));
  show(JSON.stringify([new Asks(), new Asks(word), new AsksToo(1, word, "z" + round)]));
  show(JSON.stringify([new Other(1), new Other(1, word), new Other(1, 2, 3), new Other(1, 2, 3, word)]), new Other(1, word) === word);
  for (const make of [() => new Fails(word), () => new Fails(1, 2), () => new Fails(1, 2, word), () => new Fails(1, 2, word, 4)]) {
    try { show(JSON.stringify(make())); } catch (e) { show(e.name, e.message); }
  }
  let depth = 0, at = new Nested(200, word);
  while (at instanceof Nested) { depth++; at = at.inner; }
  show(depth, JSON.stringify(at));
  const list = Array.from({ length: 20 + round }, (_, i) => i);
  show(new Counted(...list).sum, new Rest(...list).rest.length, new Longer(...list).rest.length, new Counted(...list, ...list).count);
}

// Many of them, whose surplus arguments nothing else holds.
let total = 0;
for (let i = 0; i < 20000; i++) {
  total += new Counted(i, 1, 2).sum;
  total += new Rest(i, { i }, [i]).rest[0].i;
  total += new Date(i, 1, 2, 3, 4, 5, 6) < new Date(0, i) ? 1 : 0;
}
show(total);
show(new Date(0).getTime(), new Date(2020, 1, 30, 25).getDate(), new Date("2020-01-02T03:04:05Z").getTime(), isNaN(new Date(NaN)), new Date(new Date(7)).getTime());
