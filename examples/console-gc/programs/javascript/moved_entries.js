const a = new Map(), b = new Map();
const key = "a".repeat(160) + "bc";
for (let i = 0; i < 500; ++i) {
    a.set(i, i);
    b.set(499 - i, i);
}
a.set(key, 17);
b.set(key, 35);
function change(m) {
    for (let i = 0; i < 470; ++i) m.delete(i);
    for (let i = 600; i < 950; ++i) m.set(i, 2 * i);
    return 3;
}
for (let i = 0; i < 80; ++i) {
    const k = 470 + (i % 15);
    a.set(k, a.get(k) + b.get(k) + (i === 32 ? change(a) : 1));
    b.set(k, a.get(k) + 1);
}
a.set("a".repeat(159) + "abc", a.get(key) + change(a));
console.log([a.size, b.size, a.get(key), b.get(key), a.get(470), b.get(484), a.get(710)].join(","));
const it = "a1b2c3d4e5".matchAll(/([a-z])(\d)/g);
const other = it;
const first = it.next().value;
const second = other.next().value;
const names = [];
for (const m of it) {
    names.push(m[0]);
    for (const n of other) names.push(n[2]);
}
console.log([first[1], second[2], names.join(":"), other.next().done].join(","));
