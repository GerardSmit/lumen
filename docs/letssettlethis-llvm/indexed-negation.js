// Short-circuit truth with a word list and a typed view. Keep the
// unconverted value available for the independent final read.
function check(list, mask) {
  const values = []
  const offsets = [0, 1, 2]
  for (let i = 0; i < 80; i++) {
    const j = i % 4
    function both(d) { return d === 1 || !list[j + d] && !mask[j + d] }
    function pair(d) { const v = mask[d]; return [!v, v] }
    values.push(offsets.every(both), offsets.find(both), pair(j))
  }
  return values
}
const keys = [0, false, undefined, { ok: true }, null, 'x']
const floats = new Float32Array([0, -0, NaN, 1.25, 0, -1])
const mask = new Uint8Array([0, 1, 0, 1, 2, 0])
console.log(JSON.stringify([check(keys, mask), check(floats, keys), check(mask, floats)]))
