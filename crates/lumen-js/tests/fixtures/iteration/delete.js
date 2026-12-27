function remove(m, s, key) {
    const saved = m.get(key);
    const a = m.delete(key), b = s.delete(key);
    if (!a || !b || m.delete(key) || s.delete(key)) throw "membership";
    return saved.n;
}
const m = new Map(), s = new Set();
let total = 0;
for (let i = 0; i < 1000; i++) {
    m.set(i, {n: 10});
    s.add(i);
    total += remove(m, s, i);
}
const out = [total], obj = {}, tail = "a".repeat(300);
for (const k of [0, NaN, obj, "key" + tail]) {
    m.set(k, {n: 11});
    s.add(k);
    const key = typeof k === "string" ? ["ke", "y", tail].join("") : k === 0 ? -0 : k;
    out.push(remove(m, s, key));
}
function drop(set, key) { return set.delete(key); }
for (let i = 0; i < 800; i++) { s.add(i); drop(s, i); }
let calls = 0;
s.add(1);
s.add(2);
for (const k of s) { calls++; if (k === 1) drop(s, 2); }
out.push(calls, s.size);
try { drop({delete: Set.prototype.delete}, 1); } catch (e) { out.push(e.name); }
s.delete = () => "late";
out.push(drop(s, 1));
out.join("|")
