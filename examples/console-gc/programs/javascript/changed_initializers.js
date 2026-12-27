const out = [], log = (...a) => out.push(a.join(' '));
const keys = o => Object.keys(o).join(',');
class Pair {
  constructor(left, right) { this.right = right; this.left = left; }
  get code() { return 'pair'; }
  read() { return this.left; }
}
class Other {
  constructor(left, right) { this.right = right; this.left = left + 100; }
  get code() { return 'other'; }
  read() { return this.right; }
}

// A change to the second store must be noticed before the first is committed.
function intercept() {
  Object.defineProperty(Pair.prototype, 'left', {
    configurable: true,
    set(v) {
      log('setter', keys(this), this.right, v);
      this.back = v + 10;
      if (v === 49) throw 'stopped';
    }
  });
}
function pairs() {
  const kept = [];
  for (let i = 0; i < 96; i++) {
    if (i === 48) intercept();
    if (i === 50) delete Pair.prototype.left;
    try { kept[i] = new Pair(i, i + 1); } catch (e) { log(e); }
  }
  log(keys(kept[47]), kept[47].read(), keys(kept[48]), kept[48].back, kept[50].read(), kept[95].right);
}
pairs();

function choose() {
  let p, sum = 0;
  const kept = [];
  for (let i = 0; i < 64; i++) {
    p = (i & 1) ? new Pair(i, 2) : new Other(i, 2);
    kept.push(p);
    sum += p.read();
  }
  log(sum, kept[0].code, kept[0].left, kept[63].code, kept[63].left);
}
choose();

function switchClass() {
  let C = Pair;
  const kept = [];
  for (let i = 0; i < 80; i++) {
    if (i === 32) C = Other;
    if (i === 48) C = Pair;
    kept.push(new C(i, i));
  }
  log(kept[31].left, kept[32].left, kept[47].left, kept[48].left);
  for (let i = 0; i < 80; i++) {
    const ref = { n: i };
    kept[i] = new Pair(ref, ref);
  }
  log(kept[0].left === kept[0].right, kept[0].right.n, kept[79].left.n);
}
switchClass();

class Child extends Pair {
  extra = 9;
  constructor(i) { super(i, 1); this.tail = i; }
}
function children() {
  const kept = [];
  for (let i = 0; i < 80; i++) {
    if (i === 32) Object.setPrototypeOf(Child, Other);
    if (i === 40) Object.setPrototypeOf(Child.prototype, Other.prototype);
    const c = new Child(i);
    if (i === 48) Object.setPrototypeOf(c, Pair.prototype);
    if (i === 31 || i === 32 || i === 40 || i === 48) log(c.code, c.left, c.extra, c.tail);
    kept.push(c);
  }
  log(keys(kept[0]), kept[0].code, kept[0].left, kept[48].read(), kept[79].read());
}
children();

class Watch {
  read() { return 1; }
  get size() {
    if (this.n === 40) {
      delete Watch.prototype.read;
      Object.defineProperty(Watch.prototype, 'size', { configurable: true, get() { return 4; } });
    }
    return 2;
  }
}
function replace() { Watch.prototype.read = function () { return 3; }; }
class Change {
  constructor(n) {
    this.n = n;
    if (n === 48) {
      Watch.prototype.read = function () { return 5; };
      delete Watch.prototype.size;
    }
  }
}
function watches() {
  const w = new Watch();
  for (let i = 0; i < 72; i++) {
    if (i === 32) replace();
    w.n = new Change(i).n;
    const size = w.size, value = w.read ? w.read() : -1;
    if (i === 31 || i === 32 || i === 40 || i === 41 || i === 48) log(i, size === undefined ? 'gone' : size, value);
  }
}
watches();

let escaped;
class Partial {
  constructor(i, ref) {
    this.first = i;
    this.ref = ref;
    if (i === 32) { escaped = this; throw 'partial'; }
    if (i === 33) return { replacement: i };
    this.last = ref;
  }
}
function partials() {
  const kept = [];
  for (let i = 0; i < 80; i++) {
    try { kept[i] = new Partial(i, { n: i }); } catch (e) { log(e, keys(escaped)); }
  }
  log(escaped.ref.n, keys(kept[33]), kept[33].replacement, kept[79].ref === kept[79].last, kept[79].last.n);
}
partials();

class Closed { constructor(x, y) { this.x = x; this.y = y; } }
function closed() {
  for (let i = 0; i < 64; i++) {
    if (i === 32) { Closed.prototype.y = 7; Object.freeze(Closed.prototype); }
    try { new Closed(i, i); } catch (e) { log('closed', i, e.name); break; }
  }
}
closed();
console.log(out.join('\n'));
