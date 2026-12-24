// deep and wide structures that die at once
let l = null; for (let i = 0; i < 2000000; i++) l = [l]; l = null;
let o = null; for (let i = 0; i < 2000000; i++) o = { a: o, b: i }; o = null;
let f = null; for (let i = 0; i < 300000; i++) { const g = f; f = () => g; } f = null;
function tree(d) { return d ? { l: tree(d - 1), r: tree(d - 1), m: [d, { x: d }] } : null; }
let t = tree(16); const kept = t.l.r; t = null;
function count(n) { return n ? 1 + count(n.l) + count(n.r) + n.m[1].x : 0; }
const w = new WeakRef(kept.l), m = new WeakMap(); let k = { z: kept }; m.set(k, { back: k }); k = null;
let shared = { s: 1 }; let many = []; for (let i = 0; i < 1000; i++) many.push({ shared, other: { shared } }); many = null;
class A { constructor(n) { this.n = n; this.self = this; } } for (let i = 0; i < 10000; i++) new A(new A(i));
console.log([count(kept), w.deref() === kept.l, shared.s].join(' '));
