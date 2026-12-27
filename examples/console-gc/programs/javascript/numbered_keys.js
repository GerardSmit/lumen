// Loops over the keys of objects that number their fields, with inherited, hidden and removed ones.
function keys(o) { const all = []; for (const k in o) all.push(k); return all.join(); }
const paths = {};
for (let i = 40; i > 0; i--) paths[i * 7919 % 101] = i;
paths.name = 'n';
paths[5000000000] = 'large';
console.log(keys(paths));
let sum = 0;
for (const k in paths) {
  if (k > 50) delete paths[k];
  else sum += paths[k] | 0;
}
console.log(sum + ' ' + keys(paths));
const base = { 3: 'x', 7: 'y', name: 'base', other: 1 };
for (let i = 0; i < 40; i++) base['field ' + i] = i;
const child = Object.create(base);
for (let i = 0; i < 30; i++) child[i * 2 + 1] = i;
Object.defineProperty(child, 'field 3', { value: 1, enumerable: false });
Object.defineProperty(child, 'other', { get() { return 2; }, enumerable: true });
child['field 5'] = 0;
console.log(keys(child));
const seen = [];
for (const k in child) { seen.push(k); if (seen.length === 2) { delete child[5]; child.late = 1; } }
console.log(seen.length + ' ' + seen.includes('5') + ' ' + seen.includes('late'));
