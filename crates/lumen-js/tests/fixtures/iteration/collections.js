function fill(m, s) {
    let absent = 0;
    for (let i = 0; i < 64; ++i) {
        const k = i * 1024;
        m.set(k, (m.get(k) ?? 0) + 1);
        s.add(k);
        if (!s.has(k + 1024 * 64)) absent++;
    }
    return absent;
}
const m = new Map(), s = new Set();
let misses = 0;
for (let j = 0; j < 80; ++j) misses += fill(m, s);
const key = {}, tail = "xyz".repeat(200);
const keys = [-0, NaN, key, "ab" + tail, 42n, false];
for (let j = 0; j < 200; j++) {
    for (const k of keys) {
        m.set(k, (m.get(k) ?? 0) + 1);
        s.add(k);
    }
}
const equal = ["a", "b", tail].join("");
let seen = 0, last;
for (const [k, v] of m) {
    if (k === 0) {
        m.delete(1024);
        m.set(1024, key);
        s.delete(NaN);
        s.add(NaN);
    }
    last = v;
    seen++;
}
let visited = 0, end;
for (const k of s) {
    if (k === 0) { s.delete(2048); s.add("added"); }
    end = k;
    visited++;
}
const old = m.get(1024);
m.set(1024, 17);
[misses, m.size, s.size, m.get(0), m.get(0 / 0), m.get(equal), m.get(key),
 m.get(BigInt("42")), m.get(false), s.has(equal), seen, last === key, old === key,
 m.get(1024), visited, end, Object.is(s.values().next().value, 0)].join("|")
