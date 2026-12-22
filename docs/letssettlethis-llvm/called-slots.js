// The value behind an own method slot can change without changing its layout.
function run(o, x) { return o.calculate(x) }
function make(i) { return { v: i, calculate(x) { return this.v + x + i } } }
const a = make(3), b = make(5)
const calls = []
for (let i = 0; i < 10; ++i) calls.push(run(i % 2 ? a : b, i))
a.calculate = function (x) { return this.v * x }
calls.push(run(a, 4), run(b, 4))
a.calculate = Math.abs
calls.push(run(a, -5))
a.calculate = b.calculate
calls.push(run(a, 4))
let reads = 0
Object.defineProperty(a, "calculate", { configurable: true, get() {
  reads++
  return function (x) { return this.v - x }
} })
calls.push(run(a, 6), run(a, -9), run(b, 7), reads)
delete a.calculate
const c = Object.create(b)
c.v = 8
calls.push(run(c, 12))
c.calculate = (x) => -x
calls.push(run(c, 13))
delete c.calculate
calls.push(run(c, 14))
console.log(JSON.stringify(calls))
