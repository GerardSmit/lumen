// Headless differential fixture for JS integer words, dynamic and typed indexing.
function operators(x, y) {
  return [x & y, x | y, x ^ y, x << y, x >> y, x >>> y, ~x, (~x) >>> y]
}
function values(list) {
  const result = []
  for (const v of list) result.push(v)
  return result
}
function replace(list, at, n) {
  let old = list[at]
  list[at] = n
  return [old, list[at], 1 / list[at] === -Infinity]
}
function fold(list) {
  let total = 0, all = 0
  for (let i = 0; i < list.length; i++) {
    total += list[i]
    all ^= list[i] << i
  }
  return [total, all]
}
const ints = new Int32Array([-1, 0, -37, 31, 32, -2147483648, 2147483647])
const uints = new Uint32Array([4294967295, 0, 7, 31, 33, 2147483648])
for (let i = 0; i < ints.length; ++i) {
  const a = ints[i]
  for (let j = 0; j < uints.length; ++j) {
    const b = uints[j]
    const x = Math.imul(a, 1)
    const y = Math.imul(b, 1)
    console.log(JSON.stringify([operators(a, b), operators(x, y), operators(a, y),
      operators(x, b), operators(b, x), operators(x + 0.25, b)]))
  }
}
function varied(view) {
  const result = []
  const numbers = [-0, 1.99, -10.25, 256, -257, 4294967295, 2147483648, 9007199254740991]
  for (let i = 0; i < numbers.length; ++i) result.push(replace(view, i, numbers[i]))
  const before = values(view)
  result.push(replace(view, 11, 42), replace(view, -1, 53), replace(view, 2, '9'))
  return [before, result, values(view), fold(view)]
}
for (const view of [new Int8Array(8), new Uint8Array(8), new Uint8ClampedArray(8),
  new Int16Array(8), new Uint16Array(8), new Int32Array(8), new Uint32Array(8),
  new Float32Array(8), new Float64Array(8)]) {
  console.log(JSON.stringify(varied(view)))
}
const buffer = new ArrayBuffer(32)
const all = new Uint8Array(buffer)
const section = new Int32Array(buffer, 8, 3)
section[1] = -1
all[12] = 7
console.log(JSON.stringify([values(section), values(all), replace(section, 3, 10), values(all)]))
function each(items) {
  const output = []
  for (const v of items) {
    output.push(v)
    if (output.length === 1) {
      items[1] = 'updated item'
      items.push({a: 5})
    }
  }
  return [output, output[output.length - 1] === items[items.length - 1]]
}
console.log(JSON.stringify(each([{a: 1}, , , 'hi'])))
function nested(rows) {
  let n = 0
  for (const row of rows) {
    for (const value of row) {
      if (value === -1) break
      if (value === 7) continue
      n += value
    }
  }
  return n
}
console.log(nested([[7, 4], [8, -1, 9], [], [12, 3]]))
