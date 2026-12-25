class P { constructor(x) { this.x = x; } get d() { return this.x * 2; } }
const read = (p, n) => { let s = 0; for (let i = 0; i < n; i++) s += p.d; return s; };
const p = new P(9);
console.log(read(p, 3));
delete P.prototype.d; console.log(read(p, 3));
Object.defineProperty(Object.prototype, 'd', { get() { return this.x; }, configurable: true });
console.log([p.d, read(p, 3)].join(' '));
delete Object.prototype.d; console.log(read(p, 3));
Object.prototype.d = 5; console.log(read(p, 3));
