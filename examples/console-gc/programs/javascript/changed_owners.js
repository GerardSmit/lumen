class Both { constructor(x) { this.first = x; this.second = x; } }
class Twice { constructor(x) { this.x = x; this.x = x + 1; this.y = x; } }
function replace(n) {
    let saved = new Both({ x: 1 }), sum = 0;
    for (let i = 0; i < n; ++i) {
        const value = { x: i };
        saved = new Both(value);
        saved.first.x++;
        sum += saved.second.x;
        if (saved.first !== value || saved.second !== value) throw "owner";
        const twice = new Twice(i);
        sum += twice.x - twice.y;
    }
    return [sum, saved.first.x, saved.second.x, Object.keys(saved).join("/")].join(",");
}
function run(C, n, write) {
    const p = new Both(1);
    let s = 0;
    for (let i = 0; i < n; i++) {
        const q = new C(i);
        if (write && (i & 1)) p.first = q.first;
        s += p.first + q.second;
    }
    return s;
}
console.log(replace(1024));
console.log([run(Both, 8000, false), run(Both, 8000, true)].join(","));
let misses = 0;
Object.defineProperty(Both.prototype, "second", {
    set(v) { misses++; this.copy = v; },
    get() { return this.copy + 1; }
});
let total = 0;
for (let i = 0; i < 80; i++) total += run(Both, 100, i % 2);
console.log([total, misses].join(","));
