// Results of matches that die, and others that take their place.
const show = (m) => JSON.stringify([m.length, [...m], m.index, m.input, m.groups && { ...m.groups }, Object.keys(m)]);
const text = "a1b22c333d4444";

function changed(k) {
  const m = /([a-z])(\d+)/.exec(text.slice(k * 2));
  if (k === 0) m.push("more", "and more");
  if (k === 1) m.extra = "extra";
  if (k === 2) delete m.input;
  if (k === 3) m.length = 0;
  if (k === 4) m[0] = { own: m[1] };
  return m;
}

// Each kind of change, and what comes after it in the same place.
for (let round = 0; round < 3; round++) {
  for (let k = 0; k < 5; k++) {
    const m = changed(k);
    if (round === 2) console.log(show(m));
    const next = /[a-z](\d)/.exec(text);
    if (round === 2) console.log(show(next));
  }
}

// Some are kept while the rest dies.
const kept = [];
let sum = 0;
for (let i = 0; i < 300; i++) {
  let nth = 0;
  for (const m of text.matchAll(/([a-z])(\d+)/g)) {
    sum += m.index + m[2].length;
    if (i % 100 === nth) kept.push(m);
    nth++;
  }
}
console.log(sum);
for (const m of kept) console.log(show(m));

// Patterns with different numbers of groups, in turn.
const patterns = [/\d/, /(\d)(\d)?/, /(((((((((((((((((\d)))))))))))))))))/, /(?<letter>[a-z])(?<digits>\d+)/, /(x)?\d/];
let all = "";
for (let i = 0; i < 40; i++) {
  const m = patterns[i % patterns.length].exec(text);
  if (i > 34) console.log(show(m));
  all += m.length + "," + m.index + ";";
}
console.log(all.length);

// With positions.
for (let i = 0; i < 3; i++) {
  const m = /(?<letter>[a-z])(\d+)/d.exec("  " + text);
  if (i === 2) console.log(JSON.stringify([m.indices[0], m.indices[2], m.indices.groups.letter, m.length, m.index]));
}

// A list that a function gets as its own, frozen ones, and one that holds itself.
function last(...given) { return given[given.length - 1]; }
let out = 0;
for (let i = 0; i < 50; i++) {
  const m = /(\d)(\d)/.exec(text);
  out += +last(...m);
  if (i % 3 === 0) Object.freeze(m);
  if (i % 5 === 0 && !Object.isFrozen(m)) m[1] = m;
  if (i % 7 === 0 && !Object.isFrozen(m)) m.input = m;
}
console.log(out);
const fresh = /(\d)(\d)/.exec(text);
console.log(show(fresh) + Object.isFrozen(fresh));
fresh[5] = "far";
console.log(JSON.stringify(fresh));
