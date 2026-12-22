let reads = 0;
function choose(x, other, skip) {
    return skip || x.code === "alpha" || x.code === "beta" || x.code === other.code;
}
function replace(x, other) {
    return x.code === "alpha" || (x = other, x.code === "gamma");
}
let seed = { code: "busy" };
let change = { get code() { ++reads; return reads % 4 === 3 ? "next" : "beta"; } };
let out = [];
for (let i = 0; i < 100; ++i) {
    const a = i % 4 === 0 ? change : seed;
    const b = { code: i % 3 === 1 ? "busy" : "gamma" };
    out.push(choose(a, b, i % 5 === 0), replace(a, b));
    seed.code = i % 7 === 0 ? "beta" : "busy";
}
console.log(JSON.stringify([out, reads]));
