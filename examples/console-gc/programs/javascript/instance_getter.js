class Counter {
  constructor(a, b) {
    this.a = a;
    this.b = b;
    this.reads = 0;
  }
  get next() {
    this.reads += 1;
    return this.reads * 10;
  }
}

function derive(n) {
  let s = 1;
  for (let i = 0; i < n; i++) s = (s * 3 + i) % 17;
  return s;
}

function mutate(o, n) {
  o.a += n;
  o.b = o.a * 2;
  return o;
}

const c = mutate(new Counter(derive(3), derive(5)), derive(4));
console.log(c.a, c.b);

const sparse = [];
const limit = (derive(6) % 5) + 6;
for (let i = 0; i < limit; i += 2) sparse[i] = i + derive(i);
let seen = 0;
let total = 0;
sparse.forEach((v) => {
  seen += 1;
  total += v;
});
let undefinedByIteration = 0;
for (const v of sparse) {
  if (v === undefined) undefinedByIteration += 1;
}
console.log(sparse.length, seen, total, undefinedByIteration);

console.log(c.next, c.next, c.reads);

const other = {
  a: derive(2),
  b: 0,
  reads: 0,
  get next() {
    this.reads += 5;
    return this.reads;
  },
};
mutate(other, derive(1));
console.log(other.a, other.b, other.next, other.next);

const holes = [1, , 3];
const explicit = { x: undefined };
console.log(1 in holes, 'x' in explicit, Object.keys(holes).length, Object.keys(explicit).length);
console.log(holes[1] === undefined, explicit.x === undefined, 'y' in explicit);
