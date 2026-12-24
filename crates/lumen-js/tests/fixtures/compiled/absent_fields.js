const out=[]; function show(...a){ out.push(a.map(String).join(' ')); }
function named({ a, b = 5, c }) { return a + b + c; }
function opts(o) { return (o.x === undefined ? 'none' : o.x) + ':' + ('y' in o) + ':' + o.toString().length; }
function deep(o) { return o.p && o.p.q ? o.p.q : 'nothing'; }
function meth(o) { return o.hasOwnProperty('k') + '' + (o.valueOf() === o); }
function run(n) { let k = 0, s = ''; for (let i = 0; i < n; i++) { k += named({ a: i, c: 1 }); k += named({ a: i, b: 2, c: 1 }); s = opts({ z: i }) + opts({ x: i }) + deep({}) + deep({ p: { q: i } }) + deep({ p: {} }) + meth({ k: 1 }) + meth({ j: 1 }); } return k + s; }
for (let r = 0; r < 6; r++) show(run(3000));
Object.prototype.b = 100; show(run(50)); show(run(3000)); delete Object.prototype.b; show(run(3000));
Object.defineProperty(Object.prototype, 'x', { get() { return 'got' + Object.keys(this).length; }, configurable: true }); show(run(3000)); delete Object.prototype.x; show(run(3000));
Object.setPrototypeOf(Object.prototype, null); show(run(3000));
Object.prototype.p = { q: 'own' }; show(run(3000)); Object.prototype.p = 0; show(run(3000)); delete Object.prototype.p; show(run(3000));
console.log(out.join('\n'));
