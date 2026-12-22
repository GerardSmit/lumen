function read(value, index) {
    return value.charCodeAt(index);
}
function visit(value, count) {
    let v = 0;
    for (let i = 0; i < count; ++i) v += value.charCodeAt(i);
    return v;
}
const checks = [];
for (const v of ["short", "ordinary ascii text", "gâteau", "💡", "Ω", "", "abc".repeat(12)]) {
    checks.push(visit(v, v.length), read(v, -1), read(v, 0.9), read(v, "1"), read(v, v.length));
}
let count = 0;
const record = {
    x: 41,
    get charCodeAt() { ++count; return function(i) { return this.x + 2 * i; }; }
};
const counter = { valueOf() { count += 10; return 2; } };
for (let i = 0; i < 80; ++i) {
    checks.push(read(i % 3 ? "abcdefghijkl" : record, 2));
}
checks.push(read("word", counter), count, visit(record, 2), count);
console.log(JSON.stringify(checks));
