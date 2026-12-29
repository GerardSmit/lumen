// Loops that add elements at the end of a list and take them from there, also through a second name, past the room
// that the list has, and where the list is no plain one.
const show = (...parts) => console.log(parts.join(" "));

function stack(n) {
  const l = [];
  let sum = 0, most = 0;
  for (let i = 0; i < n; i++) most = Math.max(most, l.push(i * 2));
  while (l.length) sum += l.pop();
  return [sum, most, l.length, l.pop()];
}
show("stack", ...stack(0), "|", ...stack(1), "|", ...stack(1000));

function search(graph, from) {
  const seen = new Set([from]), open = [from], order = [];
  while (open.length > 0) {
    const at = open.pop();
    order.push(at);
    for (const next of graph[at]) if (!seen.has(next)) { seen.add(next); open.push(next); }
  }
  return order.join("");
}
show("search", search([[1, 2], [3], [3, 4], [5], [0], []], 0));

function aliases(a, b, n) {
  let out = "";
  for (let i = 0; i < n; i++) {
    a.push("a" + i);
    out += b.length;
    if (i % 3 === 2) out += b.pop();
    out += a.length + (a[a.length - 1] ?? "-") + ",";
  }
  return out;
}
const one = [];
show("same", aliases(one, one, 7), one.join());
show("others", aliases([], ["x", "y", "z"], 7));

function while_reading(l, n) {
  let sum = 0;
  for (let i = 0; i < l.length; i++) { sum += l[i]; if (l.length < n) l.push(i); }
  return sum + ":" + l.length;
}
show("reading", while_reading([5], 3), while_reading([1, 2], 500));

function drain(l) {
  let out = "";
  for (let i = 0; i < 6; i++) { const v = l.pop(); out += (v === undefined ? "none" : v) + "/" + l.length + " "; }
  return out;
}
show("holes", drain([1, , 3, , ]));
show("mixed", drain([null, "text", 2.5, true, { toString() { return "object"; } }]));
show("spread", drain([...[1, 2, 3], ...one]));

function refused(l) {
  let out = 0;
  for (let i = 0; i < 3; i++) {
    try { l.push(i); } catch { out += 1; }
    try { l.pop(); } catch { out += 10; }
  }
  return out + ":" + l.length;
}
show("frozen", refused(Object.freeze([1, 2])), refused([1, 2]));

class Stack extends Array { push(v) { return super.push(v * 2); } }
function other(l) {
  for (let i = 0; i < 4; i++) l.push(i);
  let s = "";
  while (l.length) s += l.pop() + ".";
  return s;
}
show("own method", other(new Stack()), other([]));
show("no list", other({ length: 0, kept: [], push(v) { this.kept.push(v); this.length++; }, pop() { this.length--; return this.kept.shift(); } }));

function nested(n) {
  const rows = [];
  for (let y = 0; y < n; y++) {
    const row = [];
    for (let x = 0; x < n; x++) row.push(x * y);
    rows.push(row);
  }
  let s = 0;
  while (rows.length) { const row = rows.pop(); while (row.length) s = s * 3 % 1000003 + row.pop(); }
  return s;
}
show("nested", nested(20));

function made(l, f) {
  const out = [];
  for (const v of l) { out.push(f(v, out)); if (out.length > 3) out.length = 1; }
  return out.join();
}
show("changed by a call", made([1, 2, 3, 4, 5, 6, 7], (v, out) => { if (v === 3) out.push("extra"); return v; }));

function truths(l) {
  let out = "";
  for (let i = 0; i < 4; i++) {
    out += l.length ? "some" : "none";
    out += !l.length + " " + (l.length && "left") + ";";
    l.pop();
  }
  return out;
}
show("truth", truths([1, 2]));
