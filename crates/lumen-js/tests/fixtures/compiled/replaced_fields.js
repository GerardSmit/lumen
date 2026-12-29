const out = [];
const show = (...v) => out.push(v.join(' '));
class Node { constructor(v, next) { this.v = v; this.next = next; this.back = null; this.n = 0; } }
const chain = (n) => { let head = null; for (let i = n; i > 0; i--) head = new Node(i, head); return head; };

// What is replaced is still read afterwards, and nothing else has it.
function replaceAndRead(list, by) {
  let sum = 0;
  for (const n of list) { const old = n.next; n.next = by; if (old) sum += old.v; }
  return sum;
}
const holders = (k) => Array.from({ length: k }, (_, i) => new Node(i, new Node(i * 10, null)));
for (let k = 0; k < 50; k++) show(replaceAndRead(holders(40), k & 1 ? null : new Node(7, null)));

// The same through more than one step: the replaced object is the only owner of others.
function dropTail(list) {
  let sum = 0;
  for (const n of list) {
    const a = n.next, b = a.next, c = b.next;
    n.next = c;
    sum += a.v + b.v * 2 + c.v * 3 + n.next.v;
  }
  return sum;
}
for (let k = 0; k < 40; k++) show(dropTail(Array.from({ length: 30 }, (_, i) => chain(4 + (i & 3)))));

// Unlinking and linking.
function reverse(head) { let before = null; while (head) { const next = head.next; head.next = before; before = head; head = next; } return before; }
function text(head) { let t = ''; for (let n = head; n; n = n.next) t += n.v + ','; return t; }
for (let k = 0; k < 20; k++) show(text(reverse(chain(k * 3))));
function remove(head, least) { for (let n = head; n.next;) { if (n.next.v % least === 0) n.next = n.next.next; else n = n.next; } return head; }
for (let k = 2; k < 20; k++) show(text(remove(chain(60), k)));

// An object that has itself, and one that is put in itself.
function knots(list) { let c = 0; for (const n of list) { n.back = n; n.next = n.back; n.back = null; if (n.next === n) c++; n.next = null; } return c; }
for (let k = 0; k < 30; k++) show(knots(holders(20)));

// Other kinds of values take each other's place.
function kinds(list, others) {
  let t = '';
  for (let i = 0; i < list.length; i++) {
    const n = list[i], old = n.back;
    n.back = others[i % others.length];
    t += typeof old + (typeof old === 'string' ? old.length : '') + typeof n.back + ' ';
    n.back = old; n.back = 'text ' + i;
  }
  return t;
}
const others = [1, 'a text that is long enough for a buffer of its own', null, undefined, true, { x: 1 }, [1, 2], () => 1, 2.5];
for (let k = 0; k < 20; k++) { const l = holders(18); show(kinds(l, others)); show(kinds(l, others)); show(l.map((n) => n.back).join()); }

// A number that is known to be there is one no longer.
function counted(list, v) { let s = 0; for (const n of list) { n.n += 2; s += n.n; n.n = v; s += typeof n.n === 'number' ? n.n : 1000; n.n = 3; n.n += 1; s += n.n; } return s; }
for (let k = 0; k < 40; k++) show(counted(holders(10), k % 3 ? 'x' : k));

// Not every object has the field, and some cannot be changed.
class Odd { constructor() { this.v = 1; } get next() { return this.other; } set next(x) { this.other = x; this.set = (this.set || 0) + 1; } }
function mixed(list, by) { let s = 0; for (const n of list) { const old = n.next; n.next = by; s += old ? old.v : 1; s += n.next ? n.next.v : 5; } return s; }
for (let k = 0; k < 40; k++) { const l = holders(6); l.push(new Odd(), { v: 3 }, Object.freeze(new Node(1, new Node(2, null)))); try { show(mixed(l, new Node(k, null))); } catch (e) { show(e instanceof TypeError); } show(l.map((n) => Object.keys(n).join('')).join()); }

// Two names of one object.
function twice(a, b, x, y) { const p = a.next, q = b.next; a.next = x; b.next = y; return (p ? p.v : 0) + (q ? q.v : 0) + a.next.v + b.next.v; }
for (let k = 0; k < 60; k++) { const n = new Node(1, new Node(k, null)); show(twice(n, n, new Node(3, null), new Node(4, null)), twice(n, new Node(2, null), n, n)); n.next = null; }

// A list, a map and a closure go with what is replaced.
function owns(list) { let s = 0; for (const n of list) { const old = n.back; n.back = { list: [n.v, n.v + 1], map: new Map([[n.v, n]]), of: () => n.v }; if (old) s += old.list.length + old.map.size + old.of(); } return s; }
{ const l = holders(12); for (let k = 0; k < 30; k++) show(owns(l)); for (const n of l) n.back = null; }

// In a try block, and in a generator.
function guarded(list) { let s = 0; for (const n of list) { try { const old = n.next; n.next = null; if (old.v % 3 === 0) throw old; s += old.v; } catch (e) { s += e.v * 100; } } return s; }
for (let k = 0; k < 30; k++) show(guarded(holders(12)));
function* going(list) { for (const n of list) { const old = n.next; n.next = null; yield old.v; yield old.v + (n.next === null ? 1 : 0); } }
for (let k = 0; k < 10; k++) show([...going(holders(7))].join());
console.log(out.join('\n'));
