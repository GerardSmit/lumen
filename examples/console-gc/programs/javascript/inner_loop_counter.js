const out = [];
const search = (n, starts, queue, offsets) => {
  const from = new Int32Array(n).fill(-1);
  queue.set(starts);
  let head = 0, tail = starts.length;
  for (; head < tail; head++) {
    const i = queue[head];
    for (const o of offsets) { const next = i + o; if (next < n && from[next] < 0) { from[next] = i; queue[tail++] = next; } }
  }
  return [head, tail, from.join(), Array.from(queue).join()].join(' | ');
};
const captured = new Int32Array(16), steps = [1, 2];
const inside = (n) => {
  const from = new Int32Array(n).fill(-1);
  captured.set([0]);
  let head = 0, tail = 1;
  for (; head < tail; head++) {
    const i = captured[head];
    for (const o of steps) { const next = i + o; if (next < n && from[next] < 0) { from[next] = i; captured[tail++] = next; } }
  }
  return [head, tail, from.join()].join(' | ');
};
const count = (n, list) => { let k = 0, sum = 0; const seen = new Int32Array(64); for (let i = 0; i < n; i++) { for (const v of list) seen[k++] = v; sum += k; } return k + ' ' + sum + ' ' + seen.join(''); };
for (const n of [5, 9, 12]) out.push(search(n, [0], new Int32Array(16), [1, 2]), search(n, [0, 3], new Float64Array(16), [2, 3]), inside(n), count(n, [1, 2, 3]));
console.log(out.join('\n'));
