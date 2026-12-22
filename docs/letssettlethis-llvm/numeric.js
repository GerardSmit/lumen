// Execute in a fresh process. Stateful calls deliberately reuse one call site.
function mixed(x, k) {
  const product = Math.imul(x, k)
  return [x & k, x | k, x ^ k, x << k, x >> k, x >>> k,
    product, product ^ x, product >>> 0, product >> -1, product << 64,
    (product ^ (product >>> 15)) >>> 0, Math.imul(product, 2221713035)]
}
function scalar(x) {
  return [Number.isInteger(x), Number.isFinite(x), Number.isNaN(x),
    Math.abs(x), Math.ceil(x), Math.floor(x), Math.trunc(x),
    1 / Math.trunc(x) === -Infinity, 1 / Math.abs(x) === Infinity,
    Math.min(x, -0), Math.max(-0, x), 1 / Math.min(x, 0) === -Infinity,
    1 / Math.max(x, 0) === Infinity]
}
const inputs = [0, -0, 0.125, -7.75, 5e-324, -2147483648, 2147483648,
  4294967295, 4294967296, -4294967315, 9007199254740991, 1e28, -1e110,
  Infinity, -Infinity, NaN, true, false, '3', 'not numeric', null, undefined]
for (const x of inputs) {
  for (const k of [0, 1, -3, 31, 32, 63, 2147483651]) {
    console.log(JSON.stringify(mixed(x, k)))
  }
  console.log(JSON.stringify(scalar(x)))
}
function apply(receiver, x, y) { return receiver.op(x, y) }
function calculate(x, y) { return Math.imul(x, y) }
const saved = Math.imul
const local = {op: saved}, other = {op: Math.min}
let trace = []
const accessor = {get op() { trace.push(10); return Math.max }}
const values = []
for (const obj of [local, local, other, other, accessor, local]) values.push(apply(obj, -3, 4))
local.op = function (x, y) { trace.push(this === local); return x + y }
values.push(apply(local, 10, 4))
local.op = Math.max
values.push(apply(local, 10, 4))
delete local.op
local.op = saved
values.push(apply(local, 10, 4))
values.push(calculate(5, 3), calculate(5, -1))
Math.imul = (x, y) => x - y
values.push(calculate(5, 3))
Math.imul = saved
values.push(calculate(5, 3))
function left() { trace.push(1); Math.imul = Math.max; return 6 }
function right() { trace.push(2); return 7 }
values.push(Math.imul(left(), right()), calculate(2, 8))
Math.imul = saved
values.push(Math.imul(11, 3, left()))
Math.imul = saved
console.log(JSON.stringify([values, trace]))

// Canonical and noncanonical keys must not silently collapse into one slot.
const array = [1, 2, 3]
array['1'] = 7
array['01'] = 8
array['-0'] = 9
array[1.5] = 10
array[-1] = 11
array[4294967295] = 12
const map = new Map()
map.set('1', 'text')
map.set(1, 'numeric')
console.log(JSON.stringify([array, array['1'], array['01'], array['-0'], array[-0],
  array['1.5'], array['-1'], array['4294967295'], array.length, map.get('1'), map.get(1)]))
delete array['1']
console.log(JSON.stringify([array, 1 in array, '1' in array, array.length]))
