const out = [], log = (...a) => out.push(a.join(' '));
// The namespace has another name too, through which its members change.
const held = { m: Math }, floor = Math.floor, max = Math.max;
const sum = (n, change) => {
  let s = 0;
  for (let i = 0; i < n; i++) { if (i === 3) change(); s += Math.floor(i + 0.5) + Math.max(i, 1); }
  return s;
};
const wide = (n) => { let c = 0; for (let i = 0; i < n; i++) c += Math.PI > 3 ? 1 : 10; return c; };
const keep = () => {};
log(sum(6, keep), wide(3));
held.m.extra = 1;
log(sum(6, keep), wide(3));
log(sum(6, () => { held.m.floor = () => 100; }));
held.m.floor = floor;
log(sum(6, keep));
// The function is looked up before its argument is there.
const late = (n) => { let s = 0; for (let i = 0; i < n; i++) s += Math.floor((i === 1 ? (held.m.floor = () => 9) : 0, 1.5)); return s; };
log(late(3));
held.m.floor = floor;
try { sum(6, () => { delete held.m.max; }); } catch (e) { log(e.name); }
held.m.max = max;
log(sum(6, keep));
const other = { floor: () => 7, max: () => 0, PI: 1 };
log(sum(6, () => { globalThis.Math = other; }), wide(3));
globalThis.Math = held.m;
log(sum(6, keep), wide(3));
console.log(out.join('\n'));
