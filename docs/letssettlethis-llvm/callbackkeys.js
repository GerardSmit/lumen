// Repeated calls through an argument. Surplus arguments have effects
// even when the selected function ignores them.
let side = 0
const ids = []
function use(fn, x) {
  return fn(x, ++side)
}
function relay(fn, x) { return use(fn, x) }
function twice(x) { return x * 2 }
function other(x, y) { return x - y }
function make(bias) { return x => x + bias }
for (let i = 0; i < 16; i++) ids.push(relay(twice, i))
const alternatives = [twice, other, make(10), make(20), () => false,
  function (x) { return x + "!" }, null, twice]
for (let i = 0; i < alternatives.length; i++) {
  try { ids.push(relay(alternatives[i], i)) } catch { ids.push("caught") }
}
const flag = () => true
function invoke(check, a, b) { return check(a, b) }
for (let i = 0; i < 12; i++) ids.push(invoke(flag, i, -i))
console.log(JSON.stringify([side, ids]))
