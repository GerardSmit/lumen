const out = [], log = (...a) => out.push(a.join(' '));
const handed = {};
(() => {
  // Functions that are there before the variable has a value.
  const early = () => later === undefined ? 'none' : later;
  log(early());
  var later = 'set';
  log(early());
  const unready = () => ready + 1;
  try { unready(); } catch (e) { log(e.name); }
  let ready = 4;
  log(unready());
  // One that several functions store in.
  let count = 0;
  const up = (n) => { count += n; return count; }, reset = () => { count = 0; };
  for (let i = 0; i < 100; i++) up(i);
  log(count, up(1));
  reset();
  log(count);
  count = 'text';
  log(up(1));
  // Beside those that a function has for each call, and those of each turn of a loop.
  const table = [1, 2, 3], base = 10;
  const make = (k) => { let own = k; return () => { own += table.length; return own + base; }; };
  const a = make(1), b = make(100);
  a();
  log(a(), b(), a());
  const each = [];
  for (let i = 0; i < 3; i++) { let square = i * i; each.push(() => square++ + i); }
  log(each.map((f) => f()).join(), each.map((f) => f()).join());
  // Functions.
  const even = (n) => n === 0 ? true : odd(n - 1), odd = (n) => n === 0 ? false : even(n - 1);
  log(even(10), odd(10));
  let step = (x) => x + 1;
  const twice = (x) => step(step(x));
  log(twice(1));
  step = (x) => x * 3;
  log(twice(1));
  step = null;
  try { twice(1); } catch (e) { log(e.name); }
  // Between two steps of a generator.
  let seen = 0;
  function* steps() { while (seen < 3) { seen++; yield seen; } }
  for (const s of steps()) seen += s === 1 ? 1 : 0;
  log(seen);
  // A list that grows between two loops.
  const grid = [];
  for (let y = 0; y < 4; y++) grid.push([y, y * 2]);
  const sum = () => { let s = 0; for (let i = 0; i < grid.length; i++) s += grid[i][1]; return s; };
  log(sum());
  grid.push([0, 5]);
  log(sum());
  // What outlives the function.
  count = 1;
  handed.next = () => ++count;
})();
log(handed.next(), handed.next());
const again = () => { let v = 0; return () => ++v; };
const x = again(), y = again();
x();
log(x(), y());
console.log(out.join('\n'));
