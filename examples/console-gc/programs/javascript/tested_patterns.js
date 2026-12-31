// Expressions asked only whether and where they match, in texts of every width and with positions of their own.
const texts = ["", "aaabbbc", "the quick brown fox jumps over 42 dogs", "één 42 naïve", "日本 42 語", "😀 42 😀", "a\nb42"];
for (const text of texts) {
  console.log([/\d+/.test(text), /^$/.test(text), /b+c?/.test(text), /./u.test(text), /^b/m.test(text)].join());
  console.log([text.search(/\d+/), text.search(/$/), text.search(/x/), text.search(/42/g)].join());
  const every = /\d/g, here = /[a-z]/y;
  const seen = [];
  for (let turn = 0; turn < 5; turn++) seen.push(every.test(text), every.lastIndex, here.test(text), here.lastIndex);
  console.log(seen.join());
}
const far = /a/g; far.lastIndex = 100; console.log(far.test("aaa") + " " + far.lastIndex);
const joined = "x".repeat(40) + texts[2] + "1".repeat(3);
console.log(/42 dogs1{3}$/.test(joined) + " " + joined.search(/111/));
const fail = /(a+)+$/; console.log(fail.test("aaaaaaaaaaaaaaaab"));
const log = [];
const odd = { toString() { log.push("read"); return "b42"; } };
console.log(/\d/.test(odd) + " " + /undefined/.test(undefined) + " " + /1/.test(1) + " " + log.join());
const keeps = /b/g; keeps.lastIndex = 2; console.log("abb".search(keeps) + " " + keeps.lastIndex);
// Each time round makes an expression of its own, whether or not the one before is still there.
const kept = [], known = new WeakMap();
for (let i = 0; i < 6; i++) {
  const made = /a/g;
  console.log(made.lastIndex + " " + known.has(made) + " " + kept.includes(made));
  made.test("aaa");
  known.set(made, i);
  if (i % 2) kept.push(made);
}
console.log(kept.map(e => e.lastIndex + ":" + known.get(e)).join());
const make = () => /x/y;
console.log((make() === make()) + " " + new Set([make(), make(), make()]).size);
const inner = text => { const e = /[0-9]+/g; const found = []; while (e.test(text)) { found.push(e.lastIndex); if (text.length > 3) found.push(inner(text.slice(2)).length); } return found; };
console.log(inner("1 22 333 4").join());
