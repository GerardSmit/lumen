const out = [], log = (...a) => out.push(a.join(' '));
let calls = 0;
class Pair {
  constructor(left, right) { this.right = right; this.left = left; }
  get label() { return this.left + ':' + this.right.id; }
}
function make(left, right) { return new Pair(left, right); }
function run(n, use) {
  ++calls;
  const p = make('row' + n, {id: n});
  const alias = p;
  for (let i = 0; i < 3; ++i) alias.left = p.left + i;
  const text = alias.left;
  if (use) return use(p, alias, text);
  return text + '/' + alias.right.id;
}
function unpack(n) {
  const {left, right} = make('x' + n, {id: n + 1});
  return left + '/' + right.id;
}
function nest(n) {
  const outer = make(make('inside', {id: n}), {id: n + 1});
  return outer.left.right.id + outer.right.id;
}
function across(n, act) {
  const p = make('a', {id: n});
  p.left = p.left + n;
  try {
    act();
    return p.label;
  } catch (e) {
    return p.left + '/' + e + '/' + p.right.id;
  }
}
function noChange() {}
for (let i = 0; i < 80; ++i) {
  run(i, null);
  unpack(i);
  nest(i);
  across(i, noChange);
}
calls = 0;
log(run(5, null), unpack(4), nest(7), make('here', {id: 20}).left);
const kept = run(8, (p, alias, text) => {
  log(p === alias, p instanceof Pair, text, Object.keys(p).join(','));
  return alias;
});
log(kept.label, calls);
log(across(2, () => { throw 'stop'; }));
log(across(3, () => {
  Object.defineProperty(Pair.prototype, 'label', {
    configurable: true, get() { return this.right.id + '!' + this.left; }
  });
}));
let seen = 0;
Object.defineProperty(Pair.prototype, 'right', {
  configurable: true,
  set(value) { ++seen; this.saved = value; },
  get() { return this.saved; }
});
log(run(6, null), calls, seen, kept.label);
delete Pair.prototype.right;
log(run(7, null), calls, seen);
console.log(out.join('\n'));
