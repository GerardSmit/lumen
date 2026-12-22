// The same body can belong to distinct closures with different owners.
// A bound prefix, another body and a replacement must all be honored.
function shift(n) { return x => x + n }
function scale(n) { return x => x * n }
function outer(fn, bias) { return x => fn(x - bias) + bias }
function apply(fn, x) { return fn(x) }
function run(xs, fn) { return xs.some(fn) }
const output = []
const first = shift(1), other = shift(20), times = scale(3)
const xs = [first, other, times, first.bind(null, 71), shift(-1)]
for (let i = 0; i < 80; i++) {
  const f = xs[i % xs.length]
  output.push(apply(f, i), outer(f, 5)(i), run([-1], f), outer(shift(i), i)(3))
}
const z = { add: 2, calc(x) { return this.add + x } }
function call(x) { return z.calc(x) }
output.push(call(3))
z.calc = z.calc.bind({add: 99})
output.push(call(3))
let leaf = shift(2)
function branch(n) { return leaf(n) * 2 }
output.push(branch(3))
leaf = shift(41)
output.push(branch(3))
leaf = function (x) { throw x }
try { branch(6) } catch (e) { output.push(e) }
console.log(JSON.stringify(output))
