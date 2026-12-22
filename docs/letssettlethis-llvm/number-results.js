// Numeric library results must participate in later Number operations.
function arithmetic(a, b) {
  return [a + b, a - b, a * b, Object.is(a * b, -0), a / b, a % b, Number.isNaN(a % b)]
}
const x = new Uint32Array(2)
x[1] = -1
const i = new Int32Array(2)
i[1] = -1
const tests = [
  arithmetic(x[1], x[1]), arithmetic(i[1], x[0]), arithmetic(x[0], i[0]),
  arithmetic(Math.imul(65536, 32767), Math.imul(65536, 32767)),
  arithmetic(Math.imul(-1, 1), Math.imul(0, 0)),
  arithmetic(Math.fround(1), Math.fround(1 / 16777216)),
  arithmetic(Math.clz32(0), Math.clz32(1)), arithmetic(x.length, [].length),
]
console.log(JSON.stringify(tests))
function gather(a, keys, values) {
  const results = []
  for (let n = 0; n < keys.length; n++) {
    const k = keys[n]
    const before = a[k]
    a[k] = values[n]
    results.push([typeof k, typeof before, k, before, a[k]])
  }
  return results
}
for (const keys of [new Int16Array([3, 0, 2, -1, 5]), new Float64Array([1.5, 0, 2, -0, NaN]),
                     [1, '02', false, -1, 5]]) {
  const values = [6, 9, 13, 17, 25]
  console.log(JSON.stringify(gather(new Uint16Array(4), keys, values)))
  console.log(JSON.stringify(gather([3, 5, 7, 9], keys, values)))
}
function step(n) {
  const before = n++
  return [typeof before, typeof n, String(before), String(n), Object.is(before, -0)]
}
for (const n of [0, -0, 1.5, '2', -3, null, false, 1n, -5n]) console.log(JSON.stringify(step(n)))
