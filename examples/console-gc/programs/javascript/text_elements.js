// Elements and characters of texts, short and long, joined and cut, while the loop changes what it reads.
"use strict";
const long = "the quick brown fox jumps over the lazy dog";
const wide = "a\u00e9\u{1f642}b\u20acc and some more of it";
const show = (text) => [...text].map((c) => c.length === 1 && c >= "\ud800" && c < "\ue000" ? "half" + c.charCodeAt(0) : c).join("|");

const count = (t, x) => { let n = 0; for (let i = 0; i < t.length; i++) if (t[i] === x) n++; return n; };
console.log([count(long, "o"), count(wide, "o"), count("ab", "b"), count("", "b"), count("abcdefg", "g"), count("x\ud83dy and a good deal more", "y")].join(" "));
const past = (t, more) => { const out = []; for (let i = -1; i < t.length + more; i++) out.push(String(t[i])); return out; };
console.log(past("abc", 2).join("|"));
console.log(past(long, 1).join("|"));
console.log(past(wide, 2).map(show).join(","));

// The text changes in the loop, and so does the register that takes the element.
let t = long, all = "";
for (let i = 0; i < 60; i++) {
  let c = t[i % 7];
  all += c;
  if (i % 9 === 8) t = t + t[i % 11] + i;
  if (c === "q") c = [c]; else c = c + "!";
  all += c;
}
console.log(all);

let joined = "";
for (let i = 0; i < 30; i++) joined += "abc" + i;
let s = "";
for (let i = 0; i < joined.length; i += 3) s += joined[i];
const cut = joined.slice(5, 60);
for (let i = 0; i < cut.length; i++) s += cut[i];
for (const c of cut) s += c;
console.log(s);

const odd = [0.5, -1, 1e10, NaN, "1", "01", "length", 2, -0, true, null, undefined, 4294967296, "4294967296"];
const found = [];
for (const k of odd) found.push(String(long[k]));
console.log(found.join("|"));

let self = long;
for (let i = 5; i >= 0; i--) self = self[i > 0 ? 0 : i] ?? "none";
console.log(self);

// Lists and texts at one place.
const either = (x) => { let n = ""; for (let i = 0; i < 3; i++) n += x[i]; return n; };
console.log(either("abc") + either([1, 2, 3]) + either({ 0: "p", 2: "q" }) + either(new Uint8Array([7, 8, 9])) + either(long));
try { either(null); } catch (e) { console.log(String(e instanceof TypeError)); }

const parse = (text) => {
  let at = 0, n = 0;
  while (at < text.length) {
    const c = text[at];
    if (c >= "0" && c <= "9") n = n * 10 + (text.charCodeAt(at) - 48); else n += c === " " ? 1 : 2;
    at++;
  }
  return n;
};
console.log(String(parse("12 34 ab 5")));

// Reads, searches and lists that grow between two reads of one captured text.
const words = (text, seen) => {
  const out = [];
  let from = 0;
  for (let i = 0; i <= text.length; i++) {
    if (i < text.length && text[i] !== " ") continue;
    const word = text.slice(from, i);
    if (!seen.has(word) && !word.includes("zz") && text.indexOf(word) >= 0) { seen.set(word, i); out.push(word + text.charCodeAt(from)); }
    from = i + 1;
  }
  return out;
};
console.log(words(long + " " + long + " jazz x", new Map()).join(" "));

// Characters: whole ones, halves that do not belong together, and a text that is joined from halves.
const high = "\u{1f642}"[0], low = "\u{1f642}"[1];
for (const text of ["", "x", "ab\u00e9", "\u65e5\u672c\u8a9e text", wide, high, low + high, "a" + high + "b", (high + "x").slice(0, 1) + low + "tail", "\u{10f000}\u{10ffff}z", long + "\u{1f642}" + long]) {
  const by = [];
  for (const c of text) by.push(show(c));
  console.log(by.length + " " + by.join(",") + " " + (by.join("|") === show(text)));
}

// The loop leaves early, starts again, and the text it goes over gets another value.
let turns = 0, over = "abc";
for (let n = 0; n < 5; n++) {
  for (const c of over) { turns++; if (c === "c") { over += n; break; } if (n === 3) over = "d\u00e9f"; }
}
console.log(turns + over);
const [first, , third = "none", ...rest] = over;
const [one, two = "none"] = "\u00e9";
console.log([first, third, rest.length, one, two].join("|"));
const pair = (text) => { const it = text[Symbol.iterator](); it.next(); return [...it].join("+") + String(it.next().done); };
console.log(pair("abc") + pair(wide) + pair("x"));
function* each(text) { for (const c of text) yield c + (yield* [c]); }
console.log([...each("x\u00e9")].join("|"));

const kept = [];
for (const c of long) if (!kept.includes(c)) kept.push(c);
console.log(kept.sort().join(""));
String.prototype[Symbol.iterator] = function* () { yield this.length; };
let last = "";
for (const c of "abc") last += c;
console.log(last + [..."abcd"].join());
