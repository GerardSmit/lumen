// Objects of parsed JSON: names that repeat, that are positions, that come twice, and more of them than objects share.
const many = (n, name) => "{" + Array.from({ length: n }, (_, i) => JSON.stringify(String(name(i))) + ":" + i).join(",") + "}";
for (const n of [0, 1, 4, 33, 64, 65, 200]) {
  const text = many(n, i => "key" + i);
  const a = JSON.parse(text), b = JSON.parse(text);
  console.log(n, Object.keys(a).length, JSON.stringify(a) === text, a.key3, b["key" + (n - 1)], "key64" in a);
  a.later = 1; delete b.key0;
  console.log(Object.keys(a).slice(-2).join(), Object.keys(b)[0], b.key0, a.key0);
}
console.log(JSON.stringify(JSON.parse(many(70, i => 70 - i))).slice(0, 40));
console.log(JSON.stringify(JSON.parse(many(80, i => i % 2 ? "k" + i : i))).slice(0, 60));
const twice = JSON.parse(many(100, i => "k" + i % 70));
console.log(Object.keys(twice).length, twice.k0, twice.k29, twice.k30, Object.keys(twice)[0]);
console.log(JSON.stringify(JSON.parse('{"a":1,"b":2,"a":3}')));
const odd = JSON.parse('{"__proto__":{"x":1},"":2,"\\u0061b":3,"\\ud83d\\ude00":4,"ab ":5,"toString":6}');
console.log(Object.keys(odd).join("|"), odd.x, odd[""], odd.ab, odd["😀"], odd.toString, Object.getPrototypeOf(odd) === Object.prototype);
// Names of the same length and ends.
const near = ["abcdxfgh", "abcdyfgh", "abcdzfgh", "aXcdxfgh"];
for (let turn = 0; turn < 3; turn++) for (const name of near) {
  const o = JSON.parse(`{"${name}":${turn},"rest":1}`);
  console.log(Object.keys(o).join(), o[name], o.abcdyfgh);
}
const big = JSON.parse("[" + Array.from({ length: 3 }, () => many(70, i => "row" + i)).join(",") + "]");
big[1].row5 = "own";
console.log(big.map(r => r.row5).join(), big[2].row69);
console.log(JSON.stringify(JSON.parse(many(66, i => "n" + i), (k, v) => k === "n1" ? undefined : v)).slice(0, 30));
