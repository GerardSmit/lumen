// Objects that take over all fields of others, by Object.assign and by spread, again and again for the same kinds.
const show = v => console.log(JSON.stringify(v) + " " + Object.keys(v).join());
const a = { x: 1, y: { deep: 1 } }, b = { z: 3 }, over = { y: "own", x: 7, w: 4 }, none = {};
class Point { constructor(x) { this.x = x; } get len() { return this.x; } }
for (let turn = 0; turn < 4; turn++) {
  show(Object.assign({}, a, b));
  show(Object.assign({}, a, over));
  show(Object.assign({ q: 0, y: 1 }, a, none, over, b));
  show({ ...a, ...b });
  show({ ...a, ...over });
  show({ q: 1, ...a, last: 2 });
  show({ ...b, ...a, ...b, ...over });
  const p = Object.assign(new Point(turn), a, b);
  show(p); console.log(p.len + " " + (p instanceof Point) + " " + (p.y === a.y));
  const same = { x: 1 }; show(Object.assign(same, same));
}
// More fields than there was room for.
const wide = Object.fromEntries(Array.from({ length: 30 }, (_, i) => ["f" + i, i]));
for (let turn = 0; turn < 3; turn++) { const o = { first: turn }; Object.assign(o, wide, a); console.log(Object.keys(o).length + " " + o.f29 + " " + o.x); }
// A setter that the target inherits runs for an assignment, not for a definition.
const seen = [];
const assign = () => Object.assign({ k: 1 }, { late: 2, more: 3 });
const spread = () => ({ k: 1, ...{ late: 2, more: 3 } });
for (let turn = 0; turn < 3; turn++) { show(assign()); show(spread()); }
Object.defineProperty(Object.prototype, "late", { set(v) { seen.push(v); }, configurable: true });
for (let turn = 0; turn < 2; turn++) { show(assign()); show(spread()); }
delete Object.prototype.late;
show(assign()); console.log(seen.join());
class Watch { set x(v) { seen.push("x" + v); } }
for (let turn = 0; turn < 3; turn++) show(Object.assign(new Watch(), a, b));
console.log(seen.join());
// Targets that refuse, and sources with getters.
for (const target of [Object.freeze({ x: 0 }), Object.preventExtensions({ x: 0 })]) {
  try { Object.assign(target, a); console.log("taken"); } catch (e) { console.log(e instanceof TypeError); }
}
let reads = 0;
const counting = { get x() { return ++reads; }, z: 1 };
for (let turn = 0; turn < 2; turn++) { show(Object.assign({ x: 0 }, counting)); show({ z: 0, ...counting }); }
// What a field held goes once.
let held = { big: [1, 2, 3] };
for (let turn = 0; turn < 3; turn++) { held = Object.assign({ big: held }, { big: [turn] }); show(held); }
