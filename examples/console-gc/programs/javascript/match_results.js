"use strict";
const keys = (o) => { const out = []; for (const k in o) out.push(k); return out.join(); };
const show = (m) => {
  console.log([m.length, m.index, m.input, String(m), Array.isArray(m)].join(" / "));
  console.log([keys(m), Object.keys(m).join(), JSON.stringify(m), JSON.stringify(Object.entries(m))].join(" / "));
};
const plain = /b(.)(x)?/.exec("abcd");
show(plain);
console.log([plain.groups === undefined, "groups" in plain, "indices" in plain, plain[2] === undefined, plain.hasOwnProperty(2)].join());
const named = /(?<first>\w)(?<rest>\w*)/.exec("- word");
show(named);
console.log([JSON.stringify(named.groups), Object.getPrototypeOf(named.groups) === null, keys(named.groups)].join(" / "));
const placed = /(?<a>.)(z)?(.)/d.exec("xyz");
show(placed);
console.log([JSON.stringify(placed.indices), JSON.stringify(placed.indices.groups), "indices" in placed].join(" / "));

// Results are lists like any other.
const { index, input, groups, 0: all, length } = named;
console.log([index, input, groups.first, all, length].join());
const [whole, first, ...others] = named;
console.log([whole, first, others.length, [...named].join("+"), named.slice(1).join("+"), named.concat([1]).length].join());
console.log([keys(named.slice()), keys([...named]), named.map((x) => x.length).join(), keys(Object.assign({}, plain))].join(" / "));
plain.push("more");
plain.index = 7;
plain.extra = true;
plain[0] = "changed";
show(plain);
delete plain.input;
console.log([keys(plain), plain.input === undefined, plain.length].join(" / "));
plain.length = 1;
console.log([keys(plain), plain.join(), plain.index].join(" / "));

// More groups than a short list has, and results that outlive their loop.
const many = /(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)(.)/.exec("abcdefghijklmnopqrstuvwxyz");
console.log([many.length, many.index, many.join(""), many[20], many[21] === undefined, Object.keys(many).length].join());
const kept = [];
for (let i = 0; i < 300; i++) {
  const m = /(\d)(\d*)/.exec("n" + i);
  if (i % 60 === 7) kept.push(m);
}
console.log(kept.map((m) => `${m.index}${m.input}${m[1]}${m[2]}`).join());
const re = /(\w)(\d)?/g, found = [];
let m;
while ((m = re.exec("a1b c3"))) found.push([m.index, m[1], m[2] ?? "none"].join(":"));
console.log(found.join() + " " + re.lastIndex);
console.log(["a1b".match(/\d/g).join(), "abc".match(/\d/g) === null, "a1b".match(/\d/).index, "a1b22".match(/\d+/g).length].join());
console.log([..."a1b22".matchAll(/(?<n>\d+)/g)].map((m) => m.index + m.groups.n + m.input).join());
