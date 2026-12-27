function show(n) { return Object.is(n, -0) ? "-0" : String(n); }
function parse(x) { return [Number(x), parseInt(x), parseFloat(x)].map(show).join("|"); }
for (let i = 0; i < 300; ++i) parse(String(i));
for (const x of ["-0", -0, "\ufeff+0123px", "12e-", "1.25e+2", "0x20", "-0X10", "0b11",
                 "  ", "\u00852", "Inf", "Infinity!", "9007199254740993"]) console.log(parse(x));
let order = "";
const value = { toString() { order += "t"; return "0x20"; } };
const radix = { valueOf() { order += "r"; return 10; } };
console.log([parseInt(value, radix), order, parseInt("-0x10", 16), parseInt("19", 8)].join("|"));
