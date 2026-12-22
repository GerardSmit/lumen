// A skipped result copy must keep the original argument owners through
// all guards. An alternative callable can produce an object or throw.
const out = []
function calculate(x, y) { return x * 2 + y }
function run(f, x, y) {
  let slot = { x }
  const old = slot
  try {
    slot = f(x, y)
    return [old.x, slot, f(y, x), x, y]
  } catch (e) {
    return [old.x, slot.x, e]
  }
}
let reads = 0
for (let i = 0; i < 160; i++) {
  let f = calculate
  if (i === 21) f = (a, b) => ({ a, b })
  if (i === 41) f = () => { throw "left" }
  if (i === 61) f = (a, b) => a < b
  if (i === 81) f = () => undefined
  const x = i === 120 ? { valueOf() { reads++; return 17 } } : -i
  out.push(run(f, x, i + 0.5))
}
console.log(JSON.stringify([out, reads]))
