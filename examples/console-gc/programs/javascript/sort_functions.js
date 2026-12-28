// Functions that tell a sort the order: what they can give, and what they can do meanwhile.
const show = (name, f) => {
  let result;
  try { result = f(); } catch (e) { result = e.name; }
  console.log(name + ": " + result);
};
const numbers = [3, 1, 2, 5, 4, 9, 7, 8, 6, 0];
show("greater", () => numbers.slice().sort((a, b) => a > b).join());
show("less", () => numbers.slice(0, 5).sort((a, b) => a < b).join());
show("text", () => numbers.slice().sort((a, b) => String(a - b)).join());
show("object", () => numbers.slice().sort((a, b) => ({ valueOf: () => b - a })).join());
show("nothing", () => numbers.slice().sort(() => {}).join());
show("absent", () => [3, undefined, 1, null, 2, 9, 8, 7, undefined, 6].sort((a, b) => a - b).map(String).join());
show("holes", () => {
  const l = [3, , 1, , 2, 9, 8, 7, 6, 5];
  l.sort((a, b) => a - b);
  return JSON.stringify(l) + l.length + (7 in l) + (8 in l);
});
show("grown", () => {
  const l = numbers.slice();
  l.sort((a, b) => { if (l.length < 12) l.push(-1); return a - b; });
  return l.join();
});
show("thrown", () => {
  const l = numbers.slice();
  try { l.sort((a, b) => { if (a === 2 || b === 2) throw new Error("two"); return a - b; }); } catch (e) { return e.message + l.join(); }
});
show("sorted", () => {
  const l = [3, 1, , 2, 9, 8, 7, 6, 5];
  const m = l.toSorted((a, b) => b - a);
  return JSON.stringify([l, m]);
});
show("itself", () => { const l = numbers.slice(); return l.sort((a, b) => a - b) === l; });
show("typed", () => new Float64Array(numbers).sort((a, b) => b - a).join());
show("no function", () => numbers.slice().sort({}));
show("undefined", () => [2, 10, 1, 33, 4].sort(undefined).join());
show("integers", () => [5, -12, 100, 10, 9, -1, 0, 1e15, -1e15, 11].sort().join());

// Many elements, of which some are equal: these keep their order.
for (const count of [8, 9, 31, 64, 100, 257]) {
  const items = Array.from({ length: count }, (_, i) => ({ key: Math.imul(i, 7919) % 23, i }));
  let calls = 0;
  const sorted = items.slice().sort((a, b) => { calls++; return a.key - b.key; });
  let right = true;
  for (let i = 1; i < count; i++) {
    const [a, b] = [sorted[i - 1], sorted[i]];
    if (a.key > b.key || a.key === b.key && a.i > b.i) right = false;
  }
  console.log([count, right, calls < count * Math.ceil(Math.log2(count)) + count].join(" "));
}

// The order of texts is that of their UTF-16 units.
const texts = ["", "a", "ab", "abcdefg", "abcdefgh", "abcdefghi", "abcdefghijklmnop", "abcdefghijklmnoq", "é", "è", "z",
  "\u{10000}", "\uffff", "\ud800", "a long text é", "a long text è", "a long text", "a long text and more"];
const order = (a, b) => a < b ? -1 : a > b ? 1 : 0;
console.log(JSON.stringify(texts.slice().sort(order)));
console.log(JSON.stringify(texts.slice().reverse().sort(order)) === JSON.stringify(texts.slice().sort()));
let steps = 0;
for (const a of texts) for (const b of texts) steps = Math.imul(steps, 3) + (a < b) + 2 * (a <= b) + 4 * (a > b) + 8 * (a >= b) + 16 * (a === b) | 0;
console.log(steps);
const pieces = texts.map((t) => (t + "#" + t).slice(0, t.length));
console.log(pieces.every((p, i) => p === texts[i] && !(p < texts[i]) && p <= texts[i]));
// A function that compares texts first and something else later.
const mixed = [["b", "a", "c", "e", "d", "h", "g", "f"], [2, 1, 3, 5, 4, 8, 7, 6], ["10", 9, "8", 70, "6", 5, "40", 3]];
for (let i = 0; i < 6; i++) console.log(mixed[i % 3].slice().sort(order).join());
