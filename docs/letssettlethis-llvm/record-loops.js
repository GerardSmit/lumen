// Record arguments and results in loops. The promoted value at a
// continuation can differ from either its original slot or its last use.
const saved = []
let fold = weight
function weight(p) { return p.col * 31 + p.row }
function retain(p) { saved.push(p); p.row += 9; return p.col - p.row }
function coord(x, y) { return {col: y + 2, row: x - 1} }
function run(n) {
  let total = 0, scale = 1.25, previous = -1
  for (let i = 0; i < n; i++) {
    if (i === 17) fold = retain
    if (i === 19) fold = weight
    const base = i * scale
    const a = fold({col: base, row: i + previous})
    const {row, col} = coord(a, base)
    previous = row + col
    total += previous * scale
    scale += 0.125
  }
  return [total, previous, scale]
}
const result = [run(33), run(2), saved]
function withThrow(log) {
  let sum = 0, i = 0
  try {
    for (; i < 13; ++i) {
      const col = i === 9 ? {valueOf() { log.push('stop'); throw 12 }} : i + 1
      sum += weight({col, row: i * 7})
    }
  } catch (e) { log.push([sum, i, e]) }
}
withThrow(result)
function escape(n) {
  const values = []
  for (let i = 0; i < n; i++) values.push(coord(i, n - i))
  return values
}
result.push(escape(3))
console.log(JSON.stringify(result))
