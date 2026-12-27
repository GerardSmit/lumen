function bounds(x, y, z) {
    return [1 / Math.min(x, y, z), 1 / Math.max(x, y, z)].join("|");
}
for (let i = 0; i < 500; ++i) bounds(i, -i, 0);
console.log(bounds(-0, 0, 0));
console.log(bounds(0, 0, -0));
console.log(bounds(0, NaN, 1));
console.log([Math.max(), Math.min(), 1 / Math.max(-0), Math.floor(), Math.imul(7)].join("|"));
let order = "";
function arg(tag, value) {
    return {valueOf() { order += tag; return value; }};
}
const fail = {valueOf() { order += "!"; throw "stop"; }};
console.log(bounds(arg("a", NaN), arg("b", 9), arg("c", 1)) + "|" + order);
console.log([Math.ceil(arg("d", -3.1)), Math.imul(arg("e", 4), arg("f", -2)), order].join("|"));
try { Math.min(NaN, fail, arg("g", 5)); } catch (e) { console.log(e + "|" + order); }
console.log([Math.hypot(-0), Math.hypot(3, 4, 0, 0), Math.hypot(0, 3, 0, 4, 0)].join("|"));
console.log(String(Math.hypot(NaN, Infinity, arg("h", 1))));
try { Math.hypot(Infinity, 0, 0, 0, fail); } catch (e) { console.log(e + "|" + order); }
