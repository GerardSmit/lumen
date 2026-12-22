// Repeat an operand, overwrite it with an unboxed return, change the
// callee and pass an object that converts through user code. No stale
// machine argument can leak from an earlier iteration or past a throw.
let conversions = 0
const record = {valueOf() { conversions++; return 19 }}
function pair(a, b, x) { return {x:a + b, y:x + 0.125} }
function fallback(a, b, x) { return {x:+a - b, y:-x} }
function fold(p, y) { return (p.x + p.y) * y }
function compute(limit, replacement, withError) {
  let sum = 0, x = 1, saved = 0, f = pair
  for (let i = 0; i < limit; i++) {
    if (i === 17) f = replacement
    if (i === 24) f = pair
    const arg = i === 26 ? record : x
    const {x: a, y} = f(arg, arg, x)
    saved = y
    x = fold({x:a, y}, 0.125)
    sum += x + i * 0.01
    if (withError && i === 30) throw [x, sum, saved]
  }
  return [x, sum, saved]
}
function test(f) {
  const values = [compute(200, f, false)]
  try { compute(40, f, true) } catch (e) { values.push(e) }
  return values
}
function numbers() {
  let a = 0.01, b = 0.5
  for (let n = 0; n < 100; n++) {
    const {x, y} = pair(a, a, b)
    b = y
    a = fold({x, y}, -0.5)
  }
  return [a, b]
}
console.log(JSON.stringify([test(pair), test(fallback), numbers(), conversions]))
