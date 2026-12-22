// Both the taken and untaken branches read the private accumulator.
// A failed numeric guard must leave the ordinary call exactly one write.
function adder(value) {
  return function add(delta, twice) {
    if (twice) value += delta
    value += delta
    return value
  }
}
function series(initial) {
  let total = initial
  return [x => { total += x; return total }, () => total, x => { total = x }]
}
const log = []
const a = adder(2)
const b = adder(-4)
for (let i = 0; i < 50; i++) log.push(a(1.25, i % 2 === 0), b(0.5, false))
log.push(a("!", true), a(3, false))
const [step, read, replace] = series(12)
for (let i = 0; i < 50; ++i) step(2)
log.push(read())
replace({ valueOf() { log.push("convert"); return 10 } })
log.push(step(2), read())
replace(13)
try { step({ valueOf() { throw "bad" } }) } catch (e) { log.push(e, read()) }
const f = adder(11)
function apply(g) { return g(1, true) }
for (let i = 0; i < 35; i++) log.push(apply((i & 1) ? b : f))
console.log(JSON.stringify(log))
