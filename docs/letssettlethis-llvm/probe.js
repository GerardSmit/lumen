// Standalone differential checks. Compare each line with Node.
function classify(x) {
  return [x === undefined, x === null, x != null, undefined == x, !x]
}
function numeric(x) {
  const y = x / 2
  return y ? 1 : 0
}
function sum(n) {
  let result = 0
  for (let i = 0; i < n; ++i) result += i
  return result
}
function update(x) {
  return [x++, x, --x]
}
function points(x) {
  const a = {x, y: -x}
  const b = {y: x, x: x + 1}
  const alias = a
  alias.y += b.x
  return [a.x, a.y, b.x, b.y, alias === a, a === b]
}
const values = [undefined, null, false, 0, -0, NaN, 1, '', '0', {}, []]
console.log(JSON.stringify(values.map(classify)))
console.log(JSON.stringify([0, -0, NaN, Infinity, -Infinity, 2, -2].map(numeric)))
console.log(JSON.stringify([sum(17), sum(0), update('7'), points(4)]))
const a = [10], m = new Map()
const count = a.push(...[11, 12].slice(0, 2))
m.set(...[42, a])
console.log(JSON.stringify([count, a, m.get(42) === a]))
function record(x, y, z) {
  return [{x, y}, {x, y, z}, {x, z}, {x, y}, {x, y, x: z}]
}
const shared = {label: 'long key value'}
const records = record(shared, 4, 9)
records[0].x.label = 'changed'
console.log(JSON.stringify([records, record(1, null, 2), records[0] !== records[3]]))
function strictWrite(o) {
  'use strict'
  try { o.x = 2 } catch (e) { return 'caught' }
  return 'wrote'
}
const frozen = Object.freeze({x: 1})
frozen.x = 3
const status = strictWrite(frozen)
frozen.x = 4
console.log(JSON.stringify([status, frozen.x]))
function kinds(x) {
  return [x === 'hall', 'hall' != x, x === '1234567', x === '12345678', x < 'ab', x == '7', x === false]
}
console.log(JSON.stringify(['hall', 'hal', '1234567', '12345678', 'ba', 'é', 7, false].map(kinds)))
function fields(items) {
  let total = 0
  for (let i = 0; i < items.length; i++) total += items[i].x + items[i].y
  return total
}
console.log(fields([{x: 2, y: 1}, {y: 2, x: 4}, {get x() { return 7 }, y: 9}]))
