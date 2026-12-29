// Loops that change what they walk over after a comparison showed that there is an element.
const show = (name, ...values) => console.log(name + ": " + values.join(" "));

function shrinks(list) {
  let seen = 0, missing = 0;
  for (let i = 0; i < list.length; i++) {
    if (i % 3 === 1) { list.pop(); list.pop(); }
    const v = list[i];
    if (v === undefined) missing++; else seen += v;
  }
  return seen + "/" + missing + "/" + list.length;
}
show("shrinks", shrinks([1, 2, 3, 4, 5, 6, 7, 8, 9, 10]), shrinks([1, 2]), shrinks([]));

function empties(list, at) {
  const out = [];
  for (let i = 0; i < list.length; i++) {
    if (i === at) list.length = 0;
    out.push(String(list[i]));
  }
  return out.join();
}
show("empties", empties([1, 2, 3, 4], 2), empties([1.5, 2.5], 0), empties(["a", "b"], 5));

function keptLength(list, shorter) {
  let s = 0;
  const n = list.length;
  for (let i = 0; i < n; i++) {
    if (i === 2) list = shorter;
    const v = list[i];
    s += v === undefined ? 1000 : v;
  }
  return s;
}
show("keptLength", keptLength([1, 2, 3, 4], [9]), keptLength([1, 2, 3, 4], [9, 9, 9, 9]), keptLength([1, 2], []));

function twoLists(a, b, turn) {
  let s = 0;
  for (let i = 0; i < 6; i++) {
    const n = i % 2 === turn ? a.length : b.length;
    if (i < n) {
      const x = a[i], y = b[i];
      s += (x === undefined ? 100 : x) + (y === undefined ? 10000 : y);
    }
  }
  return s;
}
show("twoLists", twoLists([1, 2, 3, 4, 5, 6], [1], 0), twoLists([1], [1, 2, 3, 4, 5, 6], 0), twoLists([1, 2, 3], [1, 2, 3, 4, 5, 6], 1));

function moves(list) {
  let s = "";
  for (let i = 0; i < list.length; i++) {
    let at = i;
    if (at < list.length) { at += 2; s += list[at] + ","; }
    i++;
    s += list[i] + ";";
  }
  return s;
}
show("moves", moves([1, 2, 3, 4, 5]), moves(["a"]));

function below(list) {
  let s = "";
  for (let i = -2; i < list.length; i++) s += list[i] + ",";
  return s;
}
show("below", below([1, 2]), below([]));

function grows(list, most) {
  let s = 0;
  for (let i = 0; i < list.length; i++) {
    if (list.length < most) list.push(list[i] + 1);
    s += list[i];
  }
  return s + "/" + list.length;
}
show("grows", grows([1], 40), grows([0.5, 1], 5));

const numbers = new Float64Array([1, 2, 3]), bytes = new Uint8Array([4, 5, 6]);
function total(list) {
  let s = 0;
  for (let i = 0; i < list.length; i++) s += list[i];
  return s;
}
show("total", total([1, 2, 3]), total(numbers), total(bytes), total({ length: 2, 0: 7, 1: 8 }), total("12"), total([1, , 3]));

function units(text) {
  let s = 0;
  for (let i = 0; i < text.length; i++) { s = s * 3 + text.charCodeAt(i) | 0; if (i === 3) text = text.slice(1, -2); }
  return s;
}
show("units", units("abcdefgh"), units("aéz€bcdef"), units(""));

// Several fields of one object after another, in objects of different shapes.
class Pair { constructor(a, b) { this.a = a; this.b = b; } }
class Loud { constructor(a) { this.a = a; } get b() { return this.a * 100; } }
const made = [
  { a: 1, b: 2 }, { a: 3, b: 4 }, { b: 5, a: 6 }, { b: 7, a: 8 }, { a: 9, x: 0, b: 10 }, new Pair(11, 12), new Pair(13, 14), new Loud(15),
  { a: 1, b: 2 }, { a: 16 }, Object.create({ b: 17, a: 18 }), { a: 19, get b() { return 20; } },
];
function both(list) {
  let s = "";
  for (const { a, b } of list) s += a + "-" + b + " ";
  return s;
}
show("both", both(made), both([made[0], made[2], made[0], made[2]]));

function edited(list) {
  let s = 0;
  for (const o of list) {
    const a = o.a;
    if (a === 3) { delete o.a; o.c = 1; }
    if (a === 5) o.b = o;
    const b = o.b;
    s = s * 2 + a + (typeof b === "number" ? b : 1000) + (o.a ?? 500);
  }
  return s;
}
show("edited", edited([{ a: 1, b: 2 }, { a: 1, b: 2 }, { a: 3, b: 4 }, { a: 1, b: 2 }, { a: 5, b: 6 }, { a: 1, b: 2 }]));

function swapped(list, other) {
  let s = 0;
  for (let o of list) {
    s += o.a;
    if (o.a > 2) o = other;
    s = s * 3 + o.b + o.a;
  }
  return s;
}
show("swapped", swapped([{ a: 1, b: 2 }, { a: 2, b: 2 }, { a: 3, b: 2 }, { a: 4, b: 5 }], { b: 7, z: 1, a: 9 }));

function stored(list) {
  for (const o of list) { o.a = o.a + 1; o.b = o.a * 2; o.c = o.b - o.a; }
  return list.map((o) => o.a + ":" + o.b + ":" + o.c + ":" + Object.keys(o).join("")).join(" ");
}
show("stored", stored([{ a: 1, b: 2, c: 3 }, { a: 1, b: 2 }, { c: 0, b: 2, a: 4 }, { a: 1, b: 2, c: 3 }, { a: 5 }]));
