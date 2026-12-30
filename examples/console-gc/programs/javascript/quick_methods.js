// Methods of texts, numbers and lists on every kind of receiver and argument.
const show = (v) => typeof v === "string" ? JSON.stringify(v) : Array.isArray(v) ? "[" + v.map(show).join() + "]" : String(v);
const attempt = (f) => { try { return show(f()); } catch (e) { return e.name; } };

const receivers = ["", "a", "Some words here", "  padded\t", "caf\u00e9 noir", "\u{1f600}b\u{1f680}", "\ud83d", "\ude00x", "x".repeat(20),
  [1, 2, 3], [], ["b", , "a"], ["a", null, undefined, 1.5, [2, [3]]], 255, -0.5, 0, 1e21, true, new String("boxed"),
  { slice: (a, b) => "own slice " + a + b, at: () => "own at", toString: (r) => "own text " + r, concat: () => "own concat", trim: () => "own trim" }];
const numbers = [undefined, 0, 1, 2.7, -1, -3, 40, NaN, Infinity, "1", null, { valueOf: () => 2 }];

const slice = (on, a, b) => on.slice(a, b), sliceOne = (on, a) => on.slice(a), sliceAll = (on) => on.slice();
const at = (on, i) => on.at(i), charAt = (on, i) => on.charAt(i), code = (on, i) => on.codePointAt(i), unit = (on, i) => on.charCodeAt(i);
const between = (on, a, b) => on.substring(a, b), from = (on, a) => on.substring(a), back = (on, a, b) => on.substr(a, b);
const radix = (on, r) => Array.isArray(on) ? on.toString() : on.toString(r), fixed = (on, n) => on.toFixed(n), repeat = (on, n) => on.repeat(n);
const start = (on, n) => on.padStart(n), end = (on, n, w) => on.padEnd(n, w), starts = (on, n, w) => on.padStart(n, w);
for (const on of receivers) {
  let line = "";
  for (const n of numbers) {
    line += [sliceOne, at, charAt, code, unit, from, radix, fixed, repeat, start].map((f) => attempt(() => f(on, n))).join(" ") + ";";
    for (const m of [undefined, 2, -1]) line += [slice, between, back].map((f) => attempt(() => f(on, n, m))).join(" ") + ";";
    for (const w of [undefined, "", "ab", "\u00e9", "\ud83d", 7]) line += attempt(() => end(on, n, w)) + attempt(() => starts(on, n, w)) + ";";
  }
  console.log(attempt(() => sliceAll(on)), line);
}

const upper = (on) => on.toUpperCase(), lower = (on) => on.toLowerCase(), trim = (on) => on.trim(), left = (on) => on.trimStart(), right = (on) => on.trimEnd();
const join = (on, by) => on.join(by), joined = (on) => on.join(), concat = (on, by) => on.concat(by), last = (on, by) => on.lastIndexOf(by);
const split = (on, by) => on.split(by), replace = (on, by, to) => on.replace(by, to), all = (on, by, to) => on.replaceAll(by, to);
const others = ["", "a", " ", "o", "\u{1f680}", 1.5, null, undefined, [2, 3], /o/g, { [Symbol.split]: () => ["own split"], [Symbol.replace]: () => "own replace" }];
for (const on of receivers) {
  let line = [upper, lower, trim, left, right, joined].map((f) => attempt(() => f(on))).join(" ");
  for (const by of others) {
    line += "; " + [join, concat, last, split].map((f) => attempt(() => f(on, by))).join(" ");
    for (const to of ["$&$&", "-", "$1", 5, (m) => "<" + m + ">"]) line += " " + attempt(() => replace(on, by, to)) + " " + attempt(() => all(on, by, to));
  }
  console.log(line);
}

// Numbers in registers, and texts that stay where they are.
function scan(text) {
  let words = 0, codes = 0, letters = "";
  for (let i = -1; i <= text.length; i++) {
    const c = text.charAt(i), n = text.codePointAt(i);
    if (c === " ") words++;
    if (n !== undefined) codes = (codes * 31 + n) % 1000003;
    if (c >= "a" && c <= "e") letters += c;
  }
  return words + " " + codes + " " + letters;
}
for (const text of ["the quick brown fox", "caf\u00e9 \u{1f600} bad", "", "abc", "abcdefgh".repeat(3)]) console.log(scan(text));

// The program's own methods come first, also when they arrive late.
const calls = (list, text, n) => [text.slice(1), list.slice(1).length, text.charAt(0), n.toString(16), list.join("-"), text.trim(), text.at(-1), list.at(-1)].join("|");
console.log(calls([1, 2, 3], " abc ", 255));
const own = [1, 2, 3];
own.join = () => "own join";
own.slice = () => "own";
console.log(calls(own, " abc ", 255));
class Words extends Array { at(i) { return "heir " + i; } }
const heir = new Words();
heir.push(4, 5);
console.log(calls(heir, "x", 10));
console.log(calls(Object.freeze([1, 2]), "yy", -1));
