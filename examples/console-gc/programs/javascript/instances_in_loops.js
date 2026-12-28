// Instances that nothing else sees for most of a loop, while something changes what is known of them now and then.
class Point {
  constructor(x, y) { this.x = x; this.y = y; }
  plus(o) { return new Point(this.x + o.x, this.y + o.y); }
  scaled(k) { return new Point(this.x * k, this.y * k); }
  size() { return this.x * this.x + this.y * this.y; }
}
const OwnPoint = Point;

function restore() {
  Point = OwnPoint;
  Shape = FirstShape;
  delete Point.prototype.plus;
  Point.prototype.plus = function (o) { return new Point(this.x + o.x, this.y + o.y); };
  Point.prototype.size = function () { return this.x * this.x + this.y * this.y; };
  delete Object.prototype.z;
  delete Object.prototype.plus;
}

// The class of a variable.
let Shape = class Shape { constructor(n) { this.n = n; } more(o) { return new Shape(this.n + o.n); } };
const FirstShape = Shape;

const seen = [];
function summed(turns, at, change) {
  let p = new Point(0, 0);
  for (let i = 0; i < turns; i++) {
    p = p.plus(new Point(i, 1));
    if (i % 10 === 9) seen.push(p.x);
    if (i === at) change(p, i);
  }
  return p.x + ':' + p.y;
}

function report(name, work) {
  let result;
  try { result = work(); } catch (e) { result = e.constructor.name; }
  restore();
  console.log(name + ' ' + result + ' ' + seen.splice(0).join(','));
}

const changes = {
  nothing() {},
  otherMethod() { Point.prototype.plus = function (o) { return new Point(this.x + 2 * o.x, this.y - o.y); }; },
  sameMethodAgain() { const f = Point.prototype.plus; Point.prototype.plus = f; },
  noMethod() { delete Point.prototype.plus; },
  methodIsText() { Point.prototype.plus = 'plus'; },
  objectMethod() { delete Point.prototype.plus; Object.prototype.plus = function (o) { return new Point(this.x, o.y); }; },
  otherField(p) { p.x = 'a'; },
  moreFields(p) { p.extra = 1; p.plus = function (o) { return new Point(o.x, o.y); }; },
  otherPrototype(p) { Object.setPrototypeOf(p, { plus(o) { return new Point(this.x + 100, o.y); } }); },
  noPrototype(p) { Object.setPrototypeOf(p, null); },
  getter() {
    Object.defineProperty(Point.prototype, 'plus', {
      configurable: true, get() { return function (o) { return new Point(this.x + 3, this.y + o.x); }; },
    });
  },
  setter() {
    Object.defineProperty(Point.prototype, 'x', { configurable: true, set(v) { seen.push('set ' + v); }, get() { return 5; } });
  },
  frozen(p) { Object.freeze(p); Object.freeze(Point.prototype); },
};
for (const name in changes) {
  if (name === 'setter' || name === 'frozen') continue;
  report(name, () => summed(40, 17, changes[name]));
  report(name + ' late', () => summed(41, 40, changes[name]));
}

const OtherShape = class Other { constructor(n) { this.n = n * 2; } more(o) { return new Shape(this.n + o.n + 0.5); } };
function shapes(turns, at, next) {
  let s = new Shape(1), kinds = '';
  for (let i = 0; i < turns; i++) {
    s = s.more(new Shape(i));
    if (i % 8 === 7) { kinds += s.constructor.name[0]; }
    if (i === at) Shape = next;
  }
  return s.n + kinds;
}
report('other class', () => shapes(30, 11, OtherShape));
report('no class', () => shapes(30, 11, undefined));
report('a function', () => shapes(30, 11, function Made(n) { this.n = n + 0.25; this.more = o => new FirstShape(o.n); }));
report('the same class', () => shapes(30, 11, FirstShape));

// Instances that meet, are compared, kept and thrown.
function kept(turns) {
  const list = [];
  let p = new Point(1, 1), last = p, same = 0;
  for (let i = 0; i < turns; i++) {
    const q = i % 3 ? p.plus(new Point(1, i)) : new Point(i, i);
    if (q === last) same++;
    if (i % 5 === 0) { last = q; list.push(q); }
    if (i % 7 === 0) p = last; else p = q;
    if (p === last) same += 100;
  }
  return same + ' ' + list.map(o => o.size()).join('/') + ' ' + (list[0] instanceof Point) + Object.keys(list[1]);
}
report('kept', () => kept(30));

function thrown(turns) {
  let p = new Point(0, 0), caught = '';
  for (let i = 0; i < turns; i++) {
    const q = new Point(i, -i);
    try {
      p = p.plus(q);
      if (i % 6 === 5) throw q;
      if (i % 6 === 2) p.missing(q);
    } catch (e) {
      caught += e === q ? e.y : e.constructor.name;
      p = q;
    }
  }
  return p.x + caught;
}
report('thrown', () => thrown(14));

function nested(rows, columns) {
  let total = new Point(0, 0);
  for (let r = 0; r < rows; r++) {
    let row = new Point(r, 0);
    for (let c = 0; c < columns; c++) {
      const step = new Point(c, r).scaled(2);
      row = row.plus(step);
      if (c === 2 && r === 1) seen.push(row);
    }
    total = total.plus(row);
  }
  return total.x + ',' + total.y + ',' + seen.map(o => o.size());
}
report('nested', () => { const r = nested(5, 4); seen.length = 0; return r; });

// A closure and a list hold the only owner of what the loop goes on with.
function handed(turns) {
  let p = new Point(0, 0);
  const box = [null], peek = () => box[0].x;
  let peeked = 0;
  for (let i = 0; i < turns; i++) {
    p = p.plus(new Point(1, 2));
    if (i % 4 === 3) { box[0] = p; p = null; peeked += peek(); p = box[0].scaled(1); box[0] = p; }
  }
  return p.x + ' ' + p.y + ' ' + peeked;
}
report('handed', () => handed(21));

// Reads of what an instance does not have itself.
function absent(turns, at) {
  let n = 0;
  for (let i = 0; i < turns; i++) {
    const p = new Point(i, 1);
    n += (p.z ?? 0) + ('z' in p ? 1000 : 0) + (p.size === Point.prototype.size ? 1 : 0);
    if (i === at) Object.prototype.z = 7;
  }
  return n;
}
report('absent', () => absent(20, 9));

report('setter', () => summed(40, 17, changes.setter));
delete Point.prototype.x;
report('after the setter', () => summed(12, 5, changes.nothing));
report('frozen', () => { 'use strict'; return summed(40, 17, changes.frozen); });
