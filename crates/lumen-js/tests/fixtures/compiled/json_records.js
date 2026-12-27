const first = '{"abc":1,"a\\nb":"\\ud800","\\u0063":-0,"__proto__":9}';
const second = '{"abc":2,"a\\nb":"\\udc00","\\u0063":33,"__proto__":8}';
const others = '{"abcd":3,"abc":4,"\\u0061bc":5,"2":6,"1":7,"nested":[{"abc":1},{"abc":2}]}';
const src = "[" + [first, second, others, first, second].join(",") + "]";
let rows;
for (let k = 0; k < 150; ++k) rows = JSON.parse(src);
console.log([rows[0].abc, rows[1]["a\nb"].charCodeAt(0), Object.is(rows[0].c, -0),
    Object.getPrototypeOf(rows[0]) === Object.prototype, rows[1].__proto__, rows[3] !== rows[0]].join("|"));
console.log(JSON.stringify(rows[2]));
delete rows[0].abc;
rows[1].c = 99;
console.log(JSON.stringify(rows[3]));
console.log(JSON.parse(src, (k, v) => k === "abc" ? v * 3 : v)[2].abc);
for (const bad of ['{"abc" 1}', '{"abc\\q":2}', '{"a\\nb":3,}', '{"abc":4']) {
    try { JSON.parse("[" + [first, second, first, bad].join(",") + "]"); }
    catch (e) { console.log(e.name); }
}
