// Constant names can address both fixed and hashed properties.
// Every lookup can independently fail over to a getter or conversion.
const events = [], out = [];
const keys = ["first", "a longer name", "last"];
function inspect(keys, row, cost) {
  function pick(k) { return row.counts[k] < (cost[k] ?? 0); }
  return [keys.find(pick), keys.findLast(pick), keys.every(pick), keys.some(pick)];
}
function pick(keys, row, cost) {
  return keys.find(k => row.counts[k] < (cost[k] ?? 0));
}
const row = { counts: { first: 3, "a longer name": 2, last: 1 } };
const cost = { first: 2, last: 5 };
for (let i = 0; i < 80; ++i) {
  if (i === 17) cost["a longer name"] = 20;
  if (i === 26) delete cost.first;
  if (i === 34) cost["a longer name"] = undefined;
  if (i === 41) cost.last = null;
  if (i === 46) Object.setPrototypeOf(cost, { first: 6 });
  if (i === 56) Object.defineProperty(cost, "a longer name", {
    configurable: true, get() { events.push(i); return i % 2 ? 10 : 1; }
  });
  out.push(pick(keys, row, cost));
}
out.push(inspect(keys, row, cost));
const other = { first: 0, last: 9 };
out.push(inspect([], row, other), inspect(["first", , "last"], row, other));
const custom = keys.slice();
custom.find = p => { events.push("custom"); return p("last") ? "match" : "none"; };
out.push(pick(custom, row, other));
const key = { toString() { events.push("convert"); return "last"; } };
out.push(pick([key], row, other) === key);
Object.defineProperty(other, "last", { get() { events.push("throw"); throw 42; } });
try { pick(keys, row, other); } catch (e) { out.push(e); }
console.log(JSON.stringify([out, events]));
