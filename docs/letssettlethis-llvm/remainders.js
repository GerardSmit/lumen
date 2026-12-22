// Include nonnumeric and fractional cases to force the ordinary arithmetic path.
function rem(a, b) { return a % b }
function describe(v) { return Object.is(v, -0) ? "-0" : String(v) }
function dynamic(a, b, out) {
  out[0] = a % b
  out[1] = a % 3
  return out
}
const result = []
let reads = 0
for (const x of [-7, -6, -0, 0, 6, 7, NaN, Infinity, 4.5, 2 ** 54, "12", {valueOf(){reads++;return -12}}]) {
  for (const y of [-3, 0, 3, 1.5, Infinity, undefined]) {
    const out = dynamic(x, y, [{}, {}])
    result.push([describe(rem(x, y)), describe(out[0]), describe(out[1])])
  }
}
console.log(JSON.stringify([result, reads]))
