// A dynamic tag comparison can only fold empties. Objects can still
// convert on a loose comparison, and false, 0 and "" are not empty.
const calls = []
const record = {valueOf() { calls.push(1); return 0 }}
const values = [null, undefined, true, false, 0, -0, NaN, 1, "", "0", "longer than seven", record, {}]
const report = []
function compare(x, y) { return [x === y, x == y, x !== y, x != y] }
function run(x) {
  let n = 0
  for (let i = 0; i < values.length; i++) {
    const y = values[i]
    report.push(compare(x, y))
    if (y === void 0) n++
    if (y == null) n += 3
    if (y === null) n *= 2
  }
  return n
}
console.log(JSON.stringify([values.map(run), report, calls.length]))
