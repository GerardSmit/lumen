const out = [], log = (...a) => out.push(a.join(' '));
class Point { constructor(x, y) { this.x = x; this.y = y; } get sum() { return this.x + this.y; } set both(v) { this.x = v; this.y = v; } }
const sums = (p, n) => { let s = 0; for (let i = 0; i < n; i++) s += p.sum; return s; };
const sets = (p, n) => { for (let i = 0; i < n; i++) p.both = i; return p.x + ',' + p.y; };
const points = (n) => { let s = 0; for (let i = 0; i < n; i++) s += new Point(i, 1).x; return s; };
const p = new Point(1, 2); log(sums(p, 100), sets(p, 10), points(10));
const own = new Point(1, 2); Object.defineProperty(own, 'sum', { value: 5 }); log(sums(own, 10), sums(p, 10));
class Derived extends Point { constructor(i) { super(i, 1); this.z = 2; } get sum() { return super.sum + this.z; } }
const derived = (n) => { let s = 0; for (let i = 0; i < n; i++) s += new Derived(i).sum; return s; }; log(derived(3));
Object.defineProperty(Point.prototype, 'sum', { get() { return 1000; }, configurable: true }); log(sums(p, 3), derived(3));
{ let s = 0; for (let i = 0; i < 6; i++) { if (i === 3) Object.defineProperty(Point.prototype, 'sum', { get() { return 1; }, configurable: true }); s += p.sum; } log(s); }
Object.defineProperty(Point.prototype, 'sum', { get() { if (this.x > 2) throw new RangeError('r' + this.x); return 1; }, configurable: true });
try { sums(new Point(5, 1), 3); } catch (e) { log(e.name, e.message); }
Object.defineProperty(Point.prototype, 'sum', { value: 7, configurable: true }); log(sums(p, 3));
delete Point.prototype.sum; log(sums(p, 3));
Object.defineProperty(Object.prototype, 'sum', { get() { return this.x; }, configurable: true }); log(sums(p, 3)); delete Object.prototype.sum;
Object.setPrototypeOf(p, { get sum() { return 4; } }); log(sums(p, 3), sets(p, 3), p.both);
const read = Object.defineProperty({ x: 1, y: 1 }, 'both', { get() { return 3; } }); log(sets(read, 3));
try { log(sets(Object.freeze(new Point(1, 2)), 3)); } catch (e) { log(e.name); }
class Replaced { constructor(i) { this.x = i; if (i & 1) return { x: 100 }; } }
{ let s = 0; for (let i = 0; i < 4; i++) s += new Replaced(i).x; log(s); }
function Kept(i) { this.x = i; return i & 1 ? 'text' : 7; }
{ let s = 0; for (let i = 0; i < 4; i++) s += new Kept(i).x; log(s); }
{ let s = 0; for (let i = 0; i < 4; i++) { if (i === 2) Kept.prototype = { k: 5 }; if (new Kept(i).k === 5) s++; } log(s); }
function Library() { this.x = 1; return Math.max; }
{ let s = 0; for (let i = 0; i < 3; i++) if (new Library() === Math.max) s++; log(s); }
class Asks { constructor() { this.t = new.target === Asks; } }
{ let s = 0; for (let i = 0; i < 3; i++) if (new Asks().t) s++; log(s); }
class Fails { constructor(i) { if (i === 2) throw new Error('e' + i); this.x = i; } }
{ let s = 0; for (let i = 0; i < 4; i++) { try { s += new Fails(i).x; } catch (e) { log(e.message); } } log(s); }
class Default { constructor(a = 4) { this.x = a; } }
{ let s = 0; for (let i = 0; i < 3; i++) s += new Default().x + new Default(undefined).x; log(s); }
Object.setPrototypeOf(Derived, class { constructor() { this.x = 50; this.y = 0; } });
{ let s = 0; for (let i = 0; i < 3; i++) s += new Derived(i).x; log(s); }
console.log(out.join('\n'));
