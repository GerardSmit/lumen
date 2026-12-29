//! Texts that grow in place, or whose join fits into a word, while others may still read what they were.
const show = (...parts) => console.log(parts.join(" | "));

// A text that a read replaces, while another name still has it.
const replaced = (n) => { let s = n + "abcdefghijk"; const a = s; s = s[1]; const b = n + "xyzxyzxyzxyz"; return a.length + a + s + b.length; };
const again = (n) => {
  let s = "abcdefghijk" + n, t = 0;
  for (let i = 0; i < 5; i++) { const a = s; s = s[i]; const c = "0123456789ab" + i; t += a.length + c.length; s = "abcdefghijk" + i; }
  return t + s;
};
for (const f of [replaced, again]) { let x = ""; for (let i = 0; i < 40; i++) x = f(i % 7); show(x, f(3), f(4)); }

// Everybody else keeps the text from before.
const kept = (n) => {
  let t = "the start of it";
  const all = [];
  for (let i = 0; i < n; i++) { const before = t; t += i; if (i % 3 === 0) all.push(before); t += ", "; }
  return all.join("/") + "=" + t;
};
show(kept(1), kept(12));
const twoNames = (n) => { let t = "a longer text", u = t; for (let i = 0; i < n; i++) { t += "x"; u = i % 2 ? t : u; } return t + "/" + u; };
show(twoNames(1), twoNames(4), twoNames(9));
const fields = (n) => { const o = { t: "a field with a text" }; let t = o.t; for (let i = 0; i < n; i++) { t += i; if (i === 2) o.t = t; t += "."; } return o.t + "/" + t; };
show(fields(2), fields(6));
const captured = (n) => { let t = "a captured text"; const read = () => t; const seen = []; for (let i = 0; i < n; i++) { t += i; seen.push(read()); } return seen.join(); };
show(captured(4));
const twice = (n) => { let t = "ab"; for (let i = 0; i < n; i++) t += t; return t.length + t.slice(-5); };
show(twice(1), twice(3), twice(6));
const turned = (n) => { let t = "z"; for (let i = 0; i < n; i++) t = i + t + i; return t; };
show(turned(2), turned(12));
const swapped = (n) => { let a = "first text ....", b = "second text ..."; for (let i = 0; i < n; i++) { const c = a; a = b + i; b = c; } return a + "/" + b; };
show(swapped(1), swapped(6));
const chosen = (n) => { let t = ""; for (let i = 0; i < n; i++) t += i + (i % 2 ? "a" : `${i * 2}:`); return t; };
show(chosen(9));

// A key from before is another one than the text that grew from it.
const keys = {};
{ let t = "some key: "; for (let i = 0; i < 6; i++) { keys[t] = i; t += i; keys[t] = -i; } }
show(JSON.stringify(keys));
const seen = new Map();
{ let t = ""; for (let i = 0; i < 12; i++) { t += "k" + i; seen.set(t, i); } }
show([...seen.keys()].map((k) => seen.get(k) + k.length).join());

// Numbers of every kind, in the word and behind a text.
const numbers = [0, -0, 1, -1, 9, 10, 99, 100, 12345, -99999, 999999, 1e6, 9999999, -9999999, 1e7, 99999999, 1e8, -1e7, 4294967296, 1e15, 2 ** 53,
  1e20, 1e21, 1e22, 0.5, -0.25, 0.1, 1.5e-7, 123456.789, NaN, Infinity, -Infinity];
const short = (n) => "" + n, before = (n) => n + "x", behind = (n) => "x" + n, both = (n, m) => n + "/" + m;
const long = (n) => { let t = "a text with room for more, "; t += n; t += ";"; t += n + n; t += "|" + n; return t; };
for (const n of numbers) show(short(n), before(n), behind(n), both(n, 7), both(n, n), long(n));
for (const v of [true, null, undefined, [1, 2], { toString: () => "own" }]) show(short(v), before(v), both(v, 1), long(v));

// Texts of every length around those of a word and of the moves of eight bytes.
let made = "";
for (let n = 0; n < 70; n++) {
  const part = "0123456789".repeat(7).slice(0, n);
  let t = "=";
  for (let i = 0; i < 3; i++) t += part + i;
  made += t.length + t.slice(-3) + (t.indexOf("=", 1)) + " ";
}
show(made);

// Other characters, and halves that become one.
const wide = (n) => { let t = "é"; for (let i = 0; i < n; i++) t += i % 2 ? "ü" : "a"; return t + t.length; };
show(wide(3), wide(20));
const halves = (n) => { let t = "a text that ends in "; for (let i = 0; i < n; i++) { t += "\ud83d"; t += "\ude00"; } return t.length + ":" + t.codePointAt(20).toString(16) + ":" + t; };
show(halves(1), halves(3));
const apart = "\ud83d", low = "\ude00";
show((apart + low).length, (apart + low).codePointAt(0), (apart + "x" + low).length, (apart + 1).length);

// The first operand is another one by the time of the join.
const changed = (n) => { let t = "", s = "word "; for (let i = 0; i < n; i++) { const u = s + i; s = i + ", "; t += u + s; } return t; };
show(changed(1), changed(5));
const thrown = (n) => {
  let t = "until ";
  try { for (let i = 0; i < 9; i++) { t += i; if (i === n) throw t; t += "+"; } } catch (e) { return e + "/" + t; }
  return t;
};
show(thrown(3), thrown(20));
