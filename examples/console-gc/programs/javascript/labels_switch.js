const grid = [[1, 2, 3], [4, 5, 6], [7, 8, 9]];
let found = null;
outer: for (let r = 0; r < grid.length; r++) {
  for (let c = 0; c < grid[r].length; c++) {
    if (grid[r][c] === 5) { found = [r, c]; break outer; }
    if (grid[r][c] % 2 === 0) continue outer;
  }
}
console.log(found.join(','));

let skipped = 0;
rows: for (const row of grid) {
  for (const v of row) {
    if (v > 6) break rows;
    if (v % 3 === 0) { skipped++; continue rows; }
  }
}
console.log(skipped);

function classify(n) {
  switch (true) {
    case n < 0: return 'negative';
    case n === 0: return 'zero';
    case n < 10: return 'small';
    default: return 'large';
  }
}
console.log([-5, 0, 7, 70].map(classify).join(','));

function fall(x) {
  const out = [];
  switch (x) {
    case 1: out.push('one');
    case 2: out.push('two'); break;
    case 3: { out.push('three'); }
    default: out.push('dflt');
    case 4: out.push('four');
  }
  return out.join('>');
}
console.log(fall(1), fall(2), fall(3), fall(4), fall(9));

let n = 0;
loop: while (true) {
  switch (n++) {
    case 0: continue loop;
    case 1: break;
    case 5: break loop;
  }
}
console.log(n);

const kinds = ['a', 'b', 'c'].map((k) => {
  switch (k) { case 'a': return 1; case 'b': return 2; }
  return 0;
});
console.log(kinds.join(''));

block: {
  console.log('in block');
  if (kinds.length === 3) break block;
  console.log('unreachable');
}
console.log('after block');
