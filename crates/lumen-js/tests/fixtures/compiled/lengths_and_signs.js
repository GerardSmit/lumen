function get(o) { return o.x; }
function mk(v) { var o = { x: v }; o[0] = 1; o[1] = 2; return o; }
function sum(a, n) { var s = 0; for (var i = 0; i < n; i++) { var o = a[i & 7]; s += o[o.x] === undefined ? -1 : o[o.x]; s = (s + (get(o) >> 1) + get(o) * 3) | 0; } return s; }
var a = []; for (var i = 0; i < 8; i++) a.push(mk(i - 4));
for (var r = 0; r < 60; r++) console.log(sum(a, 30000) + ' ' + r);
for (const v of [1.5, -0, 2147483648, NaN, -2147483648]) { a[3].x = v; console.log(sum(a, 30000) + ' ' + 1 / get(a[3])); }
var z = []; z.length = 2147483647; z.length++; console.log(z.length + ' ' + get({ x: 1 })); z.length = 4294967295; console.log(z.length);
