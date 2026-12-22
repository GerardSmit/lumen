// Different math spellings and numeric/operator guards, including mutations.
const output = []
const number = n => Number.isNaN(n) ? "NaN" : Object.is(n, -0) ? "-0" : String(n)
function pairs(x, y) {
  return [x ** y, Math.pow(x, y), Math.atan2(x, y), Math.hypot(x, y)].map(number)
}
function square(x) { return x ** 2 }
function series(values) {
  let total = 0
  for (let i = 0; i < values.length; i++) total += values[i] ** 2
  return total
}
for (const x of [0, -0, 1, -1, 2, -2, Infinity, NaN, "2", {valueOf(){ return 2 }}]) {
  for (const y of [-0, 0, 1, 2, -3, Infinity, NaN]) {
    output.push([number(x ** y), number(Math.pow(x, y)), number(square(x))])
  }
}
for (const pair of [[-0, 1], [1, 0], [3, 4], [Infinity, NaN]]) output.push(pairs(pair[0], pair[1]))
output.push(series(new Float64Array([2, -3, 4, .5])))
const original = Math.pow
Math.pow = (a, b) => a - b
output.push(pairs(3, 4))
Math.pow = original
output.push(pairs(3, 4))
console.log(JSON.stringify(output))
