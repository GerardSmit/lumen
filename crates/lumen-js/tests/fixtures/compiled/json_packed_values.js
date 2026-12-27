const a = [0, "x", null, 3, 4, 5, 6];
const proto = Object.create(Array.prototype);
proto[4] = "inherited";
Object.setPrototypeOf(a, proto);
let calls = "";
a[2] = { toJSON(k) {
    calls += k;
    a[3] = 33;
    delete a[4];
    Object.defineProperty(a, "5", { get() { calls += "g"; a[6] = 66; return 55; } });
    a.push(7);
    return false;
} };
console.log(JSON.stringify(a));
console.log(calls);
const b = ["ab", undefined, Symbol(), NaN, -0, Infinity, "\udfff", "a\nb"];
console.log(JSON.stringify(b));
console.log(JSON.stringify([1, 2, 3], function(k, v) {
    if (k === "0") this[1] = 22;
    return k === "2" ? undefined : v;
}, 2));
const c = [1, 2, 3];
c.push(c);
try { JSON.stringify(c); } catch (e) { console.log(e.name); }
const d = [1, { toJSON() { d.length = 1; return 42; } }, 2];
console.log(JSON.stringify(d));
