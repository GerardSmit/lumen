// Object graphs that come and go: a splay tree, binary trees, a priority queue.
const random = (seed) => () => { seed = (seed * 1103515245 + 12345) & 0x7fffffff; return seed / 0x7fffffff; };
class Node { constructor(key, value) { this.key = key; this.value = value; this.left = null; this.right = null; } }
class Splay {
  constructor() { this.root = null; this.size = 0; }
  splay(key) {
    if (this.root === null) return;
    const dummy = new Node(null, null);
    let left = dummy, right = dummy, current = this.root;
    for (;;) {
      if (key < current.key) {
        if (current.left === null) break;
        if (key < current.left.key) {
          const t = current.left; current.left = t.right; t.right = current; current = t;
          if (current.left === null) break;
        }
        right.left = current; right = current; current = current.left;
      } else if (key > current.key) {
        if (current.right === null) break;
        if (key > current.right.key) {
          const t = current.right; current.right = t.left; t.left = current; current = t;
          if (current.right === null) break;
        }
        left.right = current; left = current; current = current.right;
      } else break;
    }
    left.right = current.left; right.left = current.right;
    current.left = dummy.right; current.right = dummy.left;
    this.root = current;
  }
  insert(key, value) {
    if (this.root === null) { this.root = new Node(key, value); this.size++; return; }
    this.splay(key);
    if (this.root.key === key) return;
    const n = new Node(key, value);
    if (key > this.root.key) { n.left = this.root; n.right = this.root.right; this.root.right = null; } else { n.right = this.root; n.left = this.root.left; this.root.left = null; }
    this.root = n; this.size++;
  }
  remove(key) {
    this.splay(key);
    if (this.root === null || this.root.key !== key) return null;
    const gone = this.root;
    if (this.root.left === null) this.root = this.root.right;
    else { const right = this.root.right; this.root = this.root.left; this.splay(key); this.root.right = right; }
    this.size--;
    return gone;
  }
}
const payload = (d, tag) => d === 0 ? { array: [0, 1, 2, 3, 4], string: 'String for key ' + tag } : { left: payload(d - 1, tag), right: payload(d - 1, tag) };
const next = random(49734321);
const tree = new Splay();
const keys = [];
for (let i = 0; i < 6000; i++) { const k = next(); keys.push(k); tree.insert(k, payload(3, i)); }
for (let i = 0; i < 40000; i++) {
  const k = next();
  tree.insert(k, payload(2, i));
  const at = (next() * keys.length) | 0;
  tree.remove(keys[at]);
  keys[at] = k;
}
const make = (depth) => depth === 0 ? { left: null, right: null } : { left: make(depth - 1), right: make(depth - 1) };
const check = (t) => t.left === null ? 1 : 1 + check(t.left) + check(t.right);
let sum = 0;
for (let i = 0; i < 40; i++) sum += check(make(12));
class Heap {
  constructor(less) { this.items = []; this.less = less; }
  push(x) {
    const a = this.items; let i = a.length; a.push(x);
    while (i > 0) { const p = (i - 1) >> 1; if (!this.less(x, a[p])) break; a[i] = a[p]; i = p; }
    a[i] = x;
  }
  pop() {
    const a = this.items, top = a[0], x = a.pop();
    if (a.length === 0) return top;
    let i = 0;
    for (;;) { let c = 2 * i + 1; if (c >= a.length) break; if (c + 1 < a.length && this.less(a[c + 1], a[c])) c++; if (!this.less(a[c], x)) break; a[i] = a[c]; i = c; }
    a[i] = x;
    return top;
  }
}
const heap = new Heap((a, b) => a.cost < b.cost);
let order = 0;
for (let i = 0; i < 60000; i++) { heap.push({ cost: next() * 1000, id: i }); if (i % 3 === 2) order = (order * 31 + heap.pop().id) % 1000003; }
while (heap.items.length) order = (order * 31 + heap.pop().id) % 1000003;
console.log('trees', tree.size, sum, order);
