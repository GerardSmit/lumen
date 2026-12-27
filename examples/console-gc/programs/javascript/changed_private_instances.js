const out = [], log = (...a) => out.push(a.join(' '));
class Pair {
  constructor(x, y) { this.y = y; this.x = x; }
  get total() { return this.x + this.y; }
  read() { return this.x; }
}
class Shift {
  constructor(x, y) { this.y = y; this.x = x; }
  get total() { return this.x - this.y; }
}

function accumulate(n) {
  const p = new Pair(1, 2);
  let sum = 0;
  for (let i = 0; i < n; ++i) {
    p.x = i;
    sum += p.total;
  }
  return sum;
}
function replace() {
  Object.defineProperty(Pair.prototype, 'total', {
    configurable: true, get() { return this.x - this.y; }
  });
  Pair.prototype.read = function () { return this.y; };
}

function maybeKeep(stop) {
  let p = new Pair(0, 1);
  for (let i = 0; i < 8; ++i) {
    const n = p.x + p.y;
    p = (i & 1) ? new Pair(n, 2) : new Shift(n, 3);
    if (i === stop) return p;
  }
  return p.x + p.y;
}
function show(p) {
  log(Object.keys(p).join(','), p.x, p.y, p instanceof Pair, p.total);
}

function deliver(n, keep) {
  let p = new Pair(1, 2);
  for (let i = 0; i < n; ++i) p = new Pair(p.x + 1, p.y + 2);
  if (keep) return p;
  return p.x;
}
function pass(n, use) {
  const p = new Pair(1, 2);
  for (let i = 0; i < n; ++i) p.x = p.x + p.y;
  return use(p);
}

function acrossCall(change) {
  const p = new Pair(5, 2);
  let n = 0;
  for (let i = 0; i < 6; ++i) {
    if (i === 3 && change) change();
    n += p.total + p.read();
  }
  return n;
}
function untilThrow(stop) {
  let p = new Pair(0, 3);
  for (let i = 0; i < 8; ++i) {
    p = new Pair(p.x + p.y, i);
    if (i === stop) throw p;
  }
  return p.x;
}

function sweep(p, n, stop) {
  'use strict';
  let sum = 0;
  for (let i = 0; i < n; ++i) {
    p.x = i;
    if (i === stop) throw p;
    sum += p.total;
  }
  return sum;
}

const existing = new Pair(12, 2);
for (let i = 0; i < 80; ++i) {
  accumulate(6);
  maybeKeep(-1);
  deliver(5, 0);
  untilThrow(-1);
  acrossCall(null);
  sweep(existing, 6, -1);
}
const handed = deliver(5, 1);
log(deliver(4, 0));
show(handed);
let calls = 0;
const received = pass(5, p => { ++calls; return p; });
log(calls, received === handed);
show(received);
existing.x = 12;
log(sweep(existing, 0, -1), existing.x, sweep(existing, 6, -1), existing.x);
try { sweep(existing, 6, 2); } catch (p) { log(p === existing, p.x, p.total); }
const closed = Object.freeze(new Pair(8, 2));
try { sweep(closed, 6, -1); } catch (e) { log(e.name, closed.x); }
let writes = 0;
Object.defineProperty(existing, 'x', {
  get() { return this.saved; },
  set(v) { ++writes; this.saved = v + 1; }
});
log(sweep(existing, 3, -1), existing.x, writes);
log(accumulate(6), maybeKeep(-1), untilThrow(-1), acrossCall(null));
const kept = maybeKeep(3);
show(kept);
show(maybeKeep(4));
try { untilThrow(5); } catch (p) { show(p); }
log(acrossCall(replace), accumulate(6));
show(kept);
delete Pair.prototype.total;
log(Number.isNaN(accumulate(6)));
Object.setPrototypeOf(Pair.prototype, { get total() { return this.y; } });
log(accumulate(6));

// Two classes with the same constructor body and fields. Only the cell
// changes after the loop warms up, with no change to either prototype.
function counter() {
  return class {
    constructor(x) { this.x = x; }
    next() { return new Target(this.x + 1); }
  };
}
const First = counter(), Second = counter();
let Target = First;
Second.prototype.next = function () { return new First(this.x + 10); };
function advance(n) {
  let p = new First(0);
  for (let i = 0; i < n; ++i) p = p.next();
  return p.x;
}
for (let i = 0; i < 80; ++i) advance(4);
log(advance(4));
Target = Second;
log(advance(4));
Target = null;
try { advance(4); } catch (e) { log(e.name); }
console.log(out.join('\n'));
